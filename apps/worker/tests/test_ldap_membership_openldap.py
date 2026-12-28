"""Offline protocol proof for transactional OpenLDAP membership writes."""

# ruff: noqa: PLR0911, PLR0912, PLR2004

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any
from uuid import uuid4

import pytest
from ldap3.core.results import RESULT_ASSERTION_FAILED, RESULT_SUCCESS
from ldap3.protocol.rfc4511 import ModifyRequest
from pyasn1.codec.ber import encoder
from pydantic import SecretStr
from urm_directory_ldap import managed_move, membership_openldap
from urm_directory_ldap.plugin import LdapConfig, LdapDirectory

from urm_worker.plugins.capabilities import MembershipWriteRequest
from urm_worker.plugins.context import ActionContext, SecretRef
from urm_worker.plugins.resources import ResourceError

_TXN_OID = "1.3.6.1.1.21.2"
_ASSERTION_OID = "1.3.6.1.1.12"
_USER_DN = "uid=alice,ou=People,dc=example,dc=test"
_BOB_DN = "uid=bob,ou=People,dc=example,dc=test"
_GROUP_DN = "cn=admins,ou=Groups,dc=example,dc=test"


@dataclass
class _State:
    dn: str
    identity: str
    revision: str
    classes: list[str]
    uid: str | None = None
    gid: str | None = None
    members: list[str] = field(default_factory=list)
    member_uids: list[str] = field(default_factory=list)
    member_of: list[str] = field(default_factory=list)


class _Directory:
    def __init__(self, users: list[_State], groups: list[_State]) -> None:
        self.users = users
        self.groups = groups
        self.counter = 0

    def _row(self, state: _State, *, user: bool) -> dict[str, Any]:
        raw: dict[str, list[bytes]] = {
            "entryUUID": [state.identity.encode()],
            "entryCSN": [state.revision.encode()],
            "objectClass": [value.encode() for value in state.classes],
        }
        if user:
            if state.uid is not None:
                raw["uid"] = [state.uid.encode()]
            if state.gid is not None:
                raw["gidNumber"] = [state.gid.encode()]
            raw["memberOf"] = [value.encode() for value in state.member_of]
        else:
            raw["member"] = [value.encode() for value in state.members]
            raw["memberUid"] = [value.encode() for value in state.member_uids]
            if state.gid is not None:
                raw["gidNumber"] = [state.gid.encode()]
        return {"dn": state.dn, "raw_attributes": raw}

    def search(
        self,
        _connection: object,
        base: str,
        query: str,
        *,
        search_scope: str,
        **_kwargs: object,
    ) -> list[dict[str, Any]]:
        if search_scope == "BASE":
            for user in self.users:
                if user.dn.casefold() == base.casefold():
                    return [self._row(user, user=True)]
            return []
        if "entryUUID=" in query:
            identity = query.split("entryUUID=", 1)[1].split(")", 1)[0]
            for user in self.users:
                if user.identity == identity:
                    return [self._row(user, user=True)]
            for group in self.groups:
                if group.identity == identity:
                    return [self._row(group, user=False)]
            return []
        if "(uid=" in query:
            uid = query.split("(uid=", 1)[1].split(")", 1)[0]
            return [self._row(user, user=True) for user in self.users if user.uid == uid]
        return []

    def _find(self, dn: str) -> tuple[_State, bool] | None:
        for user in self.users:
            if user.dn.casefold() == dn.casefold():
                return user, True
        for group in self.groups:
            if group.dn.casefold() == dn.casefold():
                return group, False
        return None

    def apply(self, queued: list[dict[str, Any]]) -> None:
        for item in queued:
            found = self._find(item["dn"])
            if found is None:
                continue
            state, is_user = found
            self.counter += 1
            state.revision = f"20261227000000.{self.counter:06d}Z#000000#000#000000"
            if is_user:
                continue
            for attribute, (operation, values) in item["changes"].items():
                target = state.members if attribute == "member" else state.member_uids
                for raw in values:
                    value = raw.decode()
                    if operation == 0:
                        if value not in target:
                            target.append(value)
                    elif value in target:
                        target.remove(value)
                if attribute == "member" and any(
                    value.casefold() == "groupofnames" for value in state.classes
                ):
                    for raw in values:
                        member = self._find(raw.decode())
                        if member is None or not member[1]:
                            continue
                        if operation == 0:
                            if state.dn not in member[0].member_of:
                                member[0].member_of.append(state.dn)
                        elif state.dn in member[0].member_of:
                            member[0].member_of.remove(state.dn)


class _Connection:
    def __init__(self, directory: _Directory) -> None:
        self.directory = directory
        self.strategy_type = "SYNC"
        self.bound = True
        self.result: dict[str, Any] = {"result": RESULT_SUCCESS}
        self.strategy = self
        self.next_mid = 1
        self.enqueued: list[dict[str, Any]] = []
        self.start_code = RESULT_SUCCESS
        self.start_value: object = b"txn-1"
        self.queue_code = RESULT_SUCCESS
        self.end_code = RESULT_SUCCESS
        self.end_ack = True
        self.end_response_value: bytes | None = None
        self.commit_override: bool | None = None
        self.extended_oids: list[str] = []

    def extended(self, oid: str, request_value: object = None, controls: object = None) -> bool:
        del controls
        self.extended_oids.append(oid)
        if oid == managed_move._START:
            self.result = {"result": self.start_code, "responseValue": self.start_value}
            return self.start_code == RESULT_SUCCESS
        if oid == managed_move._END and request_value is not None:
            assert isinstance(request_value, managed_move.TxnEndReq)
        commit = bool(request_value["commit"]) if request_value is not None else False  # type: ignore[index]
        if self.end_code != RESULT_SUCCESS:
            self.result = {"result": self.end_code}
            if self.end_response_value is not None:
                self.result["responseValue"] = self.end_response_value
            return False
        if commit and self.end_ack:
            self.directory.apply(self.enqueued)
        self.result = {"result": RESULT_SUCCESS}
        return self.end_ack

    def send(self, kind: str, request: object, controls: object) -> int:
        assert kind == "modifyRequest"
        assert isinstance(request, ModifyRequest)
        changes: dict[str, tuple[int, list[bytes]]] = {}
        for change in request["changes"]:
            attr = str(change["modification"]["type"])
            changes[attr] = (
                int(change["operation"]),
                [bytes(value) for value in change["modification"]["vals"]],
            )
        mid = self.next_mid
        self.next_mid += 1
        self.enqueued.append(
            {"dn": str(request["object"]), "changes": changes, "controls": controls}
        )
        self.result = {"result": self.queue_code}
        return mid

    def post_send_single_response(self, _message_id: int) -> None:
        self.result = {"result": self.queue_code}

    def unbind(self) -> None:
        pass


def _user(
    dn: str = _USER_DN,
    uid: str = "alice",
    gid: str = "1000",
    *,
    identity: str | None = None,
) -> _State:
    return _State(
        dn=dn,
        identity=identity or str(uuid4()),
        revision="20261226000000.000001Z#000000#000#000000",
        classes=["top", "person", "organizationalPerson", "inetOrgPerson", "posixAccount"],
        uid=uid,
        gid=gid,
    )


def _group(
    classes: list[str],
    *,
    gid: str | None = "2000",
    members: list[str] | None = None,
    member_uids: list[str] | None = None,
    dn: str = _GROUP_DN,
) -> _State:
    return _State(
        dn=dn,
        identity=str(uuid4()),
        revision="20261226000000.000002Z#000000#000#000000",
        classes=classes,
        gid=gid,
        members=members or [],
        member_uids=member_uids or [],
    )


def _config(**overrides: object) -> LdapConfig:
    payload: dict[str, object] = {
        "dialect": "openldap",
        "mode": "ldaps",
        "hosts": ["ldap.example.test"],
        "base_dn": "dc=example,dc=test",
        "bind_dn": "cn=bind,dc=example,dc=test",
        "bind_password_ref": "secret://bind",
        "allow_writes": True,
        "openldap_transactional_memberships": True,
        "user_parent_dn": "ou=People,dc=example,dc=test",
        "group_parent_dn": "ou=Groups,dc=example,dc=test",
    }
    return LdapConfig.model_validate({**payload, **overrides})


def _request(user: _State, group: _State, kind: str = "apply") -> MembershipWriteRequest:
    source = uuid4()
    return MembershipWriteRequest.model_validate(
        {
            "kind": kind,
            "member_ref": {
                "source_id": source,
                "resource_type": "user",
                "external_id": user.identity,
            },
            "group_ref": {
                "source_id": source,
                "resource_type": "group",
                "external_id": group.identity,
            },
        }
    )


async def _secret(_ref: SecretRef) -> SecretStr:
    return SecretStr("fixture")


def _install(
    monkeypatch: pytest.MonkeyPatch, directory: _Directory
) -> _Connection:
    connection = _Connection(directory)
    monkeypatch.setattr(membership_openldap, "_connect", lambda *_args: connection)
    monkeypatch.setattr(membership_openldap, "_prepare", lambda _connection: None)
    monkeypatch.setattr(membership_openldap, "_root", lambda _connection: None)
    monkeypatch.setattr(membership_openldap, "_search", directory.search)
    return connection


def _controls(controls: object) -> list[tuple[str, bool, bytes]]:
    assert isinstance(controls, list)
    result: list[tuple[str, bool, bytes]] = []
    for control in controls:
        value = control["controlValue"]
        result.append(
            (
                str(control["controlType"]),
                bool(control["criticality"]),
                bytes(value) if value.isValue else b"",
            )
        )
    return result


async def _write(
    config: LdapConfig, request: MembershipWriteRequest
) -> membership_openldap.MembershipWriteOutcome:
    return await LdapDirectory().membership_write(
        ActionContext(secret_resolver=_secret), config, request
    )


@pytest.mark.asyncio
async def test_groupofnames_add_and_remove_use_asserted_empty_modifies_then_unasserted(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    alice, bob = _user(), _user(_BOB_DN, "bob", "1001")
    group = _group(["top", "groupOfNames"], gid=None, members=[_USER_DN])
    directory = _Directory([alice, bob], [group])
    connection = _install(monkeypatch, directory)
    config = _config()

    outcome = await _write(config, _request(bob, group))
    assert outcome.changed is True
    assert connection.extended_oids == [managed_move._START, managed_move._END]
    assert len(connection.enqueued) == 3
    first, second, third = connection.enqueued
    assert first["dn"] == _BOB_DN
    assert first["changes"] == {}
    assert second["dn"] == _GROUP_DN
    assert second["changes"] == {}
    assert third["dn"] == _GROUP_DN
    assert third["changes"] == {"member": (0, [_BOB_DN.encode()])}
    first_controls = _controls(first["controls"])
    second_controls = _controls(second["controls"])
    third_controls = _controls(third["controls"])
    assert first_controls[0][:2] == (_TXN_OID, True)
    assert second_controls[0][:2] == (_TXN_OID, True)
    assert third_controls == [(_TXN_OID, True, b"txn-1")]
    assert first_controls[1][0] == _ASSERTION_OID
    assert first_controls[1][1] is True
    assert b"entryUUID" in first_controls[1][2]
    assert b"entryCSN" in first_controls[1][2]
    assert second_controls[1][0] == _ASSERTION_OID
    assert second_controls[1][1] is True
    assert b"entryUUID" in second_controls[1][2]
    assert b"entryCSN" in second_controls[1][2]
    assert _BOB_DN in group.members
    assert _GROUP_DN in bob.member_of

    connection.enqueued.clear()
    removed = await _write(config, _request(bob, group, "remove"))
    assert removed.changed is True
    assert connection.enqueued[2]["changes"] == {"member": (1, [_BOB_DN.encode()])}
    assert _BOB_DN not in group.members
    assert _GROUP_DN not in bob.member_of


@pytest.mark.asyncio
async def test_dual_posix_updates_member_and_memberuid_together(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    alice, bob = _user(), _user(_BOB_DN, "bob", "1001")
    group = _group(
        ["top", "posixGroup", "extensibleObject"],
        members=[_USER_DN],
        member_uids=["alice"],
    )
    directory = _Directory([alice, bob], [group])
    connection = _install(monkeypatch, directory)
    config = _config()

    outcome = await _write(config, _request(bob, group))
    assert outcome.changed is True
    change = connection.enqueued[2]["changes"]
    assert change == {
        "member": (0, [_BOB_DN.encode()]),
        "memberUid": (0, [b"bob"]),
    }
    assert _BOB_DN in group.members
    assert "bob" in group.member_uids
    assert bob.member_of == []

    connection.enqueued.clear()
    await _write(config, _request(bob, group, "remove"))
    assert connection.enqueued[2]["changes"] == {
        "member": (1, [_BOB_DN.encode()]),
        "memberUid": (1, [b"bob"]),
    }
    assert _BOB_DN not in group.members
    assert "bob" not in group.member_uids


@pytest.mark.asyncio
async def test_groupofnames_extensible_mirror_requires_consistency(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    alice, bob = _user(), _user(_BOB_DN, "bob", "1001")
    group = _group(
        ["top", "groupOfNames", "extensibleObject"],
        gid=None,
        members=[_USER_DN],
        member_uids=["alice"],
    )
    directory = _Directory([alice, bob], [group])
    connection = _install(monkeypatch, directory)

    outcome = await _write(_config(), _request(bob, group))
    assert outcome.changed is True
    assert connection.enqueued[2]["changes"] == {
        "member": (0, [_BOB_DN.encode()]),
        "memberUid": (0, [b"bob"]),
    }

    group.member_uids = ["alice"]
    connection.enqueued.clear()
    with pytest.raises(ResourceError) as error:
        await _write(_config(), _request(bob, group))
    assert error.value.code == "unsupported"
    assert connection.enqueued == []


@pytest.mark.asyncio
async def test_primary_gid_membership_is_never_removed(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    alice = _user(_USER_DN, "alice", "2000")
    group = _group(
        ["top", "posixGroup", "extensibleObject"],
        gid="2000",
        members=[_USER_DN],
        member_uids=["alice"],
    )
    directory = _Directory([alice], [group])
    connection = _install(monkeypatch, directory)

    with pytest.raises(ResourceError) as error:
        await _write(_config(), _request(alice, group, "remove"))
    assert error.value.code == "conflict"
    assert connection.enqueued == []
    assert group.members == [_USER_DN]
    assert group.member_uids == ["alice"]
    assert alice.gid == "2000"


@pytest.mark.asyncio
async def test_last_mandatory_groupofnames_member_is_not_removed(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    alice = _user()
    group = _group(["top", "groupOfNames"], gid=None, members=[_USER_DN])
    directory = _Directory([alice], [group])
    connection = _install(monkeypatch, directory)

    with pytest.raises(ResourceError) as error:
        await _write(_config(), _request(alice, group, "remove"))
    assert error.value.code == "conflict"
    assert connection.enqueued == []
    assert group.members == [_USER_DN]


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "classes",
    [
        ["top", "posixGroup"],
        ["top", "groupOfNames", "posixGroup"],
        ["top", "someFutureGroup"],
    ],
)
async def test_non_dual_and_mixed_models_stay_unsupported(
    monkeypatch: pytest.MonkeyPatch,
    classes: list[str],
) -> None:
    alice = _user()
    group = _group(classes, gid="2000", members=[_USER_DN], member_uids=["alice"])
    directory = _Directory([alice], [group])
    connection = _install(monkeypatch, directory)

    with pytest.raises(ResourceError) as error:
        await _write(_config(), _request(alice, group))
    assert error.value.code == "unsupported"
    assert connection.enqueued == []


@pytest.mark.asyncio
async def test_ambiguous_uid_is_refused_before_transaction(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    alice = _user(_USER_DN, "alice", "1000")
    duplicate = _user("uid=alice,ou=Other,dc=example,dc=test", "alice", "1001")
    group = _group(["top", "posixGroup", "extensibleObject"])
    directory = _Directory([alice, duplicate], [group])
    connection = _install(monkeypatch, directory)

    with pytest.raises(ResourceError) as error:
        await _write(_config(), _request(alice, group))
    assert error.value.code == "unsupported"
    assert connection.enqueued == []


@pytest.mark.asyncio
async def test_entries_outside_configured_parent_scope_are_refused(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    alice = _user("uid=alice,ou=Elsewhere,dc=example,dc=test", "alice", "1000")
    group = _group(["top", "groupOfNames"], gid=None, members=[alice.dn])
    directory = _Directory([alice], [group])
    connection = _install(monkeypatch, directory)

    with pytest.raises(ResourceError) as error:
        await _write(_config(), _request(alice, group))
    assert error.value.code == "conflict"
    assert connection.enqueued == []


@pytest.mark.asyncio
async def test_stale_assertion_abort_proves_conflict(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    alice, bob = _user(), _user(_BOB_DN, "bob", "1001")
    group = _group(["top", "groupOfNames"], gid=None, members=[_USER_DN])
    directory = _Directory([alice, bob], [group])
    connection = _install(monkeypatch, directory)
    connection.end_code = RESULT_ASSERTION_FAILED
    response = managed_move.TxnEndRes()
    response["messageID"] = 2
    connection.end_response_value = encoder.encode(response)

    with pytest.raises(ResourceError) as error:
        await _write(_config(), _request(bob, group))
    assert error.value.code == "conflict"
    assert group.members == [_USER_DN]


@pytest.mark.asyncio
async def test_lost_commit_and_readback_mismatch_are_unknown(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    alice, bob = _user(), _user(_BOB_DN, "bob", "1001")
    group = _group(["top", "groupOfNames"], gid=None, members=[_USER_DN])
    directory = _Directory([alice, bob], [group])
    connection = _install(monkeypatch, directory)
    connection.end_ack = False

    with pytest.raises(ResourceError) as error:
        await _write(_config(), _request(bob, group))
    assert error.value.code == "effect_unknown"

    connection.end_ack = True
    group.members = [_USER_DN]
    bob.member_of = []
    original_apply = directory.apply

    def stale_member_of(queued: list[dict[str, Any]]) -> None:
        original_apply(queued)
        bob.member_of.clear()

    directory.apply = stale_member_of  # type: ignore[method-assign]
    with pytest.raises(ResourceError) as error:
        await _write(_config(), _request(bob, group))
    assert error.value.code == "effect_unknown"


@pytest.mark.asyncio
async def test_missing_runtime_opt_in_refuses_before_secret(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    alice = _user()
    group = _group(["top", "posixGroup", "extensibleObject"])
    directory = _Directory([alice], [group])
    connection = _install(monkeypatch, directory)
    calls = 0

    async def no_secret(_ref: SecretRef) -> SecretStr:
        nonlocal calls
        calls += 1
        return SecretStr("fixture")

    config = _config().model_copy(update={"user_parent_dn": None})
    with pytest.raises(ResourceError) as error:
        await LdapDirectory().membership_write(
            ActionContext(secret_resolver=no_secret),
            config,
            _request(alice, group),
        )
    assert error.value.code == "unsupported"
    assert calls == 0
    assert connection.extended_oids == []

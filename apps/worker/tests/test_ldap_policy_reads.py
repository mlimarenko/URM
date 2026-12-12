"""Policy evidence on the read paths: per-entry DN, paging, read-only TLS."""

from __future__ import annotations

from datetime import UTC, datetime
from typing import Any
from uuid import UUID, uuid4

import ldap3
import pytest
from urm_directory_ldap import resource_read as reads
from urm_directory_ldap.plugin import LdapConfig

from urm_worker.plugins import ActionContext, Secret, SecretRef
from urm_worker.plugins.loader import ResourceProviderPin, load_manifest
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceGetRequest,
    ResourceListRequest,
    ResourceObject,
    ResourcePage,
    ResourceRef,
    dispatch_resource_read,
)

PAGED_OID = "1.2.840.113556.1.4.319"
POLICY_A = "cn=policy-a,dc=example,dc=com"
POLICY_B = "cn=policy-b,dc=example,dc=com"


def _config(*, allow_writes: bool) -> LdapConfig:
    return LdapConfig.model_validate(
        {
            "dialect": "openldap",
            "mode": "ldaps",
            "hosts": ["unused"],
            "base_dn": "dc=example,dc=com",
            "bind_dn": "cn=service,dc=example,dc=com",
            "bind_password_ref": "unused",
            "allow_writes": allow_writes,
        }
    )


def _pin() -> ResourceProviderPin:
    plugin = next(p for p in load_manifest().plugins if p.package == "directory-ldap")
    return ResourceProviderPin(
        package=plugin.package, kind="directory.ldap", content_digest=plugin.content_digest
    )


def _entry(identity: UUID, login: str, policy_dn: str) -> dict[str, Any]:
    return {
        "type": "searchResEntry",
        "dn": f"uid={login},dc=example,dc=com",
        "attributes": {
            "objectClass": ["top", "inetOrgPerson"],
            "uid": [login],
            "cn": [login],
            "pwdPolicySubentry": [policy_dn],
        },
        "raw_attributes": {"entryUUID": [str(identity).encode()], "entryCSN": [b"rev"]},
    }


def _policy(dn: str, lockout: object) -> dict[str, Any]:
    attributes: dict[str, Any] = {"objectClass": ["pwdPolicy"]}
    if lockout is not None:
        attributes["pwdLockout"] = lockout if isinstance(lockout, list) else [lockout]
    return {
        "type": "searchResEntry",
        "dn": dn,
        "attributes": attributes,
        "raw_attributes": {},
    }


class _Conn:
    def __init__(
        self,
        pages: dict[bytes, tuple[list[dict[str, Any]], bytes]],
        policies: dict[str, object],
        *,
        policy_read_error: bool = False,
    ) -> None:
        self.strategy_type = ldap3.SYNC
        self.bound = True
        self.auto_referrals = True
        self.server = type("Server", (), {"host": "unused"})()
        self.socket = type("Socket", (), {"getpeername": lambda _self: ("127.0.0.1", 636)})()
        self.result: dict[str, Any] = {"result": 0}
        self.response: list[dict[str, Any]] = []
        self.pages = pages
        self.policies = policies
        self.policy_read_error = policy_read_error
        self.unbound = False
        self.calls: list[tuple[str, object, bytes]] = []

    def search(self, base: str, _filter: str, **kwargs: object) -> bool:
        scope = kwargs.get("search_scope")
        raw_cookie = kwargs.get("paged_cookie")
        cookie = raw_cookie if isinstance(raw_cookie, bytes) else b""
        self.calls.append((base, scope, cookie))
        if scope == ldap3.BASE:
            if base not in self.policies:
                self.response = []
                self.result = {"result": 0}
                return True
            if self.policy_read_error:
                raise RuntimeError("policy read")
            self.response = [_policy(base, self.policies[base])]
            self.result = {"result": 0}
            return True
        rows, next_cookie = self.pages[cookie]
        self.response = rows
        self.result = {"result": 0, "controls": {PAGED_OID: {"value": {"cookie": next_cookie}}}}
        return True

    def unbind(self) -> None:
        self.unbound = True


def _context() -> ActionContext:
    async def secret(_ref: SecretRef) -> Secret:
        return Secret("bind-secret")

    return ActionContext(secret_resolver=secret)


def _ref(source: UUID, identity: UUID) -> ResourceRef:
    return ResourceRef(source_id=source, resource_type="user", external_id=str(identity))


@pytest.mark.asyncio
async def test_get_on_read_only_tls_projects_proved_state(monkeypatch: pytest.MonkeyPatch) -> None:
    identity, source = uuid4(), uuid4()
    conn = _Conn({b"": ([_entry(identity, "alice", POLICY_A)], b"")}, {POLICY_A: "TRUE"})
    monkeypatch.setattr(reads, "_connect", lambda *_args: conn)
    result = await dispatch_resource_read(
        pin=_pin(),
        ctx=_context(),
        config=_config(allow_writes=False).model_dump(),
        request=ResourceGetRequest(ref=_ref(source, identity)),
    )
    assert isinstance(result, ResourceObject)
    assert result.attributes["enabled"] is True
    assert result.attributes["locked"] is False
    assert "disable" not in result.supported_operations
    assert conn.unbound


@pytest.mark.asyncio
@pytest.mark.parametrize("policies", [{}, {POLICY_A: "FALSE"}])
async def test_unknown_policy_is_unavailable_not_enabled(
    monkeypatch: pytest.MonkeyPatch, policies: dict[str, object]
) -> None:
    identity, source = uuid4(), uuid4()
    conn = _Conn({b"": ([_entry(identity, "alice", POLICY_A)], b"")}, policies)
    monkeypatch.setattr(reads, "_connect", lambda *_args: conn)
    result = await dispatch_resource_read(
        pin=_pin(),
        ctx=_context(),
        config=_config(allow_writes=False).model_dump(),
        request=ResourceGetRequest(ref=_ref(source, identity)),
    )
    assert isinstance(result, ResourceObject)
    assert "enabled" not in result.attributes
    assert "locked" not in result.attributes
    assert "enabled" in result.unavailable_fields
    assert "locked" in result.unavailable_fields


@pytest.mark.asyncio
@pytest.mark.parametrize("lockout", [True, "TRUE", "true"])
async def test_native_and_textual_true_prove_the_state(
    monkeypatch: pytest.MonkeyPatch, lockout: object
) -> None:
    identity, source = uuid4(), uuid4()
    conn = _Conn({b"": ([_entry(identity, "alice", POLICY_A)], b"")}, {POLICY_A: lockout})
    monkeypatch.setattr(reads, "_connect", lambda *_args: conn)
    result = await dispatch_resource_read(
        pin=_pin(),
        ctx=_context(),
        config=_config(allow_writes=False).model_dump(),
        request=ResourceGetRequest(ref=_ref(source, identity)),
    )
    assert isinstance(result, ResourceObject)
    assert result.attributes["enabled"] is True
    assert result.attributes["locked"] is False
    assert "enabled" not in result.unavailable_fields


@pytest.mark.asyncio
@pytest.mark.parametrize("lockout", [False, None, 1, "1", "yes", [True, True]])
async def test_other_lockout_values_are_unavailable(
    monkeypatch: pytest.MonkeyPatch, lockout: object
) -> None:
    identity, source = uuid4(), uuid4()
    conn = _Conn({b"": ([_entry(identity, "alice", POLICY_A)], b"")}, {POLICY_A: lockout})
    monkeypatch.setattr(reads, "_connect", lambda *_args: conn)
    result = await dispatch_resource_read(
        pin=_pin(),
        ctx=_context(),
        config=_config(allow_writes=False).model_dump(),
        request=ResourceGetRequest(ref=_ref(source, identity)),
    )
    assert isinstance(result, ResourceObject)
    assert "enabled" not in result.attributes
    assert "locked" not in result.attributes
    assert "enabled" in result.unavailable_fields
    assert "locked" in result.unavailable_fields


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "locked_value",
    ["000001010000Z", b"000001010000Z", datetime(2026, 1, 1, tzinfo=UTC)],
)
async def test_projection_accepts_native_lockout_shapes(
    monkeypatch: pytest.MonkeyPatch, locked_value: object
) -> None:
    identity, source = uuid4(), uuid4()
    entry = _entry(identity, "alice", POLICY_A)
    entry["attributes"]["pwdAccountLockedTime"] = [locked_value]
    conn = _Conn({b"": ([entry], b"")}, {POLICY_A: "TRUE"})
    monkeypatch.setattr(reads, "_connect", lambda *_args: conn)
    result = await dispatch_resource_read(
        pin=_pin(),
        ctx=_context(),
        config=_config(allow_writes=False).model_dump(),
        request=ResourceGetRequest(ref=_ref(source, identity)),
    )
    assert isinstance(result, ResourceObject)
    assert result.attributes["enabled"] is False
    assert result.attributes["locked"] is True


@pytest.mark.asyncio
@pytest.mark.parametrize("locked_value", ["", b"", None, 1, True, ["a", "b"]])
async def test_projection_marks_malformed_lockout_unavailable(
    monkeypatch: pytest.MonkeyPatch, locked_value: object
) -> None:
    identity, source = uuid4(), uuid4()
    entry = _entry(identity, "alice", POLICY_A)
    entry["attributes"]["pwdAccountLockedTime"] = (
        locked_value if isinstance(locked_value, list) else [locked_value]
    )
    conn = _Conn({b"": ([entry], b"")}, {POLICY_A: "TRUE"})
    monkeypatch.setattr(reads, "_connect", lambda *_args: conn)
    result = await dispatch_resource_read(
        pin=_pin(),
        ctx=_context(),
        config=_config(allow_writes=False).model_dump(),
        request=ResourceGetRequest(ref=_ref(source, identity)),
    )
    assert isinstance(result, ResourceObject)
    assert "enabled" not in result.attributes
    assert "locked" not in result.attributes
    assert "enabled" in result.unavailable_fields


def test_duplicate_case_insensitive_lockout_key_refuses_projection() -> None:
    entry = _entry(uuid4(), "alice", POLICY_A)
    entry["attributes"]["pwdAccountLockedTime"] = ["000001010000Z"]
    entry["attributes"]["pwdaccountlockedtime"] = ["000001010000Z"]
    config = _config(allow_writes=False)
    source_id = uuid4()
    now = datetime.now(UTC)
    with pytest.raises(ResourceError, match="invalid_provider_response"):
        reads.observed_resource(
            entry,
            config,
            source_id,
            "user",
            now,
            policy_enforced=True,
        )


@pytest.mark.asyncio
async def test_scan_uses_each_entry_policy_dn(monkeypatch: pytest.MonkeyPatch) -> None:
    alice, bob, source = uuid4(), uuid4(), uuid4()
    conn = _Conn(
        {b"": ([_entry(alice, "alice", POLICY_A), _entry(bob, "bob", POLICY_B)], b"")},
        {POLICY_A: "TRUE", POLICY_B: "FALSE"},
    )
    monkeypatch.setattr(reads, "_connect", lambda *_args: conn)
    page = await dispatch_resource_read(
        pin=_pin(),
        ctx=_context(),
        config=_config(allow_writes=True).model_dump(),
        request=ResourceListRequest(source_id=source, resource_type="user", limit=50),
    )
    assert isinstance(page, ResourcePage)
    by_id = {item.ref.external_id: item for item in page.items}
    assert by_id[str(alice)].attributes["enabled"] is True
    assert "enable" in by_id[str(alice)].supported_operations
    assert "enabled" not in by_id[str(bob)].attributes
    assert "enable" not in by_id[str(bob)].supported_operations


@pytest.mark.asyncio
async def test_scan_captures_the_paged_cookie_before_policy_reads(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    alice, bob, source = uuid4(), uuid4(), uuid4()
    conn = _Conn(
        {
            b"": ([_entry(alice, "alice", POLICY_A)], b"next"),
            b"next": ([_entry(bob, "bob", POLICY_A)], b""),
        },
        {POLICY_A: "TRUE"},
    )
    monkeypatch.setattr(reads, "_connect", lambda *_args: conn)
    page = await dispatch_resource_read(
        pin=_pin(),
        ctx=_context(),
        config=_config(allow_writes=False).model_dump(),
        request=ResourceListRequest(source_id=source, resource_type="user", limit=50),
    )
    assert isinstance(page, ResourcePage)
    assert {item.ref.external_id for item in page.items} == {str(alice), str(bob)}
    assert all(item.attributes["enabled"] is True for item in page.items)
    assert all("disable" not in item.supported_operations for item in page.items)

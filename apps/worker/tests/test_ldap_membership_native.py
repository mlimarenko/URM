from __future__ import annotations

from collections.abc import Callable
from typing import Any, Literal, cast
from uuid import UUID, uuid4

import ldap3
import pytest
from ldap3.core.exceptions import LDAPNoSuchAttributeResult
from ldap3.operation.search import search_operation
from ldap3.utils.ciDict import CaseInsensitiveDict
from pydantic import SecretStr, ValidationError
from urm_directory_ldap import membership
from urm_directory_ldap.plugin import (
    DirectoryCleartextChannelError,
    DirectoryWritesDisabledError,
    LdapConfig,
    LdapDirectory,
)

from urm_worker.plugins.capabilities import MembershipWriteRequest
from urm_worker.plugins.context import ActionContext, SecretRef
from urm_worker.plugins.resources import ResourceError


class Directory:
    def __init__(self, dialect: Literal["active_directory", "openldap"]) -> None:
        self.dialect = dialect
        self.user = str(uuid4())
        self.group = str(uuid4())
        self.user_dn = "cn=user,dc=example,dc=test"
        self.group_dn = "cn=group,dc=example,dc=test"
        self.members: list[str] = []
        self.classes = [b"group"] if dialect == "active_directory" else [b"groupOfNames"]
        self.strategy_type = ldap3.SYNC
        self.bound = True
        self.result: dict[str, object] = {"result": 0}
        self.calls: list[tuple[str, Any, Any]] = []
        self.compares: list[tuple[str, str, str]] = []
        self.uncertain = False
        self.hidden = False
        self.compare_denied = False
        self.compare_missing = False
        self.ranged = False
        self.replace_after_compare = False

    def search_rows(
        self, _connection: object, _base: str, query: str, **_kwargs: object
    ) -> list[Any]:
        is_user = "inetOrgPerson" in query or "objectClass=user" in query
        identifier = self.user if is_user else self.group
        raw_id = (
            UUID(identifier).bytes_le if self.dialect == "active_directory" else identifier.encode()
        )
        raw = {
            "objectGUID" if self.dialect == "active_directory" else "entryUUID": [raw_id],
            "objectClass": [b"user" if self.dialect == "active_directory" else b"inetOrgPerson"]
            if is_user
            else self.classes,
            "member": [] if is_user else [item.encode() for item in self.members],
            "entryCSN": [b"20261104000000.000000Z#000000#000#000000"],
            "uSNChanged": [b"42"],
        }
        if not is_user and self.hidden:
            del raw["member"]
        if not is_user and self.ranged:
            del raw["member"]
            raw["member;range=0-1499"] = [b"cn=other,dc=example,dc=test"]
        return [{"dn": self.user_dn if is_user else self.group_dn, "raw_attributes": raw}]

    def compare(self, dn: str, attribute: str, value: str) -> bool:
        self.compares.append((dn, attribute, value))
        present = value in self.members
        if self.compare_missing and not present:
            raise LDAPNoSuchAttributeResult(
                result=16,
                description="noSuchAttribute",
                dn=None,
                message=None,
                response_type="compareResponse",
            )
        self.result = {
            "type": "compareResponse",
            "result": 50 if self.compare_denied else 6 if present else 5,
        }
        if self.replace_after_compare:
            self.group = str(uuid4())
        return present and not self.compare_denied

    def modify(self, dn: str, changes: dict[str, Any], *, controls: object) -> bool:
        self.calls.append((dn, changes, controls))
        if self.uncertain:
            raise ConnectionError("lost reply")
        self.result = {"result": 0}
        operation = changes["member"][0][0]
        if operation == ldap3.MODIFY_ADD:
            self.members.append(self.user_dn)
        else:
            self.members.remove(self.user_dn)
        return True

    def unbind(self) -> None:
        pass


def _config(dialect: Literal["active_directory", "openldap"]) -> LdapConfig:
    return LdapConfig(
        dialect=dialect,
        mode="ldaps",
        hosts=["ldap.example.test"],
        base_dn="dc=example,dc=test",
        bind_dn="cn=bind,dc=example,dc=test",
        bind_password_ref=SecretRef("secret://bind"),
        allow_writes=True,
    )


def _request(directory: Directory, kind: str = "apply") -> MembershipWriteRequest:
    source = uuid4()
    return MembershipWriteRequest.model_validate(
        {
            "kind": kind,
            "member_ref": {
                "source_id": source,
                "resource_type": "user",
                "external_id": directory.user,
            },
            "group_ref": {
                "source_id": source,
                "resource_type": "group",
                "external_id": directory.group,
            },
        }
    )


@pytest.fixture
def directory(monkeypatch: pytest.MonkeyPatch) -> Directory:
    instance = Directory("active_directory")
    monkeypatch.setattr(membership, "_connect", lambda *_: instance)
    monkeypatch.setattr(membership, "_search", instance.search_rows)
    return instance


async def _secret(_ref: SecretRef) -> SecretStr:
    return SecretStr("fixture")


@pytest.mark.asyncio
async def test_empty_ad_group_missing_member_attribute_is_absent_not_unavailable(
    directory: Directory,
) -> None:
    directory.members = []
    directory.compare_missing = True
    request = _request(directory)
    outcome = await LdapDirectory().membership_write(
        ActionContext(secret_resolver=_secret), _config("active_directory"), request
    )
    assert outcome.changed is True
    assert directory.members == [directory.user_dn]


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ["apply", "remove"])
@pytest.mark.parametrize("present", [False, True])
async def test_openldap_dn_reuse_after_final_precheck_is_refused(
    monkeypatch: pytest.MonkeyPatch, kind: str, present: bool
) -> None:
    directory = Directory("openldap")
    old_dn = directory.user_dn
    replacement = str(uuid4())
    occupants = {old_dn: directory.user}
    directory.members = ["cn=anchor,dc=example,dc=test", *([old_dn] if present else [])]
    before = directory.members.copy()
    request = _request(directory, kind)
    predicate = membership._predicate
    prechecks = 0
    secrets = 0

    def replace_after_last_check(
        connection: ldap3.Connection, config: LdapConfig, value: MembershipWriteRequest
    ) -> tuple[membership._Entry, membership._Entry, bool]:
        nonlocal prechecks
        result = predicate(connection, config, value)
        prechecks += 1
        if prechecks == 1:
            # Group CSN is unchanged: only A moves and B takes A's old locator.
            directory.user_dn = "cn=moved,dc=example,dc=test"
            occupants[directory.user_dn] = directory.user
            occupants[old_dn] = replacement
        return result

    def modify(dn: str, changes: dict[str, Any], *, controls: object) -> bool:
        directory.calls.append((dn, changes, controls))
        operation, values = changes["member"][0]
        assert occupants[values[0]] == replacement
        if operation == ldap3.MODIFY_ADD:
            directory.members.append(values[0])
        else:
            directory.members.remove(values[0])
        directory.result = {"result": 0}
        return True

    async def secret(_ref: SecretRef) -> SecretStr:
        nonlocal secrets
        secrets += 1
        return SecretStr("fixture")

    monkeypatch.setattr(membership, "_connect", lambda *_: directory)
    monkeypatch.setattr(membership, "_search", directory.search_rows)
    monkeypatch.setattr(membership, "_predicate", replace_after_last_check)
    monkeypatch.setattr(directory, "modify", modify)
    context = ActionContext(secret_resolver=secret)
    ldap_config = _config("openldap")
    action = LdapDirectory()
    with pytest.raises(ResourceError) as error:
        await action.membership_write(context, ldap_config, request)
    assert not directory.calls, "a DN write reached replacement B after the last precheck"
    assert directory.members == before
    assert error.value.code == "unsupported"
    assert error.value.effect == "not_applied"
    assert error.value.retryable is False
    assert prechecks == 0
    assert secrets == 0


@pytest.mark.asyncio
@pytest.mark.parametrize("guard", ["writes", "tls"])
async def test_private_membership_guards_before_secret(directory: Directory, guard: str) -> None:
    async def no_secret(_ref: SecretRef) -> SecretStr:
        raise AssertionError("secret was resolved before the guard")

    config = _config(directory.dialect).model_copy(
        update={"allow_writes": False} if guard == "writes" else {"mode": "plain"}
    )
    expected = DirectoryWritesDisabledError if guard == "writes" else DirectoryCleartextChannelError
    context = ActionContext(secret_resolver=no_secret)
    write_request = _request(directory)
    action = LdapDirectory()
    with pytest.raises(expected):
        await action.membership_write(context, config, write_request)
    assert not directory.calls


@pytest.mark.asyncio
@pytest.mark.parametrize("classes", [[b"posixGroup"], [b"group", b"posixGroup"], [b"person"]])
async def test_private_membership_rejects_unsupported_classes(
    directory: Directory, classes: list[bytes]
) -> None:
    directory.classes = classes
    context = ActionContext(secret_resolver=_secret)
    ldap_config = _config(directory.dialect)
    write_request = _request(directory)
    action = LdapDirectory()
    with pytest.raises(ResourceError) as error:
        await action.membership_write(context, ldap_config, write_request)
    assert error.value.code == "unsupported"
    assert not directory.calls


@pytest.mark.asyncio
@pytest.mark.parametrize("classes", [[b"posixGroup"], [b"groupOfNames", b"posixGroup"], [b"other"]])
async def test_openldap_rejects_unsupported_classes(
    monkeypatch: pytest.MonkeyPatch, classes: list[bytes]
) -> None:
    directory = Directory("openldap")
    directory.classes = classes
    monkeypatch.setattr(membership, "_connect", lambda *_: directory)
    monkeypatch.setattr(membership, "_search", directory.search_rows)
    context = ActionContext(secret_resolver=_secret)
    ldap_config = _config("openldap")
    action = LdapDirectory()
    for kind in ("apply", "remove"):
        write_request = _request(directory, kind)
        with pytest.raises(ResourceError) as error:
            await action.membership_write(context, ldap_config, write_request)
        assert error.value.code == "unsupported"
        assert not directory.calls


@pytest.mark.asyncio
@pytest.mark.parametrize("present", [False, True])
async def test_openldap_noop_is_not_identity_proof(
    monkeypatch: pytest.MonkeyPatch, present: bool
) -> None:
    directory = Directory("openldap")
    directory.members = ["cn=other,dc=example,dc=test"]
    if present:
        directory.members.append(directory.user_dn)
    monkeypatch.setattr(membership, "_connect", lambda *_: directory)
    monkeypatch.setattr(membership, "_search", directory.search_rows)
    context = ActionContext(secret_resolver=_secret)
    ldap_config = _config("openldap")
    write_request = _request(directory, "apply" if present else "remove")
    action = LdapDirectory()
    with pytest.raises(ResourceError) as error:
        await action.membership_write(context, ldap_config, write_request)
    assert error.value.code == "unsupported"
    assert not directory.compares
    assert not directory.calls


def test_openldap_sync_entrypoint_refuses_before_connection(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    directory = Directory("openldap")

    def connect(*_args: object) -> None:
        pytest.fail("unsupported membership must not connect")

    monkeypatch.setattr(membership, "_connect", connect)
    ldap_config = _config("openldap")
    write_request = _request(directory)
    with pytest.raises(ResourceError) as error:
        membership._write_sync(ldap_config, "fixture", write_request)
    assert error.value.code == "unsupported"


@pytest.mark.asyncio
async def test_membership_reads_use_dialect_schema_and_mapping(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    dialect: Literal["active_directory"] = "active_directory"
    directory = Directory(dialect)
    directory.members = [directory.user_dn]
    monkeypatch.setattr(membership, "_connect", lambda *_: directory)
    seen: list[set[str]] = []
    # types-ldap3 omits supported offline schema constants from get_info.
    schema = ldap3.Server("schema.invalid", get_info=cast(Any, ldap3.OFFLINE_AD_2012_R2)).schema
    build_search = cast(Callable[..., object], search_operation)

    def schema_search(connection: object, base: str, query: str, **kwargs: object) -> list[Any]:
        attrs = kwargs["attributes"]
        assert isinstance(attrs, list)
        values = set(attrs)
        user = "objectClass=user" in query or "inetOrgPerson" in query
        identity, revision = "objectGUID", "uSNChanged"
        assert values == {identity, "objectClass", revision} | (set() if user else {"member"})
        build_search(
            base,
            query,
            ldap3.SUBTREE,
            ldap3.DEREF_NEVER,
            attrs,
            2,
            10,
            False,
            False,
            True,
            schema,
            check_names=schema is not None,
        )
        seen.append(values)
        rows = directory.search_rows(connection, base, query, **kwargs)
        rows[0]["raw_attributes"] = CaseInsensitiveDict(rows[0]["raw_attributes"])
        return rows

    monkeypatch.setattr(membership, "_search", schema_search)
    outcome = await LdapDirectory().membership_write(
        ActionContext(secret_resolver=_secret), _config(dialect), _request(directory)
    )
    assert not outcome.changed
    identity, revision = "objectGUID", "uSNChanged"
    user_attributes = {identity, "objectClass", revision}
    assert seen == [user_attributes, user_attributes | {"member"}] * 2


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("code", "expected"),
    [
        (16, "effect_unknown"),
        (20, "effect_unknown"),
        (50, "permission_denied"),
        (53, "effect_unknown"),
        (68, "effect_unknown"),
    ],
)
async def test_membership_write_errors_never_prove_ownership(
    directory: Directory, monkeypatch: pytest.MonkeyPatch, code: int, expected: str
) -> None:
    def reject(_dn: str, _changes: dict[str, Any], *, controls: object) -> bool:
        del controls
        directory.result = {"result": code}
        return False

    monkeypatch.setattr(directory, "modify", reject)
    context = ActionContext(secret_resolver=_secret)
    ldap_config = _config(directory.dialect)
    write_request = _request(directory)
    action = LdapDirectory()
    with pytest.raises(ResourceError) as error:
        await action.membership_write(context, ldap_config, write_request)
    assert error.value.code == expected


@pytest.mark.asyncio
async def test_missing_group_rejected_before_write(
    directory: Directory, monkeypatch: pytest.MonkeyPatch
) -> None:
    search = directory.search_rows

    def no_group(connection: object, base: str, query: str, **kwargs: object) -> list[Any]:
        if "objectClass=user" not in query:
            return []
        return search(connection, base, query, **kwargs)

    monkeypatch.setattr(membership, "_search", no_group)
    context = ActionContext(secret_resolver=_secret)
    ldap_config = _config(directory.dialect)
    write_request = _request(directory)
    action = LdapDirectory()
    with pytest.raises(ResourceError) as error:
        await action.membership_write(context, ldap_config, write_request)
    assert error.value.code == "not_found"
    assert not directory.calls


@pytest.mark.asyncio
async def test_provider_uses_guid_addresses_and_readback(directory: Directory) -> None:
    result = await LdapDirectory().membership_write(
        ActionContext(secret_resolver=_secret), _config(directory.dialect), _request(directory)
    )
    assert result.changed
    target, changes, controls = directory.calls[0]
    assert target == f"<GUID={directory.group}>"
    assert changes["member"][0][1] == [f"<GUID={directory.user}>"]
    assert controls is None
    removed = await LdapDirectory().membership_write(
        ActionContext(secret_resolver=_secret),
        _config(directory.dialect),
        _request(directory, "remove"),
    )
    assert removed.changed
    assert directory.calls[1][0] == f"<GUID={directory.group}>"
    assert directory.calls[1][1]["member"] == [(ldap3.MODIFY_DELETE, [f"<GUID={directory.user}>"])]


@pytest.mark.asyncio
async def test_noop_and_uncertain_reply(directory: Directory) -> None:
    ctx = ActionContext(secret_resolver=_secret)
    config = _config(directory.dialect)
    directory.members = [directory.user_dn]
    assert not (await LdapDirectory().membership_write(ctx, config, _request(directory))).changed
    assert not directory.calls
    directory.members.clear()
    directory.uncertain = True
    action = LdapDirectory()
    write_request = _request(directory)
    with pytest.raises(ResourceError) as error:
        await action.membership_write(ctx, config, write_request)
    assert error.value.code == "effect_unknown"


@pytest.mark.asyncio
@pytest.mark.parametrize("present", [False, True])
async def test_hidden_members_require_successful_compare(
    directory: Directory, present: bool
) -> None:
    directory.hidden = True
    if present:
        directory.members = [directory.user_dn]
    request = _request(directory, "apply" if present else "remove")
    ctx, config = ActionContext(secret_resolver=_secret), _config(directory.dialect)
    directory.compare_denied = True
    action = LdapDirectory()
    with pytest.raises(ResourceError) as error:
        await action.membership_write(ctx, config, request)
    assert error.value.code == "unavailable"
    assert not directory.calls
    directory.compare_denied = False
    assert not (await LdapDirectory().membership_write(ctx, config, request)).changed
    assert directory.compares[-1] == (f"<GUID={directory.group}>", "member", directory.user_dn)
    assert not directory.calls


@pytest.mark.asyncio
async def test_compare_response_omission_and_identity_replacement(
    directory: Directory, monkeypatch: pytest.MonkeyPatch
) -> None:
    ctx, config = ActionContext(secret_resolver=_secret), _config(directory.dialect)
    request = _request(directory, "remove")

    def no_response(_dn: str, _attribute: str, _value: str) -> bool:
        directory.result = {"result": 5}
        return False

    original = directory.compare
    action = LdapDirectory()
    monkeypatch.setattr(directory, "compare", no_response)
    with pytest.raises(ResourceError) as error:
        await action.membership_write(ctx, config, request)
    assert error.value.code == "unavailable"
    monkeypatch.setattr(directory, "compare", original)
    directory.replace_after_compare = True
    with pytest.raises(ResourceError) as error:
        await action.membership_write(ctx, config, request)
    assert error.value.code == "conflict"
    assert not directory.calls


@pytest.mark.asyncio
async def test_group_replaced_after_write_is_unknown(
    directory: Directory, monkeypatch: pytest.MonkeyPatch
) -> None:
    original_modify = directory.modify

    def replace(dn: str, changes: dict[str, Any], *, controls: object) -> bool:
        result = original_modify(dn, changes, controls=controls)
        directory.group = str(uuid4())
        return result

    monkeypatch.setattr(directory, "modify", replace)
    context = ActionContext(secret_resolver=_secret)
    ldap_config = _config(directory.dialect)
    write_request = _request(directory)
    action = LdapDirectory()
    with pytest.raises(ResourceError) as error:
        await action.membership_write(context, ldap_config, write_request)
    assert error.value.code == "effect_unknown"
    assert len(directory.calls) == 1


@pytest.mark.asyncio
async def test_ranged_members_are_not_used_as_complete(directory: Directory) -> None:
    directory.ranged = True
    context = ActionContext(secret_resolver=_secret)
    ldap_config = _config(directory.dialect)
    write_request = _request(directory)
    action = LdapDirectory()
    with pytest.raises(ResourceError) as error:
        await action.membership_write(context, ldap_config, write_request)
    assert error.value.code == "unsupported"
    assert not directory.calls


@pytest.mark.asyncio
async def test_openldap_hidden_members_refuse_removal(monkeypatch: pytest.MonkeyPatch) -> None:
    directory = Directory("openldap")
    directory.members = [directory.user_dn, "cn=other,dc=example,dc=test"]
    directory.hidden = True
    monkeypatch.setattr(membership, "_connect", lambda *_: directory)
    monkeypatch.setattr(membership, "_search", directory.search_rows)
    context = ActionContext(secret_resolver=_secret)
    ldap_config = _config("openldap")
    write_request = _request(directory, "remove")
    action = LdapDirectory()
    with pytest.raises(ResourceError) as error:
        await action.membership_write(context, ldap_config, write_request)
    assert error.value.code == "unsupported"
    assert not directory.calls


@pytest.mark.asyncio
async def test_absent_remove_and_readback_loss(
    directory: Directory, monkeypatch: pytest.MonkeyPatch
) -> None:
    ctx = ActionContext(secret_resolver=_secret)
    config = _config("active_directory")
    action = LdapDirectory()
    probe_request = _request(directory, "remove")
    assert not (await action.membership_write(ctx, config, probe_request)).changed
    assert not directory.calls
    search = directory.search_rows

    def vanished(connection: object, base: str, query: str, **kwargs: object) -> list[Any]:
        if directory.calls:
            return []
        return search(connection, base, query, **kwargs)

    monkeypatch.setattr(membership, "_search", vanished)
    readback_request = _request(directory)
    with pytest.raises(ResourceError) as error:
        await action.membership_write(ctx, config, readback_request)
    assert error.value.code == "effect_unknown"


@pytest.mark.asyncio
async def test_wrong_target_and_unsupported_class(directory: Directory) -> None:
    ctx = ActionContext(secret_resolver=_secret)
    data = _request(directory).model_dump()
    data["member_ref"]["external_id"] = str(uuid4())
    request = MembershipWriteRequest.model_validate(data)
    action = LdapDirectory()
    wrong_target_config = _config(directory.dialect)
    with pytest.raises(ResourceError):
        await action.membership_write(ctx, wrong_target_config, request)
    directory.classes = [b"posixGroup"]
    classless_config = _config(directory.dialect)
    classless_request = _request(directory)
    with pytest.raises(ResourceError):
        await action.membership_write(ctx, classless_config, classless_request)
    assert not directory.calls


def test_request_rejects_cross_source_and_wrong_type() -> None:
    directory = Directory("openldap")
    data = _request(directory).model_dump()
    data["group_ref"]["source_id"] = uuid4()
    with pytest.raises(ValidationError):
        MembershipWriteRequest.model_validate(data)


def test_membership_request_never_accepts_a_batch_of_groups() -> None:
    data = _request(Directory("openldap")).model_dump()
    data["group_ref"] = [data["group_ref"], data["group_ref"]]
    with pytest.raises(ValidationError):
        MembershipWriteRequest.model_validate(data)

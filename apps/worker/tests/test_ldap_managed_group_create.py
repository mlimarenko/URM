"""Managed OpenLDAP groupOfNames creation: opt-in gate, inert placeholder, receipts."""

from __future__ import annotations

from typing import Any
from unittest.mock import AsyncMock, MagicMock
from uuid import UUID

import pytest
from ldap3.core.exceptions import LDAPNoSuchObjectResult
from pydantic import SecretStr
from test_plugin_directory_group_ou import add_root, post_read_add
from urm_directory_ldap import add_proof, group_managed, group_ou, plugin
from urm_directory_ldap.group_managed import _validate
from urm_directory_ldap.group_ou import (
    EMPTY_MEMBERSHIP_PLACEHOLDER,
    CreateGroupInput,
    DirectoryError,
    create_group,
)
from urm_directory_ldap.plugin import LdapConfig

from urm_worker.plugins import ActionContext
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceOperationRequest,
    ResourceOperationResult,
)

BASE = "dc=example,dc=com"
GROUP_PARENT = "ou=Groups,dc=example,dc=com"
USER_PARENT = "ou=People,dc=example,dc=com"
ID = str(UUID(bytes=bytes(range(16))))
PLACEHOLDER = EMPTY_MEMBERSHIP_PLACEHOLDER
ABSENT_PLACEHOLDER = (None, {"result": 32})
EXPECTED_PRE_ADD_SEARCHES = 2


def config(
    *,
    transactional: bool = True,
    dialect: str = "openldap",
    **overrides: object,
) -> LdapConfig:
    payload: dict[str, object] = {
        "dialect": dialect,
        "mode": "ldaps",
        "hosts": ["unused"],
        "base_dn": BASE,
        "bind_dn": "cn=service,dc=example,dc=com",
        "bind_password_ref": "unused",
        "allow_writes": True,
    }
    if transactional:
        payload.update(
            {
                "openldap_transactional_memberships": True,
                "user_parent_dn": USER_PARENT,
                "group_parent_dn": GROUP_PARENT,
            }
        )
    payload.update(overrides)
    return LdapConfig.model_validate(payload)


def request(
    *,
    values: dict[str, object],
    resource_type: str = "group",
) -> ResourceOperationRequest:
    return ResourceOperationRequest.model_validate(
        {
            "target": {
                "kind": "collection",
                "ref": {"source_id": str(UUID(int=1)), "resource_type": resource_type},
            },
            "operation": "create",
            "required_guarantee": "create",
            "values": values,
            "preconditions": {"version": None, "expectations": {}},
        }
    )


def context() -> ActionContext:
    return ActionContext(secret_resolver=AsyncMock(return_value=SecretStr("secret")))


def parent_record(
    dn: str = GROUP_PARENT, classes: tuple[bytes, ...] = (b"top", b"organizationalUnit")
) -> dict[str, Any]:
    return {
        "type": "searchResEntry",
        "dn": dn,
        "raw_attributes": {"objectClass": list(classes)},
    }


def placeholder_record() -> dict[str, Any]:
    return {
        "type": "searchResEntry",
        "dn": PLACEHOLDER,
        "attributes": {"objectClass": ["inetOrgPerson"]},
        "raw_attributes": {"objectClass": [b"inetOrgPerson"]},
    }


def connection(steps: list[object]) -> MagicMock:
    conn = MagicMock()
    conn.strategy_type = "SYNC"
    conn.bound = True
    conn.auto_referrals = False
    queue = iter(steps)

    def search(*args: object, **kwargs: object) -> bool:
        del args, kwargs
        item = next(queue)
        if isinstance(item, BaseException):
            raise item
        if isinstance(item, tuple):
            response, result = item
            conn.response = response
            conn.result = result
            return True
        conn.response = [item]
        conn.result = {"result": 0}
        return True

    conn.search.side_effect = search
    conn.add.return_value = True
    return conn


def group_post_read(
    conn: MagicMock,
    *,
    members: list[str] | None = None,
    description: list[str] | None = None,
    identity: str = ID,
    revision: str = "csn-new",
) -> None:
    post_read_add(
        conn,
        {
            "objectClass": ["top", "groupOfNames"],
            "cn": ["Team"],
            "description": [] if description is None else list(description),
            "entryUUID": [identity],
            "entryCSN": [revision],
            "member": [PLACEHOLDER] if members is None else list(members),
        },
    )


def test_create_group_adds_pure_groupofnames_with_only_inert_placeholder() -> None:
    conn = connection([parent_record(), ABSENT_PLACEHOLDER, add_root()])
    group_post_read(conn, description=["team"])
    entry = create_group(
        config(),
        conn,
        CreateGroupInput(parent_dn=GROUP_PARENT, name="Team", description=["team"]),
    )
    assert entry.dn == "cn=Team,ou=Groups,dc=example,dc=com"
    assert entry.kind == "group"
    assert entry.identity == ID.encode("ascii").hex()
    assert entry.revision == "csn-new"
    assert entry.object_classes == ["top", "groupOfNames"]
    assert entry.description == ["team"]
    assert conn.add_calls == [
        (
            "cn=Team,ou=Groups,dc=example,dc=com",
            ["top", "groupOfNames"],
            {
                "cn": "Team",
                "member": [PLACEHOLDER],
                "description": ["team"],
            },
            conn.add_calls[0][3],
        )
    ]
    assert len(conn.add_calls[0][3]) == 1
    control = conn.calls[0]
    assert str(control["controlType"]) == add_proof.POST_READ_CONTROL
    assert bool(control["criticality"])
    assert [call.args[0] for call in conn.search.call_args_list] == [
        GROUP_PARENT,
        PLACEHOLDER,
        "",
    ]
    assert conn.add_calls[0][2]["member"] == [PLACEHOLDER]


@pytest.mark.parametrize(
    "absence",
    [ABSENT_PLACEHOLDER, LDAPNoSuchObjectResult(result=32)],
)
def test_create_group_accepts_explicit_no_such_object_for_placeholder(absence: object) -> None:
    conn = connection([parent_record(), absence, add_root()])
    group_post_read(conn)
    entry = create_group(config(), conn, CreateGroupInput(parent_dn=GROUP_PARENT, name="Team"))
    assert entry.description == []
    assert conn.add_calls[0][2] == {"cn": "Team", "member": [PLACEHOLDER]}


def test_create_group_refuses_when_placeholder_is_occupied() -> None:
    conn = connection([parent_record(), placeholder_record()])
    with pytest.raises(DirectoryError, match="placeholder_occupied"):
        create_group(config(), conn, CreateGroupInput(parent_dn=GROUP_PARENT, name="Team"))
    conn.add.assert_not_called()
    assert conn.search.call_count == EXPECTED_PRE_ADD_SEARCHES


def test_create_group_refuses_when_bind_identity_is_placeholder() -> None:
    conn = connection([parent_record()])
    with pytest.raises(DirectoryError, match="placeholder_occupied"):
        create_group(
            config(bind_dn=PLACEHOLDER),
            conn,
            CreateGroupInput(parent_dn=GROUP_PARENT, name="Team"),
        )
    conn.add.assert_not_called()
    assert conn.search.call_count == 1


def test_create_group_fails_closed_when_placeholder_lookup_is_unproven() -> None:
    conn = connection([parent_record(), (None, {"result": 50})])
    with pytest.raises(DirectoryError, match="search_failed"):
        create_group(config(), conn, CreateGroupInput(parent_dn=GROUP_PARENT, name="Team"))
    conn.add.assert_not_called()


def test_create_group_requires_explicit_transactional_opt_in() -> None:
    conn = connection([])
    with pytest.raises(DirectoryError, match="unsupported"):
        create_group(
            config(transactional=False),
            conn,
            CreateGroupInput(parent_dn=GROUP_PARENT, name="Team"),
        )
    conn.search.assert_not_called()
    conn.add.assert_not_called()


def test_create_group_native_path_rejects_ad() -> None:
    conn = connection([])
    with pytest.raises(DirectoryError, match="unsupported"):
        create_group(
            config(transactional=False, dialect="active_directory"),
            conn,
            CreateGroupInput(parent_dn=GROUP_PARENT, name="Team"),
        )
    conn.search.assert_not_called()
    conn.add.assert_not_called()


def test_create_group_refuses_non_ou_parent_before_placeholder_or_add() -> None:
    conn = connection([parent_record(classes=(b"top", b"group"))])
    with pytest.raises(DirectoryError, match="invalid_parent"):
        create_group(config(), conn, CreateGroupInput(parent_dn=GROUP_PARENT, name="Team"))
    conn.add.assert_not_called()
    assert conn.search.call_count == 1


@pytest.mark.parametrize(
    "members",
    [
        [PLACEHOLDER, "uid=alice,ou=People,dc=example,dc=com"],
        ["uid=alice,ou=People,dc=example,dc=com"],
        [],
    ],
)
def test_create_group_readback_must_prove_only_the_placeholder_member(
    members: list[str],
) -> None:
    conn = connection([parent_record(), ABSENT_PLACEHOLDER, add_root()])
    group_post_read(conn, members=members)
    with pytest.raises(DirectoryError, match="readback_uncertain"):
        create_group(config(), conn, CreateGroupInput(parent_dn=GROUP_PARENT, name="Team"))
    assert len(conn.add_calls) == 1


def test_transactional_group_validation_accepts_only_name_and_description() -> None:
    source = config()
    fields = _validate(
        source,
        request(values={"name": "Team", "description": ["team"]}),
        "group",
        "create",
    )
    assert fields == {"name": "Team", "description": ["team"]}
    assert group_managed._create_parent(source, "group") == GROUP_PARENT


@pytest.mark.parametrize(
    "overrides",
    [
        {"group_parent_dn": None},
        {"group_parent_dn": "   "},
        {"group_parent_dn": "ou=Other,dc=outside,dc=com"},
    ],
)
def test_transactional_group_validation_requires_explicit_parent(
    overrides: dict[str, object],
) -> None:
    source = config().model_copy(update=overrides)
    with pytest.raises(ResourceError, match="invalid_request"):
        _validate(
            source,
            request(values={"name": "Team"}),
            "group",
            "create",
        )


@pytest.mark.parametrize(
    "values",
    [
        {"name": "Team", "sam_account_name": "team", "group_type": -2147483646},
        {"name": "Team", "group_type": 2},
        {"name": "Team", "member": ["uid=alice,ou=People,dc=example,dc=com"]},
        {"sam_account_name": "team", "group_type": 2},
    ],
)
def test_transactional_group_validation_rejects_ad_fields_and_members(
    values: dict[str, object],
) -> None:
    with pytest.raises(ResourceError, match="invalid_request"):
        _validate(config(), request(values=values), "group", "create")


def test_opt_out_openldap_group_create_stays_unsupported() -> None:
    with pytest.raises(ResourceError, match="unsupported"):
        _validate(
            config(transactional=False),
            request(values={"name": "Team"}),
            "group",
            "create",
        )


@pytest.mark.asyncio
async def test_create_group_action_applies_placeholder_group(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = connection([parent_record(), ABSENT_PLACEHOLDER, add_root()])
    group_post_read(conn, description=["team"])
    monkeypatch.setattr(group_managed, "_connect", lambda *_args: conn)
    result = await group_managed.create_group(
        context(),
        config(),
        request(values={"name": "Team", "description": ["team"]}),
    )
    assert isinstance(result, ResourceOperationResult)
    assert result.status == "applied"
    assert result.changed_attributes == ("name", "description")
    assert result.resource is not None
    assert result.resource.ref.resource_type == "group"
    assert result.resource.ref.external_id == ID
    assert result.resource.version == "csn-new"
    assert result.resource.attributes == {
        "id": ID,
        "dn": "cn=Team,ou=Groups,dc=example,dc=com",
        "name": "Team",
        "description": ["team"],
        "object_classes": ["top", "groupOfNames"],
        "membership_support": "member_dn",
    }
    assert "member" not in result.changed_attributes
    assert conn.add_calls[0][2]["member"] == [PLACEHOLDER]


@pytest.mark.asyncio
async def test_directory_create_group_action_accepts_transactional_openldap(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = connection([parent_record(), ABSENT_PLACEHOLDER, add_root()])
    group_post_read(conn, description=["team"])
    monkeypatch.setattr(group_managed, "_connect", lambda *_args: conn)
    action_input = plugin.LdapGroupOuInput(
        config=config(),
        request=request(values={"name": "Team", "description": ["team"]}),
    )
    result = await plugin.create_group(context(), action_input)
    assert isinstance(result, ResourceOperationResult)
    assert result.status == "applied"
    assert result.changed_attributes == ("name", "description")
    assert result.resource is not None
    assert result.resource.ref.resource_type == "group"
    assert result.resource.ref.external_id == ID
    assert conn.add_calls[0][2] == {
        "cn": "Team",
        "member": [PLACEHOLDER],
        "description": ["team"],
    }


@pytest.mark.asyncio
async def test_create_group_action_maps_occupied_placeholder_to_conflict(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = connection([parent_record(), placeholder_record()])
    monkeypatch.setattr(group_managed, "_connect", lambda *_args: conn)
    with pytest.raises(ResourceError) as raised:
        await group_managed.create_group(
            context(),
            config(),
            request(values={"name": "Team"}),
        )
    assert raised.value.code == "conflict"
    conn.add.assert_not_called()


def test_placeholder_constant_matches_keycloak_pattern() -> None:
    assert group_ou.EMPTY_MEMBERSHIP_PLACEHOLDER == "cn=empty-membership-placeholder"

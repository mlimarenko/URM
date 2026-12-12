"""Managed group/OU lifecycle: capability gates, assertions and receipts."""

from __future__ import annotations

import xml.etree.ElementTree as ET
from typing import Any, Literal, cast
from unittest.mock import AsyncMock, MagicMock
from uuid import UUID

import ldap3
import pytest
from pydantic import SecretStr
from test_plugin_directory_group_ou import (
    add_root,
    bind_entry,
    parent,
    post_read_add,
    root,
    script,
)
from urm_directory_ldap import add_proof, group_managed, group_ou, plugin
from urm_directory_ldap.adws_create import AdwsError, CreatedIdentity, CreateRequest
from urm_directory_ldap.effect_phase import EffectPhase
from urm_directory_ldap.group_managed import (
    _create_sync,
    _error,
    _group_type,
    _validate,
    create_ou,
    rename_group,
    rename_ou,
    supported_operations,
    update_ou,
)
from urm_directory_ldap.plugin import LdapConfig
from urm_directory_ldap.resource_read import RESOURCE_SPEC

from urm_worker.plugins import ActionContext
from urm_worker.plugins.actions import action_spec
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceOperationRequest,
    ResourceOperationResult,
)

ID = str(UUID(bytes=bytes(range(16))))
#: ``global`` with the security bit: the only groupType this case requests.
AD_SECURITY_GLOBAL = -2147483646
BASE = "dc=example,dc=com"
ResourceType = Literal["group", "ou"]


def config(
    dialect: str = "openldap", *, enabled: bool = True, mode: str = "ldaps"
) -> plugin.LdapConfig:
    return plugin.LdapConfig.model_validate(
        {
            "dialect": dialect,
            "mode": mode,
            "hosts": ["unused"],
            "base_dn": BASE,
            "bind_dn": "cn=service,dc=example,dc=com",
            "bind_password_ref": "unused",
            "allow_writes": enabled,
        }
    )


def ou_entry(
    dn: str = "ou=People,dc=example,dc=com",
    *,
    revision: str = "csn-1",
    description: tuple[str, ...] = ("people",),
    identity: str = ID,
) -> dict[str, Any]:
    return {
        "type": "searchResEntry",
        "dn": dn,
        "attributes": {
            "objectClass": ["top", "organizationalUnit"],
            "ou": [dn.split(",", 1)[0].split("=", 1)[1]],
            "entryCSN": [revision],
            "entryUUID": [identity],
            "description": list(description),
        },
        "raw_attributes": {
            "objectClass": [b"top", b"organizationalUnit"],
            "entryUUID": [identity.encode("ascii")],
            "entryCSN": [revision.encode("ascii")],
        },
    }


def group_entry(
    dn: str = "cn=Team,dc=example,dc=com",
    *,
    revision: str = "csn-1",
    description: tuple[str, ...] = ("team",),
    identity: str = ID,
) -> dict[str, Any]:
    record = ou_entry(dn, revision=revision, description=description, identity=identity)
    record["attributes"]["objectClass"] = ["top", "groupOfNames"]
    record["attributes"]["cn"] = record["attributes"].pop("ou")
    record["raw_attributes"]["objectClass"] = [b"top", b"groupOfNames"]
    return record


def request(
    operation: str,
    *,
    resource_type: str = "ou",
    values: dict[str, object] | None = None,
    version: str | None = "csn-1",
    expectations: dict[str, object] | None = None,
) -> ResourceOperationRequest:
    ref = {"source_id": str(UUID(int=1)), "resource_type": resource_type}
    target: dict[str, object] = (
        {"kind": "collection", "ref": ref}
        if operation == "create"
        else {"kind": "object", "ref": {**ref, "external_id": ID}}
    )
    return ResourceOperationRequest.model_validate(
        {
            "target": target,
            "operation": operation,
            "required_guarantee": "create" if operation == "create" else "backend_atomic",
            "values": values or {},
            "preconditions": {
                "version": None if operation == "create" else version,
                "expectations": expectations or {},
            },
        }
    )


def check(  # noqa: PLR0913 - one helper mirrors the four request fields
    operation: Literal["create", "update", "rename"],
    resource_type: ResourceType,
    *,
    values: dict[str, object] | None = None,
    version: str | None = "csn-1",
    expectations: dict[str, object] | None = None,
    source: plugin.LdapConfig | None = None,
) -> dict[str, Any]:
    return _validate(
        source or config(),
        request(
            operation,
            resource_type=resource_type,
            values=values,
            version=version,
            expectations=expectations,
        ),
        resource_type,
        operation,
    )


def context() -> ActionContext:
    return ActionContext(secret_resolver=AsyncMock(return_value=SecretStr("secret")))


def patch_connection(monkeypatch: pytest.MonkeyPatch, records: list[dict[str, Any]]) -> MagicMock:
    connection = script(records)
    monkeypatch.setattr(group_managed, "_connect", lambda *_args: connection)
    return connection


def test_supported_operations_follow_measured_capability() -> None:
    assert supported_operations(config(), "ou", writable=True) == ("update", "rename")
    assert supported_operations(config(), "group", writable=True) == ("update", "rename")
    assert supported_operations(config("active_directory"), "group", writable=True) == ()
    assert supported_operations(config(), "user", writable=True) == ()
    assert supported_operations(config(), "ou", writable=False) == ()


@pytest.mark.parametrize(
    ("dialect", "operation", "resource_type", "values", "code"),
    [
        (
            "openldap",
            "create",
            "group",
            {"name": "Team", "sam_account_name": "team", "group_type": -2147483646},
            "unsupported",
        ),
        ("openldap", "create", "ou", {"name": "Team", "member": ["cn=x"]}, "invalid_request"),
        ("openldap", "create", "ou", {"description": []}, "invalid_request"),
        (
            "openldap",
            "update",
            "ou",
            {"description": [], "name": "x"},
            "invalid_request",
        ),
        ("openldap", "rename", "ou", {"description": []}, "invalid_request"),
    ],
)
def test_value_validation_refuses_before_secret(
    dialect: str,
    operation: Literal["create", "update", "rename"],
    resource_type: ResourceType,
    values: dict[str, object],
    code: str,
) -> None:
    source_config = config(dialect)
    with pytest.raises(ResourceError, match=code):
        check(operation, resource_type, values=values, source=source_config)


@pytest.mark.parametrize(
    ("source", "code"),
    [
        (config(enabled=False), "permission_denied"),
        (config(mode="plain"), "permission_denied"),
    ],
)
def test_source_guards_precede_secret(source: plugin.LdapConfig, code: str) -> None:
    with pytest.raises(ResourceError, match=code):
        check("rename", "ou", values={"name": "Other"}, source=source)


def test_writes_require_the_exact_version_without_observed_fallback() -> None:
    with pytest.raises(ResourceError, match="conflict"):
        check("update", "ou", values={"description": []}, version=None)
    with pytest.raises(ResourceError, match="invalid_request"):
        check(
            "update",
            "ou",
            values={"description": []},
            expectations={"description": {"kind": "absent"}},
        )


def test_operation_and_resource_type_must_match_the_action() -> None:
    source_config = config()
    group_request = request("rename", values={"name": "x"})
    with pytest.raises(ResourceError, match="invalid_request"):
        _validate(source_config, group_request, "ou", "update")
    source_config = config()
    group_request = request("rename", resource_type="group", values={"name": "x"})
    with pytest.raises(ResourceError, match="invalid_request"):
        _validate(source_config, group_request, "ou", "rename")


@pytest.mark.parametrize(
    ("value", "expected"),
    [
        (2, ("global", False)),
        (4, ("domain_local", False)),
        (8, ("universal", False)),
        (-2147483646, ("global", True)),
        (-2147483644, ("domain_local", True)),
        (-2147483640, ("universal", True)),
    ],
)
def test_group_type_maps_ad_bits(value: int, expected: tuple[str, bool]) -> None:
    assert _group_type(value) == expected


@pytest.mark.parametrize("value", [0, 1, 16, 0x40000002, 2147483650, "2", True, None])
def test_unknown_group_type_is_refused(value: object) -> None:
    with pytest.raises(ResourceError, match="invalid_request"):
        _group_type(value)


def receipt_values(
    *, identity: str = ID, revision: str = "csn-new", description: list[str] | None = None
) -> dict[str, list[object]]:
    values: dict[str, list[object]] = {
        "objectClass": ["top", "organizationalUnit"],
        "entryUUID": [identity],
        "entryCSN": [revision],
    }
    values["description"] = [] if description is None else list(description)
    return values


def test_create_ou_returns_add_owned_identity(monkeypatch: pytest.MonkeyPatch) -> None:
    connection = patch_connection(monkeypatch, [parent(), add_root()])
    post_read_add(connection, receipt_values())
    resource = _create_sync(
        config(),
        "secret",
        request("create", values={"name": "Team"}),
        {"name": "Team", "description": []},
        EffectPhase(),
    )
    assert connection.add_calls[0][0] == "ou=Team,dc=example,dc=com"
    assert connection.add_calls[0][1] == ["top", "organizationalUnit"]
    assert connection.add_calls[0][2] == {"ou": "Team"}
    assert str(connection.calls[0]["controlType"]) == add_proof.POST_READ_CONTROL
    assert bool(connection.calls[0]["criticality"])
    assert resource.ref.external_id == ID
    assert resource.version == "csn-new"
    assert resource.attributes["name"] == "Team"
    assert resource.attributes["object_classes"] == ["top", "organizationalUnit"]


def test_create_race_keeps_the_add_owned_ref(monkeypatch: pytest.MonkeyPatch) -> None:
    """A read at the reused DN must never replace the created identity."""
    replacement = ou_entry("ou=Team,dc=example,dc=com", revision="csn-other")
    replacement["attributes"]["entryUUID"] = [str(UUID(int=99))]
    replacement["raw_attributes"]["entryUUID"] = [str(UUID(int=99)).encode("ascii")]
    connection = patch_connection(monkeypatch, [parent(), add_root(), replacement])
    post_read_add(connection, receipt_values())
    resource = _create_sync(
        config(),
        "secret",
        request("create", values={"name": "Team"}),
        {"name": "Team", "description": []},
        EffectPhase(),
    )
    assert resource.ref.external_id == ID
    assert [call.args[0] for call in connection.search.call_args_list] == [
        "dc=example,dc=com",
        "",
    ]


def test_create_without_provable_identity_is_effect_unknown(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    connection = patch_connection(monkeypatch, [parent(), add_root()])
    post_read_add(connection, {"objectClass": ["top", "organizationalUnit"], "description": []})
    source_config = config()
    group_request = request("create", values={"name": "Team"})
    effect_phase = EffectPhase()
    with pytest.raises(group_ou.DirectoryError, match="effect_unknown"):
        _create_sync(
            source_config,
            "secret",
            group_request,
            {"name": "Team", "description": []},
            effect_phase,
        )
    assert len(connection.add_calls) == 1


def test_lost_create_ack_is_uncertain_and_not_retried(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    connection = patch_connection(monkeypatch, [parent(), add_root()])
    post_read_add(connection, receipt_values())
    lost = connection.add

    def lose(*args: object, **kwargs: object) -> bool:
        lost(*args, **kwargs)
        connection.result = {"result": 0}
        return False

    connection.add = lose
    source_config = config()
    group_request = request("create", values={"name": "Team"})
    effect_phase = EffectPhase()
    with pytest.raises(group_ou.DirectoryError, match="write_failed_or_uncertain"):
        _create_sync(
            source_config,
            "secret",
            group_request,
            {"name": "Team", "description": []},
            effect_phase,
        )
    assert len(connection.add_calls) == 1


PARENT_GUID = str(UUID(int=77))


def _parent_record(
    dn: str = "dc=example,dc=com",
    *,
    guid: str | None = PARENT_GUID,
    classes: tuple[str, ...] = ("top", "domain", "domainDNS"),
) -> dict[str, Any]:
    record: dict[str, Any] = {
        "type": "searchResEntry",
        "dn": dn,
        "attributes": {"objectClass": list(classes)},
        "raw_attributes": {},
    }
    if guid is not None:
        record["raw_attributes"]["objectGUID"] = [UUID(guid).bytes_le]
    return record


def _parent_reference(built: CreateRequest) -> str:
    from urm_directory_ldap.adws_codec import decode_document  # noqa: PLC0415

    xml, _ = decode_document(built.document)
    element = ET.fromstring(xml).find(
        "s:Body/imda:AddRequest/imda:AttributeTypeAndValue"
        "[imda:AttributeType='ad:container-hierarchy-parent']"
        "/imda:AttributeValue/ad:value",
        {
            "s": "http://www.w3.org/2003/05/soap-envelope",
            "imda": "http://schemas.microsoft.com/2006/11/IdentityManagement/DirectoryAccess",
            "ad": "http://schemas.microsoft.com/2008/1/ActiveDirectory",
        },
    )
    assert element is not None
    assert element.text is not None
    return element.text


def _adws_source(**overrides: object) -> LdapConfig:
    return config("active_directory").model_copy(
        update={
            "adws_host": "dc1.example.test",
            "adws_username": "svc@example.test",
            **overrides,
        }
    )


def _adws_group_request() -> tuple[ResourceOperationRequest, Any]:
    return (
        request(
            "create",
            resource_type="group",
            values={"name": "Team", "sam_account_name": "team", "group_type": -2147483646},
        ),
        {
            "name": "Team",
            "description": [],
            "sam_account_name": "team",
            "group_type": -2147483646,
            "scope": "global",
            "security_enabled": True,
        },
    )


def _fake_transport(seen: dict[str, object], created: list[object]) -> type:
    class FakeTransport:
        def __init__(self, _endpoint: object, _credential: object) -> None:
            created.append(self)

        def __enter__(self) -> FakeTransport:
            return self

        def __exit__(self, *_exc: object) -> None:
            pass

        def create(self, built: CreateRequest, *, on_dispatch: object = None) -> CreatedIdentity:
            del on_dispatch
            seen["built"] = built
            return CreatedIdentity(guid=UUID(ID), message_id=built.message_id)

    return FakeTransport


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("failure", "expected"),
    [
        (AdwsError("permission_denied", stage="auth", effect_possible=False), "conflict"),
        (AdwsError("unsupported", stage="upgrade", effect_possible=False), "unsupported"),
        (AdwsError("effect_unknown", stage="protocol", effect_possible=True), "effect_unknown"),
        (ResourceError("permission_denied"), "conflict"),
        (ResourceError("invalid_secret"), "conflict"),
    ],
)
async def test_adws_action_boundary_keeps_phase(
    monkeypatch: pytest.MonkeyPatch,
    failure: Exception,
    expected: str,
) -> None:
    def fail(*_args: object, **_kwargs: object) -> object:
        raise failure

    monkeypatch.setattr(group_managed, "_adws_create_resource", fail)
    request_, _fields = _adws_group_request()
    action_context = ActionContext(secret_resolver=AsyncMock(return_value=SecretStr("bind")))
    ldap_group_ou_input = plugin.LdapGroupOuInput(config=_adws_source(), request=request_)
    with pytest.raises(ResourceError) as raised:
        await plugin.create_group(
            action_context,
            ldap_group_ou_input,
        )
    assert raised.value.code == expected


@pytest.mark.asyncio
async def test_ad_create_with_host_but_no_username_is_unsupported_before_secret() -> None:
    resolver = AsyncMock(side_effect=AssertionError("secret"))
    source = config("active_directory").model_copy(update={"adws_host": "dc1.example.test"})
    request_, _fields = _adws_group_request()
    action_context = ActionContext(secret_resolver=resolver)
    ldap_group_ou_input = plugin.LdapGroupOuInput(config=source, request=request_)
    with pytest.raises(ResourceError, match="unsupported"):
        await plugin.create_group(
            action_context,
            ldap_group_ou_input,
        )
    resolver.assert_not_called()


def test_ad_create_uses_the_parent_objectguid(monkeypatch: pytest.MonkeyPatch) -> None:
    seen: dict[str, object] = {}
    created: list[object] = []
    monkeypatch.setattr(group_managed, "AdwsTransport", _fake_transport(seen, created))
    monkeypatch.setattr(group_managed, "_connect", lambda *_args: MagicMock())
    monkeypatch.setattr(group_managed, "_search", lambda *_args, **_kwargs: [_parent_record()])
    request_, fields = _adws_group_request()
    resource = group_managed._adws_create_resource(
        _adws_source(), SecretStr("bind"), request_, "group", fields, EffectPhase()
    )
    assert seen["built"] is not None
    parent_reference = _parent_reference(cast(CreateRequest, seen["built"]))
    assert parent_reference == PARENT_GUID
    assert parent_reference != "dc=example,dc=com"
    assert resource.ref.external_id == ID
    assert resource.attributes["id"] == ID
    assert resource.attributes["dn"] == "CN=Team,dc=example,dc=com"
    assert resource.attributes["object_classes"] == ["top", "group"]
    assert resource.version is None
    assert len(created) == 1


@pytest.mark.parametrize("group_type", [-2147483646, -2147483644, 8])
def test_ad_group_create_encodes_group_type_as_directory_string(
    monkeypatch: pytest.MonkeyPatch, group_type: int
) -> None:
    from urm_directory_ldap.adws_codec import decode_document  # noqa: PLC0415 - protocol test

    seen: dict[str, object] = {}
    monkeypatch.setattr(group_managed, "AdwsTransport", _fake_transport(seen, []))
    monkeypatch.setattr(group_managed, "_connect", lambda *_args: MagicMock())
    monkeypatch.setattr(group_managed, "_search", lambda *_args, **_kwargs: [_parent_record()])
    request_, fields = _adws_group_request()
    fields["group_type"] = group_type
    group_managed._adws_create_resource(
        _adws_source(), SecretStr("bind"), request_, "group", fields, EffectPhase()
    )
    xml, _ = decode_document(cast(CreateRequest, seen["built"]).document)
    ns = {
        "s": "http://www.w3.org/2003/05/soap-envelope",
        "imda": "http://schemas.microsoft.com/2006/11/IdentityManagement/DirectoryAccess",
        "ad": "http://schemas.microsoft.com/2008/1/ActiveDirectory",
    }
    value = ET.fromstring(xml).find(
        "s:Body/imda:AddRequest/imda:AttributeTypeAndValue"
        "[imda:AttributeType='addata:groupType']/imda:AttributeValue/ad:value",
        ns,
    )
    assert value is not None
    assert value.get("{http://www.w3.org/2001/XMLSchema-instance}type") == "xsd:string"
    assert value.text == str(group_type)


@pytest.mark.parametrize(
    ("rows", "failure", "expected"),
    [
        ([], None, "unsupported"),
        ([_parent_record(), _parent_record()], None, "unsupported"),
        ([_parent_record(guid=None)], None, "unsupported"),
        # An ADWS create parent must be a domain or an organizational unit: a
        # configured group parent is an OU, so a group-shaped parent is the
        # wrong-container case that stays refused.
        ([_parent_record(classes=("top", "group"))], None, "unsupported"),
        (None, ResourceError("permission_denied"), "permission_denied"),
    ],
)
def test_parent_preflight_refuses_before_dispatch(
    monkeypatch: pytest.MonkeyPatch,
    rows: list[dict[str, Any]] | None,
    failure: ResourceError | None,
    expected: str,
) -> None:
    created: list[object] = []

    def search(*_args: object, **_kwargs: object) -> list[dict[str, Any]]:
        if failure is not None:
            raise failure
        assert rows is not None
        return rows

    monkeypatch.setattr(group_managed, "AdwsTransport", _fake_transport({}, created))
    monkeypatch.setattr(group_managed, "_connect", lambda *_args: MagicMock())
    monkeypatch.setattr(group_managed, "_search", search)
    request_, fields = _adws_group_request()
    adws_source = _adws_source()
    bind_password = SecretStr("bind")
    effect_phase = EffectPhase()
    with pytest.raises(ResourceError, match=expected):
        group_managed._adws_create_resource(
            adws_source, bind_password, request_, "group", fields, effect_phase
        )
    assert created == []


def test_parent_preflight_uses_the_configured_container(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    seen: dict[str, object] = {}
    created: list[object] = []
    bases: list[str] = []

    def search(_connection: object, base: str, *_args: object, **_kwargs: object) -> list[Any]:
        bases.append(base)
        return [
            _parent_record("ou=Managed,dc=example,dc=com", classes=("top", "organizationalUnit"))
        ]

    monkeypatch.setattr(group_managed, "AdwsTransport", _fake_transport(seen, created))
    monkeypatch.setattr(group_managed, "_connect", lambda *_args: MagicMock())
    monkeypatch.setattr(group_managed, "_search", search)
    request_, fields = _adws_group_request()
    group_managed._adws_create_resource(
        _adws_source(group_parent_dn="ou=Managed,dc=example,dc=com"),
        SecretStr("bind"),
        request_,
        "group",
        fields,
        EffectPhase(),
    )
    assert bases == ["ou=Managed,dc=example,dc=com"]
    assert _parent_reference(cast(CreateRequest, seen["built"])) == PARENT_GUID


@pytest.mark.asyncio
async def test_create_ou_action_returns_the_managed_result(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    connection = patch_connection(monkeypatch, [parent(), add_root()])
    post_read_add(connection, receipt_values())
    result = await create_ou(
        context(), config(), request("create", values={"name": "Team", "description": []})
    )
    assert isinstance(result, ResourceOperationResult)
    assert result.status == "applied"
    assert result.changed_attributes == ("name", "description")
    assert result.resource is not None
    assert result.resource.ref.external_id == ID
    assert len(connection.add_calls) == 1


@pytest.mark.asyncio
async def test_update_requires_critical_assertion_and_proves_new_revision(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    before = ou_entry(revision="csn-1")
    after = ou_entry(revision="csn-2", description=("updated",))
    connection = patch_connection(monkeypatch, [root(), before, root(), before, after, after])
    result = await update_ou(
        context(), config(), request("update", values={"description": ["updated"]})
    )
    assert result.status == "applied"
    assert result.changed_attributes == ("description",)
    assert result.resource is not None
    assert result.resource.version == "csn-2"
    assert result.resource.attributes["description"] == ["updated"]
    assert connection.modify.call_args.args[1] == {
        "description": [(ldap3.MODIFY_REPLACE, ["updated"])]
    }
    controls = connection.modify.call_args.kwargs["controls"]
    assert [str(control["controlType"]) for control in controls] == [group_managed.ASSERTION_OID]
    assert all(bool(control["criticality"]) for control in controls)
    encoded = bytes(controls[0]["controlValue"])
    assert all(part in encoded for part in (b"entryUUID", b"entryCSN", b"objectClass"))


@pytest.mark.asyncio
async def test_update_refuses_a_missing_assertion_control_before_reading_target(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    connection = patch_connection(monkeypatch, [root(supported=False)])
    action_context = context()
    source_config = config()
    group_request = request("update", values={"description": ["x"]})
    with pytest.raises(ResourceError, match="unsupported"):
        await update_ou(action_context, source_config, group_request)
    connection.modify.assert_not_called()
    assert [call.args[0] for call in connection.search.call_args_list] == [""]


@pytest.mark.asyncio
async def test_update_refuses_a_stale_version(monkeypatch: pytest.MonkeyPatch) -> None:
    connection = patch_connection(monkeypatch, [root(), ou_entry(revision="csn-2")])
    action_context = context()
    source_config = config()
    group_request = request("update", values={"description": ["updated"]}, version="csn-1")
    with pytest.raises(ResourceError, match="conflict"):
        await update_ou(
            action_context,
            source_config,
            group_request,
        )
    connection.modify.assert_not_called()


@pytest.mark.asyncio
async def test_update_without_a_proven_write_is_effect_unknown(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    before = ou_entry(revision="csn-1")
    patch_connection(monkeypatch, [root(), before, root(), before, before])
    action_context = context()
    source_config = config()
    group_request = request("update", values={"description": ["updated"]})
    with pytest.raises(ResourceError, match="effect_unknown"):
        await update_ou(action_context, source_config, group_request)


@pytest.mark.asyncio
async def test_rename_is_a_same_parent_modify_dn(monkeypatch: pytest.MonkeyPatch) -> None:
    before = group_entry(revision="csn-1")
    after = group_entry("cn=Renamed,dc=example,dc=com", revision="csn-2")
    connection = patch_connection(
        monkeypatch, [root(), before, parent(), root(), before, bind_entry(), after, after]
    )
    result = await rename_group(
        context(), config(), request("rename", resource_type="group", values={"name": "Renamed"})
    )
    assert result.status == "applied"
    assert result.changed_attributes == ("name",)
    assert result.resource is not None
    assert result.resource.attributes["name"] == "Renamed"
    assert result.resource.attributes["dn"] == "cn=Renamed,dc=example,dc=com"
    assert connection.modify_dn.call_args.args[:2] == ("cn=Team,dc=example,dc=com", "cn=Renamed")
    assert connection.modify_dn.call_args.kwargs["new_superior"] == BASE


@pytest.mark.asyncio
async def test_ou_rename_keeps_children_and_omits_the_emptiness_term(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    before = ou_entry("ou=People,dc=example,dc=com", revision="csn-1")
    before["raw_attributes"]["hasSubordinates"] = [b"TRUE"]
    after = ou_entry("ou=Staff,dc=example,dc=com", revision="csn-2")
    connection = patch_connection(
        monkeypatch, [root(), before, parent(), root(), before, bind_entry(), after, after]
    )
    result = await rename_ou(context(), config(), request("rename", values={"name": "Staff"}))
    assert result.status == "applied"
    assert result.resource is not None
    assert result.resource.attributes["dn"] == "ou=Staff,dc=example,dc=com"
    control = connection.modify_dn.call_args.kwargs["controls"][0]
    assert b"hasSubordinates" not in bytes(control["controlValue"])


@pytest.mark.asyncio
async def test_rename_to_the_current_name_is_unchanged(monkeypatch: pytest.MonkeyPatch) -> None:
    connection = patch_connection(monkeypatch, [root(), group_entry()])
    result = await rename_group(
        context(), config(), request("rename", resource_type="group", values={"name": "Team"})
    )
    assert result.status == "unchanged"
    assert result.changed_attributes == ()
    connection.modify_dn.assert_not_called()


@pytest.mark.asyncio
async def test_active_directory_update_is_refused_by_the_live_server(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    connection = patch_connection(monkeypatch, [root(supported=False)])
    action_context = context()
    source_config = config("active_directory")
    group_request = request("update", values={"description": ["updated"]})
    with pytest.raises(ResourceError, match="unsupported"):
        await update_ou(
            action_context,
            source_config,
            group_request,
        )
    connection.modify.assert_not_called()


def test_connection_is_not_retried_for_a_restartable_strategy(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    connection = patch_connection(monkeypatch, [])
    connection.strategy_type = "RESTARTABLE"
    source_config = config()
    group_request = request("create", values={"name": "Team"})
    effect_phase = EffectPhase()
    with pytest.raises(group_ou.DirectoryError, match="unsupported_connection"):
        _create_sync(
            source_config,
            "secret",
            group_request,
            {"name": "Team", "description": []},
            effect_phase,
        )
    connection.search.assert_not_called()


@pytest.mark.parametrize(
    ("code", "expected"),
    [
        ("assertion_unsupported", "unsupported"),
        ("stale_entry", "conflict"),
        ("not_found_or_ambiguous", "not_found"),
        ("writes_forbidden", "permission_denied"),
        ("write_failed_or_uncertain", "effect_unknown"),
        ("readback_uncertain", "effect_unknown"),
        ("search_failed", "unavailable"),
        ("unexpected_code", "effect_unknown"),
    ],
)
def test_native_codes_map_to_one_stable_error(code: str, expected: str) -> None:
    assert _error(code).code == expected


@pytest.mark.asyncio
async def test_unexpected_provider_failure_is_not_laundered(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def fail(*_args: object) -> None:
        raise RuntimeError("backend-private-canary")

    monkeypatch.setattr(group_managed, "_create_sync", fail)
    action_context = context()
    source_config = config()
    group_request = request("create", values={"name": "Team"})
    with pytest.raises(RuntimeError) as raised:
        await create_ou(action_context, source_config, group_request)
    assert "canary" in str(raised.value)


def test_registered_operations_and_actions_match_the_descriptor() -> None:
    group = next(item for item in RESOURCE_SPEC.types if item.name == "group")
    ou = next(item for item in RESOURCE_SPEC.types if item.name == "ou")
    assert [(op.name, op.guarantee) for op in ou.operations] == [
        ("create", "create"),
        ("update", "backend_atomic"),
        ("rename", "backend_atomic"),
        ("move", "backend_atomic"),
        ("delete", "backend_atomic"),
        ("update_observed", "observed_write"),
        ("rename_observed", "observed_write"),
        ("move_observed", "observed_write"),
        ("delete_observed", "observed_write"),
    ]
    group_operations = {op.name: op for op in group.operations}
    assert (group_operations["create"].action, group_operations["create"].target) == (
        "directory.create_group",
        "collection",
    )
    assert group_operations["create"].attributes == (
        "name",
        "description",
        "sam_account_name",
        "group_type",
    )
    assert (group_operations["update"].action, group_operations["update"].attributes) == (
        "directory.update_group",
        ("description",),
    )
    assert (group_operations["rename"].action, group_operations["rename"].attributes) == (
        "directory.rename_group",
        ("name",),
    )
    for name, action in (
        ("directory.create_ou", plugin.create_ou),
        ("directory.update_ou", plugin.update_ou),
        ("directory.rename_ou", plugin.rename_ou),
        ("directory.create_group", plugin.create_group),
        ("directory.update_group", plugin.update_group),
        ("directory.rename_group", plugin.rename_group),
    ):
        spec = action_spec(action)
        assert spec is not None
        assert spec.name == name
        assert spec.inputs.model_fields["config"].annotation is plugin.LdapConfig
        assert spec.outputs is ResourceOperationResult
        assert spec.form_check is False


def test_create_parent_comes_from_source_configuration() -> None:
    configured = config().model_copy(update={"ou_parent_dn": f"ou=Managed,{BASE}"})
    assert check("create", "ou", values={"name": "Team"}, source=configured) == {
        "name": "Team",
        "description": [],
    }
    outside = config("active_directory").model_copy(
        update={
            "group_parent_dn": "ou=Other,dc=outside,dc=com",
            "adws_host": "dc1.example.test",
            "adws_username": "svc@example.test",
        }
    )
    with pytest.raises(ResourceError, match="invalid_request"):
        check(
            "create",
            "group",
            values={"name": "Team", "sam_account_name": "team", "group_type": 2},
            source=outside,
        )


def test_descriptor_advertises_name_as_the_rename_value() -> None:
    ou = next(item for item in RESOURCE_SPEC.types if item.name == "ou")
    name = next(item for item in ou.attributes if item.name == "name")
    assert (name.mutation_class, name.mutable) == ("ordinary", True)

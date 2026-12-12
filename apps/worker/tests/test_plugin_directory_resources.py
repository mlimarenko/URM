from datetime import UTC, datetime
from typing import Any, cast
from uuid import UUID, uuid4

import ldap3
import pytest
import urm_directory_ldap.resource_read as reads
from ldap3.core.exceptions import (
    LDAPInsufficientAccessRightsResult,
    LDAPInvalidCredentialsResult,
    LDAPOperationResult,
    LDAPResponseTimeoutError,
    LDAPTimeLimitExceededResult,
)
from ldap3.utils.ciDict import CaseInsensitiveDict
from ldap3.utils.conv import escape_bytes
from urm_directory_ldap.plugin import LdapConfig
from urm_directory_ldap.resource_read import RESOURCE_SPEC, observed_resource

from urm_worker.plugins import ActionContext, Secret, SecretRef, loader
from urm_worker.plugins.loader import ResourceProviderPin
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceGetRequest,
    ResourceListRequest,
    ResourceObject,
    ResourceOperationRequest,
    ResourcePage,
    ResourceProbeRequest,
    ResourceProbeResult,
    ResourceRef,
    build_resource_plan,
    dispatch_resource_read,
    sanitize_resource,
)

AD_DSA = (str(UUID(int=101)), str(UUID(int=102)))


def _read_pin() -> ResourceProviderPin:
    plugin = next(p for p in loader.load_manifest().plugins if p.package == "directory-ldap")
    return ResourceProviderPin(
        package=plugin.package, kind="directory.ldap", content_digest=plugin.content_digest
    )


def ad_version(usn: str) -> str:
    return f"ad1:{AD_DSA[0]}:{AD_DSA[1]}:{usn}"


def test_user_descriptor_classifies_identity_and_profile() -> None:
    user = next(item for item in RESOURCE_SPEC.types if item.name == "user")
    assert next(item for item in user.attributes if item.name == "id").mutation_class == "protected"
    assert (
        next(item for item in user.attributes if item.name == "description").mutation_class
        == "ordinary"
    )


@pytest.mark.parametrize("dialect", ["openldap", "active_directory"])
def test_partial_profile_advertises_only_usable_plans(dialect: str) -> None:
    identifier = uuid4()
    config = _config(dialect).model_copy(update={"mode": "ldaps", "allow_writes": True})
    raw = (
        {"entryUUID": [str(identifier).encode()], "entryCSN": [b"rev"]}
        if dialect == "openldap"
        else {"objectGUID": [identifier.bytes_le], "uSNChanged": [b"42"]}
    )
    record: dict[str, Any] = {
        "type": "searchResEntry",
        "dn": "cn=a,dc=example,dc=org",
        "attributes": {
            "objectClass": ["inetOrgPerson" if dialect == "openldap" else "user"],
            "mail": ["a@example.org"],
        },
        "raw_attributes": raw,
    }
    observed = observed_resource(
        record,
        config,
        uuid4(),
        "user",
        datetime.now(UTC),
        context=AD_DSA if dialect == "active_directory" else None,
        policy_enforced=True if dialect == "openldap" else None,
    )
    operation = "update_profile" if dialect == "openldap" else "update_profile_observed"
    assert observed.supported_operations == (
        (operation, "disable", "enable", "unlock", "reset_password", "delete", "move")
        if dialect == "openldap"
        else (operation,)
    )

    def req(field: str) -> ResourceOperationRequest:
        return ResourceOperationRequest.model_validate(
            {
                "target": {"kind": "object", "ref": observed.ref.model_dump(mode="json")},
                "operation": operation,
                "required_guarantee": "backend_atomic"
                if dialect == "openldap"
                else "observed_precondition",
                "values": {field: ["updated"]},
                "preconditions": {
                    "version": observed.version,
                    "expectations": {}
                    if dialect == "openldap"
                    else {field: {"kind": "present", "value": ["a@example.org"]}},
                },
            }
        )

    assert build_resource_plan(RESOURCE_SPEC, req("mail_addresses"), observed).changes
    req_value = req("telephone_numbers")
    with pytest.raises(ResourceError, match="conflict"):
        build_resource_plan(RESOURCE_SPEC, req_value, observed)
    record["attributes"] = {"objectClass": ["inetOrgPerson" if dialect == "openldap" else "user"]}
    empty = observed_resource(
        record,
        config,
        observed.ref.source_id,
        "user",
        datetime.now(UTC),
        context=AD_DSA if dialect == "active_directory" else None,
        policy_enforced=True if dialect == "openldap" else None,
    )
    assert empty.supported_operations == (
        ("disable", "enable", "unlock", "reset_password", "delete", "move")
        if dialect == "openldap"
        else ()
    )


def test_openldap_withholds_group_delete_while_user_keeps_it() -> None:
    identifier = uuid4()
    config = _config("openldap").model_copy(update={"mode": "ldaps", "allow_writes": True})
    now = datetime.now(UTC)
    group = observed_resource(_row(identifier, "team"), config, uuid4(), "group", now)
    assert group.supported_operations == ("update", "rename", "move")
    user_record: dict[str, Any] = {
        "type": "searchResEntry",
        "dn": "uid=alice,dc=example,dc=org",
        "attributes": {"objectClass": ["inetOrgPerson"], "mail": ["alice@example.org"]},
        "raw_attributes": {"entryUUID": [str(identifier).encode()], "entryCSN": [b"rev1"]},
    }
    user = observed_resource(user_record, config, uuid4(), "user", now, policy_enforced=True)
    assert "delete" in user.supported_operations
    assert "delete_observed" not in user.supported_operations


def test_active_directory_group_keeps_observed_delete_and_never_the_atomic_one() -> None:
    identifier = uuid4()
    config = _config("active_directory").model_copy(
        update={"mode": "ldaps", "allow_writes": True, "allow_observed_writes": True}
    )
    record: dict[str, Any] = {
        "type": "searchResEntry",
        "dn": "cn=team,dc=example,dc=org",
        "attributes": {"objectClass": ["group"], "cn": "team", "groupType": "-2147483646"},
        "raw_attributes": {"objectGUID": [identifier.bytes_le], "uSNChanged": [b"42"]},
    }
    group = observed_resource(record, config, uuid4(), "group", datetime.now(UTC), context=AD_DSA)
    assert "delete_observed" in group.supported_operations
    assert "delete" not in group.supported_operations


def _config(dialect: str) -> LdapConfig:
    return LdapConfig.model_validate(
        {
            "dialect": dialect,
            "mode": "plain",
            "hosts": ["localhost"],
            "port": 389,
            "base_dn": "dc=example,dc=org",
            "bind_dn": "cn=reader,dc=example,dc=org",
            "bind_password_ref": "secret://bind",
        }
    )


@pytest.mark.parametrize("dialect", ["active_directory", "openldap"])
def test_observed_identity_survives_rename_and_missing_fields(dialect: str) -> None:
    identifier, source = uuid4(), uuid4()
    raw = (
        {"objectGUID": [identifier.bytes_le], "uSNChanged": [b"42"]}
        if dialect == "active_directory"
        else {"entryUUID": [str(identifier).encode()]}
    )
    classes = ["top", "GROUP"] if dialect == "active_directory" else ["top", "posixGroup"]
    record: dict[str, Any] = {
        "type": "searchResEntry",
        "dn": "cn=old,dc=example,dc=org",
        "attributes": {"objectClass": classes, "cn": "old", "member": ["secret"]},
        "raw_attributes": raw,
    }
    now = datetime.now(UTC)
    context = AD_DSA if dialect == "active_directory" else None
    first = observed_resource(record, _config(dialect), source, "group", now, context=context)
    record["dn"] = "cn=new,dc=example,dc=org"
    second = observed_resource(record, _config(dialect), source, "group", now, context=context)
    assert first.ref == second.ref
    assert first.ref.external_id == str(identifier)
    assert first.version == (ad_version("42") if context else None)
    assert "description" in first.unavailable_fields
    assert "member" not in first.attributes
    assert not first.supported_operations
    assert first.attributes["membership_support"] == (
        "member_dn" if dialect == "active_directory" else "posix_member_uid"
    )
    assert sanitize_resource(RESOURCE_SPEC.types[0], first) == first


def test_missing_identity_fails_closed() -> None:
    record = {
        "type": "searchResEntry",
        "dn": "ou=team,dc=example,dc=org",
        "attributes": {"objectClass": ["organizationalUnit"]},
        "raw_attributes": {},
    }
    config = _config("openldap")
    source_id = UUID(int=1)
    now = datetime.now(UTC)
    with pytest.raises(ResourceError) as error:
        observed_resource(record, config, source_id, "ou", now)
    assert error.value.code == "invalid_provider_response"


@pytest.mark.parametrize("dialect", ["active_directory", "openldap"])
def test_resource_accepts_native_ldap_mappings_and_rejects_bad_identity(dialect: str) -> None:
    identifier = uuid4()
    record = _row(identifier, "team")
    if dialect == "active_directory":
        record["attributes"]["objectClass"] = ["group"]
        record["raw_attributes"] = {"objectGUID": [identifier.bytes_le], "uSNChanged": [b"42"]}
    record["attributes"] = CaseInsensitiveDict(record["attributes"])
    record["raw_attributes"] = CaseInsensitiveDict(record["raw_attributes"])
    context = AD_DSA if dialect == "active_directory" else None
    result = observed_resource(
        record, _config(dialect), uuid4(), "group", datetime.now(UTC), context=context
    )
    assert result.ref.external_id == str(identifier)
    assert result.version == (ad_version("42") if context else "rev1")
    identity = "objectGUID" if dialect == "active_directory" else "entryUUID"
    record["raw_attributes"][identity] = [b"invalid"]
    config = _config(dialect)
    source_id = uuid4()
    now = datetime.now(UTC)
    with pytest.raises(ResourceError, match="invalid_provider_response"):
        observed_resource(record, config, source_id, "group", now, context=context)


@pytest.mark.parametrize("dialect", ["active_directory", "openldap"])
def test_probe_accepts_native_ldap_attribute_mapping(
    dialect: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    config = _config(dialect)
    record = {
        "type": "searchResEntry",
        "dn": config.base_dn,
        "attributes": CaseInsensitiveDict({"objectClass": ["top"]}),
    }
    conn = ScriptedConnection([([record], b"")])
    monkeypatch.setattr(reads, "_connect", lambda _config, _password: conn)
    assert isinstance(reads._probe_sync(config, "secret"), ResourceProbeResult)


async def _secret(_ref: SecretRef) -> Secret:
    return Secret("test-bind-secret")


def _row(identifier: UUID, name: str, revision: str = "rev1") -> dict[str, Any]:
    return {
        "type": "searchResEntry",
        "dn": f"cn={name},dc=example,dc=org",
        "attributes": {"objectClass": ["groupOfNames"], "cn": name},
        "raw_attributes": {
            "entryUUID": [str(identifier).encode()],
            "entryCSN": [revision.encode()],
        },
    }


class ScriptedConnection:
    def __init__(self, pages: list[tuple[list[dict[str, Any]], bytes]]) -> None:
        self.pages = list(pages)
        self.result: dict[str, Any] = {}
        self.response: list[dict[str, Any]] = []
        self.calls: list[tuple[str, str, dict[str, Any]]] = []
        self.closed = False

    def search(self, base: str, ldap_filter: str, **kwargs: object) -> None:
        self.calls.append((base, ldap_filter, kwargs))
        self.response, cookie = self.pages.pop(0)
        self.result = {"result": 0, "controls": {reads._PAGED_OID: {"value": {"cookie": cookie}}}}

    def unbind(self) -> None:
        self.closed = True


@pytest.mark.asyncio
async def test_dispatch_scan_cursor_and_get_probe(monkeypatch: pytest.MonkeyPatch) -> None:
    first, second = UUID(int=1), UUID(int=2)
    rows = [_row(second, "second"), _row(first, "first")]
    connections: list[ScriptedConnection] = []

    def connect(_config: LdapConfig, _password: str) -> ScriptedConnection:
        connection = ScriptedConnection([([rows[0]], b"more"), ([rows[1]], b"")])
        connections.append(connection)
        return connection

    monkeypatch.setattr(reads, "_connect", connect)
    monkeypatch.setattr(reads, "_endpoint", lambda _connection: "ldap|127.0.0.1|389")
    ctx, config, source = ActionContext(secret_resolver=_secret), _config("openldap"), uuid4()
    request = ResourceListRequest(
        source_id=source, resource_type="group", query="a*)(uid=*)", limit=1
    )
    page = await dispatch_resource_read(
        pin=_read_pin(), ctx=ctx, config=config.model_dump(), request=request
    )
    assert isinstance(page, ResourcePage)
    assert page.items[0].ref.external_id == str(first)
    assert page.next_cursor
    assert connections[0].calls[0][2]["paged_criticality"] is True
    assert connections[0].calls[1][2]["paged_cookie"] == b"more"
    assert r"\2a\29\28uid=\2a\29" in connections[0].calls[0][1]
    page2 = await dispatch_resource_read(
        pin=_read_pin(),
        ctx=ctx,
        config=config.model_dump(),
        request=request.model_copy(update={"cursor": page.next_cursor}),
    )
    assert isinstance(page2, ResourcePage)
    assert page2.items[0].ref.external_id == str(second)
    assert page2.next_cursor is None
    for changed in (
        {"source_id": uuid4()},
        {"resource_type": "ou"},
        {"query": "other"},
        {"cursor": page.next_cursor[:-1] + ("A" if page.next_cursor[-1] != "A" else "B")},
    ):
        updated = request.model_copy(update={"cursor": page.next_cursor, **changed})
        read_pin = _read_pin()
        config_dump = config.model_dump()
        with pytest.raises(ResourceError) as failure:
            await dispatch_resource_read(
                pin=read_pin,
                ctx=ctx,
                config=config_dump,
                request=updated,
            )
        assert failure.value.code == "invalid_cursor"
    changed_config = config.model_copy(update={"base_dn": "dc=other,dc=org"})
    read_pin = _read_pin()
    changed_config_dump = changed_config.model_dump()
    request_copy = request.model_copy(update={"cursor": page.next_cursor})
    with pytest.raises(ResourceError) as failure:
        await dispatch_resource_read(
            pin=read_pin,
            ctx=ctx,
            config=changed_config_dump,
            request=request_copy,
        )
    assert failure.value.code == "invalid_cursor"
    monkeypatch.setattr(reads, "_endpoint", lambda _connection: "ldap|127.0.0.2|389")
    read_pin = _read_pin()
    config_dump = config.model_dump()
    request_copy = request.model_copy(update={"cursor": page.next_cursor})
    with pytest.raises(ResourceError) as failure:
        await dispatch_resource_read(
            pin=read_pin,
            ctx=ctx,
            config=config_dump,
            request=request_copy,
        )
    assert failure.value.code == "invalid_cursor"
    monkeypatch.setattr(reads, "_endpoint", lambda _connection: "ldap|127.0.0.1|389")
    rows[0]["raw_attributes"]["entryCSN"] = [b"changed"]
    read_pin = _read_pin()
    config_dump = config.model_dump()
    request_copy = request.model_copy(update={"cursor": page.next_cursor})
    with pytest.raises(ResourceError) as failure:
        await dispatch_resource_read(
            pin=read_pin,
            ctx=ctx,
            config=config_dump,
            request=request_copy,
        )
    assert failure.value.code == "invalid_cursor"
    assert all(connection.closed for connection in connections)


@pytest.mark.asyncio
async def test_get_probe_and_unsupported_type(monkeypatch: pytest.MonkeyPatch) -> None:
    first, source = UUID(int=1), uuid4()
    ctx, config = ActionContext(secret_resolver=_secret), _config("openldap")
    get_conn = ScriptedConnection([([_row(first, "moved")], b"")])
    monkeypatch.setattr(reads, "_connect", lambda _config, _password: get_conn)
    ref = ResourceRef(source_id=source, resource_type="group", external_id=str(first))
    obj = await dispatch_resource_read(
        pin=_read_pin(),
        ctx=ctx,
        config=config.model_dump(),
        request=ResourceGetRequest(ref=ref),
    )
    assert isinstance(obj, ResourceObject)
    assert obj.ref == ref
    assert "entryUUID=" + str(first) in get_conn.calls[0][1]
    ambiguity_limit = 2
    assert get_conn.calls[0][2]["size_limit"] == ambiguity_limit
    assert get_conn.closed
    probe_conn = ScriptedConnection(
        [
            (
                [
                    {
                        "type": "searchResEntry",
                        "dn": config.base_dn,
                        "attributes": {"objectClass": ["domain"]},
                    }
                ],
                b"",
            )
        ]
    )
    monkeypatch.setattr(reads, "_connect", lambda _config, _password: probe_conn)
    probe = await dispatch_resource_read(
        pin=_read_pin(),
        ctx=ctx,
        config=config.model_dump(),
        request=ResourceProbeRequest(source_id=source),
    )
    assert isinstance(probe, ResourceProbeResult)
    assert len(probe_conn.calls) == 1
    assert probe_conn.closed
    read_pin = _read_pin()
    config_dump = config.model_dump()
    resource_list_request = ResourceListRequest(source_id=source, resource_type="unknown")
    with pytest.raises(ResourceError) as failure:
        await dispatch_resource_read(
            pin=read_pin,
            ctx=ctx,
            config=config_dump,
            request=resource_list_request,
        )
    assert failure.value.code == "unsupported"


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "failure", ["referral", "control", "acl", "timeout", "unknown", "backend", "ambiguous"]
)
async def test_fail_closed_and_redact(monkeypatch: pytest.MonkeyPatch, failure: str) -> None:
    row = _row(UUID(int=1), "first")

    class Broken(ScriptedConnection):
        def search(self, base: str, ldap_filter: str, **kwargs: object) -> None:
            if failure == "backend":
                raise RuntimeError("private backend diagnostic")
            super().search(base, ldap_filter, **kwargs)
            if failure == "referral":
                self.response.append({"type": "searchResRef", "uri": "private backend diagnostic"})
            if failure == "control":
                self.result.pop("controls")
            if failure == "acl":
                self.result = {"result": 50, "message": "private backend diagnostic"}
            if failure == "timeout":
                self.result = {"result": 3, "message": "private backend diagnostic"}
            if failure == "unknown":
                self.result = {"result": 4, "message": "private backend diagnostic"}

    conn = Broken([([row, row] if failure == "ambiguous" else [row], b"")])
    monkeypatch.setattr(reads, "_connect", lambda _config, _password: conn)
    monkeypatch.setattr(reads, "_endpoint", lambda _connection: "endpoint")
    source = uuid4()
    request: ResourceListRequest | ResourceGetRequest = ResourceListRequest(
        source_id=source, resource_type="group"
    )
    if failure == "ambiguous":
        request = ResourceGetRequest(
            ref=ResourceRef(source_id=source, resource_type="group", external_id=str(UUID(int=1)))
        )
    read_pin = _read_pin()
    action_context = ActionContext(secret_resolver=_secret)
    config_dump = _config("openldap").model_dump()
    with pytest.raises(ResourceError) as error:
        await dispatch_resource_read(
            pin=read_pin,
            ctx=action_context,
            config=config_dump,
            request=request,
        )
    expected = {"ambiguous": "conflict", "acl": "permission_denied", "timeout": "timeout"}.get(
        failure, "unavailable"
    )
    assert error.value.code == expected
    assert "private backend diagnostic" not in str(error.value)
    assert conn.closed


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("exception", "expected"),
    [
        (LDAPInsufficientAccessRightsResult(message="private ldap text"), "permission_denied"),
        (LDAPTimeLimitExceededResult(message="private ldap text"), "timeout"),
        (LDAPResponseTimeoutError("private ldap text"), "timeout"),
        (LDAPOperationResult(result=50, message="private ldap text"), "permission_denied"),
        (LDAPOperationResult(result=4, message="private ldap text"), "unavailable"),
    ],
)
async def test_native_search_errors_are_safe(
    monkeypatch: pytest.MonkeyPatch, exception: Exception, expected: str
) -> None:
    class Failing(ScriptedConnection):
        def search(self, base: str, ldap_filter: str, **kwargs: object) -> None:
            self.calls.append((base, ldap_filter, kwargs))
            raise exception

        def unbind(self) -> None:
            self.closed = True
            raise RuntimeError("private cleanup text")

    conn = Failing([])
    monkeypatch.setattr(reads, "_connect", lambda _config, _password: conn)
    monkeypatch.setattr(reads, "_endpoint", lambda _connection: "endpoint")
    read_pin = _read_pin()
    action_context = ActionContext(secret_resolver=_secret)
    config_dump = _config("openldap").model_dump()
    resource_list_request = ResourceListRequest(source_id=uuid4(), resource_type="group")
    with pytest.raises(ResourceError) as error:
        await dispatch_resource_read(
            pin=read_pin,
            ctx=action_context,
            config=config_dump,
            request=resource_list_request,
        )
    assert error.value.code == expected
    assert str(error.value) == f"Resource request failed: {expected}"
    assert conn.closed


@pytest.mark.asyncio
@pytest.mark.parametrize("raises", [True, False])
async def test_invalid_bind_is_invalid_secret_and_unbinds(
    monkeypatch: pytest.MonkeyPatch, raises: bool
) -> None:
    class BindFailure:
        def __init__(self) -> None:
            self.result = {"result": 49, "message": "private ldap text"}
            self.bound = False
            self.closed = False

        def bind(self) -> bool:
            if raises:
                raise LDAPInvalidCredentialsResult(message="private ldap text")
            return False

        def unbind(self) -> None:
            self.closed = True

    conn = BindFailure()
    monkeypatch.setattr(ldap3, "Connection", lambda *_args, **_kwargs: conn)
    read_pin = _read_pin()
    action_context = ActionContext(secret_resolver=_secret)
    config_dump = _config("openldap").model_dump()
    resource_probe_request = ResourceProbeRequest(source_id=uuid4())
    with pytest.raises(ResourceError) as error:
        await dispatch_resource_read(
            pin=read_pin,
            ctx=action_context,
            config=config_dump,
            request=resource_probe_request,
        )
    assert error.value.code == "invalid_secret"
    assert str(error.value) == "Resource request failed: invalid_secret"
    assert conn.closed


@pytest.mark.asyncio
async def test_bounded_scan_and_missing_revision_fail_closed(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    first, second = _row(UUID(int=1), "first"), _row(UUID(int=2), "second")
    connections: list[ScriptedConnection] = []

    def connect(_config: LdapConfig, _password: str) -> ScriptedConnection:
        conn = ScriptedConnection([([first], b"cookie"), ([second], b"cookie")])
        connections.append(conn)
        return conn

    monkeypatch.setattr(reads, "_connect", connect)
    monkeypatch.setattr(reads, "_endpoint", lambda _connection: "endpoint")
    monkeypatch.setattr(reads, "_MAX_PAGES", 2)
    ctx, config = ActionContext(secret_resolver=_secret), _config("openldap")
    request = ResourceListRequest(source_id=uuid4(), resource_type="group", limit=1)
    read_pin = _read_pin()
    config_dump = config.model_dump()
    with pytest.raises(ResourceError) as error:
        await dispatch_resource_read(
            pin=read_pin,
            ctx=ctx,
            config=config_dump,
            request=request,
        )
    assert error.value.code == "unavailable"
    assert connections[-1].closed

    first["raw_attributes"].pop("entryCSN")
    conn = ScriptedConnection([([first, second], b"")])
    monkeypatch.setattr(reads, "_connect", lambda _config, _password: conn)
    read_pin = _read_pin()
    config_dump = config.model_dump()
    with pytest.raises(ResourceError) as error:
        await dispatch_resource_read(
            pin=read_pin,
            ctx=ctx,
            config=config_dump,
            request=request,
        )
    assert error.value.code == "unavailable"
    assert conn.closed


@pytest.mark.asyncio
async def test_ad_get_uses_binary_guid_and_rejects_mismatched_identity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    identifier, other = uuid4(), uuid4()
    config, source = _config("active_directory"), uuid4()
    monkeypatch.setattr(reads, "_ad_context", lambda _connection: AD_DSA)
    record: dict[str, Any] = {
        "type": "searchResEntry",
        "dn": "cn=moved,dc=example,dc=org",
        "attributes": {"objectClass": ["group"], "cn": "moved", "groupType": "-2147483646"},
        "raw_attributes": {"objectGUID": [identifier.bytes_le]},
    }
    conn = ScriptedConnection([([record], b"")])
    monkeypatch.setattr(reads, "_connect", lambda _config, _password: conn)
    ref = ResourceRef(source_id=source, resource_type="group", external_id=str(identifier))
    result = await dispatch_resource_read(
        pin=_read_pin(),
        ctx=ActionContext(secret_resolver=_secret),
        config=config.model_dump(),
        request=ResourceGetRequest(ref=ref),
    )
    assert isinstance(result, ResourceObject)
    assert result.ref == ref
    expected_group_type = -2147483646
    assert result.attributes["group_type"] == expected_group_type
    assert f"(objectGUID={escape_bytes(identifier.bytes_le)})" in conn.calls[0][1]
    record["raw_attributes"]["objectGUID"] = [other.bytes_le]
    conn = ScriptedConnection([([record], b"")])
    monkeypatch.setattr(reads, "_connect", lambda _config, _password: conn)
    read_pin = _read_pin()
    action_context = ActionContext(secret_resolver=_secret)
    config_dump = config.model_dump()
    resource_get_request = ResourceGetRequest(ref=ref)
    with pytest.raises(ResourceError) as error:
        await dispatch_resource_read(
            pin=read_pin,
            ctx=action_context,
            config=config_dump,
            request=resource_get_request,
        )
    assert error.value.code == "invalid_provider_response"
    assert conn.closed


def _assert_user_fields(obj: ResourceObject, dialect: str, ldap_filter: str) -> None:
    assert obj.attributes["common_names"] == ["Alice", "A. Example"]
    assert obj.attributes["description"] == ["one", "two"]
    assert obj.attributes["telephone_numbers"] == ["111", "222"]
    assert not obj.supported_operations
    assert "surnames" in obj.unavailable_fields
    assert "private-secret" not in obj.model_dump_json()
    assert "private-membership" not in obj.model_dump_json()
    assert "private-credential" not in obj.model_dump_json()
    if dialect == "active_directory":
        assert "(!(objectClass=computer))" in ldap_filter
        assert "(mail=*)" not in ldap_filter
        assert "mail_addresses" in obj.unavailable_fields
        expected_uac = 512
        assert obj.attributes["user_account_control"] == expected_uac
    else:
        assert obj.attributes["login_names"] == ["alice", "alias"]
        assert obj.attributes["mail_addresses"] == ["a@example.org", "b@example.org"]
        expected_uid, expected_gid = 1001, 1002
        assert obj.attributes["uid_number"] == expected_uid
        assert obj.attributes["gid_number"] == expected_gid


@pytest.mark.asyncio
@pytest.mark.parametrize("dialect", ["active_directory", "openldap"])
async def test_user_read_dispatch_and_immutable_get(
    monkeypatch: pytest.MonkeyPatch, dialect: str
) -> None:
    identifier, source = uuid4(), uuid4()
    monkeypatch.setattr(reads, "_ad_context", lambda _connection: AD_DSA)
    config = _config(dialect).model_copy(update={"user_filter": "(department=Engineering)"})
    attrs: dict[str, Any] = {
        "objectClass": ["top", "user" if dialect == "active_directory" else "inetOrgPerson"],
        "cn": ["Alice", "A. Example"],
        "description": ["one", "two"],
        "telephoneNumber": ["111", "222"],
        "givenName": ["Alice"],
        "memberOf": ["private-membership"],
        "userPassword": ["private-secret"],
        "unicodePwd": ["private-credential"],
    }
    raw = (
        {"objectGUID": [identifier.bytes_le], "uSNChanged": [b"42"]}
        if dialect == "active_directory"
        else {"entryUUID": [str(identifier).encode()], "entryCSN": [b"rev"]}
    )
    if dialect == "active_directory":
        attrs.update({"sAMAccountName": ["alice"], "userAccountControl": 512})
    else:
        attrs.update(
            {
                "uid": ["alice", "alias"],
                "mail": ["a@example.org", "b@example.org"],
                "uidNumber": "1001",
                "gidNumber": 1002,
            }
        )
    row = {
        "type": "searchResEntry",
        "dn": "cn=Alice,dc=example,dc=org",
        "attributes": attrs,
        "raw_attributes": raw,
    }
    connections: list[ScriptedConnection] = []

    def connect(_config: LdapConfig, _password: str) -> ScriptedConnection:
        conn = ScriptedConnection([([row], b"")])
        connections.append(conn)
        return conn

    monkeypatch.setattr(reads, "_connect", connect)
    monkeypatch.setattr(reads, "_endpoint", lambda _connection: "endpoint")
    ctx = ActionContext(secret_resolver=_secret)
    request = ResourceListRequest(source_id=source, resource_type="user", query="a*)(uid=*)")
    page = await dispatch_resource_read(
        pin=_read_pin(), ctx=ctx, config=config.model_dump(), request=request
    )
    assert isinstance(page, ResourcePage)
    obj = page.items[0]
    assert obj.ref.external_id == str(identifier)
    assert obj.version == (ad_version("42") if dialect == "active_directory" else "rev")
    ldap_filter, options = connections[0].calls[0][1:]
    _assert_user_fields(obj, dialect, ldap_filter)
    assert "(department=Engineering)" in ldap_filter
    assert r"\2a\29\28uid=\2a\29" in ldap_filter
    assert "*" not in options["attributes"]
    assert "+" not in options["attributes"]
    assert all(
        item.casefold() not in {"memberof", "member", "userpassword"}
        for item in options["attributes"]
    )
    row["dn"] = "cn=Renamed,ou=People,dc=example,dc=org"
    reread = await dispatch_resource_read(
        pin=_read_pin(),
        ctx=ctx,
        config=config.model_dump(),
        request=ResourceGetRequest(ref=obj.ref),
    )
    assert isinstance(reread, ResourceObject)
    assert reread.ref == obj.ref
    assert reread.version == obj.version
    assert "(department=Engineering)" in connections[1].calls[0][1]
    ambiguity_limit = 2
    assert connections[1].calls[0][2]["size_limit"] == ambiguity_limit
    assert all(conn.closed for conn in connections)
    user_spec = next(item for item in RESOURCE_SPEC.types if item.name == "user")
    assert {operation.name for operation in user_spec.operations} == {
        "create",
        "update_profile",
        "update_profile_observed",
        "rename",
        "disable",
        "enable",
        "unlock",
        "reset_password",
        "move",
        "delete",
        "rename_observed",
        "move_observed",
        "disable_observed",
        "enable_observed",
        "unlock_observed",
        "reset_password_observed",
        "delete_observed",
    }
    assert {attribute.name for attribute in user_spec.attributes if attribute.mutable} == {
        "login_names",
        "password",
        "name",
        "enabled",
        "locked",
        "description",
        "telephone_numbers",
        "given_names",
        "surnames",
        "display_names",
        "mail_addresses",
    }
    assert {
        attribute.name for attribute in user_spec.attributes if attribute.visibility == "secret"
    } == {"password"}
    assert "password" in obj.redacted_fields
    assert "password" not in obj.attributes


@pytest.mark.asyncio
@pytest.mark.parametrize("value", [True, 1.5, "1.0", ["1", "2"], " 1"])
async def test_user_invalid_numeric_rejected(
    monkeypatch: pytest.MonkeyPatch, value: object
) -> None:
    identifier = uuid4()
    row = {
        "type": "searchResEntry",
        "dn": "uid=a,dc=example,dc=org",
        "attributes": {"objectClass": ["inetOrgPerson"], "uidNumber": value},
        "raw_attributes": {"entryUUID": [str(identifier).encode()]},
    }
    conn = ScriptedConnection([([row], b"")])
    monkeypatch.setattr(reads, "_connect", lambda _config, _password: conn)
    monkeypatch.setattr(reads, "_endpoint", lambda _connection: "endpoint")
    read_pin = _read_pin()
    action_context = ActionContext(secret_resolver=_secret)
    config_dump = _config("openldap").model_dump()
    resource_list_request = ResourceListRequest(source_id=uuid4(), resource_type="user")
    with pytest.raises(ResourceError) as failure:
        await dispatch_resource_read(
            pin=read_pin,
            ctx=action_context,
            config=config_dump,
            request=resource_list_request,
        )
    assert failure.value.code == "invalid_provider_response"
    assert conn.closed


@pytest.mark.asyncio
async def test_user_rejects_computer_and_malformed_filter(monkeypatch: pytest.MonkeyPatch) -> None:
    identifier = uuid4()
    monkeypatch.setattr(reads, "_ad_context", lambda _connection: AD_DSA)
    row = {
        "type": "searchResEntry",
        "dn": "cn=pc,dc=example,dc=org",
        "attributes": {"objectClass": ["user", "computer"]},
        "raw_attributes": {"objectGUID": [identifier.bytes_le]},
    }
    conn = ScriptedConnection([([row], b"")])
    monkeypatch.setattr(reads, "_connect", lambda _config, _password: conn)
    monkeypatch.setattr(reads, "_endpoint", lambda _connection: "endpoint")
    ctx = ActionContext(secret_resolver=_secret)
    request = ResourceListRequest(source_id=uuid4(), resource_type="user")
    read_pin = _read_pin()
    config_dump = _config("active_directory").model_dump()
    with pytest.raises(ResourceError) as failure:
        await dispatch_resource_read(
            pin=read_pin,
            ctx=ctx,
            config=config_dump,
            request=request,
        )
    assert failure.value.code == "invalid_provider_response"
    config = _config("openldap").model_copy(update={"user_filter": "(cn=a)(uid=b)"})
    read_pin = _read_pin()
    config_dump = config.model_dump()
    with pytest.raises(ResourceError) as failure:
        await dispatch_resource_read(
            pin=read_pin,
            ctx=ctx,
            config=config_dump,
            request=request,
        )
    assert failure.value.code == "invalid_request"


@pytest.mark.asyncio
@pytest.mark.parametrize("ambiguous", [False, True])
async def test_user_get_rejects_wrong_or_ambiguous_identity(
    monkeypatch: pytest.MonkeyPatch, ambiguous: bool
) -> None:
    identifier, other = uuid4(), uuid4()
    row = {
        "type": "searchResEntry",
        "dn": "uid=other,dc=example,dc=org",
        "attributes": {"objectClass": ["inetOrgPerson"]},
        "raw_attributes": {"entryUUID": [str(other).encode()]},
    }
    conn = ScriptedConnection([([row, row] if ambiguous else [row], b"")])
    monkeypatch.setattr(reads, "_connect", lambda _config, _password: conn)
    read_pin = _read_pin()
    action_context = ActionContext(secret_resolver=_secret)
    config_dump = _config("openldap").model_dump()
    resource_get_request = ResourceGetRequest(
        ref=ResourceRef(
            source_id=uuid4(),
            resource_type="user",
            external_id=str(identifier),
        )
    )
    with pytest.raises(ResourceError) as error:
        await dispatch_resource_read(
            pin=read_pin,
            ctx=action_context,
            config=config_dump,
            request=resource_get_request,
        )
    assert error.value.code == ("conflict" if ambiguous else "invalid_provider_response")
    assert conn.closed


@pytest.mark.asyncio
async def test_user_cursor_rescans_and_binds_user_filter(monkeypatch: pytest.MonkeyPatch) -> None:
    rows = [
        {
            "type": "searchResEntry",
            "dn": f"uid={number},dc=example,dc=org",
            "attributes": {"objectClass": ["inetOrgPerson"], "uid": [str(number)]},
            "raw_attributes": {"entryUUID": [str(UUID(int=number)).encode()], "entryCSN": [b"rev"]},
        }
        for number in (1, 2)
    ]
    connections: list[ScriptedConnection] = []

    def connect(_config: LdapConfig, _password: str) -> ScriptedConnection:
        conn = ScriptedConnection([([rows[0]], b"next"), ([rows[1]], b"")])
        connections.append(conn)
        return conn

    monkeypatch.setattr(reads, "_connect", connect)
    monkeypatch.setattr(reads, "_endpoint", lambda _connection: "endpoint")
    ctx, source = ActionContext(secret_resolver=_secret), uuid4()
    config = _config("openldap").model_copy(update={"user_filter": "(ou=team)"})
    request = ResourceListRequest(source_id=source, resource_type="user", limit=1)
    first = await dispatch_resource_read(
        pin=_read_pin(), ctx=ctx, config=config.model_dump(), request=request
    )
    assert isinstance(first, ResourcePage)
    assert first.next_cursor is not None
    second_request = request.model_copy(update={"cursor": first.next_cursor})
    second = await dispatch_resource_read(
        pin=_read_pin(),
        ctx=ctx,
        config=config.model_dump(),
        request=second_request,
    )
    assert isinstance(second, ResourcePage)
    assert first.items[0].ref != second.items[0].ref
    assert second.next_cursor is None
    assert all(len(conn.calls) == len(rows) for conn in connections)
    changed = config.model_copy(update={"user_filter": "(ou=other)"})
    read_pin = _read_pin()
    changed_dump = changed.model_dump()
    with pytest.raises(ResourceError) as error:
        await dispatch_resource_read(
            pin=read_pin,
            ctx=ctx,
            config=changed_dump,
            request=second_request,
        )
    assert error.value.code == "invalid_cursor"


def test_ad_partition_referrals_are_ignored_but_other_referrals_fail() -> None:
    entry = {"type": "searchResEntry", "dn": "dc=example,dc=net", "attributes": {}}

    class Conn:
        def __init__(self, response: list[object]) -> None:
            self.result = {"result": 0, "referrals": None}
            self.response = response

    partition_refs = [
        {
            "type": "searchResRef",
            "uri": ["ldaps://DomainDnsZones.EXAMPLE.NET/DC=DomainDnsZones,DC=EXAMPLE,DC=NET"],
        },
        {
            "type": "searchResRef",
            "uri": ["ldaps://ForestDnsZones.EXAMPLE.NET/DC=ForestDnsZones,DC=EXAMPLE,DC=NET"],
        },
        {"type": "searchResRef", "uri": ["ldaps://EXAMPLE.NET/CN=Configuration,DC=EXAMPLE,DC=NET"]},
    ]
    assert reads._search_response(cast(ldap3.Connection, Conn([entry, *partition_refs]))) == [entry]

    connection = cast(
        ldap3.Connection,
        Conn([entry, {"type": "searchResRef", "uri": ["ldaps://other/DC=Other,DC=NET"]}]),
    )
    with pytest.raises(ResourceError):
        reads._search_response(connection)


def test_ad_lockout_time_datetime_is_projected_as_locked() -> None:
    result: dict[str, Any] = {"user_account_control": 66048}
    missing: list[str] = []
    reads._user_state_attributes(
        {
            "lockoutTime": [datetime(2026, 10, 30, 10, 24, 42, tzinfo=UTC)],
        },
        _config("active_directory"),
        result,
        missing,
        None,
    )
    assert result["enabled"] is True
    assert result["locked"] is True
    assert missing == []

    zero: dict[str, Any] = {"user_account_control": 512}
    reads._user_state_attributes(
        {
            "lockoutTime": [datetime(1601, 1, 1, tzinfo=UTC)],
        },
        _config("active_directory"),
        zero,
        [],
        None,
    )
    assert zero["enabled"] is True
    assert zero["locked"] is False

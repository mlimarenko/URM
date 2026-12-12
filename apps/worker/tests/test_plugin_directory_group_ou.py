"""Native group/OU reads fail closed on incomplete LDAP results."""

from collections.abc import Callable
from typing import TYPE_CHECKING, Any, Literal, cast
from unittest.mock import MagicMock
from uuid import UUID

import ldap3
import pytest
import urm_directory_ldap.directory_delete as deletion
import urm_directory_ldap.group_ou as native
from ldap3.core.exceptions import (
    LDAPNoSuchObjectResult,
    LDAPOperationResult,
    LDAPResponseTimeoutError,
)
from ldap3.operation.search import search_operation
from ldap3.protocol.formatters.standard import format_attribute_values
from ldap3.utils.ciDict import CaseInsensitiveDict
from pydantic import ValidationError
from urm_directory_ldap.directory_delete import delete_entry
from urm_directory_ldap.group_ou import (
    CreateOuInput,
    DirectoryError,
    ExpectedEntry,
    GetInput,
    ListInput,
    MoveInput,
    RenameInput,
    UpdateInput,
    WriteConnection,
    _raw_values,
    _root,
    create_ou,
    get_entry,
    list_entries,
    move_entry,
    rename_entry,
    update_entry,
)
from urm_directory_ldap.plugin import LdapConfig

from urm_worker.plugins import SecretRef
from urm_worker.plugins.loader import find_action, load_manifest
from urm_worker.plugins.resources import ResourceObject, ResourceRef

if TYPE_CHECKING:

    def _connection_compatible(connection: ldap3.Connection) -> WriteConnection:
        return connection


AD_DSA = (str(UUID(int=101)), str(UUID(int=102)))


def test_empty_ou_reference_adapter_validates_identity_version_and_wire_bytes(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    config = source().model_copy(update={"allow_writes": True})
    target = ResourceRef(source_id=UUID(int=1), resource_type="ou", external_id=str(UUID(int=2)))
    observed = ResourceObject.model_validate(
        {
            "ref": target,
            "attributes": {"id": target.external_id, "dn": "ou=Example,dc=example,dc=com"},
            "version": "20261105000000.000000Z#000001#000#000000",
            "freshness": {"origin": "live", "observed_at": "2026-11-05T00:00:00Z"},
        }
    )
    seen: list[ExpectedEntry] = []
    monkeypatch.setattr(
        deletion,
        "delete_entry",
        lambda _source, _connection, expected, _kind: seen.append(expected),
    )
    connection = cast(WriteConnection, MagicMock())
    version = observed.version
    assert version is not None
    deletion.delete_entry_by_reference(config, connection, target, version, observed)
    assert seen == [
        ExpectedEntry(
            dn="ou=Example,dc=example,dc=com",
            identity=target.external_id.encode("ascii").hex(),
            revision=version,
        )
    ]
    for changed_target, changed_version, changed_observed in [
        (target.model_copy(update={"external_id": str(UUID(int=3))}), version, observed),
        (target.model_copy(update={"external_id": str(UUID(int=0))}), version, observed),
        (target.model_copy(update={"source_id": UUID(int=0)}), version, observed),
        (target.model_copy(update={"resource_type": "group"}), version, observed),
        (target, "stale", observed),
        (target, version, observed.model_copy(update={"attributes": {"id": target.external_id}})),
        (
            target,
            version,
            observed.model_copy(
                update={"freshness": observed.freshness.model_copy(update={"origin": "snapshot"})}
            ),
        ),
    ]:
        with pytest.raises(DirectoryError):
            deletion.delete_entry_by_reference(
                config, connection, changed_target, changed_version, changed_observed
            )
    config_value = config.model_copy(update={"dialect": "active_directory"})
    with pytest.raises(DirectoryError, match="unsupported"):
        deletion.delete_entry_by_reference(
            config_value,
            connection,
            target,
            version,
            observed,
        )
    source_value = source()
    with pytest.raises(DirectoryError, match="writes_forbidden"):
        deletion.delete_entry_by_reference(source_value, connection, target, version, observed)
    assert len(seen) == 1


def ad_version(usn: str) -> str:
    return f"ad1:{AD_DSA[0]}:{AD_DSA[1]}:{usn}"


@pytest.fixture
def ad_context(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(native, "_dsa_context", lambda _connection: AD_DSA)


def source() -> LdapConfig:
    return LdapConfig(
        dialect="openldap",
        mode="ldaps",
        hosts=["unused"],
        base_dn="dc=example,dc=com",
        bind_dn="cn=service,dc=example,dc=com",
        bind_password_ref=SecretRef("unused"),
    )


def entry(dn: str = "ou=People,dc=example,dc=com") -> dict[str, Any]:
    return {
        "type": "searchResEntry",
        "dn": dn,
        "attributes": {
            "objectClass": ["top", "organizationalUnit"],
            "entryCSN": ["revision"],
            "description": ["people"],
        },
        "raw_attributes": {"entryUUID": [b"uuid"], "entryCSN": [b"revision"]},
    }


def connection(response: object, result: object = None) -> MagicMock:
    conn = MagicMock()
    conn.response = response
    conn.result = {"result": 0} if result is None else result
    return conn


def test_get_reads_identity_and_revision_with_base_scope() -> None:
    conn = connection([entry()])
    result = get_entry(source(), conn, GetInput(dn="ou=People,dc=example,dc=com"))
    assert (result.kind, result.identity, result.revision) == ("ou", b"uuid".hex(), "revision")
    assert conn.search.call_args.kwargs["search_scope"] == "BASE"


def test_native_ldap_attribute_mappings_and_invalid_values() -> None:
    record = entry()
    record["attributes"] = CaseInsensitiveDict(record["attributes"])
    record["raw_attributes"] = CaseInsensitiveDict(record["raw_attributes"])
    assert (
        get_entry(source(), connection([record]), GetInput(dn=record["dn"])).revision == "revision"
    )
    assert _raw_values(record, "entryUUID") == [b"uuid"]
    record["raw_attributes"]["entryUUID"] = [b"uuid", b"other"]
    source_value = source()
    connection_value = connection([record])
    get_input = GetInput(dn=record["dn"])
    with pytest.raises(DirectoryError, match="missing_identity_revision"):
        get_entry(source_value, connection_value, get_input)


@pytest.mark.parametrize("dialect", ["openldap", "active_directory"])
@pytest.mark.usefixtures("ad_context")
def test_native_filter_uses_dialect_schema(dialect: str) -> None:
    config = source().model_copy(update={"dialect": dialect})
    conn = connection([])
    list_entries(config, conn, ListInput(base_dn=config.base_dn))
    ldap_filter = conn.search.call_args.args[1]
    offline = ldap3.OFFLINE_SLAPD_2_4 if dialect == "openldap" else ldap3.OFFLINE_AD_2012_R2
    schema = ldap3.Server("offline", get_info=cast(Literal["ALL"], offline)).schema
    from ldap3.operation.search import parse_filter  # noqa: PLC0415 - native schema validator

    parser = cast(Callable[..., object], parse_filter)
    parser(ldap_filter, schema, False, False, None, True)
    from urm_directory_ldap.resource_read import _filter  # noqa: PLC0415 - shared filter consumer

    parser(_filter(config, "group"), schema, False, False, None, True)
    assert ("(objectClass=group)" in ldap_filter) == (dialect == "active_directory")


def test_openldap_root_requests_only_supported_controls() -> None:
    record = root()
    record["raw_attributes"] = CaseInsensitiveDict(record["raw_attributes"])
    conn = connection([record])
    _root(conn)
    assert conn.search.call_args.kwargs["attributes"] == ["supportedControl"]


@pytest.mark.parametrize("dn", ["ou=x,dc=notexample,dc=com", "ou=x,dc=example,dc=com,dc=evil"])
def test_scope_is_parsed_not_suffix(dn: str) -> None:
    conn = connection([])
    source_value = source()
    list_input = ListInput(base_dn=dn)
    with pytest.raises(DirectoryError, match="out_of_scope"):
        list_entries(source_value, conn, list_input)
    conn.search.assert_not_called()


def test_multivalued_rdn_cannot_bypass_scope_and_escaped_plus_is_valid() -> None:
    config = source().model_copy(update={"base_dn": "ou=Managed,dc=example,dc=com"})
    conn = connection([])
    list_input = ListInput(base_dn="cn=Outside+ou=Managed,dc=example,dc=com")
    with pytest.raises(DirectoryError, match="invalid_dn"):
        list_entries(
            config,
            conn,
            list_input,
        )
    conn.search.assert_not_called()
    dn = r"ou=A\+B\,C,ou=Managed,dc=example,dc=com"
    record = entry(dn)
    assert get_entry(config, connection([record]), GetInput(dn=dn)).dn == dn


def test_scope_preserves_escaped_trailing_spaces() -> None:
    base = r"ou=Managed\ ,dc=example,dc=com"
    dn = rf"ou=Name\ ,{base}"
    config = source().model_copy(update={"base_dn": base})
    assert get_entry(config, connection([entry(dn)]), GetInput(dn=dn)).dn == dn
    other = source().model_copy(update={"base_dn": "ou=Managed,dc=example,dc=com"})
    conn = connection([])
    get_input = GetInput(dn=dn)
    with pytest.raises(DirectoryError, match="out_of_scope"):
        get_entry(other, conn, get_input)
    conn.search.assert_not_called()


@pytest.mark.parametrize("response", [[{"type": "searchResRef"}], None, [entry(), entry()]])
def test_incomplete_or_oversized_results_fail(response: object) -> None:
    conn = connection(response)
    source_value = source()
    list_input = ListInput(base_dn="dc=example,dc=com", limit=1)
    with pytest.raises(DirectoryError):
        list_entries(source_value, conn, list_input)


def test_failed_search_and_missing_revision_fail_closed() -> None:
    source_value = source()
    connection_value = connection([], {"result": 4})
    get_input = GetInput(dn="dc=example,dc=com")
    with pytest.raises(DirectoryError, match="search_failed"):
        get_entry(source_value, connection_value, get_input)
    bad = entry()
    del bad["raw_attributes"]["entryCSN"]
    source_value = source()
    connection_value = connection([bad])
    get_input = GetInput(dn=bad["dn"])
    with pytest.raises(DirectoryError, match="missing_identity_revision"):
        get_entry(source_value, connection_value, get_input)


def test_extra_membership_input_rejected() -> None:
    with pytest.raises(ValidationError):
        GetInput.model_validate({"dn": "dc=example,dc=com", "member": ["cn=x"]})


@pytest.mark.usefixtures("ad_context")
def test_ad_identity_uses_wire_guid_bytes() -> None:
    config = source().model_copy(update={"dialect": "active_directory"})
    record = entry("cn=Team,dc=example,dc=com")
    record["attributes"] = {"objectClass": ["group"], "uSNChanged": ["42"]}
    record["raw_attributes"] = {"objectGUID": [b"\x00\xffguid"], "uSNChanged": [b"42"]}
    observed = get_entry(config, connection([record]), GetInput(dn=record["dn"]))
    assert (observed.kind, observed.identity, observed.revision) == (
        "group",
        "00ff67756964",
        ad_version("42"),
    )


@pytest.mark.usefixtures("ad_context")
def test_ad_revision_uses_wire_when_ldap3_schema_formats_it_as_int() -> None:
    formatter = cast(Callable[..., object], format_attribute_values)
    # types-ldap3 omits the supported offline schema constants from get_info.
    offline_info = cast(Literal["ALL"], ldap3.OFFLINE_AD_2012_R2)
    schema = ldap3.Server("offline", get_info=offline_info).schema
    revision = formatter(schema, "uSNChanged", [b"42"], None)
    assert revision == int(b"42")
    record = ad_group("42")
    record["attributes"]["uSNChanged"] = revision
    config = source().model_copy(update={"dialect": "active_directory"})
    assert get_entry(
        config, connection([record]), GetInput(dn=record["dn"])
    ).revision == ad_version("42")


def test_native_helpers_are_not_available_through_installed_action_registry() -> None:
    manifest = load_manifest()
    native_handlers: tuple[object, ...] = (
        get_entry,
        list_entries,
        create_ou,
        update_entry,
        rename_entry,
        move_entry,
    )
    assert all(spec.handler not in native_handlers for spec in manifest.actions)
    # The dispatcher resolves the name before it could consume caller-controlled JSON.
    # ``create_group``/``create_ou`` now have managed actions of their own; move
    # has none because the shared runtime cannot authorize a destination yet.
    fake_context = {"source": {"base_dn": "dc=example,dc=com", "allow_writes": True}}
    for name in ("directory.move_ou", "directory.move_group"):
        with pytest.raises(LookupError):
            _validate_registered_action(name, fake_context)


def _validate_registered_action(name: str, context: dict[str, Any]) -> None:
    """The lookup itself refuses a native helper, before any input is consumed."""
    find_action(name).inputs.model_validate(context)


def writable() -> LdapConfig:
    return source().model_copy(update={"allow_writes": True})


def root(*, supported: bool = True, ad: bool = False) -> dict[str, Any]:
    raw = {"supportedControl": [b"1.3.6.1.1.12" if supported else b"1.2.3"]}
    if ad:
        raw["dsServiceName"] = [b"cn=ntds,dc=example,dc=com"]
    return {"type": "searchResEntry", "dn": "", "raw_attributes": raw}


def parent(dn: str = "dc=example,dc=com") -> dict[str, Any]:
    return {"type": "searchResEntry", "dn": dn, "raw_attributes": {"objectClass": [b"top"]}}


def bind_entry() -> dict[str, Any]:
    return {
        "type": "searchResEntry",
        "dn": "cn=service,dc=example,dc=com",
        "raw_attributes": {"entryUUID": [b"service-uuid"]},
    }


def script(records: list[dict[str, Any]]) -> MagicMock:
    conn = connection([])
    conn.strategy_type = "SYNC"
    conn.bound = True
    queue = iter(records)

    def search(*args: object, **kwargs: object) -> bool:
        del args, kwargs
        conn.response = [next(queue)]
        conn.result = {"result": 0}
        return True

    conn.search.side_effect = search
    conn.modify.return_value = True
    conn.modify_dn.return_value = True
    conn.add.return_value = True
    return conn


DELETE_IDENTITY = UUID("550e8400-e29b-41d4-a716-446655440000")
#: OpenLDAP ``entryUUID`` on the wire is the ASCII canonical UUID; the hex of
#: these 36 bytes is the identity the delete preflight compares and asserts.
DELETE_WIRE = str(DELETE_IDENTITY).encode("ascii")


def delete_record(dn: str = "ou=People,dc=example,dc=com") -> dict[str, Any]:
    # Deletion proves absence by the canonical immutable UUID, so the record
    # must carry the real wire entryUUID instead of the short read fixture.
    record = entry(dn)
    record["raw_attributes"]["entryUUID"] = [DELETE_WIRE]
    return record


def token(identity: str = b"uuid".hex()) -> dict[str, str]:
    return {"dn": "ou=People,dc=example,dc=com", "identity": identity, "revision": "revision"}


def changed(dn: str = "ou=People,dc=example,dc=com") -> dict[str, Any]:
    result = entry(dn)
    result["attributes"]["entryCSN"] = ["revision-2"]
    result["raw_attributes"]["entryCSN"] = [b"revision-2"]
    result["attributes"]["description"] = ["updated"]
    return result


_DELETE_PREFLIGHT_SEARCHES = 4
_DELETE_READBACK_SEARCH = 5


def delete_connection() -> MagicMock:
    item = delete_record()
    item["attributes"] = CaseInsensitiveDict(item["attributes"])
    item["raw_attributes"] = CaseInsensitiveDict(item["raw_attributes"])
    empty = {
        "type": "searchResEntry",
        "dn": item["dn"],
        "raw_attributes": CaseInsensitiveDict(
            {
                "entryUUID": [DELETE_WIRE],
                "entryCSN": [b"revision"],
                "hasSubordinates": [b"FALSE"],
            }
        ),
    }
    conn = script([root(), item, bind_entry(), empty])
    conn.delete.return_value = True
    return conn


def test_delete_empty_ou_success_uses_critical_assertion_and_explicit_absence() -> None:
    conn = delete_connection()
    search = conn.search.side_effect

    def readback(*args: object, **kwargs: object) -> object:
        if conn.search.call_count == _DELETE_READBACK_SEARCH:
            conn.result = {"result": 0, "referrals": None}
            conn.response = []
            return False
        return search(*args, **kwargs)

    conn.search.side_effect = readback
    request = ExpectedEntry(**token(DELETE_WIRE.hex()))
    delete_entry(writable(), conn, request, "ou")
    conn.delete.assert_called_once()
    assert conn.delete.call_args.args == (request.dn,)
    controls = conn.delete.call_args.kwargs["controls"]
    assert len(controls) == 1
    assert str(controls[0]["controlType"]) == "1.3.6.1.1.12"
    assert bool(controls[0]["criticality"])
    encoded = bytes(controls[0]["controlValue"])
    assert all(
        part in encoded for part in (b"entryUUID", b"entryCSN", b"objectClass", b"hasSubordinates")
    )


@pytest.mark.parametrize(
    "reason",
    ["identity", "revision", "root", "bind", "outside", "group", "user", "nonempty", "control"],
)
def test_delete_empty_ou_refuses_preflight(reason: str) -> None:
    config = writable()
    request = token(DELETE_WIRE.hex())
    item = delete_record()
    empty = delete_record()
    empty["raw_attributes"]["hasSubordinates"] = [b"TRUE" if reason == "nonempty" else b"FALSE"]
    if reason == "identity":
        request["identity"] = str(UUID(int=1)).encode("ascii").hex()
    elif reason == "revision":
        request["revision"] = "stale"
    elif reason == "root":
        request["dn"] = config.base_dn
    elif reason == "bind":
        config = config.model_copy(update={"bind_dn": "cn=service,ou=People,dc=example,dc=com"})
    elif reason == "outside":
        request["dn"] = "ou=x,dc=outside,dc=com"
    elif reason in {"group", "user"}:
        item["attributes"]["objectClass"] = [
            "groupOfNames" if reason == "group" else "inetOrgPerson"
        ]
    conn = script([root(supported=reason != "control"), item, bind_entry(), empty])
    expected_entry = ExpectedEntry(**request)
    with pytest.raises(DirectoryError):
        delete_entry(config, conn, expected_entry, "ou")
    conn.delete.assert_not_called()


@pytest.mark.parametrize(
    ("code", "reason"),
    [
        (12, "assertion_unsupported"),
        (50, "permission_denied"),
        (66, "dependency"),
        (122, "stale_entry"),
    ],
)
@pytest.mark.parametrize("raises", [False, True])
def test_delete_empty_ou_refuses_explicit_ldap_failure(
    code: int, reason: str, raises: bool
) -> None:
    conn = delete_connection()

    def delete(*_args: object, **_kwargs: object) -> bool:
        if raises:
            raise LDAPOperationResult(result=code)
        conn.result = {"result": code}
        return False

    conn.delete.side_effect = delete
    source_config = writable()
    expected_entry = ExpectedEntry(**token(DELETE_WIRE.hex()))
    with pytest.raises(DirectoryError, match=reason):
        delete_entry(source_config, conn, expected_entry, "ou")
    conn.delete.assert_called_once()
    assert conn.search.call_count == _DELETE_PREFLIGHT_SEARCHES


def test_delete_empty_ou_lost_ack_is_uncertain_and_not_retried() -> None:
    conn = delete_connection()
    conn.delete.side_effect = LDAPResponseTimeoutError("lost")
    source_config = writable()
    expected_entry = ExpectedEntry(**token(DELETE_WIRE.hex()))
    with pytest.raises(DirectoryError, match="write_failed_or_uncertain"):
        delete_entry(source_config, conn, expected_entry, "ou")
    conn.delete.assert_called_once()
    assert conn.search.call_count == _DELETE_PREFLIGHT_SEARCHES


@pytest.mark.parametrize("outcome", ["timeout", "referral", "reoccupied", "malformed"])
def test_delete_empty_ou_readback_uncertainty(outcome: str) -> None:
    conn = delete_connection()
    search = conn.search.side_effect

    def readback(*args: object, **kwargs: object) -> object:
        if conn.search.call_count != _DELETE_READBACK_SEARCH:
            return search(*args, **kwargs)
        if outcome == "timeout":
            raise LDAPResponseTimeoutError("timeout")
        conn.result = {
            "result": 32 if outcome in {"referral", "malformed"} else 0,
            "referrals": ["ldap://other"] if outcome == "referral" else None,
        }
        conn.response = (
            [entry()] if outcome == "reoccupied" else None if outcome == "malformed" else []
        )
        return False

    conn.search.side_effect = readback
    source_config = writable()
    expected_entry = ExpectedEntry(**token(DELETE_WIRE.hex()))
    with pytest.raises(DirectoryError, match="readback_uncertain"):
        delete_entry(source_config, conn, expected_entry, "ou")
    conn.delete.assert_called_once()


def test_delete_empty_ou_rejects_nosuchobject_on_absent_readback() -> None:
    conn = delete_connection()
    search = conn.search.side_effect

    def readback(*args: object, **kwargs: object) -> object:
        if conn.search.call_count == _DELETE_READBACK_SEARCH:
            raise LDAPNoSuchObjectResult(result=32)
        return search(*args, **kwargs)

    conn.search.side_effect = readback
    source_config = writable()
    expected_entry = ExpectedEntry(**token(DELETE_WIRE.hex()))
    with pytest.raises(DirectoryError, match="readback_uncertain"):
        delete_entry(source_config, conn, expected_entry, "ou")


def test_update_uses_critical_assertion_and_checks_readback() -> None:
    conn = script([root(), entry(), changed()])
    output = update_entry(writable(), conn, UpdateInput(**token(), description=["updated"]))
    assert output.revision == "revision-2"
    control = conn.modify.call_args.kwargs["controls"][0]
    assert str(control["controlType"]) == "1.3.6.1.1.12"
    assert bool(control["criticality"])
    assert b"entryUUID" in bytes(control["controlValue"])
    assert b"entryCSN" in bytes(control["controlValue"])
    assert b"objectClass" in bytes(control["controlValue"])
    assert set(conn.modify.call_args.args[1]) == {"description"}
    attributes = conn.search.call_args_list[1].kwargs["attributes"]
    assert set(attributes) == {"objectClass", "description", "entryUUID", "entryCSN"}


@pytest.mark.parametrize("reason", ["control", "stale", "mixed", "missing"])
def test_update_refuses_untrusted_state_before_writing(reason: str) -> None:
    item = entry()
    if reason == "mixed":
        item["attributes"]["objectClass"] = ["groupOfNames", "posixGroup"]
    if reason == "missing":
        del item["raw_attributes"]["entryUUID"]
    expected = token()
    if reason == "stale":
        expected["revision"] = "stale"
    conn = script([root(supported=reason != "control"), item])
    source_config = writable()
    update_input = UpdateInput(**expected, description=[])
    with pytest.raises(DirectoryError):
        update_entry(source_config, conn, update_input)
    conn.modify.assert_not_called()


def test_uncertain_ack_and_readback_never_return_success() -> None:
    conn = script([root(), entry()])
    conn.modify.return_value = False
    source_config = writable()
    update_input = UpdateInput(**token(), description=[])
    with pytest.raises(DirectoryError, match="write_failed_or_uncertain"):
        update_entry(source_config, conn, update_input)
    conn = script([root(), entry(), entry()])
    source_config = writable()
    update_input = UpdateInput(**token(), description=[])
    with pytest.raises(DirectoryError, match="readback_uncertain"):
        update_entry(source_config, conn, update_input)


def test_ou_rename_keeps_children_and_asserts_identity_and_revision() -> None:
    """Rename changes only the RDN: LDAP moves the subtree with it."""
    item = entry()
    item["raw_attributes"]["hasSubordinates"] = [b"TRUE"]
    conn = script([parent(), root(), item, bind_entry(), changed("ou=New,dc=example,dc=com")])
    renamed = rename_entry(writable(), conn, RenameInput(**token(), name="New"))
    assert renamed.dn == "ou=New,dc=example,dc=com"
    control = conn.modify_dn.call_args.kwargs["controls"][0]
    encoded = bytes(control["controlValue"])
    assert b"hasSubordinates" not in encoded
    assert all(part in encoded for part in (b"entryUUID", b"entryCSN", b"objectClass"))


def test_ou_move_still_requires_an_empty_subtree() -> None:
    item = entry()
    item["raw_attributes"]["hasSubordinates"] = [b"TRUE"]
    managed = entry("ou=Managed,dc=example,dc=com")
    managed["raw_attributes"]["objectClass"] = [b"top", b"organizationalUnit"]
    conn = script([managed, root(), item, bind_entry(), item])
    source_config = writable()
    move_input = MoveInput(**token(), parent_dn="ou=Managed,dc=example,dc=com")
    with pytest.raises(DirectoryError, match="nonempty_ou"):
        move_entry(
            source_config,
            conn,
            move_input,
        )
    conn.modify_dn.assert_not_called()


def test_ou_rename_stale_identity_or_revision_writes_nothing() -> None:
    item = entry()
    item["raw_attributes"]["entryCSN"] = [b"different"]
    conn = script([parent(), root(), item])
    source_config = writable()
    rename_input = RenameInput(**token(), name="New")
    with pytest.raises(DirectoryError, match="stale_entry"):
        rename_entry(source_config, conn, rename_input)
    conn.modify_dn.assert_not_called()


def test_move_refuses_bind_subtree_and_bad_destination() -> None:
    config = writable().model_copy(update={"bind_dn": "cn=service,ou=People,dc=example,dc=com"})
    conn = script([parent()])
    move_input = MoveInput(**token(), parent_dn="dc=example,dc=com")
    with pytest.raises(DirectoryError, match="protected_dn"):
        move_entry(config, conn, move_input)
    conn.modify_dn.assert_not_called()
    conn = script([parent("cn=NotOU,dc=example,dc=com")])
    source_config = writable()
    move_input = MoveInput(**token(), parent_dn="cn=NotOU,dc=example,dc=com")
    with pytest.raises(DirectoryError, match="invalid_parent"):
        move_entry(source_config, conn, move_input)
    conn.modify_dn.assert_not_called()


def test_group_move_changes_only_dn_and_preserves_member_references() -> None:
    before = entry("cn=Team,dc=example,dc=com")
    before["attributes"]["objectClass"] = ["top", "groupOfNames"]
    after = changed("cn=Team,ou=Target,dc=example,dc=com")
    after["attributes"]["objectClass"] = ["top", "groupOfNames"]
    target = parent("ou=Target,dc=example,dc=com")
    target["raw_attributes"]["objectClass"] = [b"organizationalUnit"]
    conn = script([target, root(), before, bind_entry(), after])
    request = MoveInput(
        dn=before["dn"], identity=b"uuid".hex(), revision="revision", parent_dn=target["dn"]
    )
    assert move_entry(writable(), conn, request).dn == after["dn"]
    assert all(
        "hasSubordinates" not in call.kwargs["attributes"] for call in conn.search.call_args_list
    )
    conn.modify.assert_not_called()
    conn.modify_dn.assert_called_once()


def test_relocation_proceeds_when_bind_dn_has_no_entry() -> None:
    """A rootDN has no entry, so it cannot be the existing relocation target."""
    config = writable().model_copy(update={"bind_dn": "cn=admin,dc=example,dc=com"})
    target_parent = entry("ou=Target,dc=example,dc=com")
    target_parent["raw_attributes"]["objectClass"] = [b"organizationalUnit"]
    child = entry("ou=Child,dc=example,dc=com")
    child["raw_attributes"]["hasSubordinates"] = [b"FALSE"]
    after = changed("ou=Child,ou=Target,dc=example,dc=com")
    after["raw_attributes"]["hasSubordinates"] = [b"FALSE"]
    records = {
        "ou=Target,dc=example,dc=com": target_parent,
        "": root(),
        "ou=Child,dc=example,dc=com": child,
        "ou=Child,ou=Target,dc=example,dc=com": after,
    }
    conn = connection([])
    conn.strategy_type = "SYNC"
    conn.bound = True

    def search(dn: str, *args: object, **kwargs: object) -> bool:
        del args, kwargs
        if dn == "cn=admin,dc=example,dc=com":
            raise LDAPNoSuchObjectResult(
                result=32,
                description="noSuchObject",
                dn=dn,
                message="",
                response_type="searchResDone",
            )
        conn.response = [records[dn]]
        conn.result = {"result": 0}
        return True

    conn.search.side_effect = search
    conn.modify_dn.return_value = True
    moved = move_entry(
        config,
        conn,
        MoveInput(
            dn="ou=Child,dc=example,dc=com",
            identity=b"uuid".hex(),
            revision="revision",
            parent_dn="ou=Target,dc=example,dc=com",
        ),
    )
    assert moved.dn == "ou=Child,ou=Target,dc=example,dc=com"
    conn.modify_dn.assert_called_once()


def test_relocation_refuses_bind_identity_even_with_different_dn_escaping() -> None:
    target_dn = "cn=Team,dc=example,dc=com"
    bind_dn = r"cn=\54eam,dc=example,dc=com"
    config = writable().model_copy(update={"bind_dn": bind_dn})
    group = entry(target_dn)
    group["attributes"]["objectClass"] = ["groupOfNames"]
    bind = {"type": "searchResEntry", "dn": bind_dn, "raw_attributes": {"entryUUID": [b"uuid"]}}
    conn = script([parent(), root(), group, bind])
    rename_input = RenameInput(
        dn=target_dn, identity=b"uuid".hex(), revision="revision", name="Elsewhere"
    )
    with pytest.raises(DirectoryError, match="protected_dn"):
        rename_entry(
            config,
            conn,
            rename_input,
        )
    conn.modify_dn.assert_not_called()


def add_root() -> dict[str, Any]:
    return {
        "type": "searchResEntry",
        "dn": "",
        "raw_attributes": {"supportedControl": [b"1.3.6.1.1.13.2"]},
    }


def post_read_add(
    conn: MagicMock, attributes: dict[str, list[object]], *, code: int = 0
) -> MagicMock:
    """Install a real Add receipt: the control belongs to this operation."""
    conn.calls = []
    conn.add_calls = []

    def add(
        _dn: str,
        _classes: object = None,
        _attributes: object = None,
        *,
        controls: list[object],
    ) -> bool:
        conn.calls.append(controls[0])
        conn.add_calls.append((_dn, _classes, _attributes, controls))
        conn.result = {
            "result": code,
            "controls": {"1.3.6.1.1.13.2": {"value": {"result": attributes}}},
        }
        return code == 0

    conn.add = add
    return conn


def test_create_ou_uses_add_owned_post_read_identity() -> None:
    dn = r"ou=A\,B,dc=example,dc=com"
    created = entry(dn)
    created["attributes"]["description"] = []
    conn = script([parent(), add_root(), created])
    post_read_add(
        conn,
        {
            "objectClass": ["top", "organizationalUnit"],
            "entryUUID": [b"uuid".decode("ascii")],
            "entryCSN": ["revision"],
            "description": [],
        },
    )
    assert (
        create_ou(writable(), conn, CreateOuInput(parent_dn="dc=example,dc=com", name="A,B")).dn
        == dn
    )
    assert conn.add_calls[0][0] == dn
    # Only the parent and the RootDSE are read: identity comes from the Add control.
    assert [call.args[0] for call in conn.search.call_args_list] == ["dc=example,dc=com", ""]
    control = conn.calls[0]
    assert str(control["controlType"]) == "1.3.6.1.1.13.2"
    assert bool(control["criticality"])


def test_racing_delete_recreate_does_not_replace_the_created_identity() -> None:
    """A read at the same DN after Add would return the replacement entry."""
    dn = "ou=Team,dc=example,dc=com"
    replacement = entry(dn)
    replacement["raw_attributes"]["entryUUID"] = [b"replacement"]
    conn = script([parent(), add_root(), replacement])
    post_read_add(
        conn,
        {
            "objectClass": ["top", "organizationalUnit"],
            "entryUUID": [b"add-owned"],
            "entryCSN": ["csn-add"],
            "description": [],
        },
    )
    created = create_ou(writable(), conn, CreateOuInput(parent_dn="dc=example,dc=com", name="Team"))
    assert created.identity == b"add-owned".hex()
    assert created.revision == "csn-add"
    assert [call.args[0] for call in conn.search.call_args_list] == ["dc=example,dc=com", ""]


def test_write_input_rejects_membership_and_plaintext() -> None:
    inputs: list[tuple[type[Any], dict[str, object]]] = [
        (UpdateInput, {**token(), "description": []}),
        (RenameInput, {**token(), "name": "x"}),
        (MoveInput, {**token(), "parent_dn": "dc=example,dc=com"}),
        (CreateOuInput, {"parent_dn": "dc=example,dc=com", "name": "x"}),
    ]
    for model, values in inputs:
        with pytest.raises(ValidationError):
            model.model_validate({**values, "member": ["cn=x"]})
    config = writable().model_copy(update={"mode": "plain"})
    conn = script([])
    update_input = UpdateInput(**token(), description=[])
    with pytest.raises(DirectoryError, match="writes_forbidden"):
        update_entry(config, conn, update_input)
    conn.search.assert_not_called()


def ad_group(revision: str = "41") -> dict[str, Any]:
    return {
        "type": "searchResEntry",
        "dn": "cn=Team,dc=example,dc=com",
        "attributes": {
            "objectClass": ["top", "group"],
            "uSNChanged": [revision],
            "description": ["updated"],
        },
        "raw_attributes": {
            "objectGUID": [bytes(range(16))],
            "uSNChanged": [revision.encode("ascii")],
            "adminCount": [b"0"],
            "isCriticalSystemObject": [b"FALSE"],
            "groupType": [b"-2147483646"],
        },
    }


def ad_connection(records: list[dict[str, Any]]) -> MagicMock:
    responses = []
    for record in records:
        if record.get("dn") == "" and "dsServiceName" in record["raw_attributes"]:
            responses.append(root())
        responses.append(record)
    conn = script(responses)
    conn.server.host = "dc.example.com"
    conn.socket.getpeername.return_value = ("192.0.2.1", 636)
    return conn


@pytest.mark.parametrize("supported", [False, True])
def test_ad_capability_precedes_dsa_metadata(
    supported: bool, monkeypatch: pytest.MonkeyPatch
) -> None:
    config = writable().model_copy(update={"dialect": "active_directory"})
    conn = ad_connection([])
    schema = ldap3.Server("offline", get_info=cast(Literal["ALL"], ldap3.OFFLINE_AD_2012_R2)).schema
    validator = cast(Callable[..., object], search_operation)

    def search(base: str, ldap_filter: str, **kwargs: object) -> bool:
        validator(
            base,
            ldap_filter,
            "BASE",
            "NEVER",
            kwargs["attributes"],
            2,
            0,
            False,
            True,
            True,
            schema,
            None,
            True,
        )
        conn.response = [root(supported=supported)]
        conn.result = {"result": 0}
        return True

    conn.search.side_effect = search
    metadata = MagicMock(side_effect=DirectoryError("endpoint_unavailable"))
    monkeypatch.setattr(native, "_dsa_context", metadata)
    request = UpdateInput(
        dn="cn=Team,dc=example,dc=com",
        identity=bytes(range(16)).hex(),
        revision=ad_version("41"),
        description=[],
    )
    with pytest.raises(
        DirectoryError, match="endpoint_unavailable" if supported else "assertion_unsupported"
    ):
        update_entry(config, conn, request)
    calls = [call.kwargs["attributes"] for call in conn.search.call_args_list]
    assert calls == [["supportedControl"]]
    assert metadata.call_count == int(supported)
    conn.modify.assert_not_called()


@pytest.mark.usefixtures("ad_context")
def test_ad_update_binds_revision_to_dsa_and_asserts_binary_guid() -> None:
    config = writable().model_copy(update={"dialect": "active_directory"})
    conn = ad_connection([root(), ad_group(), ad_group("42")])
    request = UpdateInput(
        dn="cn=Team,dc=example,dc=com",
        identity=bytes(range(16)).hex(),
        revision=ad_version("41"),
        description=["updated"],
    )
    assert update_entry(config, conn, request).revision == ad_version("42")
    encoded = bytes(conn.modify.call_args.kwargs["controls"][0]["controlValue"])
    assert bytes(range(16)) in encoded
    assert b"objectGUID" in encoded
    assert b"uSNChanged" in encoded
    assert b"41" in encoded
    assert b"ad1:" not in encoded
    live = conn.search.call_args_list[1].kwargs["attributes"]
    assert set(live) == {
        "objectClass",
        "description",
        "objectGUID",
        "uSNChanged",
        "adminCount",
        "isCriticalSystemObject",
        "groupType",
    }


def test_ad_changed_dsa_after_ack_is_uncertain(monkeypatch: pytest.MonkeyPatch) -> None:
    config = writable().model_copy(update={"dialect": "active_directory"})
    conn = ad_connection([root(), ad_group()])
    metadata = MagicMock(side_effect=[AD_DSA, AD_DSA, (AD_DSA[0], str(UUID(int=103)))])
    monkeypatch.setattr(native, "_dsa_context", metadata)
    request = UpdateInput(
        dn="cn=Team,dc=example,dc=com",
        identity=bytes(range(16)).hex(),
        revision=ad_version("41"),
        description=["updated"],
    )

    with pytest.raises(DirectoryError, match="readback_uncertain"):
        update_entry(config, conn, request)
    conn.modify.assert_called_once()


@pytest.mark.usefixtures("ad_context")
def test_ad_changed_endpoint_after_ack_is_uncertain(monkeypatch: pytest.MonkeyPatch) -> None:
    config = writable().model_copy(update={"dialect": "active_directory"})
    conn = ad_connection([root(), ad_group()])
    monkeypatch.setattr(
        native, "observe_endpoint", lambda connection: connection.socket.getpeername()[0]
    )
    request = UpdateInput(
        dn="cn=Team,dc=example,dc=com",
        identity=bytes(range(16)).hex(),
        revision=ad_version("41"),
        endpoint="192.0.2.1",
        description=["updated"],
    )

    def changed_peer(*_args: object, **_kwargs: object) -> bool:
        conn.socket.getpeername.return_value = ("192.0.2.2", 636)
        return True

    conn.modify.side_effect = changed_peer
    with pytest.raises(DirectoryError, match="readback_uncertain"):
        update_entry(config, conn, request)
    conn.modify.assert_called_once()


def test_ad_dsa_and_protected_object_fail_before_write(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    config = writable().model_copy(update={"dialect": "active_directory"})
    request = UpdateInput(
        dn="cn=Team,dc=example,dc=com",
        identity=bytes(range(16)).hex(),
        revision=ad_version("41"),
        description=[],
    )
    monkeypatch.setattr(native, "_dsa_context", lambda _conn: (AD_DSA[0], str(UUID(int=103))))
    conn = ad_connection([root()])
    with pytest.raises(DirectoryError, match="endpoint_mismatch"):
        update_entry(config, conn, request)
    conn.modify.assert_not_called()
    monkeypatch.setattr(native, "_dsa_context", lambda _conn: AD_DSA)
    protected = ad_group()
    protected["raw_attributes"]["adminCount"] = [b"1"]
    # The live read follows root and DSA discovery.
    conn = ad_connection([root(), protected])
    with pytest.raises(DirectoryError, match="protected_object"):
        update_entry(config, conn, request)
    conn.modify.assert_not_called()
    unknown = ad_group()
    unknown["raw_attributes"]["groupType"] = [b"1"]
    conn = ad_connection([root(), unknown])
    with pytest.raises(DirectoryError, match="unsupported_group_type"):
        update_entry(config, conn, request)
    conn.modify.assert_not_called()


def test_referral_and_retrying_connection_are_not_used_for_writes() -> None:
    referral = {"type": "searchResRef", "uri": ["ldap://untrusted"]}
    conn = script([referral])
    source_config = writable()
    update_input = UpdateInput(**token(), description=[])
    with pytest.raises(DirectoryError, match="incomplete_search"):
        update_entry(source_config, conn, update_input)
    assert conn.auto_referrals is False
    conn.modify.assert_not_called()
    conn = script([])
    conn.strategy_type = "RESTARTABLE"
    source_config = writable()
    update_input = UpdateInput(**token(), description=[])
    with pytest.raises(DirectoryError, match="unsupported_connection"):
        update_entry(source_config, conn, update_input)
    conn.search.assert_not_called()

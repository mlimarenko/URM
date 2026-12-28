"""Native LDAP group/OU operations, not an action or an authorization boundary.

Callers must supply an independently authorized resolved source and target.
The source base is a containment constraint, not caller authorization. The
caller must separately authorize the object and destination and ensure stable
destination policy; the target assertion cannot protect a destination. Exposure
as an action and group-DN membership reconciliation require a shared contract.
"""

from __future__ import annotations

from collections.abc import Callable, Mapping
from typing import Any, Literal, Protocol, cast

import ldap3
from ldap3.core.exceptions import LDAPOperationResult
from ldap3.operation.search import compile_filter, parse_filter
from ldap3.protocol.controls import build_control
from ldap3.utils.conv import escape_bytes, escape_filter_chars
from ldap3.utils.dn import escape_rdn, parse_dn
from pydantic import BaseModel, ConfigDict, Field

from urm_directory_ldap.effect_phase import EffectPhase
from urm_directory_ldap.plugin import (
    LdapConfig,
    _ensure_encrypted_channel,
    _ensure_writes_allowed,
    _first_rdn,
    _parent_dn,
)
from urm_directory_ldap.resource_read import _ad_context, _ad_version, _parse_ad_version


class DirectoryError(Exception):
    def __init__(self, code: str) -> None:
        self.code = code
        super().__init__(code)


class _Input(BaseModel):
    model_config = ConfigDict(extra="forbid")


class GetInput(_Input):
    dn: str = Field(min_length=1)


class ListInput(_Input):
    base_dn: str = Field(min_length=1)
    limit: int = Field(default=100, ge=1, le=500)


class CreateOuInput(_Input):
    parent_dn: str = Field(min_length=1)
    name: str = Field(min_length=1)
    description: list[str] = Field(default_factory=list)


class CreateGroupInput(CreateOuInput):
    """A managed OpenLDAP group create carries only naming and description.

    Membership is owned by the access lifecycle, never supplied by this input;
    the created ``groupOfNames`` starts with the inert placeholder member.
    """


class ExpectedEntry(_Input):
    dn: str = Field(min_length=1)
    identity: str = Field(min_length=2)
    revision: str = Field(min_length=1)
    # AD uSNChanged is meaningful only on the observed DSA and connection endpoint.
    endpoint: str | None = None


class UpdateInput(ExpectedEntry):
    description: list[str]


class RenameInput(ExpectedEntry):
    name: str = Field(min_length=1)


class MoveInput(ExpectedEntry):
    parent_dn: str = Field(min_length=1)


class DirectoryEntry(BaseModel):
    dn: str
    kind: Literal["ou", "group", "unknown"]
    object_classes: list[str]
    description: list[str]
    # Binary-safe identity: hexadecimal representation of the LDAP wire value.
    identity: str
    revision: str


class SearchConnection(Protocol):
    response: object
    result: object
    auto_referrals: bool

    def search(
        self,
        base: str,
        ldap_filter: str,
        /,
        *,
        search_scope: Literal["BASE", "LEVEL", "SUBTREE"],
        attributes: list[str],
        size_limit: int,
    ) -> object: ...


class WriteConnection(SearchConnection, Protocol):
    server: Any
    socket: Any
    strategy_type: str
    bound: bool

    def add(
        self,
        dn: str,
        object_class: list[str],
        attributes: dict[str, object],
        *,
        controls: object,
    ) -> object: ...

    def modify(self, dn: str, changes: dict[str, object], *, controls: object) -> object: ...

    def delete(self, dn: str, *, controls: object) -> object: ...

    def modify_dn(
        self,
        dn: str,
        relative_dn: str,
        *,
        delete_old_dn: bool,
        new_superior: str | None,
        controls: object,
    ) -> object: ...


def _dn_parts(dn: str) -> tuple[tuple[str, str, str], ...]:
    try:
        # Stripping values would turn a valid escaped trailing space into a
        # dangling escape. Scope comparison must preserve complete RDN values.
        parts = parse_dn(dn, strip=False)
        if not parts or any(separator == "+" for _, _, separator in parts):
            raise ValueError
        return tuple((str(a).casefold(), str(v).casefold(), str(s)) for a, v, s in parts)
    except (ValueError, TypeError, IndexError) as exc:
        raise DirectoryError("invalid_dn") from exc
    except Exception as exc:
        # ldap3 raises its own LDAPInvalidDnError for invalid syntax.
        raise DirectoryError("invalid_dn") from exc


def _inside(dn: str, base: str) -> bool:
    child = _dn_parts(dn)
    parent = _dn_parts(base)
    return len(child) >= len(parent) and child[-len(parent) :] == parent


def _values(attributes: Mapping[str, Any], name: str) -> list[str]:
    matches = [value for key, value in attributes.items() if key.casefold() == name.casefold()]
    if len(matches) != 1:
        return []
    value = matches[0]
    values = value if isinstance(value, list) else [value]
    if any(not isinstance(item, str) or not item for item in values):
        raise DirectoryError("malformed_entry")
    return values


def _identity_names(source: LdapConfig) -> tuple[str, str]:
    """The dialect's wire identity and revision attribute names."""
    if source.dialect == "active_directory":
        return ("objectGUID", "uSNChanged")
    return ("entryUUID", "entryCSN")


def _entry_kind(classes: list[str]) -> Literal["ou", "group", "unknown"]:
    """Classify an entry from its object classes alone."""
    folded = {item.casefold() for item in classes}
    groups = {"group", "groupofnames", "groupofuniquenames", "posixgroup"}
    if "organizationalunit" in folded and not folded.intersection(groups):
        return "ou"
    if folded.intersection(groups) and "organizationalunit" not in folded:
        return "group"
    return "unknown"


def _wire_value(values: list[Any]) -> bytes:
    """The one non-empty wire value of a raw attribute; empty when absent or malformed."""
    if len(values) != 1 or not isinstance(values[0], list) or len(values[0]) != 1:
        return b""
    value: Any = values[0][0]
    return value if isinstance(value, bytes) else b""


def _revision_value(raw: bytes, source: LdapConfig, context: tuple[str, str] | None) -> str:
    """Decode the revision, and for AD qualify it with the bound DSA identity."""
    try:
        revision = raw.decode("ascii")
        if source.dialect == "active_directory":
            if context is None:
                raise DirectoryError("endpoint_unavailable")
            revision = _ad_version(context, revision)
    except ValueError as exc:
        raise DirectoryError("missing_identity_revision") from exc
    return revision


def _entry(
    raw: object, source: LdapConfig, context: tuple[str, str] | None = None
) -> DirectoryEntry:
    if not isinstance(raw, dict) or raw.get("type") != "searchResEntry":
        raise DirectoryError("incomplete_search")
    dn, attrs, wire = raw.get("dn"), raw.get("attributes"), raw.get("raw_attributes")
    if not isinstance(dn, str) or not isinstance(attrs, Mapping) or not isinstance(wire, Mapping):
        raise DirectoryError("malformed_entry")
    if any(not isinstance(key, str) for key in (*attrs, *wire)):
        raise DirectoryError("malformed_entry")
    if not _inside(dn, source.base_dn):
        raise DirectoryError("out_of_scope")
    classes = _values(attrs, "objectClass")
    if not classes:
        raise DirectoryError("malformed_entry")
    kind = _entry_kind(classes)
    id_name, rev_name = _identity_names(source)
    identities = [v for k, v in wire.items() if k.casefold() == id_name.casefold()]
    revisions = [v for k, v in wire.items() if k.casefold() == rev_name.casefold()]
    identity = _wire_value(identities)
    raw_revision = _wire_value(revisions)
    if not identity or not raw_revision:
        raise DirectoryError("missing_identity_revision")
    revision = _revision_value(raw_revision, source, context)
    return DirectoryEntry(
        dn=dn,
        kind=kind,
        object_classes=classes,
        description=_values(attrs, "description"),
        identity=identity.hex(),
        revision=revision,
    )


def _group_filter(source: LdapConfig) -> str:
    if source.dialect == "active_directory":
        return "(objectClass=group)"
    return "(|(objectClass=groupOfNames)(objectClass=groupOfUniqueNames)(objectClass=posixGroup))"


def _search(
    source: LdapConfig,
    connection: SearchConnection,
    base: str,
    scope: Literal["BASE", "LEVEL", "SUBTREE"],
    limit: int,
) -> list[DirectoryEntry]:
    if not _inside(base, source.base_dn):
        raise DirectoryError("out_of_scope")
    connection.auto_referrals = False
    identity, revision = _identity_names(source)
    try:
        connection.search(
            base,
            f"(|(objectClass=organizationalUnit){_group_filter(source)})",
            search_scope=scope,
            attributes=["objectClass", "description", identity, revision],
            size_limit=limit + 1,
        )
        result, response = connection.result, connection.response
    except Exception as exc:
        raise DirectoryError("search_failed") from exc
    if not isinstance(result, dict) or result.get("result") != 0:
        raise DirectoryError("search_failed")
    if not isinstance(response, list):
        raise DirectoryError("incomplete_search")
    if len(response) > limit:
        raise DirectoryError("list_limit_exceeded")
    context = _dsa_context(connection) if source.dialect == "active_directory" else None
    entries = [_entry(item, source, context) for item in response]
    if any(not _inside(entry.dn, base) for entry in entries):
        raise DirectoryError("out_of_scope")
    return entries


def list_entries(
    source: LdapConfig, connection: SearchConnection, request: ListInput
) -> list[DirectoryEntry]:
    return _search(source, connection, request.base_dn, ldap3.SUBTREE, request.limit)


def get_entry(
    source: LdapConfig, connection: SearchConnection, request: GetInput
) -> DirectoryEntry:
    entries = _search(source, connection, request.dn, ldap3.BASE, 1)
    if len(entries) != 1 or _dn_parts(entries[0].dn) != _dn_parts(request.dn):
        raise DirectoryError("not_found_or_ambiguous")
    return entries[0]


_ASSERTION_OID = "1.3.6.1.1.12"
_GUID_BYTES = 16
_PEER_FIELDS = 2
_NO_SUCH_OBJECT = 32
#: Keycloak's inert initial member for schema-valid ``groupOfNames`` creation.
EMPTY_MEMBERSHIP_PLACEHOLDER = "cn=empty-membership-placeholder"


def _guard(source: LdapConfig) -> None:
    try:
        _ensure_writes_allowed(source)
        _ensure_encrypted_channel(source)
    except Exception as exc:
        raise DirectoryError("writes_forbidden") from exc


def _read_raw(connection: SearchConnection, dn: str, attributes: list[str]) -> dict[str, Any]:
    record = _read_raw_optional(connection, dn, attributes)
    if record is None:
        raise DirectoryError("search_failed")
    return record


def _read_raw_optional(
    connection: SearchConnection, dn: str, attributes: list[str]
) -> dict[str, Any] | None:
    """Read one base entry; ``None`` only for a proved ``noSuchObject``.

    A missing entry and an unreadable entry are different states: only the
    former is a definite answer from the server. Callers that need an existing
    entry keep ``_read_raw`` and still treat absence as a failed read.
    """
    connection.auto_referrals = False
    try:
        connection.search(
            dn, "(objectClass=*)", search_scope=ldap3.BASE, attributes=attributes, size_limit=2
        )
        result, response = connection.result, connection.response
    except LDAPOperationResult as exc:
        if exc.result == _NO_SUCH_OBJECT:
            return None
        raise DirectoryError("search_failed") from exc
    except Exception as exc:
        raise DirectoryError("search_failed") from exc
    if not isinstance(result, dict):
        raise DirectoryError("search_failed")
    if result.get("result") == _NO_SUCH_OBJECT:
        return None
    if result.get("result") != 0:
        raise DirectoryError("search_failed")
    if not isinstance(response, list) or len(response) != 1:
        raise DirectoryError("incomplete_search")
    record = response[0]
    if not isinstance(record, dict) or record.get("type") != "searchResEntry":
        raise DirectoryError("incomplete_search")
    returned_dn = record.get("dn")
    if not isinstance(returned_dn, str) or (
        _dn_parts(returned_dn) != _dn_parts(dn) if dn else returned_dn != ""
    ):
        raise DirectoryError("incomplete_search")
    return record


def _raw_values(record: dict[str, Any], name: str) -> list[bytes]:
    raw = record.get("raw_attributes")
    if not isinstance(raw, Mapping) or any(not isinstance(key, str) for key in raw):
        raise DirectoryError("malformed_entry")
    matches = [value for key, value in raw.items() if key.casefold() == name.casefold()]
    if len(matches) != 1 or not isinstance(matches[0], list):
        raise DirectoryError("missing_required_attribute")
    values = matches[0]
    if not values or any(not isinstance(value, bytes) or not value for value in values):
        raise DirectoryError("missing_required_attribute")
    return list(values)


def _root(connection: WriteConnection) -> dict[str, Any]:
    root = _read_raw(connection, "", ["supportedControl"])
    if _ASSERTION_OID.encode() not in _raw_values(root, "supportedControl"):
        raise DirectoryError("assertion_unsupported")
    return root


def _prepare(connection: WriteConnection) -> None:
    # Restartable strategies may replay writes after a lost acknowledgement.
    if connection.strategy_type != ldap3.SYNC or connection.bound is not True:
        raise DirectoryError("unsupported_connection")
    connection.auto_referrals = False


def observe_endpoint(connection: WriteConnection) -> str:
    """Capture AD server/DSA affinity on the same bound connection used for writes."""
    _root(connection)
    try:
        root = _read_raw(connection, "", ["dsServiceName"])
        service = _raw_values(root, "dsServiceName")
        if len(service) != 1:
            raise ValueError
        service_dn = service[0].decode("utf-8")
        _dn_parts(service_dn)
        dsa = _read_raw(connection, service_dn, ["invocationId"])
        invocation = _raw_values(dsa, "invocationId")
        if len(invocation) != 1 or len(invocation[0]) != _GUID_BYTES:
            raise ValueError
        host = connection.server.host
        peer = connection.socket.getpeername()
        if (
            not isinstance(host, str)
            or not host
            or not isinstance(peer, tuple)
            or len(peer) < _PEER_FIELDS
        ):
            raise ValueError
        if not isinstance(peer[0], str) or not isinstance(peer[1], int):
            raise ValueError
        return f"{host.casefold()}|{peer[0]}|{peer[1]}|{invocation[0].hex()}"
    except DirectoryError:
        raise
    except Exception as exc:
        raise DirectoryError("endpoint_unavailable") from exc


def _dsa_context(connection: SearchConnection) -> tuple[str, str]:
    try:
        return _ad_context(cast(ldap3.Connection, connection))
    except Exception as exc:
        raise DirectoryError("endpoint_unavailable") from exc


def _parent(source: LdapConfig, connection: WriteConnection, dn: str) -> None:
    if not _inside(dn, source.base_dn):
        raise DirectoryError("out_of_scope")
    record = _read_raw(connection, dn, ["objectClass"])
    classes = {item.lower() for item in _raw_values(record, "objectClass")}
    if _dn_parts(dn) != _dn_parts(source.base_dn) and b"organizationalunit" not in classes:
        raise DirectoryError("invalid_parent")


def _class(entry: DirectoryEntry, source: LdapConfig) -> str:
    classes = {item.casefold() for item in entry.object_classes}
    groups = classes.intersection({"group", "groupofnames", "groupofuniquenames", "posixgroup"})
    if entry.kind == "ou" and not groups:
        return "organizationalUnit"
    expected = "group" if source.dialect == "active_directory" else "groupofnames"
    if entry.kind == "group" and groups == {expected}:
        return "group" if expected == "group" else "groupOfNames"
    raise DirectoryError("unsupported_class")


def _check_ad_object(record: dict[str, Any], entry: DirectoryEntry) -> None:
    if _raw_values(record, "adminCount") != [b"0"] or [
        v.upper() for v in _raw_values(record, "isCriticalSystemObject")
    ] != [b"FALSE"]:
        raise DirectoryError("protected_object")
    if entry.kind == "group" and _raw_values(record, "groupType") not in [
        [b"2"],
        [b"4"],
        [b"8"],
        [b"-2147483646"],
        [b"-2147483644"],
        [b"-2147483640"],
    ]:
        raise DirectoryError("unsupported_group_type")


def _protect_bind_identity(
    source: LdapConfig, connection: WriteConnection, identity_name: str, identity: bytes
) -> None:
    # DN aliases and alternate escaping can name the same bind object. Compare
    # immutable identities too; an unreadable bind object makes relocation unsafe.
    bind_record = _read_raw_optional(connection, source.bind_dn, [identity_name])
    if bind_record is None:
        # A bind principal without a directory entry (an OpenLDAP rootDN, for
        # example) cannot be an existing target: the target was observed through
        # this same connection, and a DN names at most one entry. Absence is a
        # definite answer, unlike an unreadable or malformed bind entry.
        return
    bind_identity = _raw_values(bind_record, identity_name)
    if len(bind_identity) != 1 or bind_identity[0] == identity:
        raise DirectoryError("protected_dn")


def _check_server(source: LdapConfig, connection: WriteConnection, expected: ExpectedEntry) -> None:
    if source.dialect == "active_directory":
        try:
            context, _ = _parse_ad_version(expected.revision)
        except ValueError as exc:
            raise DirectoryError("invalid_revision") from exc
        _root(connection)
        if _dsa_context(connection) != context:
            raise DirectoryError("endpoint_mismatch")
        if expected.endpoint is not None and observe_endpoint(connection) != expected.endpoint:
            raise DirectoryError("endpoint_mismatch")
    else:
        _root(connection)


def _check_empty_ou(
    connection: WriteConnection,
    expected: ExpectedEntry,
    identity_name: str,
    revision_name: str,
    native_revision: str,
) -> None:
    record = _read_raw(connection, expected.dn, [identity_name, revision_name, "hasSubordinates"])
    if _raw_values(record, identity_name) != [bytes.fromhex(expected.identity)] or _raw_values(
        record, revision_name
    ) != [native_revision.encode("ascii")]:
        raise DirectoryError("stale_entry")
    if [v.upper() for v in _raw_values(record, "hasSubordinates")] != [b"FALSE"]:
        raise DirectoryError("nonempty_ou")


def _assertion_control(ldap_filter: str) -> object:
    try:
        # ldap3's filter compiler has no annotations in types-ldap3.
        parse = cast(Callable[..., Any], parse_filter)
        compile_node = cast(Callable[..., Any], compile_filter)
        parsed = parse(ldap_filter, None, False, False, None, False)
        return build_control(_ASSERTION_OID, True, compile_node(parsed.elements[0]))
    except Exception as exc:
        raise DirectoryError("assertion_encoding_failed") from exc


Classifier = Callable[[DirectoryEntry, LdapConfig], str]


def _check_relocatable(source: LdapConfig, expected: ExpectedEntry, *, relocate: bool) -> None:
    """Refuse an out-of-base target, and for a relocation the base or bind entry."""
    if not _inside(expected.dn, source.base_dn):
        raise DirectoryError("out_of_scope")
    if not relocate:
        return
    if _dn_parts(expected.dn) == _dn_parts(source.base_dn) or _inside(source.bind_dn, expected.dn):
        raise DirectoryError("protected_dn")


def _live_attributes(source: LdapConfig) -> list[str]:
    identity_name, revision_name = _identity_names(source)
    attributes = ["objectClass", "description", identity_name, revision_name]
    if source.dialect == "active_directory":
        attributes.extend(["adminCount", "isCriticalSystemObject", "groupType"])
    return attributes


def _raw_identity(source: LdapConfig, identity: str) -> bytes:
    """The expected identity as wire bytes, in the width the dialect requires."""
    try:
        raw_identity = bytes.fromhex(identity)
    except ValueError as exc:
        raise DirectoryError("invalid_identity") from exc
    if source.dialect == "active_directory" and len(raw_identity) != _GUID_BYTES:
        raise DirectoryError("invalid_identity")
    return raw_identity


def _check_live_identity(
    entry: DirectoryEntry, expected: ExpectedEntry, raw_identity: bytes
) -> None:
    if (
        not raw_identity
        or entry.identity != expected.identity.lower()
        or entry.revision != expected.revision
    ):
        raise DirectoryError("stale_entry")


def _native_revision(source: LdapConfig, revision: str) -> str:
    """AD qualifies its revision with the DSA identity; the wire read needs the plain USN."""
    if source.dialect == "active_directory":
        _, native_revision = _parse_ad_version(revision)
        return native_revision
    return revision


def _live(  # noqa: PLR0913 - explicit guard inputs keep the preflight single-purpose
    source: LdapConfig,
    connection: WriteConnection,
    expected: ExpectedEntry,
    *,
    relocate: bool,
    require_empty: bool = True,
    classify: Classifier | None = None,
) -> tuple[DirectoryEntry, object]:
    _check_relocatable(source, expected, relocate=relocate)
    _check_server(source, connection, expected)
    identity_name, revision_name = _identity_names(source)
    record = _read_raw(connection, expected.dn, _live_attributes(source))
    context = _dsa_context(connection) if source.dialect == "active_directory" else None
    entry = _entry(record, source, context)
    object_class = (classify or _class)(entry, source)
    raw_identity = _raw_identity(source, expected.identity)
    _check_live_identity(entry, expected, raw_identity)
    if relocate:
        _protect_bind_identity(source, connection, identity_name, raw_identity)
    if source.dialect == "active_directory":
        _check_ad_object(record, entry)
    native_revision = _native_revision(source, expected.revision)
    terms = [
        f"({identity_name}={escape_bytes(raw_identity)})",
        f"({revision_name}={escape_filter_chars(native_revision)})",
        f"(objectClass={object_class})",
    ]
    if relocate and require_empty and entry.kind == "ou":
        _check_empty_ou(connection, expected, identity_name, revision_name, native_revision)
        terms.append("(hasSubordinates=FALSE)")
    return entry, _assertion_control(f"(&{''.join(terms)})")


def _ack(connection: WriteConnection, operation: object) -> None:
    if (
        operation is not True
        or not isinstance(connection.result, dict)
        or connection.result.get("result") != 0
    ):
        raise DirectoryError("write_failed_or_uncertain")


def _readback(
    source: LdapConfig, connection: WriteConnection, dn: str, before: DirectoryEntry
) -> DirectoryEntry:
    try:
        after = get_entry(source, connection, GetInput(dn=dn))
    except Exception as exc:
        raise DirectoryError("readback_uncertain") from exc
    if after.identity != before.identity or after.revision == before.revision:
        raise DirectoryError("readback_uncertain")
    if _class(after, source) != _class(before, source):
        raise DirectoryError("readback_uncertain")
    return after


def _check_endpoint_after_write(
    source: LdapConfig, connection: WriteConnection, request: ExpectedEntry
) -> None:
    if source.dialect == "active_directory":
        try:
            context, _ = _parse_ad_version(request.revision)
            endpoint = _dsa_context(connection)
        except Exception as exc:
            raise DirectoryError("readback_uncertain") from exc
        if endpoint != context:
            raise DirectoryError("readback_uncertain")
        if request.endpoint is not None:
            try:
                if observe_endpoint(connection) != request.endpoint:
                    raise DirectoryError("readback_uncertain")
            except Exception as exc:
                raise DirectoryError("readback_uncertain") from exc


def _create_read_attributes(source: LdapConfig, *, group: bool = False) -> list[str]:
    del source
    attributes = ["objectClass", "description", "entryUUID", "entryCSN"]
    if group:
        attributes.extend(["cn", "member"])
    return attributes


def _mark_abort_proven(phase: EffectPhase | None, code: str) -> None:
    """Record a proved pre-effect refusal when a phase owns the outcome."""
    if phase is not None:
        phase.mark_abort_proven("unsupported" if code == "unsupported" else "conflict")


def _add_refusal(failure: LDAPOperationResult, phase: EffectPhase | None) -> DirectoryError:
    from urm_directory_ldap.add_proof import add_refusal_code  # noqa: PLC0415 - avoid cycle

    # Only the owning ldap3 result carries a parsed Add refusal.
    if type(failure.result) is not int or failure.result == 0:
        return DirectoryError("write_failed_or_uncertain")
    refusal = add_refusal_code(failure.result)
    _mark_abort_proven(phase, refusal)
    return DirectoryError(refusal)


def _dispatch_add(  # noqa: PLR0913, PLR0917 - one Add request and its phase
    connection: WriteConnection,
    dn: str,
    classes: list[str],
    attributes: dict[str, object],
    control: object,
    phase: EffectPhase | None,
) -> object:
    try:
        return connection.add(dn, classes, attributes, controls=[control])
    except LDAPOperationResult as failure:
        raise _add_refusal(failure, phase) from None
    except Exception:
        # A foreign exception attribute is never owning Add proof.
        raise DirectoryError("write_failed_or_uncertain") from None


def _confirm_add(
    connection: WriteConnection, acknowledged: object, phase: EffectPhase | None
) -> None:
    from urm_directory_ldap.add_proof import AddProofError, acknowledged_add  # noqa: PLC0415

    try:
        acknowledged_add(connection, acknowledged)
    except AddProofError as failure:
        if failure.code in {"conflict", "unsupported"}:
            _mark_abort_proven(phase, failure.code)
        raise DirectoryError(failure.code) from None


def _add_entry(  # noqa: PLR0913 - one Add and its declared receipt
    source: LdapConfig,
    connection: WriteConnection,
    *,
    dn: str,
    classes: list[str],
    attributes: dict[str, object],
    read_attributes: list[str],
    phase: EffectPhase | None = None,
) -> object:
    from urm_directory_ldap.add_proof import (  # noqa: PLC0415 - avoid import cycle
        add_control,
        supported_add_control,
    )

    root = _read_raw(connection, "", ["supportedControl"])
    if not supported_add_control(source, _raw_values(root, "supportedControl")):
        raise DirectoryError("unsupported")
    control = add_control(source, read_attributes)
    if phase is not None:
        phase.mark_dispatched()
    acknowledged = _dispatch_add(connection, dn, classes, attributes, control, phase)
    _confirm_add(connection, acknowledged, phase)
    return connection.result


def _proven_entry(
    source: LdapConfig,
    connection: WriteConnection,
    *,
    dn: str,
    result: object,
    read_attributes: list[str],
) -> tuple[DirectoryEntry, dict[str, Any]]:
    from urm_directory_ldap.add_proof import AddProofError, proven_add  # noqa: PLC0415

    try:
        record = proven_add(
            source,
            cast(ldap3.Connection, connection),
            dn=dn,
            result=result,
            ldap_filter="(objectClass=*)",
            attributes=read_attributes,
        )
    except AddProofError as failure:
        raise DirectoryError(failure.code) from None
    try:
        return _entry(record, source), record
    except Exception:
        # The Add happened; an unreadable receipt proves no identity, not a refusal.
        raise DirectoryError("effect_unknown") from None


def _create(
    source: LdapConfig,
    connection: WriteConnection,
    request: CreateOuInput,
    *,
    phase: EffectPhase | None = None,
) -> DirectoryEntry:
    _guard(source)
    _prepare(connection)
    if source.dialect != "openldap":
        # AD create is ADWS-only; a DN readback never proves its identity.
        raise DirectoryError("unsupported")
    _parent(source, connection, request.parent_dn)
    if "\x00" in request.name:
        raise DirectoryError("invalid_name")
    dn = f"ou={escape_rdn(request.name)},{request.parent_dn}"
    attributes: dict[str, object] = {"ou": request.name}
    if request.description:
        attributes["description"] = request.description
    read_attributes = _create_read_attributes(source)
    result = _add_entry(
        source,
        connection,
        dn=dn,
        classes=["top", "organizationalUnit"],
        attributes=attributes,
        read_attributes=read_attributes,
        phase=phase,
    )
    entry, _record = _proven_entry(
        source,
        connection,
        dn=dn,
        result=result,
        read_attributes=read_attributes,
    )
    if _class(entry, source) != "organizationalUnit":
        raise DirectoryError("readback_uncertain")
    if sorted(entry.description) != sorted(request.description):
        raise DirectoryError("readback_uncertain")
    return entry


def create_ou(
    source: LdapConfig,
    connection: WriteConnection,
    request: CreateOuInput,
    *,
    phase: EffectPhase | None = None,
) -> DirectoryEntry:
    return _create(source, connection, request, phase=phase)


def _check_placeholder_inert(source: LdapConfig, connection: WriteConnection) -> None:
    """Refuse creation when the placeholder DN names any directory entry.

    ``groupOfNames`` requires a ``member`` DN, and that attribute grants
    membership by DN. A real entry at the inert Keycloak placeholder DN (or a
    bind principal that uses the placeholder identity, including an OpenLDAP
    rootDN without an entry) would become an active member of the new group.
    Only a proved absence is safe.
    """
    placeholder = EMPTY_MEMBERSHIP_PLACEHOLDER
    try:
        bind_is_placeholder = _dn_parts(source.bind_dn) == _dn_parts(placeholder)
    except DirectoryError:
        raise DirectoryError("invalid_dn") from None
    if bind_is_placeholder:
        raise DirectoryError("placeholder_occupied")
    try:
        record = _read_raw_optional(
            connection,
            placeholder,
            ["objectClass", "entryUUID"],
        )
    except DirectoryError:
        raise DirectoryError("search_failed") from None
    if record is not None:
        raise DirectoryError("placeholder_occupied")


def _create_group(
    source: LdapConfig,
    connection: WriteConnection,
    request: CreateGroupInput,
    *,
    phase: EffectPhase | None = None,
) -> DirectoryEntry:
    if not isinstance(request, CreateGroupInput):
        raise DirectoryError("invalid_input")
    _guard(source)
    _prepare(connection)
    if source.dialect != "openldap" or not source.openldap_transactional_memberships:
        # OpenLDAP groupOfNames creation is gated by the transactional opt-in;
        # AD create is ADWS-only and never uses this DN readback path.
        raise DirectoryError("unsupported")
    _parent(source, connection, request.parent_dn)
    if "\x00" in request.name:
        raise DirectoryError("invalid_name")
    _check_placeholder_inert(source, connection)
    dn = f"cn={escape_rdn(request.name)},{request.parent_dn}"
    attributes: dict[str, object] = {
        "cn": request.name,
        "member": [EMPTY_MEMBERSHIP_PLACEHOLDER],
    }
    if request.description:
        attributes["description"] = request.description
    read_attributes = _create_read_attributes(source, group=True)
    result = _add_entry(
        source,
        connection,
        dn=dn,
        classes=["top", "groupOfNames"],
        attributes=attributes,
        read_attributes=read_attributes,
        phase=phase,
    )
    entry, record = _proven_entry(
        source,
        connection,
        dn=dn,
        result=result,
        read_attributes=read_attributes,
    )
    if _class(entry, source) != "groupOfNames":
        raise DirectoryError("readback_uncertain")
    if sorted(entry.description) != sorted(request.description):
        raise DirectoryError("readback_uncertain")
    try:
        members = [item.decode("utf-8") for item in _raw_values(record, "member")]
        if len(members) != 1 or _dn_parts(members[0]) != _dn_parts(EMPTY_MEMBERSHIP_PLACEHOLDER):
            raise ValueError
    except Exception:
        # The Add created a group whose exact member set is not proved; no
        # human grant may be inferred from an unverified readback.
        raise DirectoryError("readback_uncertain") from None
    return entry


def create_group(
    source: LdapConfig,
    connection: WriteConnection,
    request: CreateGroupInput,
    *,
    phase: EffectPhase | None = None,
) -> DirectoryEntry:
    return _create_group(source, connection, request, phase=phase)


def update_entry(
    source: LdapConfig, connection: WriteConnection, request: UpdateInput
) -> DirectoryEntry:
    _guard(source)
    _prepare(connection)
    before, control = _live(source, connection, request, relocate=False)
    try:
        result = connection.modify(
            request.dn,
            {"description": [(ldap3.MODIFY_REPLACE, request.description)]},
            controls=[control],
        )
        _ack(connection, result)
    except DirectoryError:
        raise
    except Exception as exc:
        raise DirectoryError("write_failed_or_uncertain") from exc
    _check_endpoint_after_write(source, connection, request)
    after = _readback(source, connection, request.dn, before)
    if sorted(after.description) != sorted(request.description):
        raise DirectoryError("readback_uncertain")
    return after


def _relocate(
    source: LdapConfig,
    connection: WriteConnection,
    request: ExpectedEntry,
    *,
    parent: str,
    name: str | None,
) -> DirectoryEntry:
    _guard(source)
    _prepare(connection)
    if not _inside(parent, source.base_dn) or _inside(parent, request.dn):
        raise DirectoryError("out_of_scope")
    _parent(source, connection, parent)
    # A rename keeps the children; only a move has to prove an empty subtree.
    before, control = _live(source, connection, request, relocate=True, require_empty=name is None)
    parts = parse_dn(request.dn, strip=False)
    if parts[0][2] == "+":
        raise DirectoryError("unsupported_rdn")
    expected_attribute = "ou" if before.kind == "ou" else "cn"
    if str(parts[0][0]).casefold() != expected_attribute:
        raise DirectoryError("unsupported_rdn")
    if name is not None and "\x00" in name:
        raise DirectoryError("invalid_name")
    rdn = _first_rdn(request.dn) if name is None else f"{expected_attribute}={escape_rdn(name)}"
    target_dn = f"{rdn},{parent}"
    if _dn_parts(target_dn) == _dn_parts(request.dn):
        raise DirectoryError("unchanged_dn")
    try:
        result = connection.modify_dn(
            request.dn, rdn, delete_old_dn=True, new_superior=parent, controls=[control]
        )
        _ack(connection, result)
    except DirectoryError:
        raise
    except Exception as exc:
        raise DirectoryError("write_failed_or_uncertain") from exc
    _check_endpoint_after_write(source, connection, request)
    return _readback(source, connection, target_dn, before)


def rename_entry(
    source: LdapConfig, connection: WriteConnection, request: RenameInput
) -> DirectoryEntry:
    return _relocate(source, connection, request, parent=_parent_dn(request.dn), name=request.name)


def move_entry(
    source: LdapConfig, connection: WriteConnection, request: MoveInput
) -> DirectoryEntry:
    return _relocate(source, connection, request, parent=request.parent_dn, name=None)

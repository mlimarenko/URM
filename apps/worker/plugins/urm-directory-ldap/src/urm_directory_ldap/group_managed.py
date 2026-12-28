"""Managed group/OU lifecycle; authorization stays with the resource runtime.

Every function here is reached through one ``@action`` wrapper in ``plugin``
after ``validate_operation`` accepted the request. This module never grants a
permission, never picks a provider and never retries: it rechecks the exact
immutable target, performs one LDAP write, and proves the outcome by reading the
same identity back.

Create carries the ``create`` guarantee only because the creating protocol
proves the provider-assigned immutable identity of the new entry: RFC 4527
post-read for OpenLDAP, and the WS-Transfer ``ResourceCreated`` GUID for AD.
AD create without an explicit ADWS endpoint is refused as ``unsupported``
before the secret; LDAP Add is never used as an identity fallback.
OpenLDAP ``groupOfNames`` create is enabled only by the explicit
``openldap_transactional_memberships`` opt-in, uses the explicit configured
``group_parent_dn``, and starts with only the inert Keycloak placeholder member
``cn=empty-membership-placeholder`` after proving no principal occupies it.

Update and rename need RFC 4528 in the server's ``supportedControl``; the check
runs on the bound connection before the target is read, so a server without
``1.3.6.1.1.12`` is refused as ``unsupported`` with no write. The advertiseable
set follows the measured capability of the configured dialect, while this
module still asks the live server instead of trusting the dialect name.

Move is absent on purpose: neither ``ResourceOperationRequest``
(``urm_worker.plugins.resources``) nor the API grant
(``resource_operations.require_scope``) carries an authorized destination, so a
destination value could not be authorized by the shared runtime. No local OU
policy is invented here.
"""

from __future__ import annotations

import asyncio
from collections.abc import Callable, Mapping
from datetime import UTC, datetime
from typing import Any, Literal, TypedDict, cast
from uuid import UUID

import ldap3
from ldap3.core.exceptions import (
    LDAPInsufficientAccessRightsResult,
    LDAPInvalidCredentialsResult,
    LDAPOperationResult,
    LDAPResponseTimeoutError,
    LDAPTimeLimitExceededResult,
)
from ldap3.utils.conv import escape_bytes, escape_filter_chars
from ldap3.utils.dn import escape_rdn
from pydantic import SecretStr

from urm_directory_ldap.add_proof import AddProofError
from urm_directory_ldap.adws_config import AdwsEndpoint
from urm_directory_ldap.adws_create import build_create
from urm_directory_ldap.adws_transport import AdwsTransport
from urm_directory_ldap.effect_phase import EffectPhase, run_effect_async
from urm_directory_ldap.group_ou import (
    CreateGroupInput,
    CreateOuInput,
    DirectoryError,
    ExpectedEntry,
    RenameInput,
    UpdateInput,
    _dn_parts,
    _inside,
    _prepare,
    _root,
    rename_entry,
    update_entry,
)
from urm_directory_ldap.group_ou import (
    create_group as create_group_native,
)
from urm_directory_ldap.group_ou import (
    create_ou as create_ou_native,
)
from urm_directory_ldap.identity import decode_identity
from urm_directory_ldap.plugin import (
    LdapConfig,
    _dn_safe_text,
    _ensure_encrypted_channel,
    _ensure_writes_allowed,
    _validated_text,
)
from urm_directory_ldap.resource_read import (
    _MAX_VALUE_LENGTH,
    _MAX_VALUES,
    _ad_context,
    _attributes,
    _bind_password,
    _connect,
    _filter,
    _result_error,
    _search,
    _unbind,
    observed_resource,
)
from urm_worker.plugins import ActionContext
from urm_worker.plugins.resources import (
    ResourceCollectionTarget,
    ResourceError,
    ResourceErrorCode,
    ResourceFreshness,
    ResourceObject,
    ResourceObjectTarget,
    ResourceOperationRequest,
    ResourceOperationResult,
    ResourceRef,
)

ResourceType = Literal["group", "ou"]
Operation = Literal["create", "update", "rename"]

#: RFC 4528 assertion control; a server without it cannot prove a conditional
#: write, so update and rename refuse before the target is read.
ASSERTION_OID = "1.3.6.1.1.12"
_MAX_NAME_LENGTH = 64
_MAX_VERSION_LENGTH = 2048
#: Codes that prove the request stopped before any effect.
_REFUSALS: dict[str, ResourceErrorCode] = {
    "conflict": "conflict",
    "endpoint_mismatch": "conflict",
    "invalid_dn": "invalid_request",
    "invalid_identity": "invalid_request",
    "invalid_input": "invalid_request",
    "invalid_name": "invalid_request",
    "invalid_parent": "invalid_request",
    "invalid_revision": "invalid_request",
    "invalid_secret": "invalid_secret",
    "malformed_entry": "invalid_provider_response",
    "missing_identity_revision": "invalid_provider_response",
    "nonempty_ou": "conflict",
    "not_found": "not_found",
    "not_found_or_ambiguous": "not_found",
    "out_of_scope": "invalid_request",
    "permission_denied": "permission_denied",
    "placeholder_occupied": "conflict",
    "protected_dn": "permission_denied",
    "protected_object": "permission_denied",
    "stale_entry": "conflict",
    "unchanged_dn": "conflict",
    "unsupported": "unsupported",
    "unsupported_class": "unsupported",
    "unsupported_connection": "unsupported",
    "unsupported_group_creation": "unsupported",
    "unsupported_group_type": "unsupported",
    "unsupported_rdn": "unsupported",
    "writes_forbidden": "permission_denied",
}
#: The write may have happened; these stay non-retryable and reconciled by hand.
_UNCERTAIN = frozenset({"readback_uncertain", "write_failed_or_uncertain"})
#: The server answered but the connection or DSA is not usable for this write.
_UNAVAILABLE = frozenset({"endpoint_unavailable", "search_failed"})


class _CreateFields(TypedDict, total=False):
    name: str
    description: list[str]
    sam_account_name: str
    group_type: int
    scope: Literal["global", "domain_local", "universal"]
    security_enabled: bool


def supported_operations(
    config: LdapConfig, resource_type: str, *, writable: bool
) -> tuple[str, ...]:
    """Operations a live read may advertise for one group or OU.

    ``writable`` is the read's own condition (source allows writes, encrypted
    channel, known revision). Only OpenLDAP has the measured RFC 4528 assertion
    control that makes the conditional write provable; the action revalidates
    this against the live server before it reads or writes anything.
    """
    if not writable or resource_type not in {"group", "ou"}:
        return ()
    if config.dialect == "active_directory":
        if not config.allow_observed_writes:
            return ()
        return (
            "update_observed",
            "rename_observed",
            "move_observed",
            "delete_observed",
        )
    if config.dialect != "openldap":
        return ()
    return ("update", "rename")


def _error(code: str) -> ResourceError:
    if code in _UNCERTAIN:
        return ResourceError("effect_unknown")
    if code in _UNAVAILABLE:
        return ResourceError("unavailable")
    if code == "assertion_unsupported":
        return ResourceError("unsupported")
    return ResourceError(_REFUSALS.get(code, "effect_unknown"))


def _guard(config: LdapConfig) -> None:
    try:
        _ensure_writes_allowed(config)
        _ensure_encrypted_channel(config)
    except Exception:
        raise ResourceError("permission_denied") from None


def _validate(
    config: LdapConfig,
    request: ResourceOperationRequest,
    resource_type: ResourceType,
    operation: Operation,
) -> dict[str, Any]:
    """Validate the envelope and the requested values before any secret or I/O."""
    _guard(config)
    if operation != "create" and config.dialect == "active_directory":
        if not config.allow_observed_writes:
            raise ResourceError("unsupported")
        expected = {f"{operation}_observed"}
    else:
        expected = {operation}
    if request.operation not in expected or request.target.ref.resource_type != resource_type:
        raise ResourceError("invalid_request")
    try:
        _filter(config, resource_type)
    except ResourceError:
        raise
    except Exception:
        raise ResourceError("invalid_request") from None
    if operation == "create":
        if not isinstance(request.target, ResourceCollectionTarget):
            raise ResourceError("invalid_request")
        return dict(_create_fields(config, request.values, resource_type))
    if not isinstance(request.target, ResourceObjectTarget):
        raise ResourceError("invalid_request")
    return _write_fields(request, operation)


def _write_fields(request: ResourceOperationRequest, operation: Operation) -> dict[str, Any]:
    """The exact version is required: these writes have no observed fallback."""
    if request.preconditions.version is None:
        raise ResourceError("conflict")
    if (
        not isinstance(request.preconditions.version, str)
        or not request.preconditions.version
        or len(request.preconditions.version) > _MAX_VERSION_LENGTH
        or request.preconditions.expectations
    ):
        raise ResourceError("invalid_request")
    values = request.values
    if operation == "update":
        if set(values) != {"description"}:
            raise ResourceError("invalid_request")
        return {"description": _description(values["description"])}
    if set(values) != {"name"}:
        raise ResourceError("invalid_request")
    return {"name": _name(values["name"])}


def _create_fields(
    config: LdapConfig, values: Mapping[str, object], resource_type: ResourceType
) -> _CreateFields:
    if config.dialect == "active_directory" and AdwsEndpoint.from_source(config) is None:
        # LDAP Add cannot prove Add-owned identity; without ADWS there is no
        # honest create guarantee, so refuse before any secret or effect.
        raise ResourceError("unsupported")
    if resource_type == "group":
        if config.dialect == "active_directory":
            allowed = {"name", "description", "sam_account_name", "group_type"}
        elif config.dialect == "openldap" and config.openldap_transactional_memberships:
            # OpenLDAP groupOfNames creation uses the inert placeholder member;
            # AD-only identity attributes never belong to an LDAP create.
            allowed = {"name", "description"}
        else:
            raise ResourceError("unsupported")
    else:
        allowed = {"name", "description"}
    if set(values) - allowed or "name" not in values:
        raise ResourceError("invalid_request")
    name = _name(values["name"])
    description = _description(values.get("description", []))
    _create_parent(config, resource_type)
    fields = _CreateFields(name=name, description=description)
    if resource_type == "group" and config.dialect == "active_directory":
        if "sam_account_name" not in values or "group_type" not in values:
            raise ResourceError("invalid_request")
        raw_type = values["group_type"]
        scope, security = _group_type(raw_type)
        assert type(raw_type) is int
        fields["sam_account_name"] = _sam_account_name(values["sam_account_name"])
        fields["group_type"] = raw_type
        fields["scope"] = scope
        fields["security_enabled"] = security
    return fields


def _safe_text(value: object, field: str, *, dn_safe: bool) -> str:
    try:
        if not isinstance(value, str):
            raise ValueError(field)
        text = _dn_safe_text(value, field) if dn_safe else _validated_text(value, field)
        if len(text) > _MAX_NAME_LENGTH:
            raise ValueError(field)
        return text
    except ResourceError:
        raise
    except Exception:
        raise ResourceError("invalid_request") from None


def _sam_account_name(value: object) -> str:
    return _safe_text(value, "sam_account_name", dn_safe=False)


def _name(value: object) -> str:
    return _safe_text(value, "name", dn_safe=True)


def _description(value: object) -> list[str]:
    if not isinstance(value, list) or len(value) > _MAX_VALUES:
        raise ResourceError("invalid_request")
    if any(
        not isinstance(item, str) or not item or len(item) > _MAX_VALUE_LENGTH for item in value
    ) or len(value) != len(set(value)):
        raise ResourceError("invalid_request")
    return list(value)


def _group_type(value: object) -> tuple[Literal["global", "domain_local", "universal"], bool]:
    """Split the AD ``groupType`` bits into scope and security before any I/O.

    AD stores the security-enabled flag in bit 31, so a security group is a
    negative signed int32 (``-2147483646`` for a security global group) and a
    distribution group is positive (``2``/``4``/``8``). ``_create`` adds the same
    bit back from ``security_enabled``, so a wrong sign would silently create
    the other kind of group.
    """
    if type(value) is not int or not -(2**31) <= value < 2**31:
        raise ResourceError("invalid_request")
    scopes: dict[int, Literal["global", "domain_local", "universal"]] = {
        2: "global",
        4: "domain_local",
        8: "universal",
    }
    scope = scopes.get(value & 0x7FFF_FFFF)
    if scope is None:
        raise ResourceError("invalid_request")
    return scope, value < 0


def _create_parent(config: LdapConfig, resource_type: ResourceType) -> str:
    """The configured container for a new object; no organizational default."""
    parent = config.group_parent_dn if resource_type == "group" else config.ou_parent_dn
    if (
        resource_type == "group"
        and config.dialect == "openldap"
        and config.openldap_transactional_memberships
        and (parent is None or not parent.strip())
    ):
        # Transactional OpenLDAP group create never falls back to base_dn.
        raise ResourceError("invalid_request")
    parent = parent or config.base_dn
    try:
        if not _inside(parent, config.base_dn):
            raise ResourceError("invalid_request")
    except DirectoryError:
        raise ResourceError("invalid_request") from None
    return parent


def _prepare_connection(connection: ldap3.Connection) -> None:
    try:
        _prepare(connection)
        _root(connection)
    except DirectoryError as failure:
        raise _error(failure.code) from None


def _object_ref(request: ResourceOperationRequest) -> ResourceRef:
    target = request.target
    if not isinstance(target, ResourceObjectTarget):
        raise ResourceError("invalid_request")
    return target.ref


def _dn(resource: ResourceObject) -> str:
    dn = resource.attributes.get("dn")
    if not isinstance(dn, str):
        raise ResourceError("invalid_provider_response")
    return dn


def _expected(config: LdapConfig, resource: ResourceObject, version: str) -> ExpectedEntry:
    try:
        UUID(resource.ref.external_id)
        # AD carries the GUID as 16 little-endian bytes; OpenLDAP stores the
        # canonical UUID text, so the assertion value is its ASCII bytes.
        identity = (
            UUID(resource.ref.external_id).bytes_le
            if config.dialect == "active_directory"
            else resource.ref.external_id.encode("ascii")
        )
    except ValueError:
        raise ResourceError("invalid_request") from None
    return ExpectedEntry(dn=_dn(resource), identity=identity.hex(), revision=version)


def _observe(
    connection: ldap3.Connection,
    config: LdapConfig,
    ref: ResourceRef,
    resource_type: ResourceType,
) -> ResourceObject:
    """Read the same immutable identity through the canonical resource projection."""
    context = _ad_context(connection) if config.dialect == "active_directory" else None
    identity, literal = (
        ("objectGUID", escape_bytes(UUID(ref.external_id).bytes_le))
        if config.dialect == "active_directory"
        else ("entryUUID", escape_filter_chars(ref.external_id))
    )
    rows = _search(
        connection,
        config.base_dn,
        f"(&{_filter(config, resource_type)}({identity}={literal}))",
        search_scope=ldap3.SUBTREE,
        attributes=_attributes(config, resource_type),
        size_limit=2,
    )
    if not rows:
        raise ResourceError("not_found")
    if len(rows) != 1:
        raise ResourceError("conflict")
    observed = observed_resource(
        rows[0], config, ref.source_id, resource_type, datetime.now(UTC), context=context
    )
    if observed.ref != ref:
        raise ResourceError("identity_mismatch")
    return observed


def _description_values(resource: ResourceObject) -> list[str]:
    """A returned entry without ``description`` carries no value, not unknown text."""
    value = resource.attributes.get("description")
    if value is None:
        return []
    if not isinstance(value, list):
        raise ResourceError("invalid_provider_response")
    items = [item for item in value if isinstance(item, str)]
    if len(items) != len(value):
        raise ResourceError("invalid_provider_response")
    return items


def _parent_guid(connection: ldap3.Connection, parent: str) -> UUID:
    """Read the exact parent container's immutable objectGUID before dispatch.

    The parent reference must be the object reference property in GUID form
    (MS-ADDM 2.3.3.2), so the read is a prerequisite: exactly one record, the
    expected container class, and a readable ``objectGUID``.
    """
    rows = _search(
        connection,
        parent,
        "(objectClass=*)",
        search_scope=ldap3.BASE,
        attributes=["objectClass", "objectGUID"],
        size_limit=2,
    )
    if len(rows) != 1:
        raise ResourceError("unsupported")
    record = rows[0]
    attributes = record.get("attributes")
    raw = record.get("raw_attributes")
    if not isinstance(attributes, Mapping) or not isinstance(raw, Mapping):
        raise ResourceError("unsupported")
    classes = attributes.get("objectClass") or []
    if isinstance(classes, str):
        classes = [classes]
    if not isinstance(classes, list) or not all(isinstance(item, str) for item in classes):
        raise ResourceError("unsupported")
    folded = {item.casefold() for item in classes}
    if not folded.intersection({"domaindns", "organizationalunit"}):
        raise ResourceError("unsupported")
    try:
        return UUID(decode_identity(raw, "active_directory"))
    except ValueError:
        raise ResourceError("unsupported") from None


def _create_pre_effect_code(failure: BaseException) -> ResourceErrorCode | None:
    """Owning pre-effect mapper for OpenLDAP/ADWS create failures."""
    if isinstance(failure, DirectoryError):
        return _error(failure.code).code
    if isinstance(failure, AddProofError):
        if failure.code == "unsupported":
            return "unsupported"
        if failure.code == "conflict":
            return "conflict"
        return "effect_unknown"
    return None


def _adws_create_resource(  # noqa: PLR0913, PLR0917 - explicit create inputs
    config: LdapConfig,
    credential: SecretStr,
    request: ResourceOperationRequest,
    resource_type: ResourceType,
    fields: _CreateFields,
    phase: EffectPhase,
) -> ResourceObject:
    """Create through ADWS and return only the Add-owned GUID identity."""
    endpoint = AdwsEndpoint.from_source(config)
    if endpoint is None:
        raise ResourceError("unsupported")
    name = fields["name"]
    password = credential.get_secret_value()
    if not password:
        raise ResourceError("invalid_secret")
    parent = _create_parent(config, resource_type)
    connection = _connect(config, password)
    try:
        parent_guid = _parent_guid(connection, parent)
    finally:
        _unbind(connection)
    attributes: dict[str, tuple[str, ...]] = {}
    types: dict[str, str] = {}
    if fields["description"]:
        attributes["description"] = tuple(fields["description"])
    if resource_type == "group":
        attributes["sAMAccountName"] = (fields["sam_account_name"],)
        attributes["groupType"] = (str(fields["group_type"]),)
        types["groupType"] = "xsd:string"
    built = build_create(
        resource_type,
        name=name,
        parent_reference=str(parent_guid),
        resource_factory=endpoint.resource_factory,
        attributes=attributes,
        attribute_types=types,
    )
    with AdwsTransport(endpoint, credential) as transport:
        created = transport.create(built, on_dispatch=phase.mark_dispatched)
    guid = str(created.guid)
    rdn = f"{'OU' if resource_type == 'ou' else 'CN'}={escape_rdn(name)}"
    attributes_out: dict[str, Any] = {
        "id": guid,
        "dn": f"{rdn},{_create_parent(config, resource_type)}",
        "name": name,
        "description": list(fields["description"]),
        "object_classes": (
            ["top", "organizationalUnit"] if resource_type == "ou" else ["top", "group"]
        ),
    }
    if resource_type == "group":
        attributes_out["sam_account_name"] = fields["sam_account_name"]
        attributes_out["group_type"] = fields["group_type"]
    return ResourceObject(
        ref=ResourceRef(
            source_id=request.target.ref.source_id,
            resource_type=resource_type,
            external_id=guid,
        ),
        attributes=attributes_out,
        version=None,
        freshness=ResourceFreshness(origin="live", observed_at=datetime.now(UTC)),
    )


def _create_sync(
    config: LdapConfig,
    password: str,
    request: ResourceOperationRequest,
    fields: _CreateFields,
    phase: EffectPhase,
) -> ResourceObject:
    connection = _connect(config, password)
    try:
        _prepare(connection)
        entry = create_ou_native(
            config,
            connection,
            CreateOuInput(
                parent_dn=_create_parent(config, "ou"),
                name=fields["name"],
                description=fields["description"],
            ),
            phase=phase,
        )
        raw = bytes.fromhex(entry.identity)
        external = str(UUID(raw.decode("ascii")))
        if not entry.revision:
            raise ResourceError("effect_unknown")
    finally:
        _unbind(connection)
    attributes_out: dict[str, Any] = {
        "id": external,
        "dn": entry.dn,
        "name": fields["name"],
        "description": entry.description,
        "object_classes": entry.object_classes,
    }
    return ResourceObject(
        ref=ResourceRef(
            source_id=request.target.ref.source_id,
            resource_type="ou",
            external_id=external,
        ),
        attributes=attributes_out,
        version=entry.revision,
        freshness=ResourceFreshness(origin="live", observed_at=datetime.now(UTC)),
    )


def _create_group_sync(
    config: LdapConfig,
    password: str,
    request: ResourceOperationRequest,
    fields: _CreateFields,
    phase: EffectPhase,
) -> ResourceObject:
    connection = _connect(config, password)
    try:
        _prepare(connection)
        entry = create_group_native(
            config,
            connection,
            CreateGroupInput(
                parent_dn=_create_parent(config, "group"),
                name=fields["name"],
                description=fields["description"],
            ),
            phase=phase,
        )
        raw = bytes.fromhex(entry.identity)
        external = str(UUID(raw.decode("ascii")))
        if not entry.revision:
            raise ResourceError("effect_unknown")
    finally:
        _unbind(connection)
    attributes_out: dict[str, Any] = {
        "id": external,
        "dn": entry.dn,
        "name": fields["name"],
        "description": entry.description,
        "object_classes": entry.object_classes,
        "membership_support": "member_dn",
    }
    return ResourceObject(
        ref=ResourceRef(
            source_id=request.target.ref.source_id,
            resource_type="group",
            external_id=external,
        ),
        attributes=attributes_out,
        version=entry.revision,
        freshness=ResourceFreshness(origin="live", observed_at=datetime.now(UTC)),
    )


def _update_sync(
    config: LdapConfig,
    password: str,
    request: ResourceOperationRequest,
    resource_type: ResourceType,
    description: list[str],
) -> tuple[ResourceObject, tuple[str, ...]]:
    version = request.preconditions.version
    assert isinstance(version, str)
    ref = _object_ref(request)
    connection = _connect(config, password)
    try:
        _prepare_connection(connection)
        before = _observe(connection, config, ref, resource_type)
        if before.version != version:
            raise ResourceError("conflict")
        expected = _expected(config, before, version)
        update_entry(
            config,
            connection,
            UpdateInput(
                dn=expected.dn,
                identity=expected.identity,
                revision=expected.revision,
                description=description,
            ),
        )
        after = _observe(connection, config, ref, resource_type)
        if (
            not after.version
            or after.version == version
            or sorted(_description_values(after)) != sorted(description)
        ):
            raise ResourceError("effect_unknown")
        return after, ("description",)
    finally:
        _unbind(connection)


def _rename_sync(
    config: LdapConfig,
    password: str,
    request: ResourceOperationRequest,
    resource_type: ResourceType,
    name: str,
) -> tuple[ResourceObject, tuple[str, ...]]:
    version = request.preconditions.version
    assert isinstance(version, str)
    ref = _object_ref(request)
    connection = _connect(config, password)
    try:
        _prepare_connection(connection)
        before = _observe(connection, config, ref, resource_type)
        if before.version != version:
            raise ResourceError("conflict")
        if before.attributes.get("name") == name:
            return before, ()
        expected = _expected(config, before, version)
        rename_entry(
            config,
            connection,
            RenameInput(
                dn=expected.dn,
                identity=expected.identity,
                revision=expected.revision,
                name=name,
            ),
        )
        after = _observe(connection, config, ref, resource_type)
        if (
            not after.version
            or after.version == version
            or after.attributes.get("name") != name
            or _dn_parts(_dn(after)) == _dn_parts(expected.dn)
        ):
            raise ResourceError("effect_unknown")
        return after, ("name",)
    finally:
        _unbind(connection)


def _observed_write(  # noqa: PLR0913, PLR0917 - one operation on one proved target
    config: LdapConfig,
    password: str,
    request: ResourceOperationRequest,
    resource_type: ResourceType,
    fields: _CreateFields,
    operation: Operation,
) -> tuple[ResourceObject, tuple[str, ...]]:
    """Dispatch one update or rename to the adapter that owns its dialect."""
    if config.dialect == "active_directory":
        return _ad_observed_write(config, password, request, fields, operation)
    if operation == "update":
        return _update_sync(config, password, request, resource_type, fields["description"])
    return _rename_sync(config, password, request, resource_type, fields["name"])


def _ad_observed_write(
    config: LdapConfig,
    password: str,
    request: ResourceOperationRequest,
    fields: _CreateFields,
    operation: Operation,
) -> tuple[ResourceObject, tuple[str, ...]]:
    """The AD observed write addresses the immutable GUID and owns its effect phase."""
    from urm_directory_ldap import ad_observed  # noqa: PLC0415 - avoid cycle
    from urm_directory_ldap.effect_phase import EffectPhase  # noqa: PLC0415

    target = request.target
    if not isinstance(target, ResourceObjectTarget):
        raise ResourceError("invalid_request")
    ref = target.ref
    version = request.preconditions.version
    if operation == "update":
        return ad_observed.update_description(
            config, password, ref, version, fields["description"], EffectPhase()
        )
    return ad_observed.rename(config, password, ref, version, fields["name"], EffectPhase())


async def _managed_call[T](call: Callable[[], T]) -> T:
    """Run one managed write off the loop; the directory codes come before the driver's."""
    try:
        return await asyncio.to_thread(call)
    except ResourceError:
        raise
    except DirectoryError as failure:
        raise _error(failure.code) from None
    except LDAPInvalidCredentialsResult:
        raise ResourceError("invalid_secret") from None
    except LDAPInsufficientAccessRightsResult:
        raise ResourceError("permission_denied") from None
    except (TimeoutError, LDAPResponseTimeoutError, LDAPTimeLimitExceededResult):
        raise ResourceError("timeout") from None
    except LDAPOperationResult as failure:
        raise _result_error({"result": failure.result}) from None
    except BaseException as failure:
        # The thread cannot be stopped: a cancellation while the managed write is
        # in flight keeps the conservative effect_unknown outcome, everything else
        # keeps propagating unchanged.
        if isinstance(failure, asyncio.CancelledError):
            raise ResourceError("effect_unknown") from None
        raise


async def _run_create(
    ctx: ActionContext,
    config: LdapConfig,
    request: ResourceOperationRequest,
    resource_type: ResourceType,
) -> ResourceOperationResult:
    """Create through the effect owner, so an interrupted create stays unknown."""

    async def attempt(phase: EffectPhase) -> ResourceObject:
        fields = cast(
            _CreateFields,
            _validate(config, request, resource_type, "create"),
        )
        try:
            credential = await ctx.secret(config.bind_password_ref)
            password = credential.get_secret_value()
            if not password:
                raise ValueError
        except Exception:
            raise ResourceError("invalid_secret") from None
        if config.dialect == "active_directory":
            return await asyncio.to_thread(
                _adws_create_resource,
                config,
                credential,
                request,
                resource_type,
                fields,
                phase,
            )
        if resource_type == "group":
            return await asyncio.to_thread(
                _create_group_sync, config, password, request, fields, phase
            )
        return await asyncio.to_thread(_create_sync, config, password, request, fields, phase)

    resource = await run_effect_async(attempt, map_pre_effect=_create_pre_effect_code)
    return ResourceOperationResult(
        status="applied", resource=resource, changed_attributes=tuple(request.values)
    )


async def _run(
    ctx: ActionContext,
    config: LdapConfig,
    request: ResourceOperationRequest,
    resource_type: ResourceType,
    operation: Operation,
) -> ResourceOperationResult:
    if operation == "create":
        return await _run_create(ctx, config, request, resource_type)
    fields = _validate(config, request, resource_type, operation)
    password = await _bind_password(ctx, config)
    resource, changed = await _managed_call(
        lambda: _observed_write(
            config, password, request, resource_type, cast(_CreateFields, fields), operation
        )
    )
    return ResourceOperationResult(
        status="applied" if changed else "unchanged", resource=resource, changed_attributes=changed
    )


async def create_group(
    ctx: ActionContext, config: LdapConfig, request: ResourceOperationRequest
) -> ResourceOperationResult:
    return await _run(ctx, config, request, "group", "create")


async def update_group(
    ctx: ActionContext, config: LdapConfig, request: ResourceOperationRequest
) -> ResourceOperationResult:
    return await _run(ctx, config, request, "group", "update")


async def rename_group(
    ctx: ActionContext, config: LdapConfig, request: ResourceOperationRequest
) -> ResourceOperationResult:
    return await _run(ctx, config, request, "group", "rename")


async def create_ou(
    ctx: ActionContext, config: LdapConfig, request: ResourceOperationRequest
) -> ResourceOperationResult:
    return await _run(ctx, config, request, "ou", "create")


async def update_ou(
    ctx: ActionContext, config: LdapConfig, request: ResourceOperationRequest
) -> ResourceOperationResult:
    return await _run(ctx, config, request, "ou", "update")


async def rename_ou(
    ctx: ActionContext, config: LdapConfig, request: ResourceOperationRequest
) -> ResourceOperationResult:
    return await _run(ctx, config, request, "ou", "rename")

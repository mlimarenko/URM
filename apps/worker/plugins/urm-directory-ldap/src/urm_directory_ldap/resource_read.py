"""Read-only LDAP resource engine with a maximum scan of 5,000 rows."""

from __future__ import annotations

import asyncio
import base64
import hashlib
import hmac
import json
import re
from collections.abc import Callable, Mapping
from contextlib import suppress
from datetime import UTC, datetime
from typing import TYPE_CHECKING, Any, Literal, cast
from uuid import UUID

import ldap3
from ldap3.core.exceptions import (
    LDAPInsufficientAccessRightsResult,
    LDAPInvalidCredentialsResult,
    LDAPOperationResult,
    LDAPResponseTimeoutError,
    LDAPTimeLimitExceededResult,
)
from ldap3.operation.search import parse_filter, search_operation
from ldap3.utils.conv import escape_bytes, escape_filter_chars

from urm_directory_ldap.identity import decode_identity
from urm_worker.plugins import ActionContext
from urm_worker.plugins.resources import (
    ResourceAttributeSpec,
    ResourceError,
    ResourceFreshness,
    ResourceGetRequest,
    ResourceListRequest,
    ResourceObject,
    ResourceOperationSpec,
    ResourcePage,
    ResourceProbeRequest,
    ResourceProbeResult,
    ResourceProviderSpec,
    ResourceReadCapabilities,
    ResourceRef,
    ResourceTypeSpec,
)

if TYPE_CHECKING:
    from urm_directory_ldap.plugin import LdapConfig

_PAGE_SIZE = 200
_MAX_ROWS = 5000
_POLICY_SUBENTRY = "pwdPolicySubentry"
_POLICY_LOCKOUT = "pwdLockout"
_MAX_PAGES = 26
_TIME_LIMIT = 10
_PAGED_OID = "1.2.840.113556.1.4.319"
_MAX_VALUES = 100
_MAX_VALUE_LENGTH = 8192
_MAX_CURSOR_LENGTH = 4096
_PEER_PARTS = 2
_INVALID_CREDENTIALS = 49
_INSUFFICIENT_ACCESS = 50
_TIME_LIMIT_EXCEEDED = 3
_CLIENT_TIMEOUT = 85
_MAX_INTEGER_DIGITS = 20
_GUID_BYTES = 16
_ANY_OBJECT_CLASS = "(objectClass=*)"
_ACCESS_MANAGE = "access.manage"
_SOURCES_MANAGE = "sources.manage"
_PEOPLE_MANAGE = "people.manage"
_MOVE_MANAGED = "directory.move_managed"
_DELETE_OBJECT = "directory.delete_object"
PROFILE_FIELDS = (
    "description",
    "telephone_numbers",
    "given_names",
    "surnames",
    "display_names",
    "mail_addresses",
)


def _attribute(name: str, value_type: str) -> ResourceAttributeSpec:
    ordinary = set(PROFILE_FIELDS)
    return ResourceAttributeSpec.model_validate(
        {
            "name": name,
            "title": name,
            "value_type": value_type,
            "mutation_class": "ordinary" if name in ordinary else "protected",
            "mutable": name in ordinary or name == "login_names",
        }
    )


_COMMON = (
    _attribute("id", "string"),
    _attribute("dn", "string"),
    ResourceAttributeSpec(
        # The naming value the RDN carries: ``cn`` for a group, ``ou`` for an
        # organizational unit. A managed rename writes only this value.
        name="name",
        title="name",
        value_type="string",
        mutation_class="ordinary",
        mutable=True,
    ),
    _attribute("description", "string_list"),
    _attribute("object_classes", "string_list"),
)
RESOURCE_SPEC = ResourceProviderSpec(
    version=1,
    probe=True,
    types=(
        ResourceTypeSpec(
            name="group",
            title="Groups",
            identity_attribute="id",
            read=ResourceReadCapabilities(list=True, get=True, search=True),
            operations=(
                *(
                    ResourceOperationSpec(
                        name=name,
                        action=f"access.{name}",
                        permission=_ACCESS_MANAGE,
                        target="object",
                        effect="access",
                        idempotency="unsafe",
                        guarantee="access_owner",
                        managed_by="access",
                    )
                    for name in ("grant", "adopt", "renew", "revoke")
                ),
                ResourceOperationSpec(
                    name="create",
                    action="directory.create_group",
                    permission=_ACCESS_MANAGE,
                    target="collection",
                    effect="create",
                    idempotency="unsafe",
                    guarantee="create",
                    attributes=("name", "description", "sam_account_name", "group_type"),
                ),
                ResourceOperationSpec(
                    name="update",
                    action="directory.update_group",
                    permission=_ACCESS_MANAGE,
                    target="object",
                    effect="write",
                    idempotency="unsafe",
                    guarantee="backend_atomic",
                    attributes=("description",),
                ),
                ResourceOperationSpec(
                    name="rename",
                    action="directory.rename_group",
                    permission=_ACCESS_MANAGE,
                    target="object",
                    effect="write",
                    idempotency="unsafe",
                    guarantee="backend_atomic",
                    attributes=("name",),
                ),
                ResourceOperationSpec(
                    name="move",
                    action=_MOVE_MANAGED,
                    permission=_ACCESS_MANAGE,
                    target="object",
                    effect="write",
                    idempotency="unsafe",
                    guarantee="backend_atomic",
                    destination="required",
                    destination_effect="operational_metadata",
                ),
                ResourceOperationSpec(
                    name="delete",
                    action=_DELETE_OBJECT,
                    permission=_ACCESS_MANAGE,
                    target="object",
                    effect="destructive",
                    idempotency="unsafe",
                    guarantee="backend_atomic",
                ),
            ),
            attributes=(
                *_COMMON,
                _attribute("membership_support", "string"),
                ResourceAttributeSpec(
                    # Written only once, by a managed create; no update
                    # operation exposes it, so it stays out of generic writes.
                    name="sam_account_name",
                    title="sam_account_name",
                    value_type="string",
                    mutation_class="protected",
                    mutable=True,
                ),
                ResourceAttributeSpec(
                    name="group_type",
                    title="group_type",
                    value_type="integer",
                    mutation_class="protected",
                    mutable=True,
                ),
            ),
        ),
        ResourceTypeSpec(
            name="ou",
            title="Organizational units",
            identity_attribute="id",
            read=ResourceReadCapabilities(list=True, get=True, search=True),
            operations=(
                ResourceOperationSpec(
                    name="create",
                    action="directory.create_ou",
                    permission=_SOURCES_MANAGE,
                    target="collection",
                    effect="create",
                    idempotency="unsafe",
                    guarantee="create",
                    attributes=("name", "description"),
                ),
                ResourceOperationSpec(
                    name="update",
                    action="directory.update_ou",
                    permission=_SOURCES_MANAGE,
                    target="object",
                    effect="write",
                    idempotency="unsafe",
                    guarantee="backend_atomic",
                    attributes=("description",),
                ),
                ResourceOperationSpec(
                    name="rename",
                    action="directory.rename_ou",
                    permission=_SOURCES_MANAGE,
                    target="object",
                    effect="write",
                    idempotency="unsafe",
                    guarantee="backend_atomic",
                    attributes=("name",),
                ),
                ResourceOperationSpec(
                    name="move",
                    action=_MOVE_MANAGED,
                    permission=_SOURCES_MANAGE,
                    target="object",
                    effect="write",
                    idempotency="unsafe",
                    guarantee="backend_atomic",
                    destination="required",
                    destination_effect="operational_metadata",
                ),
                ResourceOperationSpec(
                    name="delete",
                    action=_DELETE_OBJECT,
                    permission=_SOURCES_MANAGE,
                    target="object",
                    effect="destructive",
                    idempotency="unsafe",
                    guarantee="backend_atomic",
                ),
            ),
            attributes=_COMMON,
        ),
        ResourceTypeSpec(
            name="user",
            title="Users",
            identity_attribute="id",
            read=ResourceReadCapabilities(list=True, get=True, search=True),
            operations=(
                ResourceOperationSpec(
                    name="create",
                    action="directory.create_user",
                    permission="people.create",
                    target="collection",
                    effect="create",
                    idempotency="unsafe",
                    guarantee="create",
                    attributes=(
                        "login_names",
                        "given_names",
                        "surnames",
                        "mail_addresses",
                        "password",
                    ),
                ),
                ResourceOperationSpec(
                    name="update_profile",
                    action="directory.update_profile",
                    permission=_PEOPLE_MANAGE,
                    target="object",
                    effect="write",
                    idempotency="unsafe",
                    guarantee="backend_atomic",
                    attributes=PROFILE_FIELDS,
                ),
                ResourceOperationSpec(
                    name="update_profile_observed",
                    action="directory.update_profile_observed",
                    permission=_PEOPLE_MANAGE,
                    target="object",
                    effect="write",
                    idempotency="unsafe",
                    guarantee="observed_precondition",
                    attributes=PROFILE_FIELDS,
                ),
                ResourceOperationSpec(
                    name="rename",
                    action="directory.rename_user_managed",
                    permission=_PEOPLE_MANAGE,
                    target="object",
                    effect="write",
                    idempotency="unsafe",
                    guarantee="backend_atomic",
                    attributes=("name",),
                ),
                ResourceOperationSpec(
                    name="move",
                    action=_MOVE_MANAGED,
                    permission=_PEOPLE_MANAGE,
                    target="object",
                    effect="write",
                    idempotency="unsafe",
                    guarantee="backend_atomic",
                    destination="required",
                    destination_effect="operational_metadata",
                ),
                ResourceOperationSpec(
                    name="disable",
                    action="directory.disable_user_managed",
                    permission=_PEOPLE_MANAGE,
                    target="object",
                    effect="write",
                    idempotency="unsafe",
                    guarantee="backend_atomic",
                    security_attributes=("enabled",),
                ),
                ResourceOperationSpec(
                    name="enable",
                    action="directory.enable_user_managed",
                    permission=_PEOPLE_MANAGE,
                    target="object",
                    effect="write",
                    idempotency="unsafe",
                    guarantee="backend_atomic",
                    security_attributes=("enabled",),
                ),
                ResourceOperationSpec(
                    name="unlock",
                    action="directory.unlock_user_managed",
                    permission=_PEOPLE_MANAGE,
                    target="object",
                    effect="write",
                    idempotency="unsafe",
                    guarantee="backend_atomic",
                    security_attributes=("locked",),
                ),
                ResourceOperationSpec(
                    name="reset_password",
                    action="directory.reset_password_managed",
                    permission=_PEOPLE_MANAGE,
                    target="object",
                    effect="write",
                    idempotency="unsafe",
                    guarantee="backend_atomic",
                    secret_attributes=("password",),
                ),
                ResourceOperationSpec(
                    name="delete",
                    action=_DELETE_OBJECT,
                    permission=_PEOPLE_MANAGE,
                    target="object",
                    effect="destructive",
                    idempotency="unsafe",
                    guarantee="backend_atomic",
                ),
            ),
            attributes=(
                _attribute("id", "string"),
                _attribute("dn", "string"),
                ResourceAttributeSpec(
                    # The naming value the RDN carries: ``uid`` on OpenLDAP,
                    # ``cn`` on AD. It is the only user value a managed rename
                    # writes, so the ordinary profile writer cannot reach it.
                    name="name",
                    title="name",
                    value_type="string",
                    mutation_class="ordinary",
                    mutable=True,
                ),
                _attribute("object_classes", "string_list"),
                ResourceAttributeSpec(
                    name="enabled",
                    title="enabled",
                    value_type="boolean",
                    mutation_class="security",
                    mutable=True,
                ),
                ResourceAttributeSpec(
                    name="locked",
                    title="locked",
                    value_type="boolean",
                    mutation_class="security",
                    mutable=True,
                ),
                ResourceAttributeSpec(
                    name="password",
                    title="password",
                    value_type="string",
                    mutation_class="protected",
                    mutable=True,
                    visibility="secret",
                ),
                *tuple(
                    _attribute(name, "string_list")
                    for name in (
                        "login_names",
                        "mail_addresses",
                        "common_names",
                        "description",
                        "telephone_numbers",
                        "given_names",
                        "surnames",
                        "display_names",
                    )
                ),
                *tuple(
                    _attribute(name, "integer")
                    for name in (
                        "user_account_control",
                        "uid_number",
                        "gid_number",
                    )
                ),
            ),
        ),
    ),
)

_OBSERVED_OPERATION_NAMES = {
    "update",
    "rename",
    "move",
    "delete",
    "disable",
    "enable",
    "unlock",
    "reset_password",
}


def _with_observed_operations(spec: ResourceProviderSpec) -> ResourceProviderSpec:
    """Add the explicit non-atomic AD variants beside their atomic descriptors.

    The descriptor is static per provider: the object read advertises these
    names only for AD with ``allow_observed_writes``. OpenLDAP keeps the
    atomic operations and never sees the observed names.
    """
    types = tuple(
        item.model_copy(
            update={
                "operations": item.operations
                + tuple(
                    operation.model_copy(
                        update={
                            "name": f"{operation.name}_observed",
                            "guarantee": "observed_write",
                        }
                    )
                    for operation in item.operations
                    if operation.name in _OBSERVED_OPERATION_NAMES
                )
            }
        )
        for item in spec.types
    )
    return spec.model_copy(update={"types": types})


RESOURCE_SPEC = _with_observed_operations(RESOURCE_SPEC)


def _values(attributes: Mapping[str, Any], name: str) -> list[Any]:
    found = [value for key, value in attributes.items() if key.casefold() == name.casefold()]
    if len(found) > 1:
        raise ResourceError("invalid_provider_response")
    if not found or found[0] is None:
        return []
    return found[0] if isinstance(found[0], list) else [found[0]]


def _strings(attributes: Mapping[str, Any], name: str) -> list[str]:
    values = _values(attributes, name)
    if len(values) > _MAX_VALUES or any(
        not isinstance(value, str) or not value or len(value) > _MAX_VALUE_LENGTH
        for value in values
    ):
        raise ResourceError("invalid_provider_response")
    return values


def _single_value(attributes: Mapping[str, Any], ldap_name: str) -> list[Any]:
    """A single-valued attribute: no value means absent, two values are malformed."""
    values = _values(attributes, ldap_name)
    if len(values) > 1:
        raise ResourceError("invalid_provider_response")
    return values


def _canonical_classes(classes: list[str]) -> list[str]:
    """Restore the class spelling the native AD helper expects."""
    canonical: list[str] = []
    for value in classes:
        folded = value.casefold()
        if folded == "group":
            canonical.append("group")
        elif folded == "posixgroup":
            canonical.append("posixGroup")
        else:
            canonical.append(value)
    return canonical


def _group_attributes(
    attributes: Mapping[str, Any],
    classes: list[str],
    config: LdapConfig,
    result: dict[str, Any],
    missing: list[str],
) -> None:
    # The plugin is the entrypoint; defer this import to avoid an import cycle.
    from urm_directory_ldap.plugin import _group_membership_support  # noqa: PLC0415

    canonical = _canonical_classes(classes)
    result["membership_support"] = _group_membership_support(canonical, dialect=config.dialect)
    if config.dialect != "active_directory":
        missing.extend(("sam_account_name", "group_type"))
        return
    _ad_group_name(attributes, result, missing)
    _ad_group_type(attributes, result, missing)


def _ad_group_name(
    attributes: Mapping[str, Any], result: dict[str, Any], missing: list[str]
) -> None:
    values = _single_value(attributes, "sAMAccountName")
    if not values:
        missing.append("sam_account_name")
    elif isinstance(values[0], str) and values[0]:
        result["sam_account_name"] = values[0]
    else:
        raise ResourceError("invalid_provider_response")


def _ad_group_type(
    attributes: Mapping[str, Any], result: dict[str, Any], missing: list[str]
) -> None:
    values = _single_value(attributes, "groupType")
    if not values:
        missing.append("group_type")
        return
    value = values[0]
    if type(value) is int:
        result["group_type"] = value
        return
    if isinstance(value, str):
        try:
            result["group_type"] = int(value)
        except ValueError as exc:
            raise ResourceError("invalid_provider_response") from exc
        return
    raise ResourceError("invalid_provider_response")


def _ad_version(context: tuple[str, str], usn: str) -> str:
    if not re.fullmatch(r"0|[1-9]\d{0,19}", usn, re.ASCII):
        raise ValueError("invalid USN")
    if any(str(UUID(value)) != value for value in context):
        raise ValueError("invalid DSA identity")
    return f"ad1:{context[0]}:{context[1]}:{usn}"


def _parse_ad_version(version: str) -> tuple[tuple[str, str], str]:
    try:
        prefix, guid, invocation, usn = version.split(":")
        context = (guid, invocation)
        if prefix != "ad1" or _ad_version(context, usn) != version:
            raise ValueError
        return context, usn
    except (ValueError, TypeError, AttributeError) as exc:
        raise ValueError("invalid AD version") from exc


def _ad_context(connection: ldap3.Connection) -> tuple[str, str]:
    try:
        root = _ad_metadata_search(connection, "", ["dsServiceName"])
        if len(root) != 1 or root[0].get("dn") != "":
            raise ValueError
        raw = root[0].get("raw_attributes")
        if not isinstance(raw, Mapping):
            raise ValueError
        service = _values(raw, "dsServiceName")
        if len(service) != 1 or not isinstance(service[0], bytes):
            raise ValueError
        dn = service[0].decode("utf-8")
        from urm_directory_ldap.group_ou import _dn_parts  # noqa: PLC0415 - avoid import cycle

        _dn_parts(dn)
        rows = _ad_metadata_search(connection, dn, ["objectGUID", "invocationId"])
        if len(rows) != 1 or _dn_parts(rows[0].get("dn")) != _dn_parts(dn):
            raise ValueError
        raw = rows[0].get("raw_attributes")
        if not isinstance(raw, Mapping):
            raise ValueError
        values = [_values(raw, name) for name in ("objectGUID", "invocationId")]
        if any(
            len(item) != 1 or not isinstance(item[0], bytes) or len(item[0]) != _GUID_BYTES
            for item in values
        ):
            raise ValueError
        return (str(UUID(bytes_le=values[0][0])), str(UUID(bytes_le=values[1][0])))
    except Exception as exc:
        raise ResourceError("unavailable") from exc


def _ad_metadata_search(
    connection: ldap3.Connection, base: str, attributes: list[str]
) -> list[Any]:
    # ldap3's normal search validates attribute selection against server.schema even
    # with check_names=False; RootDSE dsServiceName need not occur in that schema.
    # Build only the fixed metadata request without schema, then use the existing
    # authenticated synchronous connection and its normal response handling.
    if connection.strategy_type != ldap3.SYNC or connection.bound is not True:
        raise ResourceError("unavailable")
    connection.auto_referrals = False
    builder = cast(Callable[..., Any], search_operation)
    request = builder(
        base,
        _ANY_OBJECT_CLASS,
        ldap3.BASE,
        ldap3.DEREF_ALWAYS,
        attributes,
        2,
        _TIME_LIMIT,
        False,
        connection.auto_escape,
        connection.auto_encode,
        schema=None,
        validator=None,
        check_names=False,
    )
    with connection.connection_lock:
        connection.post_send_search(connection.send("searchRequest", request, None))
        return _search_response(connection)


def _revision(
    raw: Mapping[str, Any], config: LdapConfig, context: tuple[str, str] | None
) -> str | None:
    revision = _values(raw, "uSNChanged" if config.dialect == "active_directory" else "entryCSN")
    if not revision:
        return None
    try:
        if len(revision) != 1 or not isinstance(revision[0], bytes):
            raise ValueError
        value = revision[0].decode("ascii")
        if not value:
            raise ValueError
        if config.dialect == "active_directory":
            if context is None:
                raise ResourceError("unavailable")
            return _ad_version(context, value)
        return value
    except ValueError as exc:
        raise ResourceError("invalid_provider_response") from exc


def _check_classes(classes: list[str], resource_type: str, config: LdapConfig) -> None:
    folded = {item.casefold() for item in classes}
    is_group = bool(folded & {"group", "groupofnames", "groupofuniquenames", "posixgroup"})
    is_ou = "organizationalunit" in folded
    if (
        not classes
        or (resource_type == "group" and (not is_group or is_ou))
        or (resource_type == "ou" and (not is_ou or is_group))
        or (
            resource_type == "user"
            and (
                is_group
                or is_ou
                or "computer" in folded
                or ("user" if config.dialect == "active_directory" else "inetorgperson")
                not in folded
            )
        )
    ):
        raise ResourceError("invalid_provider_response")


def _record_parts(record: object) -> tuple[str, Mapping[str, Any], Mapping[str, Any]]:
    """Split one ldap3 search result into its DN, decoded and wire attributes."""
    if not isinstance(record, dict) or record.get("type") != "searchResEntry":
        raise ResourceError("invalid_provider_response")
    dn, attributes, raw = record.get("dn"), record.get("attributes"), record.get("raw_attributes")
    if (
        not isinstance(dn, str)
        or not isinstance(attributes, Mapping)
        or not isinstance(raw, Mapping)
        or any(not isinstance(key, str) for key in (*attributes, *raw))
    ):
        raise ResourceError("invalid_provider_response")
    return dn, attributes, raw


def _entry_identity(dn: str, raw: Mapping[str, Any], config: LdapConfig) -> str:
    """Decode the immutable identity, but only for an entry inside the base."""
    # The native module imports the plugin entrypoint, so load it after initialization.
    from urm_directory_ldap.group_ou import DirectoryError, _inside  # noqa: PLC0415

    try:
        if not _inside(dn, config.base_dn):
            raise ResourceError("invalid_provider_response")
        return decode_identity(raw, config.dialect)
    except (DirectoryError, ValueError) as exc:
        raise ResourceError("invalid_provider_response") from exc


def _state_known(missing: list[str]) -> bool:
    """Both state facts are asserted only when the entry proves them."""
    return "enabled" not in missing and "locked" not in missing


def _openldap_user_operations(
    config: LdapConfig, result: Mapping[str, Any], missing: list[str]
) -> list[str]:
    operations: list[str] = []
    if bool(set(PROFILE_FIELDS) - set(missing)):
        operations.append("update_profile")
    if (
        config.dialect_attributes.user_rdn_uses_login
        and result.get("name") is not None
        and result.get("login_names") == [result["name"]]
    ):
        operations.append("rename")
    if _state_known(missing):
        operations.extend(("disable", "enable", "unlock"))
    operations.append("reset_password")
    # OpenLDAP keeps the measured assertion control, so the atomic delete is
    # advertised for users; AD offers only ``delete_observed`` below.
    operations.append("delete")
    return operations


def _observed_user_operations(result: Mapping[str, Any], missing: list[str]) -> list[str]:
    operations: list[str] = []
    if result.get("name") is not None:
        operations.append("rename_observed")
    operations.append("move_observed")
    if _state_known(missing):
        operations.extend(("disable_observed", "enable_observed", "unlock_observed"))
    operations.extend(("reset_password_observed", "delete_observed"))
    return operations


def _user_operations(
    config: LdapConfig, result: Mapping[str, Any], missing: list[str]
) -> list[str]:
    if config.dialect == "openldap":
        return _openldap_user_operations(config, result, missing)
    operations: list[str] = []
    if bool(set(PROFILE_FIELDS) - set(missing)):
        operations.append("update_profile_observed")
    if config.dialect == "active_directory" and config.allow_observed_writes:
        operations.extend(_observed_user_operations(result, missing))
    return operations


def _container_operations(config: LdapConfig, resource_type: str, *, writable: bool) -> list[str]:
    """A group or OU: the managed operations, plus the atomic OU delete and move."""
    operations: list[str] = []
    # A group delete is unreachable: the assertion would have to prove an empty
    # object while ``groupOfNames`` requires a member, so no schema-valid group
    # can satisfy it. Advertising it would offer a plan that can only fail, and
    # AD keeps its ``delete_observed`` instead. An OU can prove emptiness.
    if config.dialect == "openldap" and resource_type == "ou":
        operations.append("delete")
    from urm_directory_ldap.group_managed import (  # noqa: PLC0415 - avoid cycle
        supported_operations,
    )

    operations.extend(supported_operations(config, resource_type, writable=writable))
    return operations


def _operations(
    config: LdapConfig,
    resource_type: str,
    result: Mapping[str, Any],
    missing: list[str],
    version: str | None,
) -> list[str]:
    """Advertise only the operations the proved state and the dialect support."""
    writable = bool(config.allow_writes and config.mode in {"ldaps", "starttls"} and version)
    if not writable:
        return []
    if resource_type == "user":
        operations = _user_operations(config, result, missing)
    else:
        operations = _container_operations(config, resource_type, writable=writable)
    if config.dialect == "openldap":
        operations.append("move")
    return operations


def _project_attributes(  # noqa: PLR0913, PLR0917 - one projection per resource type
    attributes: Mapping[str, Any],
    classes: list[str],
    config: LdapConfig,
    resource_type: str,
    result: dict[str, Any],
    missing: list[str],
    policy_enforced: bool | None,
) -> None:
    if resource_type == "user":
        _user_attributes(attributes, config, result, missing, policy_enforced)
        _user_name(attributes, config, result, missing)
    else:
        _common_attributes(attributes, resource_type, result, missing)
    if resource_type == "group":
        _group_attributes(attributes, classes, config, result, missing)


def observed_resource(  # noqa: PLR0913 - projection includes connection-bound revision context
    record: object,
    config: LdapConfig,
    source_id: UUID,
    resource_type: str,
    observed_at: datetime,
    *,
    context: tuple[str, str] | None = None,
    policy_enforced: bool | None = None,
) -> ResourceObject:
    """Project a single LDAP search response without inventing missing fields."""
    if resource_type not in {"group", "ou", "user"}:
        raise ResourceError("unsupported")
    dn, attributes, raw = _record_parts(record)
    identifier = _entry_identity(dn, raw, config)
    classes = _strings(attributes, "objectClass")
    _check_classes(classes, resource_type, config)
    result: dict[str, Any] = {"id": identifier, "dn": dn, "object_classes": classes}
    missing: list[str] = []
    _project_attributes(
        attributes, classes, config, resource_type, result, missing, policy_enforced
    )
    version = _revision(raw, config, context)
    return ResourceObject(
        ref=ResourceRef(source_id=source_id, resource_type=resource_type, external_id=identifier),
        attributes=result,
        redacted_fields=("password",) if resource_type == "user" else (),
        unavailable_fields=tuple(missing),
        version=version,
        supported_operations=tuple(_operations(config, resource_type, result, missing, version)),
        freshness=ResourceFreshness(origin="live", observed_at=observed_at.astimezone(UTC)),
    )


def _common_attributes(
    attributes: Mapping[str, Any], resource_type: str, result: dict[str, Any], missing: list[str]
) -> None:
    for field, ldap_name, multiple in (
        ("name", "cn" if resource_type == "group" else "ou", False),
        ("description", "description", True),
    ):
        values = _strings(attributes, ldap_name)
        if not values:
            missing.append(field)
        elif multiple:
            result[field] = values
        elif len(values) == 1:
            result[field] = values[0]
        else:
            raise ResourceError("invalid_provider_response")


def _ldap_integer(value: object) -> int:
    """One LDAP integer: a native int or a bounded decimal string in 64-bit range."""
    if type(value) is int:
        number = value
    elif (
        isinstance(value, str)
        and len(value) <= _MAX_INTEGER_DIGITS
        and re.fullmatch(r"-?\d+", value, re.ASCII)
    ):
        number = int(value)
    else:
        raise ResourceError("invalid_provider_response")
    if not -(2**63) <= number < 2**63:
        raise ResourceError("invalid_provider_response")
    return number


def _user_attributes(
    attributes: Mapping[str, Any],
    config: LdapConfig,
    result: dict[str, Any],
    missing: list[str],
    policy_enforced: bool | None,
) -> None:
    login = "sAMAccountName" if config.dialect == "active_directory" else "uid"
    for field, ldap_name in (
        ("login_names", login),
        ("mail_addresses", "mail"),
        ("common_names", "cn"),
        ("description", "description"),
        ("telephone_numbers", "telephoneNumber"),
        ("given_names", "givenName"),
        ("surnames", "sn"),
        ("display_names", "displayName"),
    ):
        values = _strings(attributes, ldap_name)
        if values:
            result[field] = values
        else:
            missing.append(field)
    for field, ldap_name, dialect in (
        ("user_account_control", "userAccountControl", "active_directory"),
        ("uid_number", "uidNumber", "openldap"),
        ("gid_number", "gidNumber", "openldap"),
    ):
        numeric = _single_value(attributes, ldap_name) if config.dialect == dialect else []
        if not numeric:
            missing.append(field)
        else:
            result[field] = _ldap_integer(numeric[0])
    _user_state_attributes(attributes, config, result, missing, policy_enforced)


def _lockout_time_present(attributes: Mapping[str, Any]) -> bool:
    """AD ``lockoutTime``: a set date or a non-zero integer means locked."""
    lockout = _values(attributes, "lockoutTime")
    if len(lockout) > 1:
        raise ResourceError("invalid_provider_response")
    if not lockout:
        return False
    item = lockout[0]
    if isinstance(item, datetime):
        return item.astimezone(UTC) > datetime(1601, 1, 1, tzinfo=UTC)
    if isinstance(item, bool):
        raise ResourceError("invalid_provider_response")
    if isinstance(item, int):
        return item != 0
    if (
        isinstance(item, str)
        and item
        and len(item) <= _MAX_INTEGER_DIGITS
        and re.fullmatch(r"\d+", item, re.ASCII)
    ):
        return int(item) != 0
    raise ResourceError("invalid_provider_response")


def _bitmask_state(
    attributes: Mapping[str, Any],
    result: dict[str, Any],
    missing: list[str],
    disabled_bit: int,
) -> None:
    """AD derives both state facts from ``userAccountControl`` and ``lockoutTime``."""
    control = result.get("user_account_control")
    if type(control) is not int:
        missing.extend(("enabled", "locked"))
        return
    result["enabled"] = not bool(control & disabled_bit)
    result["locked"] = _lockout_time_present(attributes)


def _user_state_attributes(
    attributes: Mapping[str, Any],
    config: LdapConfig,
    result: dict[str, Any],
    missing: list[str],
    policy_enforced: bool | None,
) -> None:
    mechanism = config.dialect_attributes.disable_mechanism
    if mechanism.kind == "bitmask":
        _bitmask_state(attributes, result, missing, mechanism.disabled_bit)
        return
    # OpenLDAP ``pwdAccountLockedTime`` is enforced only by an attached ppolicy
    # with ``pwdLockout=TRUE``. Without that live evidence the state is unknown,
    # so neither the fact nor the operation is advertised.
    if policy_enforced is not True:
        missing.extend(("enabled", "locked"))
        return
    presence = _lockout_presence(_values(attributes, mechanism.attribute))
    if presence is None:
        missing.extend(("enabled", "locked"))
        return
    result["enabled"] = not presence
    result["locked"] = presence


def _user_name(
    attributes: Mapping[str, Any], config: LdapConfig, result: dict[str, Any], missing: list[str]
) -> None:
    """Project the single value the configured RDN carries, without guessing."""
    values = _strings(attributes, config.dialect_attributes.user_rdn_attribute)
    if len(values) == 1:
        result["name"] = values[0]
    else:
        missing.append("name")


def _filter(config: LdapConfig, resource_type: str, query: str | None = None) -> str:
    names: tuple[str, ...]
    if resource_type == "group":
        from urm_directory_ldap.group_ou import _group_filter  # noqa: PLC0415 - avoid import cycle

        kind = _group_filter(config)
        names = ("cn",)
    elif resource_type == "ou":
        kind, names = "(objectClass=organizationalUnit)", ("ou",)
    elif resource_type == "user":
        if config.dialect == "active_directory":
            kind, login = "(&(objectClass=user)(!(objectClass=computer)))", "sAMAccountName"
        else:
            kind, login = "(objectClass=inetOrgPerson)", "uid"
        if config.user_filter:
            try:
                # ldap3 has no typed signature for its native filter parser.
                parser = cast(Callable[..., Any], parse_filter)
                parser(config.user_filter, None, False, False, None, False)
            except Exception as exc:
                raise ResourceError("invalid_request") from exc
            kind = f"(&{kind}{config.user_filter})"
        names = ("cn", login, "mail", "givenName", "sn", "displayName")
    else:
        raise ResourceError("unsupported")
    if query is None:
        return kind
    escaped = escape_filter_chars(query)
    matches = "".join(f"({name}=*{escaped}*)" for name in names)
    return f"(&{kind}(|{matches}))"


def _attributes(config: LdapConfig, resource_type: str) -> list[str]:
    identity = (
        ["objectGUID", "uSNChanged"]
        if config.dialect == "active_directory"
        else ["entryUUID", "entryCSN"]
    )
    if resource_type == "user":
        common = [
            "objectClass",
            "description",
            "cn",
            "mail",
            "telephoneNumber",
            "givenName",
            "sn",
            "displayName",
        ]
        common += (
            ["sAMAccountName", "userAccountControl", "lockoutTime"]
            if config.dialect == "active_directory"
            else list(
                dict.fromkeys(
                    (
                        config.dialect_attributes.user_rdn_attribute,
                        "uid",
                        "uidNumber",
                        "gidNumber",
                        config.dialect_attributes.disable_mechanism.attribute,
                        "pwdPolicySubentry",
                    )
                )
            )
        )
        return common + identity
    common = ["objectClass", "description", "cn" if resource_type == "group" else "ou"]
    if resource_type == "group" and config.dialect == "active_directory":
        common += ["sAMAccountName", "groupType"]
    return common + identity


def _result_error(result: object) -> ResourceError:
    code = result.get("result") if isinstance(result, dict) else None
    if code == _INVALID_CREDENTIALS:
        return ResourceError("invalid_secret")
    if code == _INSUFFICIENT_ACCESS:
        return ResourceError("permission_denied")
    if code in (_TIME_LIMIT_EXCEEDED, _CLIENT_TIMEOUT):
        return ResourceError("timeout")
    return ResourceError("unavailable")


def _unbind(connection: ldap3.Connection) -> None:
    # A cleanup failure must not hide the LDAP result already observed.
    with suppress(Exception):
        connection.unbind()


async def _bind_password(ctx: ActionContext, config: LdapConfig) -> str:
    """The resolved bind secret; an unresolved or empty reference cannot authenticate."""
    try:
        password = (await ctx.secret(config.bind_password_ref)).get_secret_value()
        if not password:
            raise ValueError
    except Exception:
        raise ResourceError("invalid_secret") from None
    return password


async def _call_in_thread[T](call: Callable[[], T]) -> T:
    """Run one blocking adapter call off the loop and map driver failures to codes."""
    try:
        return await asyncio.to_thread(call)
    except ResourceError:
        raise
    except LDAPInvalidCredentialsResult:
        raise ResourceError("invalid_secret") from None
    except LDAPInsufficientAccessRightsResult:
        raise ResourceError("permission_denied") from None
    except (TimeoutError, LDAPResponseTimeoutError, LDAPTimeLimitExceededResult):
        raise ResourceError("timeout") from None
    except LDAPOperationResult as failure:
        raise _result_error({"result": failure.result}) from None
    except Exception:
        raise ResourceError("unavailable") from None


def _connect(config: LdapConfig, password: str) -> ldap3.Connection:
    # Construct here rather than using the mutation binding helper: reads need
    # explicit timeouts, no referrals, and cleanup even when binding fails.
    from urm_directory_ldap.plugin import _build_tls  # noqa: PLC0415 - avoid entrypoint cycle

    server = ldap3.Server(
        config.hosts[0],
        port=config.port,
        use_ssl=config.mode == "ldaps",
        tls=_build_tls(config) if config.mode != "plain" else None,
        connect_timeout=_TIME_LIMIT,
    )
    connection = ldap3.Connection(
        server,
        user=config.bind_dn,
        password=password,
        auto_referrals=False,
        receive_timeout=_TIME_LIMIT,
        raise_exceptions=True,
    )
    try:
        if config.mode == "starttls":
            connection.open()
            if not connection.start_tls():
                raise _result_error(connection.result)
        if not connection.bind() or not connection.bound:
            raise _result_error(connection.result)
        return connection
    except Exception:
        _unbind(connection)
        raise


def _endpoint(connection: ldap3.Connection) -> str:
    peer = connection.socket.getpeername()
    if not isinstance(peer, tuple) or len(peer) < _PEER_PARTS or not isinstance(peer[0], str):
        raise ResourceError("unavailable")
    return f"{connection.server.host.casefold()}|{peer[0]}|{peer[1]}"


def _search(  # noqa: PLR0913 - mirrors the LDAP search options used by the read engine
    connection: ldap3.Connection,
    base: str,
    ldap_filter: str,
    *,
    search_scope: Literal["BASE", "LEVEL", "SUBTREE"],
    attributes: list[str],
    size_limit: int,
    paged_size: int | None = None,
    paged_cookie: bytes | None = None,
    paged_criticality: bool = False,
) -> list[Any]:
    connection.search(
        base,
        ldap_filter,
        time_limit=_TIME_LIMIT,
        search_scope=search_scope,
        attributes=attributes,
        size_limit=size_limit,
        paged_size=paged_size,
        paged_cookie=paged_cookie,
        paged_criticality=paged_criticality,
    )
    return _search_response(connection)


_AD_PARTITION_REFERRALS = ("cn=configuration", "dc=domaindnszones", "dc=forestdnszones")


def _ad_partition_referral(item: object) -> bool:
    """AD returns these partitions as referrals even when the source is one domain.

    They contain configuration and DNS zones, not user/group/OU resources, so a
    domain-root list would otherwise fail before returning its own entries.
    Any other referral remains a hard failure: it may contain real objects.
    """
    if not isinstance(item, Mapping) or item.get("type") != "searchResRef":
        return False
    uri = item.get("uri")
    if isinstance(uri, str):
        values = [uri]
    elif isinstance(uri, list):
        values = [value for value in uri if isinstance(value, str)]
    else:
        return False
    return bool(values) and all(
        any(marker in value.casefold() for marker in _AD_PARTITION_REFERRALS) for value in values
    )


def _search_response(connection: ldap3.Connection) -> list[Any]:
    result, response = connection.result, connection.response
    if not isinstance(result, dict) or result.get("result") != 0:
        raise _result_error(result)
    if result.get("referrals"):
        raise ResourceError("unavailable")
    if not isinstance(response, list):
        raise ResourceError("unavailable")
    entries: list[Any] = []
    for item in response:
        if isinstance(item, dict) and item.get("type") == "searchResEntry":
            entries.append(item)
        elif _ad_partition_referral(item):
            continue
        else:
            raise ResourceError("unavailable")
    return entries


def _cookie(connection: ldap3.Connection) -> bytes:
    try:
        cookie = connection.result["controls"][_PAGED_OID]["value"]["cookie"]
    except (KeyError, TypeError) as exc:
        raise ResourceError("unavailable") from exc
    if not isinstance(cookie, bytes) or len(cookie) > _MAX_CURSOR_LENGTH:
        raise ResourceError("unavailable")
    return cookie


def _policy_lockout_proven(value: object) -> bool:
    """Whether one ``pwdLockout`` value proves enforcement.

    ldap3 decodes the boolean attribute as Python ``True``; a server may also
    expose the LDAP textual form. ``False``, ``None``, an integer, a numeric
    string or any other value is not proof.
    """
    if value is True:
        return True
    return isinstance(value, str) and value.casefold() == "true"


def _policy_dn_value(values: list[object]) -> str | None:
    """The attached policy DN is exactly one non-empty LDAP string."""
    if len(values) != 1:
        return None
    value = values[0]
    if not isinstance(value, str) or not value.strip():
        return None
    return value


def _lockout_presence(values: list[object]) -> bool | None:
    """Presence of a valid ``pwdAccountLockedTime``; ``None`` is malformed.

    ldap3 may return the sentinel as ``str`` or ``bytes`` and a real
    generalized-time value as ``datetime``. Only one non-empty value of these
    types proves presence; nothing is coerced from numbers or empty values.
    """
    if not values:
        return False
    if len(values) != 1:
        return None
    value = values[0]
    if isinstance(value, str):
        return True if value else None
    if isinstance(value, bytes):
        return True if value else None
    if isinstance(value, datetime):
        return True
    return None


def _policy_enforced(
    connection: ldap3.Connection,
    config: LdapConfig,
    attributes: Mapping[str, Any] | None,
    cache: dict[str, bool | None],
) -> bool | None:
    """Prove the attached ppolicy enforces lockout; unknown is not support."""
    if config.dialect != "openldap" or attributes is None:
        return None
    try:
        subentries = _values(attributes, _POLICY_SUBENTRY)
    except ResourceError:
        return None
    policy_dn = _policy_dn_value(subentries)
    if policy_dn is None:
        return None
    if policy_dn in cache:
        return cache[policy_dn]
    enforced: bool | None = None
    try:
        from urm_directory_ldap.group_ou import _dn_parts  # noqa: PLC0415 - avoid cycle

        _dn_parts(policy_dn)
        rows = _search(
            connection,
            policy_dn,
            _ANY_OBJECT_CLASS,
            search_scope=ldap3.BASE,
            attributes=[_POLICY_LOCKOUT],
            size_limit=2,
        )
        if len(rows) == 1 and isinstance(rows[0], dict):
            row_attributes = rows[0].get("attributes")
            if isinstance(row_attributes, Mapping):
                lockout = _values(row_attributes, _POLICY_LOCKOUT)
                if len(lockout) == 1 and _policy_lockout_proven(lockout[0]):
                    enforced = True
    except Exception:
        enforced = None
    cache[policy_dn] = enforced
    return enforced


def _row_policy(
    connection: ldap3.Connection,
    config: LdapConfig,
    request: ResourceListRequest,
    row: object,
    policies: dict[str, bool | None],
) -> bool | None:
    """Prove ppolicy lockout enforcement for one user row; other rows are unknown."""
    if request.resource_type != "user" or config.mode not in {"ldaps", "starttls"}:
        return None
    if not isinstance(row, dict):
        return None
    attributes = row.get("attributes")
    return _policy_enforced(
        connection, config, attributes if isinstance(attributes, Mapping) else None, policies
    )


def _scan(
    connection: ldap3.Connection, config: LdapConfig, request: ResourceListRequest
) -> list[ResourceObject]:
    context = _ad_context(connection) if config.dialect == "active_directory" else None
    policies: dict[str, bool | None] = {}
    cookie = b""
    objects: list[ResourceObject] = []
    for _ in range(_MAX_PAGES):
        response = _search(
            connection,
            config.base_dn,
            _filter(config, request.resource_type, request.query),
            search_scope=ldap3.SUBTREE,
            attributes=_attributes(config, request.resource_type),
            paged_size=_PAGE_SIZE,
            paged_cookie=cookie,
            paged_criticality=True,
            size_limit=0,
        )
        if len(response) > _PAGE_SIZE or len(objects) + len(response) > _MAX_ROWS:
            raise ResourceError("unavailable")
        # Capture the paged cookie before any secondary policy read overwrites
        # the connection result.
        cookie = _cookie(connection)
        observed_at = datetime.now(UTC)
        for row in response:
            objects.append(
                observed_resource(
                    row,
                    config,
                    request.source_id,
                    request.resource_type,
                    observed_at,
                    context=context,
                    policy_enforced=_row_policy(connection, config, request, row, policies),
                )
            )
        if not cookie:
            break
    else:
        raise ResourceError("unavailable")
    objects.sort(key=lambda item: item.ref.external_id)
    if len({item.ref.external_id for item in objects}) != len(objects):
        raise ResourceError("invalid_provider_response")
    return objects


def _context(config: LdapConfig, request: ResourceListRequest, endpoint: str) -> str:
    data = [
        config.model_dump(mode="json"),
        str(request.source_id),
        request.resource_type,
        request.query,
        endpoint,
    ]
    return hashlib.sha256(
        json.dumps(data, sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()


def _snapshot(objects: list[ResourceObject]) -> str:
    data = [[item.ref.external_id, item.version] for item in objects]
    return hashlib.sha256(json.dumps(data, separators=(",", ":")).encode()).hexdigest()


def _cursor(payload: dict[str, str], password: str) -> str:
    data = json.dumps(payload, sort_keys=True, separators=(",", ":")).encode()
    key = hmac.digest(password.encode(), b"urm.ldap.resource.cursor.v1", "sha256")
    token = base64.urlsafe_b64encode(data + hmac.digest(key, data, "sha256")).decode().rstrip("=")
    if len(token) > _MAX_CURSOR_LENGTH:
        raise ResourceError("unavailable")
    return token


def _parse_cursor(token: str, password: str) -> dict[str, str]:
    try:
        if len(token) > _MAX_CURSOR_LENGTH:
            raise ValueError
        raw = base64.b64decode(token + "=" * (-len(token) % 4), altchars=b"-_", validate=True)
        if base64.urlsafe_b64encode(raw).decode().rstrip("=") != token:
            raise ValueError
        data, signature = raw[:-32], raw[-32:]
        key = hmac.digest(password.encode(), b"urm.ldap.resource.cursor.v1", "sha256")
        if not hmac.compare_digest(signature, hmac.digest(key, data, "sha256")):
            raise ValueError
        payload = json.loads(data)
        if (
            not isinstance(payload, dict)
            or set(payload) != {"context", "snapshot", "anchor"}
            or any(not isinstance(value, str) for value in payload.values())
        ):
            raise ValueError
        return payload
    except (ValueError, TypeError) as exc:
        raise ResourceError("invalid_cursor") from exc


def _list_sync(config: LdapConfig, password: str, request: ResourceListRequest) -> ResourcePage:
    connection = _connect(config, password)
    try:
        endpoint = _endpoint(connection)
        context = _context(config, request, endpoint)
        payload = _parse_cursor(request.cursor, password) if request.cursor else None
        if payload is not None and payload["context"] != context:
            raise ResourceError("invalid_cursor")
        objects = _scan(connection, config, request)
        snapshot = _snapshot(objects)
        start = 0
        if payload is not None:
            if payload["snapshot"] != snapshot or any(item.version is None for item in objects):
                raise ResourceError("invalid_cursor")
            anchors = [
                index
                for index, item in enumerate(objects)
                if item.ref.external_id == payload["anchor"]
            ]
            if len(anchors) != 1:
                raise ResourceError("invalid_cursor")
            start = anchors[0] + 1
        items = objects[start : start + request.limit]
        next_cursor = None
        if start + len(items) < len(objects):
            if any(item.version is None for item in objects):
                raise ResourceError("unavailable")
            next_cursor = _cursor(
                {"context": context, "snapshot": snapshot, "anchor": items[-1].ref.external_id},
                password,
            )
        return ResourcePage(
            items=tuple(items),
            next_cursor=next_cursor,
            freshness=ResourceFreshness(origin="live", observed_at=datetime.now(UTC)),
        )
    finally:
        _unbind(connection)


def _get_sync(config: LdapConfig, password: str, request: ResourceGetRequest) -> ResourceObject:
    ref = request.ref
    try:
        identifier = UUID(ref.external_id)
        if identifier.int == 0 or str(identifier) != ref.external_id:
            raise ValueError
    except ValueError as exc:
        raise ResourceError("invalid_request") from exc
    identity = "objectGUID" if config.dialect == "active_directory" else "entryUUID"
    literal = (
        escape_bytes(identifier.bytes_le)
        if config.dialect == "active_directory"
        else str(identifier)
    )
    ldap_filter = f"(&{_filter(config, ref.resource_type)}({identity}={literal}))"
    connection = _connect(config, password)
    try:
        context = _ad_context(connection) if config.dialect == "active_directory" else None
        rows = _search(
            connection,
            config.base_dn,
            ldap_filter,
            search_scope=ldap3.SUBTREE,
            attributes=_attributes(config, ref.resource_type),
            size_limit=2,
        )
        if not rows:
            raise ResourceError("not_found")
        if len(rows) != 1:
            raise ResourceError("conflict")
        policy = None
        if ref.resource_type == "user" and config.mode in {"ldaps", "starttls"}:
            row_attributes = rows[0].get("attributes") if isinstance(rows[0], dict) else None
            policy = _policy_enforced(
                connection,
                config,
                row_attributes if isinstance(row_attributes, Mapping) else None,
                {},
            )
        result = observed_resource(
            rows[0],
            config,
            ref.source_id,
            ref.resource_type,
            datetime.now(UTC),
            context=context,
            policy_enforced=policy,
        )
        if result.ref != ref:
            raise ResourceError("invalid_provider_response")
        return result
    finally:
        _unbind(connection)


def _probe_sync(config: LdapConfig, password: str) -> ResourceProbeResult:
    # Reuse the native DN parser, without importing the mutation module during plugin loading.
    from urm_directory_ldap.group_ou import _dn_parts  # noqa: PLC0415

    connection = _connect(config, password)
    try:
        rows = _search(
            connection,
            config.base_dn,
            _ANY_OBJECT_CLASS,
            search_scope=ldap3.BASE,
            attributes=["objectClass"],
            size_limit=2,
        )
        if (
            len(rows) != 1
            or not isinstance(rows[0].get("dn"), str)
            or _dn_parts(rows[0]["dn"]) != _dn_parts(config.base_dn)
            or not isinstance(rows[0].get("attributes"), Mapping)
            or any(not isinstance(key, str) for key in rows[0]["attributes"])
            or not _strings(rows[0]["attributes"], "objectClass")
        ):
            raise ResourceError("unavailable")
        return ResourceProbeResult(
            freshness=ResourceFreshness(origin="live", observed_at=datetime.now(UTC))
        )
    finally:
        _unbind(connection)


async def resource_read(
    ctx: ActionContext,
    config: LdapConfig,
    request: ResourceListRequest | ResourceGetRequest | ResourceProbeRequest,
) -> ResourcePage | ResourceObject | ResourceProbeResult:
    try:
        password = (await ctx.secret(config.bind_password_ref)).get_secret_value()
    except Exception:
        raise ResourceError("invalid_secret") from None
    if not password:
        raise ResourceError("invalid_secret")
    try:
        if isinstance(request, ResourceListRequest):
            return await asyncio.to_thread(_list_sync, config, password, request)
        if isinstance(request, ResourceGetRequest):
            return await asyncio.to_thread(_get_sync, config, password, request)
        return await asyncio.to_thread(_probe_sync, config, password)
    except ResourceError:
        raise
    except LDAPInvalidCredentialsResult:
        raise ResourceError("invalid_secret") from None
    except LDAPInsufficientAccessRightsResult:
        raise ResourceError("permission_denied") from None
    except (TimeoutError, LDAPResponseTimeoutError, LDAPTimeLimitExceededResult):
        raise ResourceError("timeout") from None
    except LDAPOperationResult as exc:
        raise _result_error({"result": exc.result}) from None
    except Exception:
        raise ResourceError("unavailable") from None

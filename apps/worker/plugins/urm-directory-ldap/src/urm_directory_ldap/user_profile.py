"""Private guarded profile mutation; not an action or authorization boundary."""

from __future__ import annotations

from collections.abc import Callable, Mapping
from datetime import UTC, datetime
from typing import Any, Literal, cast
from uuid import UUID

import ldap3
from ldap3.core.exceptions import (
    LDAPOperationResult,
)
from ldap3.utils.conv import escape_bytes, escape_filter_chars

from urm_directory_ldap.group_ou import DirectoryError, _assertion_control, _protect_bind_identity
from urm_directory_ldap.plugin import (
    LdapConfig,
    _ensure_attributes_allowed,
    _ensure_encrypted_channel,
    _ensure_writes_allowed,
)
from urm_directory_ldap.resource_read import (
    _MAX_VALUE_LENGTH,
    _MAX_VALUES,
    _ad_context,
    _attributes,
    _bind_password,
    _call_in_thread,
    _connect,
    _filter,
    _parse_ad_version,
    _result_error,
    _search,
    _unbind,
    observed_resource,
)
from urm_worker.plugins import ActionContext
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceObject,
    ResourceOperationRequest,
    ResourceRef,
    verify_resource_expectations,
)

_FIELDS = {
    "description": "description",
    "telephone_numbers": "telephoneNumber",
    "given_names": "givenName",
    "surnames": "sn",
    "display_names": "displayName",
    "mail_addresses": "mail",
}
_ASSERTION_FAILED = 122
_UNAVAILABLE_CRITICAL_EXTENSION = 12
#: Explicit server refusals that prove the rename/modify did not happen.
_ENTRY_ALREADY_EXISTS = 68
_NOT_ALLOWED_ON_NON_LEAF = 66
#: A rejected password/profile value is a constraint violation: no effect.
_CONSTRAINT_VIOLATION = 19
_MAX_VERSION_LENGTH = 2048


def _managed_identity(config: LdapConfig, ref: ResourceRef, version: str | None) -> UUID:
    """Verify writes and the immutable user target before any secret or I/O."""
    try:
        _ensure_writes_allowed(config)
        _ensure_encrypted_channel(config)
    except Exception:
        raise ResourceError("permission_denied") from None
    try:
        identifier = UUID(ref.external_id)
        if (
            identifier.int == 0
            or str(identifier) != ref.external_id
            or ref.resource_type != "user"
            or not isinstance(version, str)
            or not version
            or len(version) > _MAX_VERSION_LENGTH
        ):
            raise ValueError
        return identifier
    except Exception:
        raise ResourceError("invalid_request") from None


def _requested_profile(values: Mapping[str, object]) -> dict[str, list[str]]:
    """Validate the requested fields and map them to their LDAP attribute names."""
    if not values or any(key not in _FIELDS for key in values):
        raise ValueError
    mapped: dict[str, list[str]] = {}
    for key, value in values.items():
        if (
            not isinstance(value, list)
            or len(value) > _MAX_VALUES
            or any(
                not isinstance(item, str) or not item or len(item) > _MAX_VALUE_LENGTH
                for item in value
            )
            or len(value) != len(set(value))
        ):
            raise ValueError
        mapped[_FIELDS[key]] = list(value)
    return mapped


def _observed_version(version: str | None) -> None:
    """An observed write addresses exactly one AD version, and it must parse."""
    if not isinstance(version, str):
        raise ValueError
    _parse_ad_version(version)


def _validate(
    config: LdapConfig,
    ref: ResourceRef,
    version: str | None,
    values: Mapping[str, object],
    *,
    mode: Literal["atomic", "observed"] = "atomic",
) -> dict[str, list[str]]:
    _managed_identity(config, ref, version)
    if (mode == "atomic" and config.dialect != "openldap") or (
        mode == "observed" and config.dialect != "active_directory"
    ):
        raise ResourceError("unsupported")
    try:
        mapped = _requested_profile(values)
        _ensure_attributes_allowed(config, mapped)
        # Parse the configured filter before resolving a secret or connecting.
        _filter(config, "user")
        if mode == "observed":
            _observed_version(version)
        return mapped
    except ResourceError:
        raise
    except Exception:
        raise ResourceError("invalid_request") from None


def managed_observe(
    connection: ldap3.Connection,
    config: LdapConfig,
    ref: ResourceRef,
    version: str | None,
) -> ResourceObject:
    """Read the immutable target and refuse a stale version before any effect."""
    try:
        before = _observe(connection, config, ref)
    except ResourceError as failure:
        # A vanished entry and a mismatched identity are definite refusals.
        if failure.code in {"not_found", "identity_mismatch"}:
            raise ResourceError("conflict") from None
        raise
    if before.version != version:
        raise ResourceError("conflict")
    return before


def managed_assertion(config: LdapConfig, ref: ResourceRef, version: str) -> str:
    """Build the critical identity, revision and class assertion for this dialect."""
    identity = "objectGUID" if config.dialect == "active_directory" else "entryUUID"
    revision = "uSNChanged" if config.dialect == "active_directory" else "entryCSN"
    if config.dialect == "active_directory":
        _, native_revision = _parse_ad_version(version)
        value = escape_bytes(UUID(ref.external_id).bytes_le)
        revision_value = escape_filter_chars(native_revision)
    else:
        value = escape_filter_chars(ref.external_id)
        revision_value = escape_filter_chars(version)
    return (
        f"(&({identity}={value})({revision}={revision_value})"
        f"(objectClass={config.dialect_attributes.user_object_class}))"
    )


def protect_bind_identity(
    config: LdapConfig, connection: ldap3.Connection, ref: ResourceRef
) -> None:
    """Refuse an entry that is the configured bind account itself."""
    name = "objectGUID" if config.dialect == "active_directory" else "entryUUID"
    wire = (
        UUID(ref.external_id).bytes_le
        if config.dialect == "active_directory"
        else ref.external_id.encode("ascii")
    )
    try:
        _protect_bind_identity(config, connection, name, wire)
    except DirectoryError as failure:
        if str(failure) == "protected_dn":
            # The target is the configured bind entry: a proved pre-effect
            # refusal. ``conflict`` is the managed boundary's safe-refusal
            # classification; ``invalid_request`` would be recorded as an
            # unknown effect after I/O.
            raise ResourceError("conflict") from None
        raise ResourceError("unavailable") from None


def _observe(connection: ldap3.Connection, config: LdapConfig, ref: ResourceRef) -> ResourceObject:
    context = _ad_context(connection) if config.dialect == "active_directory" else None
    identity, literal = (
        ("objectGUID", escape_bytes(UUID(ref.external_id).bytes_le))
        if config.dialect == "active_directory"
        else ("entryUUID", escape_filter_chars(ref.external_id))
    )
    rows = _search(
        connection,
        config.base_dn,
        f"(&{_filter(config, 'user')}({identity}={literal}))",
        search_scope=ldap3.SUBTREE,
        attributes=_attributes(config, "user"),
        size_limit=2,
    )
    if not rows:
        raise ResourceError("not_found")
    if len(rows) != 1:
        raise ResourceError("conflict")
    result = observed_resource(
        rows[0], config, ref.source_id, "user", datetime.now(UTC), context=context
    )
    if result.ref != ref:
        raise ResourceError("identity_mismatch")
    return result


def _profile_values(resource: ResourceObject, field: str) -> set[str] | None:
    if field in resource.unavailable_fields:
        return None
    value = resource.attributes.get(field)
    if not isinstance(value, list) or any(not isinstance(item, str) for item in value):
        raise ResourceError("invalid_provider_response")
    return {item for item in value if isinstance(item, str)}


def _profile_dn(before: ResourceObject) -> str:
    dn = before.attributes.get("dn")
    if not isinstance(dn, str):
        raise ResourceError("invalid_provider_response")
    return dn


def _assertion_for(config: LdapConfig, ref: ResourceRef, version: str) -> object:
    """The OpenLDAP identity, revision and class assertion guarding this write."""
    ldap_filter = (
        f"(&{_filter(config, 'user')}(entryUUID={escape_filter_chars(ref.external_id)})"
        f"(entryCSN={escape_filter_chars(version)}))"
    )
    try:
        return _assertion_control(ldap_filter)
    except DirectoryError:
        raise ResourceError("invalid_request") from None


def _check_target_fields(mapped: Mapping[str, list[str]], before: ResourceObject) -> None:
    """An emptied protected field needs a readable current value to prove nothing lost."""
    for field, ldap_name in _FIELDS.items():
        if ldap_name in mapped and not mapped[ldap_name] and _profile_values(before, field) is None:
            raise ResourceError("unavailable")


def _changed_fields(mapped: Mapping[str, list[str]], before: ResourceObject) -> tuple[str, ...]:
    return tuple(
        field
        for field, ldap_name in _FIELDS.items()
        if ldap_name in mapped and _profile_values(before, field) != set(mapped[ldap_name])
    )


def _verified_write(
    connection: ldap3.Connection,
    config: LdapConfig,
    ref: ResourceRef,
    version: str,
    mapped: Mapping[str, list[str]],
) -> ResourceObject:
    """A readback proves the update only with a new revision and every written value."""
    try:
        after = _observe(connection, config, ref)
        if (
            not after.version
            or after.version == version
            or any(
                (_profile_values(after, field) or set()) != set(mapped[ldap_name])
                for field, ldap_name in _FIELDS.items()
                if ldap_name in mapped
            )
        ):
            raise ValueError
        return after
    except Exception:
        raise ResourceError("effect_unknown") from None


def _write_sync(  # noqa: PLR0913 - explicit mode and preconditions prevent downgrade
    config: LdapConfig,
    password: str,
    ref: ResourceRef,
    version: str,
    values: Mapping[str, object],
    *,
    mode: Literal["atomic", "observed"] = "atomic",
    request: ResourceOperationRequest | None = None,
) -> tuple[ResourceObject, tuple[str, ...]]:
    mapped = _validate(config, ref, version, values, mode=mode)
    connection = _connect(config, password)
    try:
        if connection.strategy_type != ldap3.SYNC or connection.bound is not True:
            raise ResourceError("unsupported")
        connection.auto_referrals = False
        before = _observe(connection, config, ref)
        if before.version != version:
            raise ResourceError("conflict")
        if request is not None:
            verify_resource_expectations(request, before)
        _check_target_fields(mapped, before)
        changed = _changed_fields(mapped, before)
        if not changed:
            return before, ()
        target = _profile_dn(before)
        control: object | None = None
        if mode == "atomic":
            control = _assertion_for(config, ref, version)
        else:
            # The server resolves this immutable GUID, not the observed mutable DN.
            target = f"<GUID={ref.external_id}>"
        changes: dict[str, Any] = {
            _FIELDS[field]: [(ldap3.MODIFY_REPLACE, mapped[_FIELDS[field]])] for field in changed
        }
        _modify(connection, target, changes, control)
        return _verified_write(connection, config, ref, version, mapped), changed
    finally:
        _unbind(connection)


def _modify(
    connection: ldap3.Connection, dn: str, changes: dict[str, Any], control: object | None
) -> None:
    try:
        # ldap3's modify method is untyped in types-ldap3.
        modify = cast(Callable[..., object], connection.modify)
        ack = modify(dn, changes, controls=[control] if control is not None else None)
    except LDAPOperationResult as exc:
        _check_modify_result(exc.result, False)
        raise ResourceError("effect_unknown") from None
    except Exception:
        raise ResourceError("effect_unknown") from None
    result = connection.result
    code = result.get("result") if isinstance(result, dict) else None
    _check_modify_result(code, ack is True)


def _check_modify_result(code: object, acknowledged: bool) -> None:
    if code in {
        _ASSERTION_FAILED,
        _ENTRY_ALREADY_EXISTS,
        _NOT_ALLOWED_ON_NON_LEAF,
        _CONSTRAINT_VIOLATION,
    }:
        raise ResourceError("conflict") from None
    if code == _UNAVAILABLE_CRITICAL_EXTENSION:
        raise ResourceError("unsupported") from None
    if code in (49, 50):
        raise _result_error({"result": code}) from None
    if not acknowledged or code != 0:
        raise ResourceError("effect_unknown") from None


async def write_profile(
    ctx: ActionContext,
    config: LdapConfig,
    ref: ResourceRef,
    version: str | None,
    values: Mapping[str, object],
) -> tuple[ResourceObject, tuple[str, ...]]:
    """Perform an OpenLDAP assertion-guarded write after the caller authorizes it."""
    return await _run(ctx, config, ref, version, values, mode="atomic")


async def write_profile_observed(  # noqa: PLR0913, PLR0917 - request carries observed expectations
    ctx: ActionContext,
    config: LdapConfig,
    ref: ResourceRef,
    version: str | None,
    values: Mapping[str, object],
    request: ResourceOperationRequest | None = None,
) -> tuple[ResourceObject, tuple[str, ...]]:
    """Use AD GUID addressing without CAS; caller owns authorization and serialization."""
    return await _run(ctx, config, ref, version, values, mode="observed", request=request)


async def _run(  # noqa: PLR0913 - explicit mode is selected before secret resolution
    ctx: ActionContext,
    config: LdapConfig,
    ref: ResourceRef,
    version: str | None,
    values: Mapping[str, object],
    *,
    mode: Literal["atomic", "observed"],
    request: ResourceOperationRequest | None = None,
) -> tuple[ResourceObject, tuple[str, ...]]:
    _validate(config, ref, version, values, mode=mode)
    assert version is not None
    password = await _bind_password(ctx, config)
    return await _call_in_thread(
        lambda: _write_sync(config, password, ref, version, values, mode=mode, request=request)
    )

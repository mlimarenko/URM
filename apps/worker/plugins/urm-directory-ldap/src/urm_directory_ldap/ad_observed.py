"""Observed AD writes: explicit non-atomic move, rename, delete, state, password.

AD LDAP does not expose the RFC 4528 assertion control, so these operations
cannot claim a native conditional write. The caller opts in through the
source's ``allow_observed_writes`` and the operation's ``observed_write``
guarantee. Before the effect the same immutable ``objectGUID`` and the exact
version are read; after the effect the same identity is read back. A concurrent
external writer between the read and the effect remains possible and is
reported by the plan as ``external_writer_race``, never as ``backend_atomic``.
"""

from __future__ import annotations

from collections.abc import Callable, Mapping
from typing import Any, Literal, cast

import ldap3
from ldap3.core.exceptions import (
    LDAPInsufficientAccessRightsResult,
    LDAPInvalidCredentialsResult,
    LDAPOperationResult,
)
from ldap3.utils.dn import escape_rdn

from urm_directory_ldap.effect_phase import EffectPhase
from urm_directory_ldap.group_managed import _observe
from urm_directory_ldap.group_ou import _dn_parts
from urm_directory_ldap.plugin import (
    LdapConfig,
    _build_tls,
    _encoded_password,
    _ensure_encrypted_channel,
    _ensure_writes_allowed,
    _parent_dn,
)
from urm_directory_ldap.resource_read import _connect, _search, _unbind
from urm_directory_ldap.user_profile import _observe as _observe_user
from urm_directory_ldap.user_profile import protect_bind_identity
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceObject,
    ResourceObjectTarget,
    ResourceOperationRequest,
    ResourceRef,
)

ResourceType = Literal["user", "group", "ou"]
_DISABLED_BIT = 0x2
_USER_ACCOUNT_CONTROL = "userAccountControl"
_LOCKOUT_TIME = "lockoutTime"
_UNICODE_PWD = "unicodePwd"
_MAX_NAME_LENGTH = 256
_MAX_PASSWORD_LENGTH = 1024
_MAX_VERSION_LENGTH = 2048
_MAX_DESCRIPTION_VALUES = 64


def _guard(config: LdapConfig) -> None:
    try:
        _ensure_writes_allowed(config)
        _ensure_encrypted_channel(config)
    except Exception:
        raise ResourceError("permission_denied") from None


def _error(code: object) -> ResourceError:  # noqa: PLR0911 - one branch per LDAP outcome
    if type(code) is not int:
        return ResourceError("effect_unknown")
    if code in {49}:
        return ResourceError("invalid_secret")
    if code in {50}:
        return ResourceError("permission_denied")
    if code in {32, 16}:
        return ResourceError("not_found")
    if code in {19, 66}:
        return ResourceError("conflict")
    if code in {53, 10, 12, 80, 81}:
        return ResourceError("effect_unknown")
    return ResourceError("effect_unknown")


def _code(connection: ldap3.Connection) -> object:
    result = connection.result
    return result.get("result") if isinstance(result, dict) else None


def _ack(connection: ldap3.Connection, acknowledged: object) -> None:
    code = _code(connection)
    if acknowledged is not True or code != 0:
        raise _error(code)


def _observe_live(
    connection: ldap3.Connection, config: LdapConfig, ref: ResourceRef, resource_type: ResourceType
) -> ResourceObject:
    try:
        if resource_type == "user":
            return _observe_user(connection, config, ref)
        return _observe(connection, config, ref, resource_type)
    except ResourceError:
        raise
    except Exception:
        raise ResourceError("unavailable") from None


def _check_version(before: ResourceObject, version: str) -> None:
    if not before.version or before.version != version:
        raise ResourceError("conflict")


def _object_ref(request: ResourceOperationRequest) -> tuple[ResourceRef, ResourceType]:
    target = request.target
    if not isinstance(target, ResourceObjectTarget):
        raise ResourceError("invalid_request")
    ref = target.ref
    if ref.resource_type not in {"user", "group", "ou"}:
        raise ResourceError("invalid_request")
    return ref, cast(ResourceType, ref.resource_type)


def _dn(before: ResourceObject) -> str:
    dn = before.attributes.get("dn")
    if not isinstance(dn, str) or not dn:
        raise ResourceError("invalid_provider_response")
    return dn


def _name_value(value: object) -> str:
    if not isinstance(value, str) or not value.strip() or len(value) > _MAX_NAME_LENGTH:
        raise ResourceError("invalid_request")
    return value


def _user_account_control(connection: ldap3.Connection, dn: str) -> int:
    rows = _search(
        connection,
        dn,
        "(objectClass=*)",
        search_scope=ldap3.BASE,
        attributes=[_USER_ACCOUNT_CONTROL, _LOCKOUT_TIME],
        size_limit=2,
    )
    if len(rows) != 1:
        raise ResourceError("conflict")
    attributes = rows[0].get("attributes")
    if not isinstance(attributes, Mapping):
        raise ResourceError("invalid_provider_response")
    values = attributes.get(_USER_ACCOUNT_CONTROL)
    if isinstance(values, list):
        values = values[0] if len(values) == 1 else None
    if isinstance(values, str):
        try:
            values = int(values)
        except ValueError:
            raise ResourceError("invalid_provider_response") from None
    if type(values) is not int:
        raise ResourceError("invalid_provider_response")
    return values


def _modify(
    connection: ldap3.Connection, dn: str, changes: Mapping[str, list[tuple[str, list[Any]]]]
) -> None:
    try:
        modify = cast(Callable[..., object], connection.modify)
        acknowledged = modify(dn, dict(changes))
    except (LDAPInvalidCredentialsResult, LDAPInsufficientAccessRightsResult):
        raise
    except LDAPOperationResult as failure:
        raise _error(failure.result) from None
    except Exception:
        raise ResourceError("effect_unknown") from None
    _ack(connection, acknowledged)


def move(  # noqa: PLR0913, PLR0917 - explicit audit inputs
    config: LdapConfig,
    password: str,
    request: ResourceOperationRequest,
    parent_ref: ResourceRef,
    name: str,
    phase: EffectPhase,
) -> ResourceObject:
    """Move one AD object to a new parent and prove the same GUID at the target."""
    _guard(config)
    ref, resource_type = _object_ref(request)
    version = request.preconditions.version
    if not isinstance(version, str) or not version or len(version) > _MAX_VERSION_LENGTH:
        raise ResourceError("invalid_request")
    safe_name = _name_value(name)
    connection = _connect(config, password)
    try:
        source = _observe_live(connection, config, ref, resource_type)
        _check_version(source, version)
        parent = _observe_live(connection, config, parent_ref, "ou")
        source_dn, parent_dn = _dn(source), _dn(parent)
        try:
            source_parts, parent_parts = _dn_parts(source_dn), _dn_parts(parent_dn)
            if (
                source_parts == _dn_parts(config.base_dn)
                or source_dn == parent_dn
                or (
                    len(parent_parts) > len(source_parts)
                    and parent_parts[-len(source_parts) :] == source_parts
                )
            ):
                raise ResourceError("invalid_request")
        except ResourceError:
            raise
        except Exception:
            raise ResourceError("invalid_provider_response") from None
        protect_bind_identity(config, connection, ref)
        rdn = f"{source_parts[0][0]}={escape_rdn(safe_name)}"
        target_dn = f"{rdn},{parent_dn}"
        if _dn_parts(target_dn) == _dn_parts(source_dn):
            raise ResourceError("conflict")
        phase.mark_dispatched()
        try:
            acknowledged = connection.modify_dn(
                source_dn, rdn, delete_old_dn=True, new_superior=parent_dn
            )
        except LDAPOperationResult as failure:
            raise _error(failure.result) from None
        except Exception:
            raise ResourceError("effect_unknown") from None
        _ack(connection, acknowledged)
        try:
            after = _observe_live(connection, config, ref, resource_type)
            after_dn = _dn(after)
            if (
                after.ref != ref
                or not after.version
                or after.version == version
                or _dn_parts(after_dn) != _dn_parts(target_dn)
            ):
                raise ValueError
        except Exception:
            raise ResourceError("effect_unknown") from None
        phase.mark_committed()
        return after
    finally:
        _unbind(connection)


def update_description(  # noqa: PLR0913, PLR0917 - explicit audit inputs
    config: LdapConfig,
    password: str,
    ref: ResourceRef,
    version: str | None,
    description: list[str],
    phase: EffectPhase,
) -> tuple[ResourceObject, tuple[str, ...]]:
    """Replace one AD description and prove the same GUID with the new value."""
    _guard(config)
    if not isinstance(version, str) or not version or len(version) > _MAX_VERSION_LENGTH:
        raise ResourceError("invalid_request")
    if (
        not description
        or len(description) > _MAX_DESCRIPTION_VALUES
        or len(set(description)) != len(description)
    ):
        raise ResourceError("invalid_request")
    resource_type = cast(ResourceType, ref.resource_type)
    connection = _connect(config, password)
    try:
        before = _observe_live(connection, config, ref, resource_type)
        _check_version(before, version)
        if before.attributes.get("description") == description:
            return before, ()
        protect_bind_identity(config, connection, ref)
        dn = _dn(before)
        phase.mark_dispatched()
        _modify(connection, dn, {"description": [(str(ldap3.MODIFY_REPLACE), description)]})
        try:
            after = _observe_live(connection, config, ref, resource_type)
            if (
                after.ref != ref
                or not after.version
                or after.version == version
                or after.attributes.get("description") != description
            ):
                raise ValueError
        except Exception:
            raise ResourceError("effect_unknown") from None
        phase.mark_committed()
        return after, ("description",)
    finally:
        _unbind(connection)


def rename(  # noqa: PLR0913, PLR0917 - explicit audit inputs
    config: LdapConfig,
    password: str,
    ref: ResourceRef,
    version: str | None,
    name: str,
    phase: EffectPhase,
) -> tuple[ResourceObject, tuple[str, ...]]:
    """Rename one AD object in its current parent and prove the same GUID."""
    _guard(config)
    if not isinstance(version, str) or not version or len(version) > _MAX_VERSION_LENGTH:
        raise ResourceError("invalid_request")
    safe_name = _name_value(name)
    resource_type = cast(ResourceType, ref.resource_type)
    connection = _connect(config, password)
    try:
        before = _observe_live(connection, config, ref, resource_type)
        _check_version(before, version)
        if before.attributes.get("name") == safe_name:
            return before, ()
        dn = _dn(before)
        try:
            parts = _dn_parts(dn)
            parent = _parent_dn(dn)
        except Exception:
            raise ResourceError("invalid_provider_response") from None
        if not parent:
            raise ResourceError("invalid_request")
        protect_bind_identity(config, connection, ref)
        rdn = f"{parts[0][0]}={escape_rdn(safe_name)}"
        target_dn = f"{rdn},{parent}"
        phase.mark_dispatched()
        try:
            acknowledged = connection.modify_dn(dn, rdn, delete_old_dn=True, new_superior=parent)
        except LDAPOperationResult as failure:
            raise _error(failure.result) from None
        except Exception:
            raise ResourceError("effect_unknown") from None
        _ack(connection, acknowledged)
        try:
            after = _observe_live(connection, config, ref, resource_type)
            if (
                after.ref != ref
                or not after.version
                or after.version == version
                or after.attributes.get("name") != safe_name
                or _dn_parts(_dn(after)) != _dn_parts(target_dn)
            ):
                raise ValueError
        except Exception:
            raise ResourceError("effect_unknown") from None
        phase.mark_committed()
        return after, ("name",)
    finally:
        _unbind(connection)


def delete(
    config: LdapConfig,
    password: str,
    ref: ResourceRef,
    version: str | None,
    phase: EffectPhase,
) -> None:
    """Delete one AD object and prove the immutable GUID no longer resolves."""
    _guard(config)
    if not isinstance(version, str) or not version or len(version) > _MAX_VERSION_LENGTH:
        raise ResourceError("invalid_request")
    resource_type = cast(ResourceType, ref.resource_type)
    connection = _connect(config, password)
    try:
        before = _observe_live(connection, config, ref, resource_type)
        _check_version(before, version)
        protect_bind_identity(config, connection, ref)
        dn = _dn(before)
        phase.mark_dispatched()
        try:
            delete = cast(Callable[..., object], connection.delete)
            acknowledged = delete(dn)
        except LDAPOperationResult as failure:
            raise _error(failure.result) from None
        except Exception:
            raise ResourceError("effect_unknown") from None
        _ack(connection, acknowledged)
        try:
            _observe_live(connection, config, ref, resource_type)
        except ResourceError as failure:
            if failure.code == "not_found":
                phase.mark_committed()
                return None
            raise ResourceError("effect_unknown") from None
        except Exception:
            raise ResourceError("effect_unknown") from None
        raise ResourceError("effect_unknown")
    finally:
        _unbind(connection)


def apply_state(  # noqa: PLR0913, PLR0917 - explicit audit inputs
    config: LdapConfig,
    password: str,
    ref: ResourceRef,
    version: str | None,
    operation: str,
    values: Mapping[str, object],
    phase: EffectPhase,
) -> tuple[ResourceObject, tuple[str, ...]]:
    """Disable, enable or unlock one AD account with an immutable readback."""
    _guard(config)
    if not isinstance(version, str) or not version or len(version) > _MAX_VERSION_LENGTH:
        raise ResourceError("invalid_request")
    wanted = {
        "disable": ("enabled", False),
        "enable": ("enabled", True),
        "unlock": ("locked", False),
    }
    target = wanted.get(operation)
    if target is None:
        raise ResourceError("invalid_request")
    attribute, desired = target
    if set(values) != {attribute} or values[attribute] is not desired:
        raise ResourceError("invalid_request")
    connection = _connect(config, password)
    try:
        before = _observe_live(connection, config, ref, "user")
        _check_version(before, version)
        if before.attributes.get(attribute) is desired:
            return before, ()
        protect_bind_identity(config, connection, ref)
        dn = _dn(before)
        if operation == "unlock":
            changes = {_LOCKOUT_TIME: [(str(ldap3.MODIFY_REPLACE), ["0"])]}
        else:
            current = _user_account_control(connection, dn)
            updated = current | _DISABLED_BIT if not desired else current & ~_DISABLED_BIT
            changes = {_USER_ACCOUNT_CONTROL: [(str(ldap3.MODIFY_REPLACE), [str(updated)])]}
        phase.mark_dispatched()
        _modify(connection, dn, changes)
        try:
            after = _observe_live(connection, config, ref, "user")
            if (
                after.ref != ref
                or not after.version
                or after.version == version
                or after.attributes.get(attribute) is not desired
            ):
                raise ValueError
        except Exception:
            raise ResourceError("effect_unknown") from None
        phase.mark_committed()
        return after, (attribute,)
    finally:
        _unbind(connection)


def _bind_as_user(config: LdapConfig, dn: str, password: str) -> bool:
    server = ldap3.Server(
        config.hosts[0],
        port=config.port,
        use_ssl=config.mode == "ldaps",
        tls=_build_tls(config) if config.mode != "plain" else None,
        connect_timeout=15,
    )
    connection = ldap3.Connection(
        server,
        user=dn,
        password=password,
        auto_referrals=False,
        receive_timeout=15,
        raise_exceptions=False,
    )
    try:
        return connection.bind() is True and connection.bound is True
    except Exception:
        return False
    finally:
        _unbind(connection)


def reset_password(  # noqa: PLR0913, PLR0917 - explicit audit inputs
    config: LdapConfig,
    password: str,
    ref: ResourceRef,
    version: str | None,
    new_password: str,
    phase: EffectPhase,
) -> tuple[ResourceObject, tuple[str, ...]]:
    """Replace an AD password over the encrypted channel and prove a user bind."""
    _guard(config)
    if not isinstance(version, str) or not version or len(version) > _MAX_VERSION_LENGTH:
        raise ResourceError("invalid_request")
    if config.mode not in {"ldaps", "starttls"}:
        raise ResourceError("permission_denied")
    if not new_password or len(new_password) > _MAX_PASSWORD_LENGTH:
        raise ResourceError("invalid_request")
    connection = _connect(config, password)
    try:
        before = _observe_live(connection, config, ref, "user")
        _check_version(before, version)
        protect_bind_identity(config, connection, ref)
        dn = _dn(before)
        encoded = _encoded_password(config.dialect_attributes.password_mechanism, new_password)
        phase.mark_dispatched()
        _modify(connection, dn, {_UNICODE_PWD: [(str(ldap3.MODIFY_REPLACE), [encoded])]})
        try:
            after = _observe_live(connection, config, ref, "user")
            if after.ref != ref or not after.version or after.version == version:
                raise ValueError
        except Exception:
            raise ResourceError("effect_unknown") from None
        if not _bind_as_user(config, dn, new_password):
            raise ResourceError("effect_unknown")
        phase.mark_committed()
        return after, ("password",)
    finally:
        _unbind(connection)


__all__ = [
    "apply_state",
    "delete",
    "move",
    "rename",
    "reset_password",
    "update_description",
]

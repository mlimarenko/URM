"""Managed same-parent rename of a user; not an action or authorization boundary.

The canonical resource runtime owns the lease, the pinned provider and the
exact version. This module rechecks that target once more, performs exactly one
``ModifyDN`` guarded by a critical assertion on the immutable identity, the
entry revision and the user class, then proves the outcome by reading the same
identity back. A lost acknowledgement or an unprovable readback stays
``effect_unknown`` and is never retried; move and destination policy are out of
scope.
"""

from __future__ import annotations

from collections.abc import Callable, Mapping
from typing import cast

import ldap3
from ldap3.core.exceptions import (
    LDAPOperationResult,
)
from ldap3.utils.dn import escape_rdn

from urm_directory_ldap.group_ou import (
    DirectoryError,
    _assertion_control,
    _dn_parts,
    _prepare,
    _root,
)
from urm_directory_ldap.plugin import _LOGIN_PATTERN, LdapConfig, _parent_dn, _validated_text
from urm_directory_ldap.resource_read import (
    _bind_password,
    _call_in_thread,
    _connect,
    _filter,
    _unbind,
)
from urm_directory_ldap.user_profile import (
    _check_modify_result,
    _managed_identity,
    _observe,
    managed_assertion,
    managed_observe,
    protect_bind_identity,
)
from urm_worker.plugins import ActionContext
from urm_worker.plugins.resources import ResourceError, ResourceObject, ResourceRef

_ASSERTION_UNSUPPORTED = "assertion_unsupported"
_UNSUPPORTED_CONNECTION = "unsupported_connection"


def _rename_value(
    config: LdapConfig,
    ref: ResourceRef,
    version: str | None,
    values: Mapping[str, object],
) -> str:
    """Validate the immutable target and the requested RDN value before I/O."""
    _managed_identity(config, ref, version)
    attrs = config.dialect_attributes
    # The descriptor renames the naming value itself. A dialect whose RDN is
    # not filled from that value (AD ``cn``) cannot express it.
    if config.dialect != "openldap" or not attrs.user_rdn_uses_login:
        raise ResourceError("unsupported")
    try:
        if set(values) != {"name"} or not isinstance(values["name"], str):
            raise ValueError
        name = _validated_text(values["name"], "name")
        if not _LOGIN_PATTERN.fullmatch(name):
            raise ValueError
        # Parse the configured filter before resolving a secret or connecting.
        _filter(config, "user")
    except ResourceError:
        raise
    except Exception:
        raise ResourceError("invalid_request") from None
    return name


def _current_name(config: LdapConfig, before: ResourceObject) -> tuple[str, str]:
    """Return the observed DN and the naming value that its RDN carries."""
    dn = before.attributes.get("dn")
    name = before.attributes.get("name")
    logins = before.attributes.get("login_names")
    if not isinstance(dn, str) or not isinstance(name, str) or logins != [name]:
        raise ResourceError("invalid_provider_response")
    try:
        parts = _dn_parts(dn)
    except DirectoryError:
        raise ResourceError("invalid_provider_response") from None
    # A DN whose RDN is not the configured naming attribute cannot be renamed
    # by this mechanism without guessing another dialect.
    if parts[0][0] != config.dialect_attributes.user_rdn_attribute.casefold():
        raise ResourceError("unsupported")
    if parts[0][1] != name.casefold():
        raise ResourceError("invalid_provider_response")
    return dn, name


def _same_parent(config: LdapConfig, dn: str) -> str:
    try:
        if _dn_parts(dn) == _dn_parts(config.base_dn):
            raise ResourceError("invalid_request")
    except DirectoryError:
        raise ResourceError("invalid_provider_response") from None
    parent = _parent_dn(dn)
    if not parent:
        raise ResourceError("invalid_request")
    return parent


def _modify_dn(
    connection: ldap3.Connection, dn: str, rdn: str, parent: str, control: object
) -> None:
    try:
        # ldap3's modify_dn method is untyped in types-ldap3.
        modify_dn = cast(Callable[..., object], connection.modify_dn)
        acknowledged = modify_dn(
            dn,
            rdn,
            delete_old_dn=True,
            new_superior=parent,
            controls=[control],
        )
    except LDAPOperationResult as failure:
        _check_modify_result(failure.result, False)
        raise ResourceError("effect_unknown") from None
    except Exception:
        raise ResourceError("effect_unknown") from None
    code = connection.result.get("result") if isinstance(connection.result, dict) else None
    _check_modify_result(code, acknowledged is True)


def _readback(  # noqa: PLR0913, PLR0917 - explicit outcome proof inputs
    config: LdapConfig,
    connection: ldap3.Connection,
    ref: ResourceRef,
    version: str,
    name: str,
    target_dn: str,
) -> ResourceObject:
    try:
        after = _observe(connection, config, ref)
        after_dn = after.attributes.get("dn")
        if (
            after.ref != ref
            or not after.version
            or after.version == version
            or after.attributes.get("name") != name
            or after.attributes.get("login_names") != [name]
            or not isinstance(after_dn, str)
            or _dn_parts(after_dn) != _dn_parts(target_dn)
        ):
            raise ValueError
    except Exception:
        raise ResourceError("effect_unknown") from None
    return after


def _rename_sync(
    config: LdapConfig,
    password: str,
    ref: ResourceRef,
    version: str,
    values: Mapping[str, object],
) -> tuple[ResourceObject, tuple[str, ...]]:
    name = _rename_value(config, ref, version, values)
    connection = _connect(config, password)
    try:
        try:
            _prepare(connection)
            _root(connection)
        except DirectoryError as failure:
            if str(failure) in {_ASSERTION_UNSUPPORTED, _UNSUPPORTED_CONNECTION}:
                raise ResourceError("unsupported") from None
            raise ResourceError("unavailable") from None
        before = managed_observe(connection, config, ref, version)
        dn, current = _current_name(config, before)
        if current == name:
            return before, ()
        parent = _same_parent(config, dn)
        protect_bind_identity(config, connection, ref)
        try:
            control = _assertion_control(managed_assertion(config, ref, version))
        except DirectoryError:
            raise ResourceError("unsupported") from None
        rdn = f"{config.dialect_attributes.user_rdn_attribute}={escape_rdn(name)}"
        target_dn = f"{rdn},{parent}"
        _modify_dn(connection, dn, rdn, parent, control)
        after = _readback(config, connection, ref, version, name, target_dn)
        return after, ("name",)
    finally:
        _unbind(connection)


def _observed_name(values: Mapping[str, object]) -> str:
    """The single rename value an observed AD rename accepts."""
    if set(values) != {"name"} or not isinstance(values["name"], str):
        raise ResourceError("invalid_request")
    return _validated_text(values["name"], "name")


async def _rename_observed(
    ctx: ActionContext,
    config: LdapConfig,
    ref: ResourceRef,
    version: str | None,
    values: Mapping[str, object],
) -> tuple[ResourceObject, tuple[str, ...]]:
    """Observed AD rename after the request and capability are proved."""
    if not config.allow_observed_writes:
        raise ResourceError("unsupported")
    _managed_identity(config, ref, version)
    assert version is not None
    name = _observed_name(values)
    password = await _bind_password(ctx, config)
    from urm_directory_ldap import ad_observed  # noqa: PLC0415 - avoid cycle
    from urm_directory_ldap.effect_phase import EffectPhase  # noqa: PLC0415

    return await _call_in_thread(
        lambda: ad_observed.rename(config, password, ref, version, name, EffectPhase())
    )


async def rename_user(
    ctx: ActionContext,
    config: LdapConfig,
    ref: ResourceRef,
    version: str | None,
    values: Mapping[str, object],
) -> tuple[ResourceObject, tuple[str, ...]]:
    """Perform the same-parent rename after the runtime authorizes it."""
    if config.dialect == "active_directory":
        return await _rename_observed(ctx, config, ref, version, values)
    _rename_value(config, ref, version, values)
    assert version is not None
    password = await _bind_password(ctx, config)
    return await _call_in_thread(lambda: _rename_sync(config, password, ref, version, values))

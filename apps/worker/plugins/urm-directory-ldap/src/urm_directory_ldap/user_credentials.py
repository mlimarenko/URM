"""Managed credential set/reset; not an authorization boundary.

The canonical resource runtime owns the lease, the pinned provider and the exact
version. The new password is resolved only after the entry, its capability and
its immutable identity have been proved; the write is one atomic ``modify``
guarded by the identity/revision/class assertion. A lost acknowledgement or an
unprovable readback stays ``effect_unknown`` and is never retried. Passwords are
never logged, compared or returned.
"""

from __future__ import annotations

import logging
from collections.abc import Mapping
from typing import Any

import ldap3

from urm_directory_ldap.group_ou import DirectoryError, _assertion_control, _prepare, _root
from urm_directory_ldap.plugin import LdapConfig, _encoded_password
from urm_directory_ldap.resource_read import (
    _bind_password,
    _call_in_thread,
    _connect,
    _filter,
    _unbind,
)
from urm_directory_ldap.user_profile import (
    _managed_identity,
    _modify,
    _observe,
    managed_assertion,
    managed_observe,
    protect_bind_identity,
)
from urm_worker.plugins import ActionContext, SecretRef
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceObject,
    ResourceRef,
)

_LOGGER = logging.getLogger(__name__)
_ASSERTION_UNSUPPORTED = "assertion_unsupported"
_UNSUPPORTED_CONNECTION = "unsupported_connection"
_MAX_PASSWORD_LENGTH = 1024
_SECRET_SCHEME = "secret://"


def validate_credential(
    config: LdapConfig,
    ref: ResourceRef,
    version: str | None,
    values: Mapping[str, object],
) -> str:
    """Validate the immutable target and return the unresolved secret reference."""
    if config.dialect == "active_directory" and not config.allow_observed_writes:
        raise ResourceError("unsupported")
    _managed_identity(config, ref, version)
    try:
        value = values.get("password")
        if (
            set(values) != {"password"}
            or not isinstance(value, str)
            or not value.startswith(_SECRET_SCHEME)
            or not value[len(_SECRET_SCHEME) :].strip()
        ):
            raise ValueError
        # Parse the configured filter before resolving a secret or connecting.
        _filter(config, "user")
    except ResourceError:
        raise
    except Exception:
        raise ResourceError("invalid_request") from None
    return value


def _preflight_sync(config: LdapConfig, password: str, ref: ResourceRef, version: str) -> None:
    """Prove capability, live target and protection before the new password exists."""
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
        if not isinstance(before.attributes.get("dn"), str):
            raise ResourceError("invalid_provider_response")
        protect_bind_identity(config, connection, ref)
        managed_assertion(config, ref, version)
        return None
    finally:
        _unbind(connection)


def _address(before: ResourceObject) -> str:
    dn = before.attributes.get("dn")
    if not isinstance(dn, str):
        raise ResourceError("invalid_provider_response")
    return dn


def _changes(config: LdapConfig, password: str) -> dict[str, Any]:
    mechanism = config.dialect_attributes.password_mechanism
    return {mechanism.attribute: [(ldap3.MODIFY_REPLACE, [_encoded_password(mechanism, password)])]}


def _ldap_result(connection: ldap3.Connection) -> int | None:
    result = connection.result
    value = result.get("result") if isinstance(result, dict) else None
    return value if type(value) is int else None


def _readback(
    config: LdapConfig, connection: ldap3.Connection, ref: ResourceRef, version: str
) -> ResourceObject:
    try:
        after = _observe(connection, config, ref)
    except ResourceError as failure:
        _LOGGER.warning("credential readback stage=observe code=%s", failure.code)
        raise ResourceError("effect_unknown") from None
    except Exception as failure:
        _LOGGER.warning("credential readback stage=observe class=%s", type(failure).__name__)
        raise ResourceError("effect_unknown") from None
    if after.ref != ref:
        _LOGGER.warning("credential readback stage=identity reason=mismatch")
        raise ResourceError("effect_unknown")
    if not after.version:
        _LOGGER.warning("credential readback stage=version reason=absent")
        raise ResourceError("effect_unknown")
    if after.version == version:
        _LOGGER.warning("credential readback stage=version reason=unchanged")
        raise ResourceError("effect_unknown")
    return after


def _apply_sync(
    config: LdapConfig,
    bind_password: str,
    ref: ResourceRef,
    version: str,
    password: str,
) -> tuple[ResourceObject, tuple[str, ...]]:
    connection = _connect(config, bind_password)
    try:
        try:
            _prepare(connection)
            _root(connection)
        except DirectoryError as failure:
            if str(failure) in {_ASSERTION_UNSUPPORTED, _UNSUPPORTED_CONNECTION}:
                raise ResourceError("unsupported") from None
            raise ResourceError("unavailable") from None
        before = managed_observe(connection, config, ref, version)
        address = _address(before)
        protect_bind_identity(config, connection, ref)
        try:
            control = _assertion_control(managed_assertion(config, ref, version))
        except DirectoryError:
            raise ResourceError("unsupported") from None
        try:
            _modify(connection, address, _changes(config, password), control)
        except ResourceError as failure:
            _LOGGER.warning(
                "credential modify stage=modify code=%s ldap_result=%s",
                failure.code,
                _ldap_result(connection),
            )
            raise
        except Exception as failure:
            _LOGGER.warning(
                "credential modify stage=modify class=%s ldap_result=%s",
                type(failure).__name__,
                _ldap_result(connection),
            )
            raise
        after = _readback(config, connection, ref, version)
        return after, ("password",)
    finally:
        _unbind(connection)


async def _new_password(ctx: ActionContext, uri: str) -> str:
    """The replacement secret named by the already validated values."""
    try:
        password = (await ctx.secret(SecretRef(uri))).get_secret_value()
        if not password or len(password) > _MAX_PASSWORD_LENGTH:
            raise ValueError
    except ResourceError:
        raise
    except Exception:
        raise ResourceError("invalid_secret") from None
    return password


async def set_password(
    ctx: ActionContext,
    config: LdapConfig,
    ref: ResourceRef,
    version: str | None,
    values: Mapping[str, object],
) -> tuple[ResourceObject, tuple[str, ...]]:
    """Resolve the new secret only after the target and capability are proved."""
    uri = validate_credential(config, ref, version, values)
    assert version is not None
    bind_password = await _bind_password(ctx, config)
    if config.dialect != "active_directory":
        await _call_in_thread(lambda: _preflight_sync(config, bind_password, ref, version))
    new_password = await _new_password(ctx, uri)
    if config.dialect == "active_directory":
        from urm_directory_ldap import ad_observed  # noqa: PLC0415 - avoid cycle
        from urm_directory_ldap.effect_phase import EffectPhase  # noqa: PLC0415

        return await _call_in_thread(
            lambda: ad_observed.reset_password(
                config, bind_password, ref, version, new_password, EffectPhase()
            )
        )
    return await _call_in_thread(
        lambda: _apply_sync(config, bind_password, ref, version, new_password)
    )

"""Managed account state (enable/disable/unlock); not an authorization boundary.

The canonical resource runtime owns the lease, the pinned provider and the exact
version. A state change is one atomic ``modify`` guarded by the immutable
identity, the entry revision and the user class, followed by a canonical readback
of the same identity. A lost acknowledgement or an unprovable readback stays
``effect_unknown`` and is never retried. The disable/lockout mechanisms are the
dialect data in ``DialectAttributes``; no organization DN or OU is hardcoded.
"""

from __future__ import annotations

import asyncio
from collections.abc import Mapping

import ldap3
from ldap3.core.exceptions import (
    LDAPInsufficientAccessRightsResult,
    LDAPInvalidCredentialsResult,
    LDAPOperationResult,
    LDAPResponseTimeoutError,
    LDAPTimeLimitExceededResult,
)

from urm_directory_ldap.group_ou import (
    DirectoryError,
    _assertion_control,
    _dn_parts,
    _prepare,
    _root,
)
from urm_directory_ldap.plugin import LdapConfig
from urm_directory_ldap.resource_read import (
    _connect,
    _filter,
    _lockout_presence,
    _policy_dn_value,
    _policy_lockout_proven,
    _result_error,
    _search,
    _unbind,
    _values,
)
from urm_directory_ldap.user_profile import (
    _managed_identity,
    _modify,
    _observe,
    managed_assertion,
    managed_observe,
    protect_bind_identity,
)
from urm_worker.plugins import ActionContext
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceObject,
    ResourceRef,
)

_STATE_VALUES: dict[str, tuple[str, bool]] = {
    "disable": ("enabled", False),
    "enable": ("enabled", True),
    "unlock": ("locked", False),
}
_ASSERTION_UNSUPPORTED = "assertion_unsupported"
_UNSUPPORTED_CONNECTION = "unsupported_connection"


def validate_state(
    config: LdapConfig,
    ref: ResourceRef,
    version: str | None,
    operation: str,
    values: Mapping[str, object],
) -> tuple[str, bool]:
    """Validate the immutable target and the requested state before I/O."""
    if config.dialect == "active_directory" and not config.allow_observed_writes:
        raise ResourceError("unsupported")
    _managed_identity(config, ref, version)
    wanted = _STATE_VALUES.get(operation)
    if wanted is None:
        raise ResourceError("invalid_request")
    attribute, desired = wanted
    try:
        if set(values) != {attribute} or values[attribute] is not desired:
            raise ValueError
        # Parse the configured filter before resolving a secret or connecting.
        _filter(config, "user")
    except ResourceError:
        raise
    except Exception:
        raise ResourceError("invalid_request") from None
    return attribute, desired


def _address(before: ResourceObject) -> str:
    dn = before.attributes.get("dn")
    if not isinstance(dn, str):
        raise ResourceError("invalid_provider_response")
    return dn


def _observation_dn(config: LdapConfig, before: ResourceObject) -> str:
    dn = before.attributes.get("dn")
    if not isinstance(dn, str):
        raise ResourceError("invalid_provider_response")
    try:
        if _dn_parts(dn) == _dn_parts(config.base_dn):
            raise ResourceError("invalid_request")
    except DirectoryError:
        raise ResourceError("invalid_provider_response") from None
    return dn


def _read_values(connection: ldap3.Connection, dn: str, name: str) -> list[object]:
    rows = _search(
        connection,
        dn,
        "(objectClass=*)",
        search_scope=ldap3.BASE,
        attributes=[name],
        size_limit=2,
    )
    if len(rows) != 1 or not isinstance(rows[0], dict):
        raise ResourceError("invalid_provider_response")
    returned = rows[0].get("dn")
    if not isinstance(returned, str) or _dn_parts(returned) != _dn_parts(dn):
        raise ResourceError("invalid_provider_response")
    attributes = rows[0].get("attributes")
    if not isinstance(attributes, Mapping) or any(not isinstance(key, str) for key in attributes):
        raise ResourceError("invalid_provider_response")
    return _values(attributes, name)


def _account_state(connection: ldap3.Connection, config: LdapConfig, dn: str) -> dict[str, bool]:
    mechanism = config.dialect_attributes.disable_mechanism
    presence = _lockout_presence(_read_values(connection, dn, mechanism.attribute))
    if presence is None:
        raise ResourceError("invalid_provider_response")
    return {"enabled": not presence, "locked": presence}


def _require_policy(connection: ldap3.Connection, config: LdapConfig, dn: str) -> None:
    """Refuse unless the attached ppolicy proves ``pwdLockout=TRUE``."""
    if config.dialect != "openldap":
        return
    try:
        policy_dn = _policy_dn_value(_read_values(connection, dn, "pwdPolicySubentry"))
        if policy_dn is None:
            raise ValueError
        _dn_parts(policy_dn)
        rows = _search(
            connection,
            policy_dn,
            "(objectClass=*)",
            search_scope=ldap3.BASE,
            attributes=["pwdLockout"],
            size_limit=2,
        )
        if len(rows) != 1 or not isinstance(rows[0], dict):
            raise ValueError
        attributes = rows[0].get("attributes")
        if not isinstance(attributes, Mapping):
            raise ValueError
        values = _values(attributes, "pwdLockout")
        if len(values) != 1 or not _policy_lockout_proven(values[0]):
            raise ValueError
    except Exception:
        raise ResourceError("unsupported") from None


def _with_state(resource: ResourceObject, state: dict[str, bool]) -> ResourceObject:
    """Attach the readback-verified state to a resource after policy proof."""
    return resource.model_copy(
        update={
            "attributes": {
                **resource.attributes,
                "enabled": state["enabled"],
                "locked": state["locked"],
            },
            "unavailable_fields": tuple(
                name for name in resource.unavailable_fields if name not in {"enabled", "locked"}
            ),
        }
    )


def _changes(config: LdapConfig, operation: str) -> dict[str, list[tuple[str, list[str]]]]:
    mechanism = config.dialect_attributes.disable_mechanism
    if operation == "disable":
        return {mechanism.attribute: [(ldap3.MODIFY_REPLACE, [mechanism.disabled_value])]}
    return {mechanism.attribute: [(ldap3.MODIFY_DELETE, [])]}


def _readback(
    config: LdapConfig,
    connection: ldap3.Connection,
    ref: ResourceRef,
    version: str,
    operation: str,
) -> tuple[ResourceObject, dict[str, bool]]:
    attribute, desired = _STATE_VALUES[operation]
    try:
        after = _observe(connection, config, ref)
        if after.ref != ref or not after.version or after.version == version:
            raise ValueError
        dn = _observation_dn(config, after)
        state = _account_state(connection, config, dn)
        if state[attribute] != desired:
            raise ValueError
    except Exception:
        raise ResourceError("effect_unknown") from None
    return after, state


def _apply_sync(  # noqa: PLR0913, PLR0917 - explicit request fields prevent a second model
    config: LdapConfig,
    password: str,
    ref: ResourceRef,
    version: str,
    operation: str,
    values: Mapping[str, object],
) -> tuple[ResourceObject, tuple[str, ...]]:
    attribute, desired = validate_state(config, ref, version, operation, values)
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
        dn = _observation_dn(config, before)
        _require_policy(connection, config, dn)
        state = _account_state(connection, config, dn)
        if state[attribute] == desired:
            return _with_state(before, state), ()
        address = _address(before)
        protect_bind_identity(config, connection, ref)
        try:
            control = _assertion_control(managed_assertion(config, ref, version))
        except DirectoryError:
            raise ResourceError("unsupported") from None
        _modify(connection, address, _changes(config, operation), control)
        after, state = _readback(config, connection, ref, version, operation)
        return _with_state(after, state), (attribute,)
    finally:
        _unbind(connection)


async def apply_state(  # noqa: PLR0913, PLR0917 - mirrors the typed request fields
    ctx: ActionContext,
    config: LdapConfig,
    ref: ResourceRef,
    version: str | None,
    operation: str,
    values: Mapping[str, object],
) -> tuple[ResourceObject, tuple[str, ...]]:
    """Perform the atomic state change after the runtime authorizes it."""
    validate_state(config, ref, version, operation, values)
    assert version is not None
    try:
        password = (await ctx.secret(config.bind_password_ref)).get_secret_value()
        if not password:
            raise ValueError
    except Exception:
        raise ResourceError("invalid_secret") from None
    try:
        if config.dialect == "active_directory":
            from urm_directory_ldap import ad_observed  # noqa: PLC0415 - avoid cycle
            from urm_directory_ldap.effect_phase import EffectPhase  # noqa: PLC0415

            return await asyncio.to_thread(
                ad_observed.apply_state,
                config,
                password,
                ref,
                version,
                operation,
                values,
                EffectPhase(),
            )
        return await asyncio.to_thread(
            _apply_sync, config, password, ref, version, operation, values
        )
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

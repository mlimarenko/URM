"""Managed user create; identity comes from the creating transport.

OpenLDAP uses the critical RFC 4527 post-read of the same Add. AD uses ADWS
``Create`` and only its correlated ``ResourceCreated`` GUID; LDAP Add is never
used as an AD identity fallback. This module keeps only the user fields,
projection and the accepted refusal vocabulary.
"""

from __future__ import annotations

import asyncio
import base64
from collections.abc import Callable, Mapping
from datetime import UTC, datetime
from typing import TYPE_CHECKING, Any, cast
from uuid import UUID

import ldap3
from ldap3.core.exceptions import (
    LDAPOperationResult,
)
from ldap3.utils.conv import escape_filter_chars
from ldap3.utils.dn import escape_rdn
from pydantic import SecretStr

from urm_directory_ldap.add_proof import (
    AddProofError,
    acknowledged_add,
    add_control,
    add_refusal_code,
    proven_add,
)
from urm_directory_ldap.adws_config import AdwsEndpoint
from urm_directory_ldap.adws_create import build_create
from urm_directory_ldap.adws_transport import AdwsTransport
from urm_directory_ldap.effect_phase import EffectPhase, run_effect_async
from urm_directory_ldap.group_ou import DirectoryError, _inside
from urm_directory_ldap.resource_read import (
    _attributes,
    _connect,
    _filter,
    _search,
    _unbind,
    observed_resource,
)
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceErrorCode,
    ResourceFreshness,
    ResourceObject,
    ResourceRef,
)

if TYPE_CHECKING:
    from urm_directory_ldap.plugin import LdapConfig

_ALREADY_EXISTS = 68
_INPUTS = ("login_names", "given_names", "surnames", "mail_addresses")


def _prepare(
    config: LdapConfig, values: Mapping[str, object], password: SecretStr | None
) -> tuple[str, dict[str, Any], list[str]]:
    from urm_directory_ldap.plugin import (  # noqa: PLC0415 - avoid plugin import cycle
        _ensure_encrypted_channel,
        _ensure_writes_allowed,
        _LdapUserCreateValues,
        _user_create_attributes,
        _user_dn,
    )

    try:
        _ensure_writes_allowed(config)
        _ensure_encrypted_channel(config)
    except Exception:
        raise ResourceError("permission_denied") from None
    if config.dialect == "active_directory" and AdwsEndpoint.from_source(config) is None:
        # LDAP Add cannot prove Add-owned identity; without ADWS there is no
        # honest create guarantee, so refuse before any secret or effect.
        raise ResourceError("unsupported")
    if config.dialect != "active_directory" and config.user_create_enabled is not None:
        raise ResourceError("invalid_request")
    if config.dialect == "active_directory" and type(config.user_create_enabled) is not bool:
        raise ResourceError("invalid_request")
    try:
        if set(values) != set(_INPUTS):
            raise ValueError
        parts = []
        for name in _INPUTS:
            item = values[name]
            if not isinstance(item, list) or len(item) != 1 or not isinstance(item[0], str):
                raise ValueError
            parts.append(item[0])
        create = _LdapUserCreateValues(
            source=config,
            login=parts[0],
            given_name=parts[1],
            surname=parts[2],
            mail=parts[3],
            password=password,
        )
        dn = _user_dn(config, create)
        if not _inside(dn, config.base_dn):
            raise ValueError
        _filter(config, "user")
        return (
            dn,
            _user_create_attributes(config.dialect_attributes, create),
            list(config.dialect_attributes.user_create_object_classes),
        )
    except Exception:
        raise ResourceError("invalid_request") from None


def _validate_created(
    resource: ResourceObject, expected: Mapping[str, list[str]]
) -> ResourceObject:
    if (
        UUID(resource.ref.external_id).int == 0
        or not resource.version
        or any(resource.attributes.get(name) != value for name, value in expected.items())
    ):
        raise ValueError
    return resource


def _receipt(
    result: object, config: LdapConfig, source_id: UUID, dn: str, expected: Mapping[str, list[str]]
) -> ResourceObject:
    try:
        record = proven_add(
            config,
            dn=dn,
            result=result,
            ldap_filter=_filter(config, "user"),
            attributes=_attributes(config, "user"),
        )
    except AddProofError:
        raise ResourceError("effect_unknown") from None
    try:
        resource = observed_resource(record, config, source_id, "user", datetime.now(UTC))
        return _validate_created(resource, expected)
    except Exception:
        raise ResourceError("effect_unknown") from None


def _check_visible_login(
    connection: ldap3.Connection, config: LdapConfig, attributes: dict[str, Any]
) -> None:
    # An empty search only excludes visible collisions; LDAP ACLs can hide entries.
    login = attributes[config.dialect_attributes.user_login_attribute][0]
    try:
        collisions = _search(
            connection,
            config.base_dn,
            f"({config.dialect_attributes.user_login_attribute}={escape_filter_chars(login)})",
            search_scope=ldap3.SUBTREE,
            attributes=[config.dialect_attributes.user_login_attribute],
            size_limit=2,
        )
    except Exception:
        raise ResourceError("unavailable") from None
    if collisions:
        raise ResourceError("conflict")


def _adws_create(  # noqa: PLR0913, PLR0917 - explicit create inputs
    config: LdapConfig,
    bind_credential: SecretStr,
    new_password: SecretStr | None,
    source_id: UUID,
    values: Mapping[str, object],
    phase: EffectPhase,
) -> ResourceObject:
    """Create one AD user through ADWS; only the returned GUID is identity."""
    endpoint = AdwsEndpoint.from_source(config)
    if endpoint is None:
        raise ResourceError("unsupported")
    parent = config.user_parent_dn or config.base_dn

    def text(name: str) -> str:
        value = values[name]
        if not isinstance(value, list) or not value:
            raise ResourceError("invalid_request")
        return str(value[0])

    login, given, surname, mail = (text(name) for name in _INPUTS)
    full_name = f"{given} {surname}"
    attributes: dict[str, tuple[str, ...]] = {
        "sAMAccountName": (str(login),),
        "givenName": (str(given),),
        "sn": (str(surname),),
        "mail": (str(mail),),
    }
    if type(config.user_create_enabled) is not bool:
        raise ResourceError("invalid_request")
    if config.user_create_enabled and (new_password is None or not new_password.get_secret_value()):
        raise ResourceError("invalid_secret")
    if new_password is not None and not new_password.get_secret_value():
        raise ResourceError("invalid_secret")
    attributes["userAccountControl"] = ("512" if config.user_create_enabled else "514",)
    types: dict[str, str] = {"userAccountControl": "xsd:string"}
    if new_password is not None:
        # ADWS carries the UTF-16LE quoted password as base64Binary, never as
        # plaintext in the request document.
        password = new_password.get_secret_value()
        encoded = base64.b64encode(f'"{password}"'.encode("utf-16-le")).decode("ascii")
        attributes["unicodePwd"] = (encoded,)
        types["unicodePwd"] = "xsd:base64Binary"
    from urm_directory_ldap.group_managed import _parent_guid  # noqa: PLC0415 - avoid cycle

    connection = _connect(config, bind_credential.get_secret_value())
    try:
        parent_guid = _parent_guid(connection, parent)
    finally:
        _unbind(connection)
    built = build_create(
        "user",
        name=full_name,
        parent_reference=str(parent_guid),
        resource_factory=endpoint.resource_factory,
        attributes=attributes,
        attribute_types=types,
    )
    with AdwsTransport(endpoint, bind_credential) as transport:
        created = transport.create(built, on_dispatch=phase.mark_dispatched)
    guid = str(created.guid)
    dn = f"CN={escape_rdn(full_name)},{parent}"
    return ResourceObject(
        ref=ResourceRef(source_id=source_id, resource_type="user", external_id=guid),
        attributes={
            "id": guid,
            "dn": dn,
            "name": full_name,
            "description": [],
            "object_classes": ["top", "user"],
        },
        version=None,
        freshness=ResourceFreshness(origin="live", observed_at=datetime.now(UTC)),
    )


def _require_sync(connection: ldap3.Connection) -> None:
    """Only an authenticated synchronous connection can carry the post-read proof."""
    if connection.strategy_type != ldap3.SYNC or connection.bound is not True:
        raise ResourceError("unsupported")
    connection.auto_referrals = False


def _expected_inputs(config: LdapConfig, attributes: dict[str, Any]) -> dict[str, list[str]]:
    """The requested input values an Add receipt must echo back."""
    return {
        field: attributes[ldap_name]
        for field, ldap_name in zip(
            _INPUTS,
            (config.dialect_attributes.user_login_attribute, "givenName", "sn", "mail"),
            strict=True,
        )
    }


def _add_error(failure: LDAPOperationResult, phase: EffectPhase) -> ResourceError:
    """A parsed non-zero Add result is the server's atomic refusal; anything else is not."""
    if type(failure.result) is not int or failure.result == 0:
        return ResourceError("effect_unknown")
    refusal = add_refusal_code(failure.result)
    if refusal == "unsupported":
        phase.mark_abort_proven("unsupported")
        return ResourceError("unsupported")
    phase.mark_abort_proven("conflict")
    return ResourceError("conflict")


def _send_add(  # noqa: PLR0913, PLR0917 - one Add request and its phase
    connection: ldap3.Connection,
    dn: str,
    classes: list[str],
    attributes: dict[str, Any],
    control: object,
    phase: EffectPhase,
) -> object:
    try:
        add = cast(Callable[..., object], connection.add)
        return add(dn, object_class=classes, attributes=attributes, controls=[control])
    except LDAPOperationResult as exc:
        raise _add_error(exc, phase) from None
    except Exception:
        raise ResourceError("effect_unknown") from None


def _confirm_add(connection: ldap3.Connection, acknowledged: object, phase: EffectPhase) -> None:
    try:
        acknowledged_add(connection, acknowledged)
    except AddProofError as failure:
        if failure.code not in {"conflict", "unsupported"}:
            raise ResourceError("effect_unknown") from None
        code: ResourceErrorCode = "unsupported" if failure.code == "unsupported" else "conflict"
        phase.mark_abort_proven(code)
        raise ResourceError(code) from None


def _sync(  # noqa: PLR0913, PLR0917 - explicit request and connection inputs
    config: LdapConfig,
    bind_password: str,
    source_id: UUID,
    dn: str,
    attributes: dict[str, Any],
    classes: list[str],
    phase: EffectPhase,
) -> ResourceObject:
    connection = _connect(config, bind_password)
    try:
        _require_sync(connection)
        expected = _expected_inputs(config, attributes)
        _check_visible_login(connection, config, attributes)
        control = add_control(config, _attributes(config, "user"))
        # Mark immediately before the actual Add sendall, after every check and
        # the critical post-read control are ready.
        phase.mark_dispatched()
        acknowledged = _send_add(connection, dn, classes, attributes, control, phase)
        _confirm_add(connection, acknowledged, phase)
        return _receipt(connection.result, config, source_id, dn, expected)
    finally:
        _unbind(connection)


def user_pre_effect_code(failure: BaseException) -> ResourceErrorCode | None:
    """Owning pre-effect mapper for user create failures."""
    if isinstance(failure, AddProofError):
        if failure.code == "unsupported":
            return "unsupported"
        if failure.code == "conflict":
            return "conflict"
        return "effect_unknown"
    if isinstance(failure, DirectoryError):
        from urm_directory_ldap.group_managed import _error  # noqa: PLC0415 - avoid cycle

        return _error(failure.code).code
    return None


async def create_user(  # noqa: PLR0913, PLR0917 - explicit create inputs
    config: LdapConfig,
    source_id: UUID,
    values: Mapping[str, object],
    bind_password: SecretStr,
    password: SecretStr | None = None,
    phase: EffectPhase | None = None,
) -> ResourceObject:
    """Create one user and return only an Add-correlated projection."""
    if (
        not isinstance(source_id, UUID)
        or not isinstance(bind_password, SecretStr)
        or (password is not None and not isinstance(password, SecretStr))
    ):
        raise ResourceError("invalid_request")
    if phase is None:
        return await run_effect_async(
            lambda owned: create_user(
                config, source_id, values, bind_password, password, phase=owned
            ),
            map_pre_effect=user_pre_effect_code,
        )
    if config.dialect == "active_directory":
        _prepare(config, values, password)
        return await asyncio.to_thread(
            _adws_create, config, bind_password, password, source_id, values, phase
        )
    dn, attributes, classes = _prepare(config, values, password)
    return await asyncio.to_thread(
        _sync,
        config,
        bind_password.get_secret_value(),
        source_id,
        dn,
        attributes,
        classes,
        phase,
    )

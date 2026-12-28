"""Private immutable-reference membership writes for the access owner."""

from __future__ import annotations

import asyncio
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from typing import TYPE_CHECKING, Any, cast
from uuid import UUID

import ldap3
from ldap3.core.exceptions import LDAPNoSuchAttributeResult
from ldap3.core.results import (
    RESULT_COMPARE_FALSE,
    RESULT_COMPARE_TRUE,
    RESULT_NO_SUCH_ATTRIBUTE,
)
from ldap3.utils.conv import escape_bytes
from pydantic import ValidationError

from urm_directory_ldap.group_ou import DirectoryError, _dn_parts, _inside
from urm_directory_ldap.identity import decode_identity
from urm_directory_ldap.resource_read import _connect, _filter, _search, _unbind
from urm_directory_ldap.user_profile import _modify
from urm_worker.plugins.capabilities import MembershipWriteOutcome, MembershipWriteRequest
from urm_worker.plugins.resources import ResourceError, ResourceRef

if TYPE_CHECKING:
    from urm_directory_ldap.plugin import LdapConfig
    from urm_worker.plugins.context import ActionContext


@dataclass(frozen=True)
class _Entry:
    dn: str
    classes: list[str]
    members: list[str] | None
    revision: str | None


def _values(raw: Mapping[str, Any], name: str) -> list[bytes]:
    values = [value for key, value in raw.items() if key.casefold() == name.casefold()]
    if len(values) > 1 or (values and not isinstance(values[0], list)):
        raise ResourceError("invalid_provider_response")
    result = values[0] if values else []
    if any(not isinstance(value, bytes) for value in result):
        raise ResourceError("invalid_provider_response")
    return list(result)


def _observe(connection: ldap3.Connection, config: LdapConfig, ref: ResourceRef) -> _Entry:
    identity = "objectGUID"
    revision_attribute = "uSNChanged"
    attributes = [identity, "objectClass", revision_attribute]
    if ref.resource_type == "group":
        attributes.append("member")
    identifier = UUID(ref.external_id)
    literal = escape_bytes(identifier.bytes_le)
    rows = _search(
        connection,
        config.base_dn,
        f"(&{_filter(config, ref.resource_type)}({identity}={literal}))",
        search_scope=ldap3.SUBTREE,
        attributes=attributes,
        size_limit=2,
    )
    if len(rows) != 1:
        raise ResourceError("not_found" if not rows else "conflict")
    row = rows[0]
    raw, dn = row.get("raw_attributes"), row.get("dn")
    if (
        not isinstance(raw, Mapping)
        or not all(isinstance(k, str) for k in raw)
        or not isinstance(dn, str)
    ):
        raise ResourceError("invalid_provider_response")
    try:
        if (
            not _inside(dn, config.base_dn)
            or decode_identity(raw, config.dialect) != ref.external_id
        ):
            raise ValueError
        # An AD ranged response is incomplete; never infer absence from a prefix.
        if any(key.casefold().startswith("member;range=") for key in raw):
            raise ResourceError("unsupported")
        classes = [value.decode("utf-8") for value in _values(raw, "objectClass")]
        member_values = _values(raw, "member")
        members = [value.decode("utf-8") for value in member_values] if member_values else None
        for member in members or []:
            _dn_parts(member)
        revisions = _values(raw, revision_attribute)
        if len(revisions) > 1:
            raise ValueError
        revision = revisions[0].decode("ascii") if revisions else None
    except (ValueError, DirectoryError) as exc:
        raise ResourceError("invalid_provider_response") from exc
    return _Entry(dn, classes, members, revision)


def _compare(connection: ldap3.Connection, target: str, member_dn: str) -> bool:
    try:
        compare = cast(Callable[..., object], connection.compare)
        result = compare(target, "member", member_dn)
        response = connection.result
    except LDAPNoSuchAttributeResult:
        # ldap3 raises this for a group that has never had a member attribute;
        # the directory answered, and the member is absent.
        return False
    except Exception:
        raise ResourceError("unavailable") from None
    if not isinstance(response, dict) or response.get("type") != "compareResponse":
        raise ResourceError("unavailable")
    code = response.get("result")
    if code == RESULT_COMPARE_TRUE and result is True:
        return True
    if code == RESULT_COMPARE_FALSE and result is False:
        return False
    # AD returns noSuchAttribute when the group has never had this attribute.
    # An absent member attribute means the member is not present, not that the
    # directory is unavailable.
    if code == RESULT_NO_SUCH_ATTRIBUTE and result is False:
        return False
    raise ResourceError("unavailable")


def _observe_pair(
    connection: ldap3.Connection, config: LdapConfig, request: MembershipWriteRequest
) -> tuple[_Entry, _Entry]:
    from urm_directory_ldap.plugin import (  # noqa: PLC0415 - entrypoint imports this module lazily
        _classify_group_object_classes,
        _group_membership_support,
    )

    user = _observe(connection, config, request.member_ref)
    group = _observe(connection, config, request.group_ref)
    classes = _classify_group_object_classes({"objectClass": group.classes})
    if _group_membership_support(classes, dialect=config.dialect) != "member_dn":
        raise ResourceError("unsupported")
    return user, group


def _predicate(
    connection: ldap3.Connection, config: LdapConfig, request: MembershipWriteRequest
) -> tuple[_Entry, _Entry, bool]:
    user, group = _observe_pair(connection, config, request)
    if not group.revision:
        raise ResourceError("unavailable")
    target = f"<GUID={request.group_ref.external_id}>"
    present = _compare(connection, target, user.dn)
    try:
        user_after, group_after = _observe_pair(connection, config, request)
    except ResourceError as exc:
        if exc.code in {"not_found", "invalid_provider_response", "conflict"}:
            raise ResourceError("conflict") from exc
        raise
    if (
        _dn_parts(user.dn) != _dn_parts(user_after.dn)
        or _dn_parts(group.dn) != _dn_parts(group_after.dn)
        or group.revision != group_after.revision
    ):
        raise ResourceError("conflict")
    return user_after, group_after, present


def _require_identity_addressing(config: LdapConfig) -> None:
    if config.dialect != "active_directory":
        raise ResourceError("unsupported")


def _write_sync(
    config: LdapConfig, password: str, request: MembershipWriteRequest
) -> MembershipWriteOutcome:
    _require_identity_addressing(config)
    connection = _connect(config, password)
    try:
        if connection.strategy_type != ldap3.SYNC or connection.bound is not True:
            raise ResourceError("unsupported")
        # ldap3 otherwise synthesizes missing attributes and may automatically
        # assemble ranged responses, obscuring whether the server supplied them.
        connection.empty_attributes = False
        connection.auto_range = False
        user, group, present = _predicate(connection, config, request)
        desired = request.kind == "apply"
        if present == desired:
            return MembershipWriteOutcome(changed=False)
        target = f"<GUID={request.group_ref.external_id}>"
        value = f"<GUID={request.member_ref.external_id}>"
        operation = ldap3.MODIFY_ADD if desired else ldap3.MODIFY_DELETE
        try:
            _modify(connection, target, {"member": [(operation, [value])]}, None)
        except ResourceError as exc:
            if exc.code == "conflict":
                raise ResourceError("effect_unknown") from exc
            raise
        try:
            user_after, group_after, present_after = _predicate(connection, config, request)
            if (
                _dn_parts(user.dn) != _dn_parts(user_after.dn)
                or _dn_parts(group.dn) != _dn_parts(group_after.dn)
                or present_after != desired
            ):
                raise ValueError
        except Exception:
            raise ResourceError("effect_unknown") from None
        return MembershipWriteOutcome(changed=True)
    finally:
        _unbind(connection)


async def membership_write(
    ctx: ActionContext, config: LdapConfig, request: MembershipWriteRequest
) -> MembershipWriteOutcome:
    from urm_directory_ldap.plugin import (  # noqa: PLC0415
        _ensure_encrypted_channel,
        _ensure_writes_allowed,
    )

    try:
        request = MembershipWriteRequest.model_validate(request.model_dump())
    except (ValidationError, AttributeError) as exc:
        raise ResourceError("invalid_request") from exc
    _ensure_writes_allowed(config)
    _ensure_encrypted_channel(config)
    if config.dialect == "openldap":
        from urm_directory_ldap.membership_openldap import (  # noqa: PLC0415 - avoid cycle
            validate_config,
            write,
        )

        validate_config(config)
        return await write(ctx, config, request)
    _require_identity_addressing(config)
    secret = await ctx.secret(config.bind_password_ref)
    return await asyncio.to_thread(_write_sync, config, secret.get_secret_value(), request)

"""Transactional OpenLDAP membership writes for the access owner.

An OpenLDAP grant is addressed by immutable ``entryUUID`` only. One RFC 5805
transaction first queues empty ``Modify`` operations with critical RFC 4528
assertions for the participant and the group, then the real membership change
without an assertion on that request. The assertion on a real ``Modify`` makes
the ``memberOf`` overlay skip its update, so both assertions must be separate
preceding operations in the same transaction.

Only explicitly opted-in sources are writable. ``groupOfNames`` and dual
``posixGroup`` + ``extensibleObject`` groups with consistent ``member`` and
``memberUid`` mirrors are supported; everything else is refused before any
effect. Success is proven only by reading back both immutable identities, the
membership mirrors and, for ``groupOfNames``, ``memberOf``.
"""

from __future__ import annotations

import asyncio
from collections.abc import Mapping
from dataclasses import dataclass
from typing import TYPE_CHECKING, Any, Literal
from uuid import UUID

import ldap3
from ldap3.core.exceptions import (
    LDAPInsufficientAccessRightsResult,
    LDAPInvalidCredentialsResult,
    LDAPOperationResult,
    LDAPResponseTimeoutError,
    LDAPTimeLimitExceededResult,
)
from ldap3.operation.modify import modify_operation
from ldap3.utils.conv import escape_filter_chars
from pydantic import ValidationError

from urm_directory_ldap import managed_move
from urm_directory_ldap.group_ou import (
    DirectoryError,
    _assertion_control,
    _dn_parts,
    _inside,
    _prepare,
    _root,
)
from urm_directory_ldap.identity import decode_identity
from urm_directory_ldap.resource_read import (
    _bind_password,
    _connect,
    _filter,
    _result_error,
    _search,
    _unbind,
)
from urm_worker.plugins.capabilities import MembershipWriteOutcome, MembershipWriteRequest
from urm_worker.plugins.resources import ResourceError, ResourceRef

if TYPE_CHECKING:
    from urm_directory_ldap.plugin import LdapConfig
    from urm_worker.plugins.context import ActionContext

_USER_CLASS = "inetOrgPerson"
_GROUP_OF_NAMES = "groupOfNames"
_POSIX_GROUP = "posixGroup"
_EXTENSIBLE_OBJECT = "extensibleObject"
_GroupModel = Literal["group_of_names", "dual_posix"]


@dataclass(frozen=True)
class _Entry:
    dn: str
    identity: str
    revision: str
    classes: tuple[str, ...]
    members: tuple[str, ...]
    member_uids: tuple[str, ...]
    uid: str | None
    gid: str | None
    member_of: tuple[str, ...]


@dataclass(frozen=True)
class _GroupPlan:
    model: _GroupModel
    group_of_names: bool
    mirror: bool


@dataclass(frozen=True)
class _Target:
    user: _Entry
    group: _Entry
    uid: str | None
    plan: _GroupPlan
    desired: bool


def validate_config(config: LdapConfig) -> None:
    """Require the explicit opt-in and bounded source scopes before any secret."""
    if config.dialect != "openldap" or not config.openldap_transactional_memberships:
        raise ResourceError("unsupported")
    if config.mode not in ("ldaps", "starttls"):
        raise ResourceError("unsupported")
    if not config.allow_writes:
        raise ResourceError("permission_denied")
    try:
        base = _dn_parts(config.base_dn)
    except DirectoryError:
        raise ResourceError("invalid_request") from None
    for parent in (config.user_parent_dn, config.group_parent_dn):
        if parent is None or not parent.strip():
            raise ResourceError("unsupported")
        try:
            parts = _dn_parts(parent.strip())
        except DirectoryError:
            raise ResourceError("invalid_request") from None
        if not _is_below(parts, base):
            raise ResourceError("invalid_request")


def _is_below(
    child: tuple[tuple[str, str, str], ...],
    parent: tuple[tuple[str, str, str], ...],
) -> bool:
    return len(child) > len(parent) and child[-len(parent) :] == parent


def _values(raw: Mapping[str, Any], name: str) -> list[bytes]:
    values = [value for key, value in raw.items() if key.casefold() == name.casefold()]
    if len(values) > 1 or (values and not isinstance(values[0], list)):
        raise ResourceError("invalid_provider_response")
    result = values[0] if values else []
    if any(not isinstance(value, bytes) for value in result):
        raise ResourceError("invalid_provider_response")
    return list(result)


def _texts(raw: Mapping[str, Any], name: str, *, allow_empty: bool = False) -> list[str]:
    result: list[str] = []
    for value in _values(raw, name):
        if not allow_empty and not value:
            raise ResourceError("invalid_provider_response")
        try:
            result.append(value.decode("utf-8"))
        except UnicodeDecodeError:
            raise ResourceError("invalid_provider_response") from None
    return result


def _single(raw: Mapping[str, Any], name: str) -> str | None:
    values = _texts(raw, name)
    if len(values) > 1:
        raise ResourceError("invalid_provider_response")
    return values[0] if values else None


def _parse_dn(value: str) -> tuple[tuple[str, str, str], ...]:
    try:
        return _dn_parts(value)
    except DirectoryError:
        raise ResourceError("invalid_provider_response") from None


def _observe(  # noqa: PLR0912 - one complete immutable read
    connection: ldap3.Connection, config: LdapConfig, ref: ResourceRef
) -> _Entry:
    attributes = ["entryUUID", "entryCSN", "objectClass"]
    if ref.resource_type == "user":
        attributes.extend(["uid", "gidNumber", "memberOf"])
    else:
        attributes.extend(["member", "memberUid", "gidNumber"])
    literal = escape_filter_chars(ref.external_id)
    rows = _search(
        connection,
        config.base_dn,
        f"(&{_filter(config, ref.resource_type)}(entryUUID={literal}))",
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
        or not all(isinstance(key, str) for key in raw)
        or not isinstance(dn, str)
    ):
        raise ResourceError("invalid_provider_response")
    if any(key.casefold().startswith("member;range=") for key in raw):
        raise ResourceError("unsupported")
    try:
        if not _inside(dn, config.base_dn) or decode_identity(raw, "openldap") != ref.external_id:
            raise ValueError
    except (ValueError, DirectoryError):
        raise ResourceError("invalid_provider_response") from None
    revisions = _texts(raw, "entryCSN")
    if len(revisions) != 1:
        raise ResourceError("invalid_provider_response")
    try:
        revisions[0].encode("ascii")
    except UnicodeEncodeError:
        raise ResourceError("invalid_provider_response") from None
    classes = tuple(_texts(raw, "objectClass"))
    if not classes:
        raise ResourceError("invalid_provider_response")
    members: list[str] = []
    member_uids: list[str] = []
    member_of: list[str] = []
    if ref.resource_type == "group":
        members = _texts(raw, "member")
        for value in members:
            _parse_dn(value)
        member_uids = _texts(raw, "memberUid")
    else:
        member_of = _texts(raw, "memberOf")
        for value in member_of:
            _parse_dn(value)
    return _Entry(
        dn=dn,
        identity=ref.external_id,
        revision=revisions[0],
        classes=classes,
        members=tuple(members),
        member_uids=tuple(member_uids),
        uid=_single(raw, "uid") if ref.resource_type == "user" else None,
        gid=_single(raw, "gidNumber"),
        member_of=tuple(member_of),
    )


def _ready_connection(connection: ldap3.Connection) -> None:
    try:
        _prepare(connection)
        _root(connection)
    except DirectoryError as failure:
        if failure.code in {"assertion_unsupported", "unsupported_connection"}:
            raise ResourceError("unsupported") from None
        raise ResourceError("unavailable") from None


def _parent_parts(parent: str | None) -> tuple[tuple[str, str, str], ...]:
    if parent is None or not parent.strip():
        raise ResourceError("unsupported")
    try:
        return _dn_parts(parent.strip())
    except DirectoryError:
        raise ResourceError("invalid_request") from None


def _require_scope(config: LdapConfig, user: _Entry, group: _Entry) -> None:
    try:
        user_parts = _dn_parts(user.dn)
        group_parts = _dn_parts(group.dn)
    except DirectoryError:
        raise ResourceError("invalid_provider_response") from None
    if not _is_below(user_parts, _parent_parts(config.user_parent_dn)):
        raise ResourceError("conflict")
    if not _is_below(group_parts, _parent_parts(config.group_parent_dn)):
        raise ResourceError("conflict")


def _same_dn(left: str, right: str) -> bool:
    try:
        return _dn_parts(left) == _dn_parts(right)
    except DirectoryError:
        return False


def _same_gid(left: str | None, right: str | None) -> bool:
    if left is None or right is None:
        return False
    try:
        return int(left) == int(right)
    except ValueError:
        return left == right


def _plan_group(group: _Entry) -> _GroupPlan:
    folded = {value.casefold() for value in group.classes}
    has_group_of_names = _GROUP_OF_NAMES.casefold() in folded
    has_posix_group = _POSIX_GROUP.casefold() in folded
    has_extensible = _EXTENSIBLE_OBJECT.casefold() in folded
    if has_group_of_names and has_posix_group:
        raise ResourceError("unsupported")
    if has_group_of_names:
        if group.member_uids and not has_extensible:
            raise ResourceError("unsupported")
        mirror = has_extensible and bool(group.member_uids)
        return _GroupPlan(model="group_of_names", group_of_names=True, mirror=mirror)
    if not has_posix_group:
        raise ResourceError("unsupported")
    if not has_extensible or group.gid is None:
        raise ResourceError("unsupported" if not has_extensible else "invalid_provider_response")
    return _GroupPlan(model="dual_posix", group_of_names=False, mirror=True)


def _decode_row_identity(raw: Mapping[str, Any]) -> str:
    try:
        return decode_identity(raw, "openldap")
    except ValueError:
        raise ResourceError("invalid_provider_response") from None


def _entry_uid_from_raw(raw: Mapping[str, Any]) -> str | None:
    values = _texts(raw, "uid")
    if len(values) > 1:
        raise ResourceError("invalid_provider_response")
    return values[0] if values else None


def _resolve_member(connection: ldap3.Connection, dn: str) -> tuple[str, str]:
    try:
        rows = _search(
            connection,
            dn,
            "(objectClass=*)",
            search_scope=ldap3.BASE,
            attributes=["entryUUID", "uid"],
            size_limit=2,
        )
    except ResourceError as failure:
        if failure.code in {"not_found", "unavailable"}:
            raise ResourceError("unsupported") from None
        raise
    if len(rows) != 1:
        raise ResourceError("unsupported")
    raw = rows[0].get("raw_attributes")
    if not isinstance(raw, Mapping) or not all(isinstance(key, str) for key in raw):
        raise ResourceError("unsupported")
    uid = _entry_uid_from_raw(raw)
    if uid is None:
        raise ResourceError("unsupported")
    return _decode_row_identity(raw), uid


def _resolve_uid(
    connection: ldap3.Connection, config: LdapConfig, uid: str
) -> tuple[str, str]:
    try:
        rows = _search(
            connection,
            config.base_dn,
            f"(&(objectClass={_USER_CLASS})(uid={escape_filter_chars(uid)}))",
            search_scope=ldap3.SUBTREE,
            attributes=["entryUUID", "uid"],
            size_limit=2,
        )
    except ResourceError as failure:
        if failure.code in {"not_found", "unavailable"}:
            raise ResourceError("unsupported") from None
        raise
    if len(rows) != 1:
        raise ResourceError("unsupported")
    raw = rows[0].get("raw_attributes")
    if not isinstance(raw, Mapping) or not all(isinstance(key, str) for key in raw):
        raise ResourceError("unsupported")
    actual = _entry_uid_from_raw(raw)
    if actual != uid:
        raise ResourceError("unsupported")
    return _decode_row_identity(raw), actual


def _verify_mirrors(connection: ldap3.Connection, config: LdapConfig, group: _Entry) -> None:
    member_identities: set[str] = set()
    seen_dns: set[str] = set()
    for dn in group.members:
        key = dn.casefold()
        if key in seen_dns:
            continue
        seen_dns.add(key)
        identity, _ = _resolve_member(connection, dn)
        member_identities.add(identity)
    uid_identities: set[str] = set()
    for uid in group.member_uids:
        identity, _ = _resolve_uid(connection, config, uid)
        uid_identities.add(identity)
    if member_identities != uid_identities:
        raise ResourceError("unsupported")


def _target_uid(connection: ldap3.Connection, config: LdapConfig, user: _Entry) -> str:
    if user.uid is None:
        raise ResourceError("unsupported")
    identity, _ = _resolve_uid(connection, config, user.uid)
    if identity != user.identity:
        raise ResourceError("conflict")
    return user.uid


def _matches_dn(values: tuple[str, ...], dn: str) -> list[str]:
    return [value for value in values if _same_dn(value, dn)]


def _build_target(  # noqa: PLR0913, PLR0917 - explicit verified write inputs
    connection: ldap3.Connection,
    config: LdapConfig,
    request: MembershipWriteRequest,
    user: _Entry,
    group: _Entry,
    plan: _GroupPlan,
) -> _Target | MembershipWriteOutcome:
    _require_scope(config, user, group)
    if not plan.mirror and group.member_uids:
        raise ResourceError("unsupported")
    if plan.mirror:
        _verify_mirrors(connection, config, group)
    uid = _target_uid(connection, config, user) if plan.mirror else None
    primary = (
        plan.model == "dual_posix" and _same_gid(user.gid, group.gid)
    )
    member_values = _matches_dn(group.members, user.dn)
    uid_present = uid is not None and any(value == uid for value in group.member_uids)
    if plan.mirror and bool(member_values) != uid_present:
        raise ResourceError("unsupported")
    present = bool(member_values) or (primary if plan.model == "dual_posix" else False)
    desired = request.kind == "apply"
    if desired:
        if present:
            return MembershipWriteOutcome(changed=False)
    else:
        if primary:
            raise ResourceError("conflict")
        if not present:
            return MembershipWriteOutcome(changed=False)
        if plan.group_of_names and not [
            value for value in group.members if not _same_dn(value, user.dn)
        ]:
            raise ResourceError("conflict")
    return _Target(user=user, group=group, uid=uid, plan=plan, desired=desired)


def _assertion_filter(entry: _Entry, object_class: str) -> str:
    identity = escape_filter_chars(entry.identity)
    revision = escape_filter_chars(entry.revision)
    return (
        f"(&(entryUUID={identity})(entryCSN={revision})"
        f"(objectClass={escape_filter_chars(object_class)}))"
    )


def _changes(target: _Target, *, add: bool) -> dict[str, Any]:
    operation = ldap3.MODIFY_ADD if add else ldap3.MODIFY_DELETE
    member_values = (
        [target.user.dn]
        if add
        else _matches_dn(target.group.members, target.user.dn)
    )
    changes: dict[str, Any] = {"member": [(operation, member_values)]}
    if target.plan.mirror:
        assert target.uid is not None
        uid_values = [target.uid] if add else [
            value for value in target.group.member_uids if value == target.uid
        ]
        changes["memberUid"] = [(operation, uid_values)]
    return changes


def _abort_queued(
    connection: ldap3.Connection, identifier: bytes, queued: list[int]
) -> None:
    try:
        receipt = managed_move._txn_end(connection, identifier, queued, commit=False)
    except ResourceError:
        raise ResourceError("effect_unknown") from None
    if receipt.abort_proven:
        raise ResourceError("conflict")
    raise ResourceError("effect_unknown")


def _verify_readback(
    connection: ldap3.Connection,
    config: LdapConfig,
    request: MembershipWriteRequest,
    target: _Target,
) -> None:
    try:
        user_after = _observe(connection, config, request.member_ref)
        group_after = _observe(connection, config, request.group_ref)
        if _dn_parts(user_after.dn) != _dn_parts(target.user.dn):
            raise ValueError
        if _dn_parts(group_after.dn) != _dn_parts(target.group.dn):
            raise ValueError
        if {value.casefold() for value in user_after.classes} != {
            value.casefold() for value in target.user.classes
        }:
            raise ValueError
        if {value.casefold() for value in group_after.classes} != {
            value.casefold() for value in target.group.classes
        }:
            raise ValueError
        if bool(_matches_dn(group_after.members, target.user.dn)) != target.desired:
            raise ValueError
        if target.plan.mirror:
            if target.uid is None:
                raise ValueError
            if (target.uid in group_after.member_uids) != target.desired:
                raise ValueError
        if target.plan.group_of_names and (
            bool(_matches_dn(user_after.member_of, target.group.dn)) != target.desired
        ):
            raise ValueError
    except Exception:
        raise ResourceError("effect_unknown") from None


def _execute(
    connection: ldap3.Connection,
    config: LdapConfig,
    request: MembershipWriteRequest,
    target: _Target,
) -> MembershipWriteOutcome:
    object_class = _GROUP_OF_NAMES if target.plan.group_of_names else _POSIX_GROUP
    try:
        user_assertion = _assertion_control(_assertion_filter(target.user, _USER_CLASS))
        group_assertion = _assertion_control(_assertion_filter(target.group, object_class))
    except DirectoryError:
        raise ResourceError("unsupported") from None
    changes = _changes(target, add=target.desired)
    try:
        user_empty = modify_operation(target.user.dn, {}, auto_encode=True)
        group_empty = modify_operation(target.group.dn, {}, auto_encode=True)
        group_change = modify_operation(target.group.dn, changes, auto_encode=True)
    except Exception:
        raise ResourceError("invalid_provider_response") from None
    identifier = managed_move._txn_start(connection)
    controls = [managed_move._txn_control(identifier)]
    queued: list[int] = []
    try:
        managed_move._queue(
            connection,
            "modifyRequest",
            user_empty,
            [*controls, user_assertion],
            queued,
        )
        managed_move._queue(
            connection,
            "modifyRequest",
            group_empty,
            [*controls, group_assertion],
            queued,
        )
        managed_move._queue(
            connection,
            "modifyRequest",
            group_change,
            [*controls],
            queued,
        )
    except BaseException:
        _abort_queued(connection, identifier, queued)
        raise  # pragma: no cover - _abort_queued always raises
    try:
        receipt = managed_move._txn_end(connection, identifier, queued, commit=True)
    except ResourceError:
        raise ResourceError("effect_unknown") from None
    if not receipt.committed:
        if receipt.abort_proven:
            raise ResourceError("conflict")
        raise ResourceError("effect_unknown")
    _verify_readback(connection, config, request, target)
    return MembershipWriteOutcome(changed=True)


def _directory_error(failure: BaseException) -> ResourceError:  # noqa: PLR0911
    if isinstance(failure, ResourceError):
        return failure
    if isinstance(failure, LDAPInvalidCredentialsResult):
        return ResourceError("invalid_secret")
    if isinstance(failure, LDAPInsufficientAccessRightsResult):
        return ResourceError("permission_denied")
    if isinstance(failure, (TimeoutError, LDAPResponseTimeoutError, LDAPTimeLimitExceededResult)):
        return ResourceError("timeout")
    if isinstance(failure, LDAPOperationResult):
        return _result_error({"result": failure.result})
    if isinstance(failure, DirectoryError):
        if failure.code in {"assertion_unsupported", "unsupported_connection"}:
            return ResourceError("unsupported")
        if failure.code == "assertion_encoding_failed":
            return ResourceError("unsupported")
        return ResourceError("unavailable")
    return ResourceError("unavailable")


def _write_sync(
    config: LdapConfig, password: str, request: MembershipWriteRequest
) -> MembershipWriteOutcome:
    validate_config(config)
    try:
        connection = _connect(config, password)
    except BaseException as failure:
        raise _directory_error(failure) from None
    try:
        _ready_connection(connection)
        user = _observe(connection, config, request.member_ref)
        group = _observe(connection, config, request.group_ref)
        plan = _plan_group(group)
        result = _build_target(connection, config, request, user, group, plan)
        if isinstance(result, MembershipWriteOutcome):
            return result
        return _execute(connection, config, request, result)
    except BaseException as failure:
        raise _directory_error(failure) from None
    finally:
        _unbind(connection)


async def write(
    ctx: ActionContext, config: LdapConfig, request: MembershipWriteRequest
) -> MembershipWriteOutcome:
    validate_config(config)
    try:
        request = MembershipWriteRequest.model_validate(request.model_dump())
    except (ValidationError, AttributeError) as exc:
        raise ResourceError("invalid_request") from exc
    # Refs are canonical UUIDs by MembershipWriteRequest; validate before secret.
    for ref in (request.member_ref, request.group_ref):
        UUID(ref.external_id)
    password = await _bind_password(ctx, config)
    try:
        return await asyncio.to_thread(_write_sync, config, password, request)
    except ResourceError:
        raise
    except asyncio.CancelledError:
        raise ResourceError("effect_unknown") from None
    except BaseException as failure:
        raise _directory_error(failure) from None

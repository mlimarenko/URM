"""Managed OpenLDAP move; one owner for user, group and OU sources.

The canonical runtime authorizes the source object and the destination parent
through the operation's destination grant. This module rechecks both immutable
identities, then performs one RFC 5805 transaction: an empty asserted Modify on
the destination parent (whose operational metadata intentionally changes) and
the child ``ModifyDN`` with the requested name. A single LDAP success is not an
effect; only a successful End commit plus an immutable readback is ``applied``.
"""

from __future__ import annotations

import asyncio
from dataclasses import dataclass
from typing import Literal, cast
from uuid import UUID

import ldap3
from ldap3.core.exceptions import (
    LDAPOperationResult,
)
from ldap3.operation.modify import modify_operation
from ldap3.operation.modifyDn import modify_dn_operation
from ldap3.protocol.controls import build_control
from ldap3.utils.conv import escape_filter_chars
from ldap3.utils.dn import escape_rdn
from pyasn1.codec.ber import decoder
from pyasn1.type import namedtype, univ

from urm_directory_ldap.effect_phase import EffectPhase, run_effect_async
from urm_directory_ldap.group_managed import _observe
from urm_directory_ldap.group_ou import (
    DirectoryError,
    _assertion_control,
    _dn_parts,
    _prepare,
    _root,
)
from urm_directory_ldap.plugin import (
    LdapConfig,
    _ensure_encrypted_channel,
    _ensure_writes_allowed,
)
from urm_directory_ldap.resource_read import _connect, _result_error, _unbind
from urm_directory_ldap.user_profile import protect_bind_identity
from urm_worker.plugins import ActionContext
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceErrorCode,
    ResourceObject,
    ResourceObjectTarget,
    ResourceOperationRequest,
    ResourceOperationResult,
    ResourceRef,
)

_START = "1.3.6.1.1.21.1"
_TXN = "1.3.6.1.1.21.2"
_END = "1.3.6.1.1.21.3"
_RESOURCE_TYPES = {"user", "group", "ou"}
_PARENT_TYPE = "ou"
_ASSERTION_FAILED = 122
_CONSTRAINT_VIOLATION = 19
_MAX_VERSION_LENGTH = 2048
Stage = Literal["preflight", "start", "queue", "commit", "readback"]


@dataclass(frozen=True)
class EndReceipt:
    committed: bool
    abort_proven: bool


class MoveError(ResourceError):
    """A provider failure with its exact stage and pre-effect definiteness."""

    def __init__(self, code: str, stage: Stage, *, definite: bool = False) -> None:
        super().__init__(code)  # type: ignore[arg-type]
        self.stage = stage
        self.definite = definite


def _error(code: str, stage: Stage, *, definite: bool = False) -> MoveError:
    return MoveError(code, stage, definite=definite)


class TxnEndRes(univ.Sequence):
    """RFC 5805 ``txnEndRes``: failed queued message id, when returned."""

    componentType = namedtype.NamedTypes(  # noqa: N815 - pyasn1 protocol name
        namedtype.OptionalNamedType("messageID", univ.Integer()),
    )


class TxnEndReq(univ.Sequence):
    """RFC 5805 ``txnEndReq``: commit flag plus the actual transaction id."""

    componentType = namedtype.NamedTypes(  # noqa: N815 - pyasn1 protocol name
        namedtype.DefaultedNamedType("commit", univ.Boolean(True)),
        namedtype.NamedType("identifier", univ.OctetString()),
    )


def _destination(request: ResourceOperationRequest) -> tuple[ResourceRef, str]:
    destination = request.destination
    if destination is None or not isinstance(request.target.ref, ResourceRef):
        raise _error("invalid_request", "preflight")
    parent = destination.parent
    name = destination.name
    if (
        parent.source_id != request.target.ref.source_id
        or parent.resource_type != _PARENT_TYPE
        or parent == request.target.ref
        or not isinstance(name, str)
        or not name.strip()
    ):
        raise _error("invalid_request", "preflight")
    return parent, name


def _validate(
    config: LdapConfig, request: ResourceOperationRequest
) -> tuple[ResourceRef, str, str]:
    """Validate the envelope before any secret or directory I/O."""
    if config.dialect == "active_directory":
        if request.operation != "move_observed" or not config.allow_observed_writes:
            raise _error("unsupported", "preflight", definite=True)
        expected_operation = "move_observed"
    else:
        expected_operation = "move"
    try:
        _ensure_writes_allowed(config)
        _ensure_encrypted_channel(config)
    except Exception:
        raise _error("permission_denied", "preflight") from None
    target = request.target
    if not isinstance(target, ResourceObjectTarget):
        raise _error("invalid_request", "preflight")
    source = target.ref
    try:
        identifier = UUID(source.external_id)
        version = request.preconditions.version
        if (
            identifier.int == 0
            or str(identifier) != source.external_id
            or source.resource_type not in _RESOURCE_TYPES
            or request.operation != expected_operation
            or not isinstance(version, str)
            or not version
            or len(version) > _MAX_VERSION_LENGTH
            or request.values
        ):
            raise ValueError
    except Exception:
        raise _error("invalid_request", "preflight") from None
    parent, name = _destination(request)
    from urm_directory_ldap.plugin import _dn_safe_text  # noqa: PLC0415 - avoid cycle

    try:
        safe_name = _dn_safe_text(name, "name")
    except Exception:
        raise _error("invalid_request", "preflight") from None
    return parent, safe_name, version


def _txn_control(identifier: bytes) -> object:
    return build_control(_TXN, True, identifier, encode_control_value=False)


def _failure(code: object, stage: Stage) -> MoveError:
    if type(code) is not int:
        return _error("effect_unknown", stage)
    if code in {_ASSERTION_FAILED, _CONSTRAINT_VIOLATION}:
        return _error("conflict", stage, definite=True)
    if code in {2, 12}:
        return _error("unsupported", stage, definite=True)
    if code in {49, 50}:
        error = _result_error({"result": code})
        return MoveError(error.code, stage, definite=False)
    return _error("effect_unknown", stage)


def _result_code(connection: ldap3.Connection) -> object:
    result = connection.result
    return result.get("result") if isinstance(result, dict) else None


def _start_failure(code: object) -> ResourceError:
    if type(code) is int and code != 0:
        if code in {2, 12}:
            return _error("unsupported", "start", definite=True)
        return _error("conflict", "start", definite=True)
    return _error("effect_unknown", "start")


def _txn_start(connection: ldap3.Connection) -> bytes:
    try:
        acknowledged = connection.extended(_START)
    except LDAPOperationResult as failure:
        raise _start_failure(failure.result) from None
    except Exception:
        raise ResourceError("unavailable") from None
    code = _result_code(connection)
    if acknowledged is not True or code != 0:
        raise _start_failure(code)
    result = connection.result
    identifier = result.get("responseValue") if isinstance(result, dict) else None
    if not isinstance(identifier, bytes):
        raise _error("effect_unknown", "start")
    return identifier


def _queue(
    connection: ldap3.Connection,
    kind: str,
    request: object,
    controls: list[object],
    queued: list[int],
) -> int:
    try:
        message_id = connection.strategy.send(kind, request, controls)
    except LDAPOperationResult as failure:
        raise _failure(failure.result, "queue") from None
    except Exception:
        raise ResourceError("effect_unknown") from None
    if type(message_id) is not int or message_id <= 0:
        raise _error("effect_unknown", "queue")
    # Register the owning id immediately: a later failed result still proves
    # abort when the parsed End names this queued request.
    queued.append(message_id)
    try:
        connection.strategy.post_send_single_response(message_id)
    except LDAPOperationResult as failure:
        raise _failure(failure.result, "queue") from None
    except Exception:
        raise ResourceError("effect_unknown") from None
    if _result_code(connection) != 0:
        raise _failure(_result_code(connection), "queue")
    return message_id


def _end_abort_proven(  # noqa: PLR0911 - one branch per receipt rejection
    connection: ldap3.Connection, queued: list[int]
) -> bool:
    """A parsed txnEndRes that proves this transaction's queued failure."""
    result = connection.result
    if not isinstance(result, dict):
        return False
    name = result.get("responseName")
    if name not in (None, _END):
        return False
    raw = result.get("responseValue")
    if not isinstance(raw, bytes) or not raw:
        return False
    try:
        parsed, rest = decoder.decode(raw, asn1Spec=TxnEndRes())
    except Exception:
        return False
    if rest:
        return False
    message_id = parsed["messageID"]
    if not message_id.isValue:
        return False
    value = int(message_id)
    return value > 0 and value in queued


def _txn_end(
    connection: ldap3.Connection, identifier: bytes, queued: list[int], *, commit: bool
) -> EndReceipt:
    """Send RFC 5805 End with ``txnEndReq`` and parse the correlated receipt."""
    request = TxnEndReq()
    request["commit"] = univ.Boolean(commit)
    request["identifier"] = univ.OctetString(identifier)
    try:
        acknowledged = connection.extended(_END, request)
    except LDAPOperationResult:
        if _end_abort_proven(connection, queued):
            return EndReceipt(committed=False, abort_proven=True)
        raise _error("effect_unknown", "commit") from None
    except Exception:
        raise _error("effect_unknown", "commit") from None
    code = _result_code(connection)
    if acknowledged is True and code == 0:
        return EndReceipt(committed=commit, abort_proven=not commit)
    if _end_abort_proven(connection, queued):
        return EndReceipt(committed=False, abort_proven=True)
    raise _error("effect_unknown", "commit")


@dataclass(frozen=True)
class _MovePlan:
    """One validated move: immutable identities, the new RDN and its classes."""

    source_ref: ResourceRef
    parent_ref: ResourceRef
    resource_type: Literal["group", "ou"]
    source_dn: str
    parent_dn: str
    target_dn: str
    rdn: str
    class_name: str
    version: str


def _ready_connection(connection: ldap3.Connection) -> None:
    """Dialect preflight; a missing capability is unsupported, the rest unavailable."""
    try:
        _prepare(connection)
        _root(connection)
    except DirectoryError as failure:
        if str(failure) in {"assertion_unsupported", "unsupported_connection"}:
            raise ResourceError("unsupported") from None
        raise ResourceError("unavailable") from None


def _observe_pair(
    connection: ldap3.Connection,
    config: LdapConfig,
    source_ref: ResourceRef,
    resource_type: Literal["group", "ou"],
    parent_ref: ResourceRef,
) -> tuple[ResourceObject, ResourceObject]:
    """Read both immutable identities; a missing or foreign object is a conflict."""
    try:
        source = _observe(connection, config, source_ref, resource_type)
        parent = _observe(
            connection, config, parent_ref, cast(Literal["group", "ou"], _PARENT_TYPE)
        )
    except ResourceError as failure:
        if failure.code in {"not_found", "identity_mismatch"}:
            raise ResourceError("conflict") from None
        raise
    return source, parent


def _check_move_scope(
    config: LdapConfig, source: ResourceObject, parent: ResourceObject, version: str
) -> tuple[str, str, tuple[tuple[str, str, str], ...]]:
    """Same revision, a real DN, and a destination outside the source's subtree."""
    if source.version != version:
        raise ResourceError("conflict")
    source_dn = source.attributes.get("dn")
    parent_dn = parent.attributes.get("dn")
    if not isinstance(source_dn, str) or not isinstance(parent_dn, str):
        raise ResourceError("invalid_provider_response")
    try:
        source_parts = _dn_parts(source_dn)
        parent_parts = _dn_parts(parent_dn)
        if (
            source_parts == _dn_parts(config.base_dn)
            or source_dn == parent_dn
            or (
                len(parent_parts) > len(source_parts)
                and parent_parts[-len(source_parts) :] == source_parts
            )
        ):
            raise ResourceError("invalid_request")
    except DirectoryError:
        raise ResourceError("invalid_provider_response") from None
    return source_dn, parent_dn, source_parts


def _abort_queue(
    connection: ldap3.Connection, identifier: bytes, queued: list[int], phase: EffectPhase
) -> None:
    """Roll back a partially queued transaction; only a parsed End proves refusal."""
    try:
        abort = _txn_end(connection, identifier, queued, commit=False)
    except ResourceError:
        raise _error("effect_unknown", "queue") from None
    if abort.abort_proven:
        phase.mark_abort_proven()
        raise _error("conflict", "queue", definite=True) from None
    raise _error("effect_unknown", "queue") from None


def _queue_move(
    connection: ldap3.Connection, phase: EffectPhase, identifier: bytes, plan: _MovePlan
) -> list[int]:
    """Queue both requests; a failed queue aborts instead of committing the partial."""
    parent_class = "organizationalUnit"
    controls = [_txn_control(identifier)]
    # The first queued request leaves this process here; cancellation after
    # this point must be joined before returning.
    phase.mark_dispatched()
    queued: list[int] = []
    try:
        _queue(
            connection,
            "modifyRequest",
            modify_operation(plan.parent_dn, {}, auto_encode=True),
            [
                *controls,
                _assertion_control(
                    f"(&(entryUUID={escape_filter_chars(plan.parent_ref.external_id)})"
                    f"(objectClass={parent_class}))"
                ),
            ],
            queued,
        )
        _queue(
            connection,
            "modDNRequest",
            modify_dn_operation(
                plan.source_dn,
                plan.rdn,
                delete_old_rdn=True,
                new_superior=plan.parent_dn,
            ),
            [
                *controls,
                _assertion_control(
                    f"(&(entryUUID={escape_filter_chars(plan.source_ref.external_id)})"
                    f"(entryCSN={escape_filter_chars(plan.version)})"
                    f"(objectClass={plan.class_name}))"
                ),
            ],
            queued,
        )
    except ResourceError:
        # Queue failure must abort, never commit the partial transaction.
        _abort_queue(connection, identifier, queued, phase)
    return queued


def _readback(config: LdapConfig, connection: ldap3.Connection, plan: _MovePlan) -> ResourceObject:
    """Only a renamed, re-versioned same object proves the move happened."""
    try:
        after = _observe(connection, config, plan.source_ref, plan.resource_type)
        after_dn = after.attributes.get("dn")
        if (
            after.ref != plan.source_ref
            or not after.version
            or after.version == plan.version
            or not isinstance(after_dn, str)
            or _dn_parts(after_dn) != _dn_parts(plan.target_dn)
        ):
            raise ValueError
    except Exception:
        raise _error("effect_unknown", "readback") from None
    return after


def _move_sync(  # noqa: PLR0913, PLR0917 - one transaction path
    config: LdapConfig,
    bind_password: str,
    request: ResourceOperationRequest,
    parent_ref: ResourceRef,
    name: str,
    version: str,
    phase: EffectPhase,
) -> ResourceOperationResult:
    target = request.target
    if not isinstance(target, ResourceObjectTarget):
        raise ResourceError("invalid_request")
    source_ref = target.ref
    resource_type = cast(Literal["group", "ou"], source_ref.resource_type)
    connection = _connect(config, bind_password)
    try:
        _ready_connection(connection)
        source, parent = _observe_pair(connection, config, source_ref, resource_type, parent_ref)
        source_dn, parent_dn, source_parts = _check_move_scope(config, source, parent, version)
        protect_bind_identity(config, connection, source_ref)
        rdn = f"{source_parts[0][0]}={escape_rdn(name)}"
        target_dn = f"{rdn},{parent_dn}"
        if _dn_parts(target_dn) == _dn_parts(source_dn):
            raise ResourceError("conflict")
        plan = _MovePlan(
            source_ref=source_ref,
            parent_ref=parent_ref,
            resource_type=resource_type,
            source_dn=source_dn,
            parent_dn=parent_dn,
            target_dn=target_dn,
            rdn=rdn,
            class_name={
                "user": config.dialect_attributes.user_object_class,
                "group": "groupOfNames",
                "ou": "organizationalUnit",
            }[source_ref.resource_type],
            version=version,
        )
        identifier = _txn_start(connection)
        queued = _queue_move(connection, phase, identifier, plan)
        receipt = _txn_end(connection, identifier, queued, commit=True)
        if not receipt.committed:
            if receipt.abort_proven:
                phase.mark_abort_proven()
            raise _error("conflict" if receipt.abort_proven else "effect_unknown", "commit")
        after = _readback(config, connection, plan)
        phase.mark_committed()
        return ResourceOperationResult(status="applied", resource=after)
    finally:
        _unbind(connection)


def _map_pre_effect(failure: BaseException) -> ResourceErrorCode | None:
    """Preserve the owning pre-effect vocabulary; never classify after dispatch."""
    if isinstance(failure, MoveError):
        if failure.code == "unsupported":
            return "unsupported"
        if failure.code in {"conflict", "invalid_request"}:
            return "conflict"
    if isinstance(failure, DirectoryError):
        return (
            "unsupported"
            if failure.code in {"assertion_unsupported", "unsupported_class"}
            else "conflict"
        )
    return None


async def move(
    ctx: ActionContext,
    config: LdapConfig,
    request: ResourceOperationRequest,
) -> ResourceOperationResult:
    """Run one phased move; the shared owner classifies every failure."""

    async def action(phase: EffectPhase) -> ResourceOperationResult:
        parent_ref, name, version = _validate(config, request)
        try:
            password = (await ctx.secret(config.bind_password_ref)).get_secret_value()
            if not password:
                raise ValueError
        except Exception:
            raise ResourceError("invalid_secret") from None
        if config.dialect == "active_directory":
            from urm_directory_ldap import ad_observed  # noqa: PLC0415 - avoid cycle

            after = await asyncio.to_thread(
                ad_observed.move, config, password, request, parent_ref, name, phase
            )
            return ResourceOperationResult(status="applied", resource=after)
        return await asyncio.to_thread(
            _move_sync, config, password, request, parent_ref, name, version, phase
        )

    return await run_effect_async(action, map_pre_effect=_map_pre_effect)


__all__ = ["move"]

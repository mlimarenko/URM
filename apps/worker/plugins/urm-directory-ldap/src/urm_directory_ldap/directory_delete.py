"""Guarded native deletion of one directory identity, not an authorization boundary.

Callers must independently authorize the exact object and obtain the access
owner's clearance. The adapter rechecks the immutable UUID, the exact revision
and the target class in one critical assertion control on a single Delete. The
source base, the bound identity and an empty object are additional containment
guards; they do not authorize the caller.

Only ``user`` and ``ou`` are deletable. A ``group`` is not: the assertion would
have to prove an empty group, while the seeded ``groupOfNames`` class requires a
member, so no schema-valid OpenLDAP group can satisfy it. The adapter therefore
refuses a group before any effect and the live read never advertises the
operation.

Only OpenLDAP is supported. Active Directory does not guarantee the assertion
control ``1.2.840.113556.1.4.2205`` on the bound connection, and an observed
precondition is not an atomic delete, so the adapter refuses AD instead of
falling back to a non-atomic read-then-delete. The successful path requires an
explicit readback of the same immutable UUID; a lost acknowledgement or an
ambiguous readback stays unknown and is never retried.
"""

from __future__ import annotations

from collections.abc import Callable
from typing import Any, Literal, cast
from uuid import UUID

import ldap3
from ldap3.core.exceptions import (
    LDAPOperationResult,
)
from ldap3.utils.conv import escape_filter_chars

from urm_directory_ldap.group_ou import (
    DirectoryEntry,
    DirectoryError,
    ExpectedEntry,
    WriteConnection,
    _check_endpoint_after_write,
    _class,
    _guard,
    _live,
    _prepare,
    _raw_values,
)
from urm_directory_ldap.plugin import (
    LdapConfig,
    _ensure_encrypted_channel,
    _ensure_writes_allowed,
)
from urm_directory_ldap.resource_read import _bind_password, _call_in_thread, _connect, _unbind
from urm_worker.plugins import ActionContext
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceErrorCode,
    ResourceObject,
    ResourceRef,
)

DeleteKind = Literal["user", "ou"]

#: The one class each destructive target may carry. A different class under the
#: same identity is refused before the Delete rather than coerced server-side.
#: A group is absent on purpose: it cannot pass the empty-object assertion, so
#: the kind is refused as unsupported instead of being offered and failing.
_DELETE_CLASS: dict[str, str] = {
    "user": "inetOrgPerson",
    "ou": "organizationalUnit",
}
_IDENTITY = "entryUUID"
_REVISION = "entryCSN"
_MAX_VERSION_LENGTH = 2048
_ASSERTION_FAILED = 122
_NO_SUCH_OBJECT = 32


def _delete_classifier(kind: DeleteKind) -> Callable[[DirectoryEntry, LdapConfig], str]:
    """Return the exact class assertion for one target kind."""

    def classify(entry: DirectoryEntry, source: LdapConfig) -> str:
        folded = {item.casefold() for item in entry.object_classes}
        if kind == "user":
            if entry.kind != "unknown" or "inetorgperson" not in folded:
                raise DirectoryError("unsupported_class")
            return _DELETE_CLASS["user"]
        if _class(entry, source) != _DELETE_CLASS[kind]:
            raise DirectoryError("unsupported_class")
        return _DELETE_CLASS[kind]

    return classify


def _reason(code: object, failures: dict[int, str]) -> str:
    if type(code) is int:
        return failures.get(code, "write_failed_or_uncertain")
    return "write_failed_or_uncertain"


def _confirm_absent(connection: WriteConnection, base_dn: str, identity: str) -> None:
    """Prove the exact immutable UUID is gone from the source scope.

    ``identity`` is the hex of the OpenLDAP wire value, which is the ASCII
    canonical UUID rather than its 16 binary bytes.
    """
    try:
        canonical = str(UUID(bytes.fromhex(identity).decode("ascii")))
    except ValueError as exc:
        raise DirectoryError("invalid_identity") from exc
    connection.auto_referrals = False
    try:
        # Synchronous ldap3 returns False for a successful search without
        # entries, so the boolean is not the proof of absence here.
        connection.search(
            base_dn,
            f"({_IDENTITY}={escape_filter_chars(canonical)})",
            search_scope=ldap3.SUBTREE,
            attributes=[_IDENTITY],
            size_limit=2,
        )
    except Exception as exc:
        raise DirectoryError("readback_uncertain") from exc
    result, response = connection.result, connection.response
    referrals = result.get("referrals") if isinstance(result, dict) else None
    if (
        isinstance(result, dict)
        and type(result.get("result")) is int
        and result.get("result") == 0
        and referrals in (None, [])
        and isinstance(response, list)
        and response == []
    ):
        return
    raise DirectoryError("readback_uncertain")


def delete_entry(
    source: LdapConfig,
    connection: WriteConnection,
    expected: ExpectedEntry,
    kind: DeleteKind,
) -> None:
    """Delete one exact identity with one asserted Delete and an explicit readback."""
    _guard(source)
    if source.dialect != "openldap" or kind not in _DELETE_CLASS:
        raise DirectoryError("unsupported")
    _prepare(connection)
    _, control = _live(
        source,
        connection,
        expected,
        relocate=True,
        classify=_delete_classifier(kind),
    )
    failures = {
        _NO_SUCH_OBJECT: "not_found",
        12: "assertion_unsupported",
        50: "permission_denied",
        66: "dependency",
        _ASSERTION_FAILED: "stale_entry",
    }
    try:
        operation = connection.delete(expected.dn, controls=[control])
    except LDAPOperationResult as exc:
        raise DirectoryError(_reason(exc.result, failures)) from exc
    except Exception as exc:
        raise DirectoryError("write_failed_or_uncertain") from exc
    if (
        operation is not True
        or not isinstance(connection.result, dict)
        or connection.result.get("result") != 0
    ):
        code = connection.result.get("result") if isinstance(connection.result, dict) else None
        raise DirectoryError(_reason(code, failures))
    _check_endpoint_after_write(source, connection, expected)
    _confirm_absent(connection, source.base_dn, expected.identity)


def _single_search_entry(result: object, response: object) -> dict[str, Any]:
    """Classify one authoritative pre-effect search answer without inventing an effect."""
    if not isinstance(result, dict):
        raise ResourceError("invalid_provider_response")
    if result.get("result") == _NO_SUCH_OBJECT:
        raise ResourceError("not_found")
    if result.get("result") != 0:
        raise ResourceError("unavailable")
    if not isinstance(response, list):
        raise ResourceError("invalid_provider_response")
    if not response:
        raise ResourceError("not_found")
    if len(response) != 1:
        raise ResourceError("conflict")
    record = response[0]
    if not isinstance(record, dict):
        raise ResourceError("invalid_provider_response")
    return record


def _precondition(
    source: LdapConfig, connection: WriteConnection, target: ResourceRef, version: str
) -> ExpectedEntry:
    """Resolve the exact UUID under the source base and require the pinned revision."""
    connection.auto_referrals = False
    try:
        connection.search(
            source.base_dn,
            f"({_IDENTITY}={escape_filter_chars(target.external_id)})",
            search_scope=ldap3.SUBTREE,
            attributes=["objectClass", _IDENTITY, _REVISION],
            size_limit=2,
        )
        result, response = connection.result, connection.response
    except LDAPOperationResult as exc:
        # The directory answered authoritatively before any Delete: an absent
        # target is not an unknown effect. A missing base proves the same
        # containment for this exact UUID without a mutation.
        if exc.result == _NO_SUCH_OBJECT and exc.response in (None, []):
            raise ResourceError("not_found") from exc
        raise ResourceError("unavailable") from exc
    except Exception as exc:
        raise ResourceError("unavailable") from exc
    record = _single_search_entry(result, response)
    dn = record.get("dn")
    if not isinstance(dn, str) or not dn:
        raise ResourceError("invalid_provider_response")
    try:
        identity = _raw_values(record, _IDENTITY)
        revision = _raw_values(record, _REVISION)
    except DirectoryError:
        raise ResourceError("invalid_provider_response") from None
    if identity != [target.external_id.encode("ascii")]:
        raise ResourceError("identity_mismatch")
    if revision != [version.encode("ascii")]:
        raise ResourceError("conflict")
    return ExpectedEntry(dn=dn, identity=target.external_id.encode("ascii").hex(), revision=version)


def delete_entry_by_reference(
    source: LdapConfig,
    connection: WriteConnection,
    target: ResourceRef,
    version: str | None,
    observed: ResourceObject,
) -> None:
    """Adapt an authorized immutable reference to the native conditional delete.

    The caller owns resource authorization and obtains the live Get. The native
    delete still rechecks identity, revision, class and emptiness atomically.
    """
    _guard(source)
    if source.dialect != "openldap":
        raise DirectoryError("unsupported")
    if target.resource_type not in _DELETE_CLASS:
        raise DirectoryError("unsupported")
    try:
        identity = UUID(target.external_id)
        if identity.int == 0 or str(identity) != target.external_id:
            raise ValueError
    except (ValueError, AttributeError) as exc:
        raise DirectoryError("invalid_identity") from exc
    if target.source_id.int == 0 or observed.ref != target:
        raise DirectoryError("invalid_identity")
    if (
        observed.freshness.origin != "live"
        or not isinstance(version, str)
        or not version
        or observed.version != version
    ):
        raise DirectoryError("stale_entry")
    dn = observed.attributes.get("dn")
    if (
        not isinstance(dn, str)
        or not dn
        or observed.attributes.get("id") != target.external_id
        or "dn" in observed.unavailable_fields
        or "dn" in observed.redacted_fields
    ):
        raise DirectoryError("malformed_entry")
    expected = ExpectedEntry(
        dn=dn, identity=target.external_id.encode("ascii").hex(), revision=version
    )
    delete_entry(source, connection, expected, cast(DeleteKind, target.resource_type))


def _validate(source: LdapConfig, target: ResourceRef, version: str | None) -> DeleteKind:
    """Refuse an unsupported dialect, kind or malformed target before any secret or I/O."""
    try:
        _ensure_writes_allowed(source)
        _ensure_encrypted_channel(source)
    except Exception:
        raise ResourceError("permission_denied") from None
    if source.dialect != "openldap":
        raise ResourceError("unsupported")
    if target.resource_type == "group":
        # Not a malformed request but a capability this dialect does not have:
        # the atomic assertion needs an empty object while ``groupOfNames``
        # requires a member, so a group delete can never be proven.
        raise ResourceError("unsupported")
    try:
        identity = UUID(target.external_id)
        kind = target.resource_type
        if (
            identity.int == 0
            or str(identity) != target.external_id
            or kind not in _DELETE_CLASS
            or target.source_id.int == 0
            or not isinstance(version, str)
            or not version
            or len(version) > _MAX_VERSION_LENGTH
        ):
            raise ValueError
        return cast(DeleteKind, kind)
    except Exception:
        raise ResourceError("invalid_request") from None


def _translate(error: DirectoryError) -> ResourceError:
    # A provider code names the stage that produced it. Precondition and search
    # failures happen before the single Delete and cannot have an effect;
    # only a lost acknowledgement or an ambiguous readback after the attempt is
    # unknown. The generic boundary may widen a canonical pre-effect code, but
    # this adapter never labels a proven pre-effect refusal as unknown.
    codes = {
        "not_found": "not_found",
        "stale_entry": "conflict",
        "dependency": "conflict",
        "nonempty_ou": "conflict",
        "invalid_identity": "invalid_request",
        "invalid_dn": "invalid_request",
        "invalid_revision": "invalid_request",
        "malformed_entry": "invalid_request",
        "unsupported_class": "invalid_request",
        "writes_forbidden": "permission_denied",
        "out_of_scope": "permission_denied",
        # A protected bind/base target is refused by the adapter before the
        # Delete. `conflict` is the generic boundary's proven safe refusal
        # (stage-proven pre-effect, as in the managed rename path), so this
        # never becomes effect_unknown by provider fault.
        "protected_dn": "conflict",
        "permission_denied": "permission_denied",
        "assertion_unsupported": "unsupported",
        "assertion_encoding_failed": "unsupported",
        "unsupported": "unsupported",
        "unsupported_connection": "unsupported",
        "search_failed": "unavailable",
        "endpoint_unavailable": "unavailable",
        "incomplete_search": "invalid_provider_response",
        "missing_identity_revision": "invalid_provider_response",
        "missing_required_attribute": "invalid_provider_response",
        "write_failed_or_uncertain": "effect_unknown",
        "readback_uncertain": "effect_unknown",
    }
    return ResourceError(cast(ResourceErrorCode, codes.get(error.code, "effect_unknown")))


def _delete_sync(
    config: LdapConfig, password: str, target: ResourceRef, version: str, kind: DeleteKind
) -> None:
    connection = _connect(config, password)
    try:
        if connection.strategy_type != ldap3.SYNC or connection.bound is not True:
            raise ResourceError("unsupported")
        connection.auto_referrals = False
        expected = _precondition(config, cast(WriteConnection, connection), target, version)
        try:
            delete_entry(config, cast(WriteConnection, connection), expected, kind)
        except DirectoryError as exc:
            raise _translate(exc) from exc
    finally:
        _unbind(connection)


def _observed_target(target: ResourceRef, version: str | None) -> None:
    """Validate the observed target and revision before any secret or I/O."""
    try:
        identity = UUID(target.external_id)
        if (
            identity.int == 0
            or str(identity) != target.external_id
            or target.resource_type not in {"user", "group", "ou"}
            or target.source_id.int == 0
            or not isinstance(version, str)
            or not version
            or len(version) > _MAX_VERSION_LENGTH
        ):
            raise ValueError
    except Exception:
        raise ResourceError("invalid_request") from None


async def _delete_observed(
    ctx: ActionContext, config: LdapConfig, target: ResourceRef, version: str | None
) -> None:
    """Delete through the observed AD path, which owns its own effect phase."""
    if not config.allow_observed_writes:
        raise ResourceError("unsupported")
    _observed_target(target, version)
    password = await _bind_password(ctx, config)
    from urm_directory_ldap import ad_observed  # noqa: PLC0415 - avoid cycle
    from urm_directory_ldap.effect_phase import EffectPhase  # noqa: PLC0415

    await _call_in_thread(
        lambda: ad_observed.delete(config, password, target, version, EffectPhase())
    )


async def delete_object(
    ctx: ActionContext,
    config: LdapConfig,
    target: ResourceRef,
    version: str | None,
) -> None:
    """Delete one authorized identity after resolving the source secret."""
    if config.dialect == "active_directory":
        await _delete_observed(ctx, config, target, version)
        return
    kind = _validate(config, target, version)
    assert version is not None
    password = await _bind_password(ctx, config)
    await _call_in_thread(lambda: _delete_sync(config, password, target, version, kind))

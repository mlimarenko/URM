"""OpenLDAP Add-owned identity proof: critical RFC 4527 post-read of the Add.

AD create no longer uses LDAP: the managed provider sends it through ADWS and
accepts only the ``ResourceCreated`` GUID. The former AD update-stats path was
removed because its stat is the highest allocated USN, not the created entry's
``uSNCreated``.
"""

from __future__ import annotations

from collections.abc import Mapping
from typing import TYPE_CHECKING, Any

from ldap3.protocol.rfc4527 import post_read_control

if TYPE_CHECKING:
    from urm_directory_ldap.plugin import LdapConfig

POST_READ_CONTROL = "1.3.6.1.1.13.2"
#: Definite Add refusals: the server rejected the request without an effect.
#: Only capability lacks proof of refusal; every other non-zero Add result is
#: an atomic refusal (conflict is the definite code the runtime accepts).
_ADD_REFUSALS: dict[int, str] = {12: "unsupported"}


class AddProofError(Exception):
    """Add evidence is missing or does not belong to this operation.

    The code uses the shared resource-error vocabulary (``effect_unknown``,
    ``unavailable``, ``conflict``, ...); each caller translates it to its own
    boundary type without re-validating the proof.
    """

    def __init__(self, code: str) -> None:
        self.code = code
        super().__init__(code)


def add_control(source: LdapConfig, attributes: list[str]) -> object:
    """The critical post-read control of this Add (OpenLDAP only)."""
    if source.dialect != "openldap":
        raise AddProofError("unsupported")
    return post_read_control(attributes, criticality=True)


def supported_add_control(source: LdapConfig, supported: object) -> bool:
    """RootDSE ``supportedControl`` must declare the RFC 4527 post-read control."""
    if source.dialect != "openldap":
        return False
    return isinstance(supported, list) and POST_READ_CONTROL.encode("ascii") in supported


def add_refusal_code(code: object) -> str:
    """Map a valid non-zero Add result to a definite refusal.

    A non-zero integer in the owning Add response proves the atomic Add was
    refused. Anything that is not a parsed result stays unproven.
    """
    if type(code) is int and code != 0:
        return _ADD_REFUSALS.get(code, "conflict")
    return "write_failed_or_uncertain"


def acknowledged_add(connection: object, operation: object) -> None:
    """One accepted Add, a parsed refusal, or an unknown effect."""
    result = getattr(connection, "result", None)
    code = result.get("result") if isinstance(result, Mapping) else None
    if type(code) is int:
        if operation is True and code == 0:
            return
        if code != 0:
            raise AddProofError(add_refusal_code(code))
    raise AddProofError("write_failed_or_uncertain")


def _post_read_values(result: object) -> Mapping[str, object]:
    """The control's ``result`` mapping; any shape deviation is unproven."""
    if not isinstance(result, Mapping):
        raise ValueError
    controls = result["controls"]
    if not isinstance(controls, Mapping):
        raise ValueError
    control = controls[POST_READ_CONTROL]
    if not isinstance(control, Mapping) or not isinstance(control.get("value"), Mapping):
        raise ValueError
    values = control["value"].get("result")
    if not isinstance(values, Mapping) or any(not isinstance(key, str) for key in values):
        raise ValueError
    return values


def _attribute_pair(item: object) -> tuple[bytes, str]:
    """One attribute value in wire and text form; mixed forms stay proof-ready."""
    if isinstance(item, str):
        return item.encode("utf-8"), item
    if isinstance(item, bytes):
        return item, item.decode("utf-8")
    raise ValueError


def _post_read_attributes(
    values: Mapping[str, object],
) -> tuple[dict[str, list[bytes]], dict[str, list[str]]]:
    raw: dict[str, list[bytes]] = {}
    formatted: dict[str, list[str]] = {}
    for key, items in values.items():
        if key.casefold() in {name.casefold() for name in raw} or not isinstance(items, list):
            raise ValueError
        pairs = [_attribute_pair(item) for item in items]
        raw[key] = [binary for binary, _text in pairs]
        formatted[key] = [text for _binary, text in pairs]
    return raw, formatted


def _post_read_record(result: object, dn: str) -> dict[str, Any]:
    try:
        raw, formatted = _post_read_attributes(_post_read_values(result))
        return {
            "type": "searchResEntry",
            "dn": dn,
            "raw_attributes": raw,
            "attributes": formatted,
        }
    except Exception:
        raise AddProofError("effect_unknown") from None


def proven_add(  # noqa: PLR0913 - explicit Add receipt inputs
    source: LdapConfig,
    connection: object | None = None,
    *,
    dn: str,
    result: object,
    ldap_filter: str,
    attributes: list[str],
    affinity: object | None = None,
    socket: object | None = None,
) -> dict[str, Any]:
    """Return the created entry's record only if the post-read proves its identity.

    ``affinity``/``socket`` are accepted for the shared call shape; the AD
    update-stats proof that used them was replaced by ADWS, and a non-OpenLDAP
    dialect is refused here rather than silently falling back.
    """
    del connection, ldap_filter, attributes, affinity, socket
    if source.dialect != "openldap":
        raise AddProofError("unsupported")
    return _post_read_record(result, dn)

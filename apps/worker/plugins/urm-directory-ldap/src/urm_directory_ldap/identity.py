"""Decode immutable identities from LDAP wire attributes."""

from collections.abc import Mapping
from uuid import UUID


def decode_identity(raw: Mapping[str, object], dialect: str) -> str:
    if dialect not in {"active_directory", "openldap"}:
        raise ValueError("invalid LDAP identity dialect")
    name = "objectguid" if dialect == "active_directory" else "entryuuid"
    matches = [value for key, value in raw.items() if key.casefold() == name]
    if len(matches) != 1 or not isinstance(matches[0], list) or len(matches[0]) != 1:
        raise ValueError("missing or ambiguous LDAP identity")
    value = matches[0][0]
    if not isinstance(value, bytes):
        raise ValueError("invalid LDAP identity")
    try:
        identity = (
            UUID(bytes_le=value) if dialect == "active_directory" else UUID(value.decode("ascii"))
        )
        if identity.int == 0:
            raise ValueError("nil LDAP identity")
        return str(identity)
    except ValueError as exc:
        raise ValueError("invalid LDAP identity") from exc

"""ADWS endpoint derived from the flat, non-secret source fields.

The credential is the existing ``bind_password_ref`` of the source: ADWS does
not introduce a second secret channel. The endpoint never silently falls back
to LDAP create and has no NTLM/trust-all mode.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from urm_directory_ldap.plugin import LdapConfig

_ADWS_PATH = "ActiveDirectoryWebServices/Windows/ResourceFactory"


@dataclass(frozen=True)
class AdwsEndpoint:
    """Canonical identity host plus an optional socket forward target."""

    host: str
    service: str
    username: str
    port: int
    connect_host: str | None
    connect_port: int | None

    @classmethod
    def from_source(cls, source: LdapConfig) -> AdwsEndpoint | None:
        if not source.adws_host:
            return None
        username = (source.adws_username or "").strip()
        if not username:
            # Ambient credentials are forbidden: no explicit principal, no ADWS.
            return None
        return cls(
            host=source.adws_host,
            service=source.adws_service,
            username=username,
            port=source.adws_port,
            connect_host=source.adws_connect_host,
            connect_port=source.adws_connect_port,
        )

    @property
    def service_principal(self) -> str:
        return f"{self.service}/{self.host}"

    @property
    def resource_factory(self) -> str:
        return f"net.tcp://{self.host}:{self.port}/{_ADWS_PATH}"

    @property
    def socket_target(self) -> tuple[str, int]:
        return (self.connect_host or self.host, self.connect_port or self.port)

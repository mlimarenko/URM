"""Kerberos-only ADWS net.tcp transport with sealed MS-NNS frames.

The wire sequence is the one proven by the native Get: MC-NMF preamble with
``application/negotiate`` upgrade, MS-NNS handshake over the 5-byte framed
NegotiateStream header, then 4-byte little-endian sealed frames. Authentication
is Kerberos only, must complete with negotiated mutual-auth/integrity/
confidentiality, and every payload frame must be encrypted; there is no NTLM,
ambient-credential or trust-all fallback. Environment variables are never
changed by this module.
"""

from __future__ import annotations

import socket
import struct
from collections.abc import Callable
from typing import TYPE_CHECKING, Any

from urm_directory_ldap.adws_codec import (
    DEFAULT_LIMITS,
    CodecError,
    Limits,
    Preamble,
    decode_document,
    decode_envelope,
    encode_envelope,
    end_message,
    upgrade_response,
)
from urm_directory_ldap.adws_create import (
    AdwsError,
    CreatedIdentity,
    CreateRequest,
    parse_create_response,
)

if TYPE_CHECKING:
    from pydantic import SecretStr

    from urm_directory_ldap.adws_config import AdwsEndpoint

_HANDSHAKE_IN_PROGRESS = 0x16
_HANDSHAKE_DONE = 0x14
_HANDSHAKE_ERROR = 0x15
_HANDSHAKE_MAJOR = 1
_HANDSHAKE_MINOR = 0
_MAX_HANDSHAKE_TOKEN = 65_536
_MAX_SEALED_FRAME = 4 * 1_048_576
_MAX_HANDSHAKES = 8
_TIMEOUT_SECONDS = 15.0

SocketFactory = Callable[[tuple[str, int], float], socket.socket]
AuthFactory = Callable[["AdwsEndpoint", str], Any]


def _default_socket(target: tuple[str, int], timeout: float) -> socket.socket:
    return socket.create_connection(target, timeout=timeout)


def _kerberos_context(endpoint: AdwsEndpoint, password: str) -> Any:  # noqa: ANN401 - pyspnego type is dynamic
    try:
        import spnego  # noqa: PLC0415 - optional Kerberos dependency
    except ImportError:
        raise AdwsError("unsupported", stage="auth", effect_possible=False) from None
    try:
        return spnego.client(
            username=endpoint.username,
            password=password,
            hostname=endpoint.host,
            service=endpoint.service,
            protocol="kerberos",
            context_req=spnego.ContextReq.default,
        )
    except Exception:
        raise AdwsError("permission_denied", stage="auth", effect_possible=False) from None


def _mutual_auth_verified(context: Any) -> bool:  # noqa: ANN401 - pyspnego context is dynamic
    if context.complete is not True or context.negotiated_protocol != "kerberos":
        return False
    try:
        import spnego  # noqa: PLC0415 - optional Kerberos dependency
    except ImportError:
        return False
    required = (
        int(spnego.ContextReq.mutual_auth)
        | int(spnego.ContextReq.integrity)
        | int(spnego.ContextReq.confidentiality)
    )
    return int(getattr(context, "context_attr", 0)) & required == required


class AdwsTransport:
    """One short-lived Create connection; one credential, explicit endpoint."""

    def __init__(
        self,
        endpoint: AdwsEndpoint,
        credential: SecretStr,
        *,
        socket_factory: SocketFactory = _default_socket,
        auth_factory: AuthFactory | None = None,
    ) -> None:
        self._endpoint = endpoint
        self._credential = credential
        self._socket_factory = socket_factory
        self._auth_factory = auth_factory or _kerberos_context
        self._socket: socket.socket | None = None
        self._context: Any = None

    def __enter__(self) -> AdwsTransport:
        self._connect()
        return self

    def __exit__(self, *_exc: object) -> None:
        self.close()

    def close(self) -> None:
        if self._socket is not None:
            try:
                self._socket.close()
            finally:
                self._socket = None

    def _connect(self) -> None:
        try:
            self._socket = self._socket_factory(self._endpoint.socket_target, _TIMEOUT_SECONDS)
            self._socket.settimeout(_TIMEOUT_SECONDS)
        except OSError:
            raise AdwsError("unavailable", stage="transport", effect_possible=False) from None
        self._preflight()

    def _preflight(self) -> None:
        assert self._socket is not None
        try:
            self._socket.sendall(Preamble(self._endpoint.resource_factory).encode())
            upgrade = self._recv_exact(1, effect_possible=False)
        except OSError:
            raise AdwsError("unavailable", stage="transport", effect_possible=False) from None
        if not upgrade_response(upgrade):
            raise AdwsError("unsupported", stage="upgrade", effect_possible=False)
        self._authenticate()

    def _authenticate(self) -> None:
        password = self._credential.get_secret_value()
        if not password:
            raise AdwsError("invalid_secret", stage="auth", effect_possible=False)
        context = self._auth_factory(self._endpoint, password)
        try:
            token = context.step(None)
        except Exception:
            raise AdwsError("permission_denied", stage="auth", effect_possible=False) from None
        for _ in range(_MAX_HANDSHAKES):
            complete, token = self._handshake_round(context, token)
            if complete:
                return
        raise AdwsError("unsupported", stage="auth", effect_possible=False)

    def _handshake_round(
        self,
        context: Any,  # noqa: ANN401 - pyspnego context is dynamic
        token: bytes | None,
    ) -> tuple[bool, bytes | None]:
        """One NegotiateStream exchange and the next client token."""
        if token is not None:
            self._send_handshake(_HANDSHAKE_IN_PROGRESS, token)
        message, payload = self._recv_handshake()
        if message == _HANDSHAKE_ERROR:
            raise AdwsError("permission_denied", stage="auth", effect_possible=False)
        if message == _HANDSHAKE_DONE:
            self._accept_handshake(context, payload)
            return True, None
        if message != _HANDSHAKE_IN_PROGRESS:
            raise AdwsError("unsupported", stage="auth", effect_possible=False)
        try:
            return False, context.step(payload)
        except Exception:
            raise AdwsError("permission_denied", stage="auth", effect_possible=False) from None

    def _accept_handshake(
        self,
        context: Any,  # noqa: ANN401 - pyspnego context is dynamic
        payload: bytes,
    ) -> None:
        try:
            context.step(payload)
        except Exception:
            raise AdwsError("permission_denied", stage="auth", effect_possible=False) from None
        if not _mutual_auth_verified(context):
            raise AdwsError("permission_denied", stage="auth", effect_possible=False)
        self._context = context

    def _send_handshake(self, message: int, token: bytes) -> None:
        assert self._socket is not None
        if not token or len(token) > _MAX_HANDSHAKE_TOKEN:
            raise AdwsError("unsupported", stage="auth", effect_possible=False)
        header = bytes(
            [
                message,
                _HANDSHAKE_MAJOR,
                _HANDSHAKE_MINOR,
                (len(token) >> 8) & 0xFF,
                len(token) & 0xFF,
            ]
        )
        try:
            self._socket.sendall(header + token)
        except OSError:
            raise AdwsError("unavailable", stage="auth", effect_possible=False) from None

    def _recv_handshake(self) -> tuple[int, bytes]:
        header = self._recv_exact(5, effect_possible=False)
        message, major, minor = header[0], header[1], header[2]
        if (major, minor) != (_HANDSHAKE_MAJOR, _HANDSHAKE_MINOR):
            raise AdwsError("unsupported", stage="auth", effect_possible=False)
        if message not in {_HANDSHAKE_IN_PROGRESS, _HANDSHAKE_DONE, _HANDSHAKE_ERROR}:
            raise AdwsError("unsupported", stage="auth", effect_possible=False)
        size = (header[3] << 8) | header[4]
        if size > _MAX_HANDSHAKE_TOKEN:
            raise AdwsError("unsupported", stage="auth", effect_possible=False)
        return message, self._recv_exact(size, effect_possible=False)

    def create(
        self, request: CreateRequest, *, on_dispatch: Callable[[], None] | None = None
    ) -> CreatedIdentity:
        """Send one Create; only a correlated GUID response is an identity."""
        assert self._socket is not None
        assert self._context is not None
        try:
            self._send_sealed(end_message(), effect_possible=False)
            self._recv_sealed(effect_possible=False)
        except AdwsError:
            raise
        except (OSError, CodecError):
            raise AdwsError("unavailable", stage="transport", effect_possible=False) from None
        try:
            frame = encode_envelope(request.document)
        except CodecError:
            raise AdwsError("invalid_request", stage="request", effect_possible=False) from None
        try:
            self._send_sealed(frame, effect_possible=True, on_dispatch=on_dispatch)
            reply = self._recv_sealed(effect_possible=True)
        except OSError:
            raise AdwsError("effect_unknown", stage="transport", effect_possible=True) from None
        try:
            payload = decode_envelope(reply, limits=self._limits)
        except CodecError:
            raise AdwsError("effect_unknown", stage="protocol", effect_possible=True) from None
        try:
            xml, _strings = decode_document(payload, limits=self._limits)
        except CodecError:
            raise AdwsError("effect_unknown", stage="protocol", effect_possible=True) from None
        return parse_create_response(
            xml,
            expected_message_id=request.message_id,
            effect_possible=True,
        )

    @property
    def _limits(self) -> Limits:
        return DEFAULT_LIMITS

    def _recv_exact(self, size: int, *, effect_possible: bool) -> bytes:
        assert self._socket is not None
        if size < 0 or size > _MAX_SEALED_FRAME:
            raise AdwsError(
                "effect_unknown" if effect_possible else "unsupported",
                stage="frame",
                effect_possible=effect_possible,
            )
        data = b""
        while len(data) < size:
            try:
                chunk = self._socket.recv(size - len(data))
            except OSError:
                raise AdwsError(
                    "effect_unknown" if effect_possible else "unavailable",
                    stage="transport",
                    effect_possible=effect_possible,
                ) from None
            if not chunk:
                raise AdwsError(
                    "effect_unknown" if effect_possible else "unavailable",
                    stage="transport",
                    effect_possible=effect_possible,
                )
            data += chunk
        return data

    def _send_sealed(
        self,
        payload: bytes,
        *,
        effect_possible: bool,
        on_dispatch: Callable[[], None] | None = None,
    ) -> None:
        assert self._socket is not None
        assert self._context is not None
        # Seal failures happen before any byte of this frame is sent: they are
        # definite even for the creating frame.
        try:
            wrapped = self._context.wrap(payload)
        except Exception:
            raise AdwsError("permission_denied", stage="security", effect_possible=False) from None
        if getattr(wrapped, "encrypted", None) is not True:
            raise AdwsError("permission_denied", stage="security", effect_possible=False)
        data = wrapped.data
        if not data or len(data) > _MAX_SEALED_FRAME:
            raise AdwsError("unsupported", stage="security", effect_possible=False)
        if on_dispatch is not None:
            # Mark only after seal/encryption/size checks: a refusal here is
            # still pre-send; a failure after this point may have sent bytes.
            on_dispatch()
        try:
            self._socket.sendall(struct.pack("<I", len(data)) + data)
        except OSError:
            raise AdwsError(
                "effect_unknown" if effect_possible else "unavailable",
                stage="transport",
                effect_possible=effect_possible,
            ) from None

    def _recv_sealed(self, *, effect_possible: bool) -> bytes:
        assert self._context is not None
        size = struct.unpack("<I", self._recv_exact(4, effect_possible=effect_possible))[0]
        blob = self._recv_exact(size, effect_possible=effect_possible)
        try:
            result = self._context.unwrap(blob)
        except Exception:
            raise AdwsError(
                "effect_unknown" if effect_possible else "unsupported",
                stage="security",
                effect_possible=effect_possible,
            ) from None
        if getattr(result, "encrypted", None) is not True:
            raise AdwsError(
                "effect_unknown" if effect_possible else "permission_denied",
                stage="security",
                effect_possible=effect_possible,
            )
        data = result.data
        if not isinstance(data, bytes):
            raise AdwsError(
                "effect_unknown" if effect_possible else "unsupported",
                stage="security",
                effect_possible=effect_possible,
            )
        return data

"""Transport-level ADWS handshake/sealing over a real scripted socket."""

from __future__ import annotations

import socket
import struct
import threading
from types import SimpleNamespace
from uuid import UUID, uuid4

import pytest
from pydantic import SecretStr
from urm_directory_ldap.adws_codec import (
    Element,
    Preamble,
    encode_document,
    encode_envelope,
)
from urm_directory_ldap.adws_config import AdwsEndpoint
from urm_directory_ldap.adws_create import AD, SOAP, WSA, WXF, AdwsError, build_create
from urm_directory_ldap.adws_transport import AdwsTransport
from urm_directory_ldap.plugin import LdapConfig

from urm_worker.plugins.context import SecretRef

GUID = str(UUID(int=42))
SECOND_WRAP = 2
HEADER = 5
LENGTH = 4
IN_PROGRESS = 0x16
DONE = 0x14
ERROR = 0x15
MESSAGE_ID = f"urn:uuid:{uuid4()}"
RESPONSE_XML = f"""<s:Envelope xmlns:s="{SOAP}" xmlns:wsa="{WSA}" xmlns:wxf="{WXF}" \
xmlns:ad="{AD}"><s:Header>
<wsa:Action>http://schemas.xmlsoap.org/ws/2004/09/transfer/CreateResponse</wsa:Action>
<wsa:RelatesTo>{MESSAGE_ID}</wsa:RelatesTo></s:Header>
<s:Body><wxf:ResourceCreated>
<wsa:Address>net.tcp://dc1.example.test:9389/ActiveDirectoryWebServices/Windows/Resource</wsa:Address>
<wsa:ReferenceParameters><ad:objectReferenceProperty>{GUID}</ad:objectReferenceProperty>
</wsa:ReferenceParameters></wxf:ResourceCreated></s:Body></s:Envelope>"""


class FakeContext:
    def __init__(self, *, done_payload: bytes = b"AP-REP", flags: int = 0x32) -> None:
        self.complete = False
        self.negotiated_protocol = "kerberos"
        self.context_attr = flags
        self._done_payload = done_payload

    def step(self, token: bytes | None) -> bytes | None:
        if token is None:
            return b"INIT"
        if token == b"MID":
            return b"MORE"
        if token == self._done_payload:
            self.complete = True
            return None
        raise AssertionError("unexpected handshake token")

    def wrap(self, data: bytes) -> SimpleNamespace:
        return SimpleNamespace(data=b"W" + data, encrypted=True)

    def unwrap(self, data: bytes) -> SimpleNamespace:
        return SimpleNamespace(data=data[1:] if data.startswith(b"W") else data, encrypted=True)


class BrokenSealContext(FakeContext):
    def wrap(self, data: bytes) -> SimpleNamespace:
        return SimpleNamespace(data=b"W" + data, encrypted=False)


class FailSecondWrapContext(FakeContext):
    def __init__(self) -> None:
        super().__init__()
        self._wraps = 0

    def wrap(self, data: bytes) -> SimpleNamespace:
        self._wraps += 1
        return SimpleNamespace(data=b"W" + data, encrypted=self._wraps != SECOND_WRAP)


class UnencryptedUnwrapContext(FakeContext):
    def __init__(self, *, after: int) -> None:
        super().__init__()
        self._after = after
        self._unwraps = 0

    def unwrap(self, data: bytes) -> SimpleNamespace:
        self._unwraps += 1
        return SimpleNamespace(
            data=data[1:] if data.startswith(b"W") else data,
            encrypted=self._unwraps != self._after,
        )


class UnverifiedContext(FakeContext):
    def step(self, token: bytes | None) -> bytes | None:
        result = super().step(token)
        if token == self._done_payload:
            self.context_attr = 0x00
        return result


def _recv_exact(sock: socket.socket, size: int) -> bytes:
    data = b""
    while len(data) < size:
        chunk = sock.recv(size - len(data))
        if not chunk:
            break
        data += chunk
    return data


def _sealed(payload: bytes) -> bytes:
    return struct.pack("<I", len(payload) + 1) + b"W" + payload


def _server(
    sock: socket.socket,
    preamble: int,
    *,
    done: bool = True,
    error: bool = False,
    intermediate: bool = False,
) -> None:
    assert len(_recv_exact(sock, preamble)) == preamble
    sock.sendall(b"\x0a")
    header = _recv_exact(sock, HEADER)
    assert len(header) == HEADER
    assert header[0] == IN_PROGRESS
    size = (header[3] << 8) | header[4]
    assert _recv_exact(sock, size) == b"INIT"
    if error:
        sock.sendall(bytes([ERROR, 1, 0, 0, 1]) + b"E")
        return
    if not done:
        sock.sendall(bytes([IN_PROGRESS, 1, 0, 0, 1]) + b"X")
        return
    if intermediate:
        sock.sendall(bytes([IN_PROGRESS, 1, 0, 0, 3]) + b"MID")
        second = _recv_exact(sock, HEADER)
        assert second[0] == IN_PROGRESS
        assert _recv_exact(sock, (second[3] << 8) | second[4]) == b"MORE"
    sock.sendall(bytes([DONE, 1, 0, 0, 6]) + b"AP-REP")
    end = _recv_exact(sock, LENGTH)
    assert len(end) == LENGTH
    end_size = struct.unpack("<I", end)[0]
    assert _recv_exact(sock, end_size) == b"W\x0c"
    sock.sendall(_sealed(b"ack"))
    frame = _recv_exact(sock, LENGTH)
    assert len(frame) == LENGTH
    size = struct.unpack("<I", frame)[0]
    assert _recv_exact(sock, size).startswith(b"W\x06")
    sock.sendall(_sealed(encode_envelope(_response_document())))


def _response_document() -> bytes:
    return encode_document(_response_tree())


def _response_tree() -> Element:
    return Element(
        "Envelope",
        prefix="s",
        attributes=(
            ("xmlns", "s", SOAP),
            ("xmlns", "wsa", WSA),
            ("xmlns", "wxf", WXF),
            ("xmlns", "ad", AD),
        ),
        children=(
            Element(
                "Header",
                prefix="s",
                children=(
                    Element(
                        "Action",
                        prefix="wsa",
                        children=("http://schemas.xmlsoap.org/ws/2004/09/transfer/CreateResponse",),
                    ),
                    Element("RelatesTo", prefix="wsa", children=(MESSAGE_ID,)),
                ),
            ),
            Element(
                "Body",
                prefix="s",
                children=(
                    Element(
                        "ResourceCreated",
                        prefix="wxf",
                        children=(
                            Element(
                                "ReferenceParameters",
                                prefix="wsa",
                                children=(
                                    Element(
                                        "objectReferenceProperty",
                                        prefix="ad",
                                        children=(GUID,),
                                    ),
                                ),
                            ),
                        ),
                    ),
                ),
            ),
        ),
    )


def _endpoint(port: int = 9389) -> AdwsEndpoint:
    return AdwsEndpoint(
        host="dc1.example.test",
        service="host",
        username="svc@example.test",
        port=port,
        connect_host=None,
        connect_port=None,
    )


def _run_transport(  # noqa: PLR0913 - explicit scripted transport inputs
    monkeypatch: pytest.MonkeyPatch,
    context: FakeContext,
    *,
    port: int = 9389,
    error: bool = False,
    intermediate: bool = False,
    dispatch: list[int] | None = None,
) -> UUID:
    client, server = socket.socketpair()
    monkeypatch.setattr(socket, "create_connection", lambda *_args, **_kwargs: client)
    preamble = len(Preamble(_endpoint(port).resource_factory).encode())
    thread = threading.Thread(
        target=_server,
        args=(server, preamble),
        kwargs={"error": error, "intermediate": intermediate},
        daemon=True,
    )
    thread.start()
    try:
        with AdwsTransport(
            _endpoint(port), SecretStr("secret"), auth_factory=lambda *_: context
        ) as transport:
            request = build_create(
                "ou",
                name="Team",
                parent_reference=GUID,
                resource_factory=_endpoint(port).resource_factory,
                message_id=MESSAGE_ID,
            )
            created = transport.create(
                request, on_dispatch=(lambda: dispatch.append(1)) if dispatch is not None else None
            )
        return created.guid
    finally:
        server.close()
        thread.join(timeout=5)


def test_handshake_accepts_done_with_ap_rep_and_sealed_create(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    assert _run_transport(monkeypatch, FakeContext()) == UUID(GUID)


def test_handshake_error_is_a_definite_refusal(monkeypatch: pytest.MonkeyPatch) -> None:
    fake_context = FakeContext()
    with pytest.raises(AdwsError) as raised:
        _run_transport(monkeypatch, fake_context, error=True)
    assert raised.value.code == "permission_denied"
    assert not raised.value.effect_possible


def test_missing_done_is_unsupported(monkeypatch: pytest.MonkeyPatch) -> None:
    client, server = socket.socketpair()
    monkeypatch.setattr(socket, "create_connection", lambda *_args, **_kwargs: client)
    preamble = len(Preamble(_endpoint().resource_factory).encode())
    thread = threading.Thread(
        target=_server, args=(server, preamble), kwargs={"done": False}, daemon=True
    )
    thread.start()
    try:
        with (
            pytest.raises(AdwsError) as raised,
            AdwsTransport(_endpoint(), SecretStr("secret"), auth_factory=lambda *_: FakeContext()),
        ):
            pass
        assert raised.value.code == "permission_denied"
    finally:
        server.close()
        thread.join(timeout=5)


def test_unverified_context_is_refused(monkeypatch: pytest.MonkeyPatch) -> None:
    unverified_context = UnverifiedContext()
    with pytest.raises(AdwsError) as raised:
        _run_transport(monkeypatch, unverified_context)
    assert raised.value.code == "permission_denied"
    assert not raised.value.effect_possible


def test_unencrypted_wrap_is_refused_before_create(monkeypatch: pytest.MonkeyPatch) -> None:
    broken_seal_context = BrokenSealContext()
    with pytest.raises(AdwsError) as raised:
        _run_transport(monkeypatch, broken_seal_context)
    assert raised.value.code == "permission_denied"
    assert not raised.value.effect_possible


def test_endpoint_port_is_used_in_uri_and_socket() -> None:
    endpoint = _endpoint(12389)
    assert ":12389/" in endpoint.resource_factory
    assert endpoint.socket_target == ("dc1.example.test", 12389)
    forwarded = AdwsEndpoint(
        host="dc1.example.test",
        service="host",
        username="svc@example.test",
        port=12389,
        connect_host="127.0.0.1",
        connect_port=19389,
    )
    assert ":12389/" in forwarded.resource_factory
    assert forwarded.socket_target == ("127.0.0.1", 19389)


def test_host_requires_an_explicit_username() -> None:
    source = LdapConfig.model_validate(
        {
            "dialect": "active_directory",
            "mode": "ldaps",
            "hosts": ["unused"],
            "base_dn": "dc=example,dc=test",
            "bind_dn": "CN=bind,DC=example,DC=test",
            "bind_password_ref": SecretRef("secret://bind"),
            "adws_host": "dc1.example.test",
        }
    )
    assert AdwsEndpoint.from_source(source) is None


def test_intermediate_handshake_then_done(monkeypatch: pytest.MonkeyPatch) -> None:
    assert _run_transport(monkeypatch, FakeContext(), intermediate=True) == UUID(GUID)


def test_unencrypted_unwrap_before_dispatch_is_definite(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    unencrypted_unwrap_context = UnencryptedUnwrapContext(after=1)
    with pytest.raises(AdwsError) as raised:
        _run_transport(monkeypatch, unencrypted_unwrap_context)
    assert raised.value.code == "permission_denied"
    assert not raised.value.effect_possible


def test_unencrypted_unwrap_after_dispatch_is_unknown(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    unencrypted_unwrap_context = UnencryptedUnwrapContext(after=2)
    with pytest.raises(AdwsError) as raised:
        _run_transport(monkeypatch, unencrypted_unwrap_context)
    assert raised.value.code == "effect_unknown"
    assert raised.value.effect_possible


def test_dispatch_marker_is_after_seal_checks(monkeypatch: pytest.MonkeyPatch) -> None:
    dispatch: list[int] = []
    fail_second_wrap_context = FailSecondWrapContext()
    with pytest.raises(AdwsError) as raised:
        _run_transport(monkeypatch, fail_second_wrap_context, dispatch=dispatch)
    assert raised.value.code == "permission_denied"
    assert not raised.value.effect_possible
    assert dispatch == []

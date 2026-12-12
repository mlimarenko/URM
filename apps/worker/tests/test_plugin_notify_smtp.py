"""``notify.smtp``: конфигурация транспорта, сборка письма и его отправка.

Проверяется на границе провайдера: ``password_ref`` обязателен ровно тогда,
когда задан ``username``; плохой адрес отвергается pydantic'ом; действие
собирает UTF-8 письмо с корректным ``Subject`` и логинится резолвнутым
секретом; режим выбирает SMTP_SSL/STARTTLS/plain; сбой, отказ всех или части
получателей и обрыв поднимают ``NotifySmtpError``, а соединение закрывается в
``finally``; значение секрета не попадает в лог.
"""

from __future__ import annotations

import email
import json
import logging
import smtplib
import ssl
from collections.abc import Callable, Mapping
from email.header import decode_header, make_header
from typing import ClassVar, NoReturn

import pytest
from pydantic import ValidationError
from urm_notify_smtp.plugin import (
    NotifySendMessageIn,
    NotifySendMessageOut,
    NotifySmtp,
    NotifySmtpConfig,
    NotifySmtpError,
    send_notification,
)

from urm_worker.plugins import ActionContext, Secret, SecretRef

_SECRET = "s3cr3t-value-that-must-not-leak"
_USERNAME = "notify-svc@example.com"


class _RecordingSmtp:
    """Двойник ``smtplib.SMTP``/``SMTP_SSL``: пишет вызовы, ничего не шлёт."""

    kind: ClassVar[str] = "smtp"
    instances: ClassVar[list[_RecordingSmtp]] = []

    def __init__(
        self,
        host: str,
        port: int,
        timeout: float | None = None,
        context: ssl.SSLContext | None = None,
    ) -> None:
        self.host = host
        self.port = port
        self.timeout = timeout
        self.context = context
        self.logins: list[tuple[str, str]] = []
        self.sent: list[bytes] = []
        self.recipients: list[list[str]] = []
        self.starttls_contexts: list[ssl.SSLContext | None] = []
        self.quit_called = False
        self.closed = False
        _RecordingSmtp.instances.append(self)

    def login(self, user: str, password: str) -> None:
        self.logins.append((user, password))

    def starttls(self, *, context: ssl.SSLContext | None = None) -> None:
        self.starttls_contexts.append(context)

    def sendmail(self, _from_addr: str, _to_addrs: list[str], message: bytes) -> dict[str, object]:
        self.sent.append(message)
        self.recipients.append(list(_to_addrs))
        return {}

    def quit(self) -> None:
        self.quit_called = True

    def close(self) -> None:
        self.closed = True


class _RecordingSmtpSsl(_RecordingSmtp):
    kind = "smtps"


def _failing_smtp(*_args: object, **_kwargs: object) -> NoReturn:
    raise smtplib.SMTPConnectError(421, b"service not available")


def _hanging_smtp(*_args: object, **_kwargs: object) -> NoReturn:
    raise TimeoutError("connection timed out")


class _RefusingSmtp(_RecordingSmtp):
    def sendmail(self, _from_addr: str, to_addrs: list[str], message: bytes) -> dict[str, object]:
        self.sent.append(message)
        raise smtplib.SMTPRecipientsRefused({to_addrs[0]: (550, b"no such user")})


class _PartiallyRefusingSmtp(_RecordingSmtp):
    """Двойник, принявший часть получателей: ``sendmail`` возвращает отказ."""

    def sendmail(self, _from_addr: str, to_addrs: list[str], message: bytes) -> dict[str, object]:
        self.sent.append(message)
        self.recipients.append(list(to_addrs))
        return {to_addrs[1]: (550, b"no such user")}


@pytest.fixture(autouse=True)
def _clear_instances() -> None:
    _RecordingSmtp.instances.clear()


def _config(**overrides: object) -> NotifySmtpConfig:
    payload: dict[str, object] = {
        "hosts": ["smtp.example.com"],
        "port": 465,
        "mode": "smtps",
        "from_address": "noreply@example.com",
        "username": _USERNAME,
        "password_ref": "secret-ref:notify-svc",
    }
    payload.update(overrides)
    return NotifySmtpConfig.model_validate(payload)


def _message_input(config: NotifySmtpConfig, **overrides: object) -> NotifySendMessageIn:
    payload: dict[str, object] = {
        "source": config,
        "to": "dest@example.com",
        "subject": "Реквизиты доступа",
        "body": "Привет, мир",
    }
    payload.update(overrides)
    return NotifySendMessageIn.model_validate(payload)


def _ctx(secret: str = _SECRET) -> ActionContext:
    async def resolver(_ref: SecretRef) -> Secret:
        return Secret(secret)

    return ActionContext(secret_resolver=resolver)


def _install(
    monkeypatch: pytest.MonkeyPatch,
    smtp: Callable[..., object],
    smtp_ssl: Callable[..., object],
) -> None:
    monkeypatch.setattr(smtplib, "SMTP", smtp)
    monkeypatch.setattr(smtplib, "SMTP_SSL", smtp_ssl)


def test_capabilities_report_the_send_action() -> None:
    assert NotifySmtp().capabilities().actions == ("notify.send_message",)


def test_password_ref_is_required_when_username_is_set() -> None:
    with pytest.raises(ValidationError, match="password_ref обязателен"):
        _config(password_ref=None)


def test_password_ref_is_not_required_without_username() -> None:
    config = _config(username=None, password_ref=None)
    assert config.username is None
    assert config.password_ref is None


def test_hosts_must_not_be_empty() -> None:
    with pytest.raises(ValidationError):
        _config(hosts=[])


def test_a_bad_from_address_is_rejected() -> None:
    with pytest.raises(ValidationError):
        _config(from_address="not-an-address")


def test_a_bad_recipient_is_rejected() -> None:
    config = _config()
    with pytest.raises(ValidationError):
        _message_input(config, to="not-an-address")


def test_config_schema_marks_password_ref_as_a_secret_without_external_refs() -> None:
    schema = NotifySmtpConfig.model_json_schema()

    variants = schema["properties"]["password_ref"]["anyOf"]
    assert {"format": "urm-secret-ref", "type": "string"} in variants
    assert _external_refs(schema) == []


def _external_refs(node: object) -> list[str]:
    """``$ref``, ведущие за пределы этой схемы: у pydantic их быть не должно."""
    if isinstance(node, Mapping):
        external: list[str] = []
        for key, value in node.items():
            if key == "$ref" and not str(value).startswith("#"):
                external.append(str(value))
            else:
                external.extend(_external_refs(value))
        return external
    if isinstance(node, list):
        result: list[str] = []
        for item in node:
            result.extend(_external_refs(item))
        return result
    return []


@pytest.mark.asyncio
@pytest.mark.parametrize("body", ["Привет, мир", "Привет, мир\n", "Привет, мир\n\n", ""])
async def test_smtp_wire_preserves_literal_body(body: str, monkeypatch: pytest.MonkeyPatch) -> None:
    _install(monkeypatch, _RecordingSmtp, _RecordingSmtpSsl)
    await send_notification(_ctx(), _message_input(_config(), body=body))
    wire = _RecordingSmtp.instances[0].sent[0]
    message = email.message_from_bytes(wire)
    assert message.get_payload(decode=True) == body.encode("utf-8")
    assert wire.endswith(b"\r\n"), (
        "SMTP DATA must use CRLF without appending a decoded-body newline"
    )


@pytest.mark.asyncio
async def test_the_action_builds_a_utf8_message_and_logs_in_with_the_resolved_secret(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _install(monkeypatch, _RecordingSmtp, _RecordingSmtpSsl)

    result = await send_notification(_ctx(), _message_input(_config()))

    assert result == NotifySendMessageOut(accepted=["dest@example.com"])
    (instance,) = _RecordingSmtp.instances
    assert instance.kind == "smtps"
    assert (instance.host, instance.port) == ("smtp.example.com", 465)
    assert instance.logins == [(_USERNAME, _SECRET)]
    (raw,) = instance.sent
    assert isinstance(raw, bytes)
    message = email.message_from_bytes(raw)
    assert message["From"] == "noreply@example.com"
    assert message["To"] == "dest@example.com"
    assert str(make_header(decode_header(message["Subject"]))) == "Реквизиты доступа"
    payload = message.get_payload(decode=True)
    assert isinstance(payload, bytes)
    assert payload.decode("utf-8").strip() == "Привет, мир"
    # Тема не ASCII, поэтому в письме она закодирована по RFC 2047.
    assert "=?utf-8?" in str(message["Subject"])
    assert instance.quit_called


@pytest.mark.asyncio
async def test_multiple_recipients_share_one_message(monkeypatch: pytest.MonkeyPatch) -> None:
    _install(monkeypatch, _RecordingSmtp, _RecordingSmtpSsl)

    result = await send_notification(
        _ctx(), _message_input(_config(), to="a@example.com, b@example.com")
    )

    assert result == NotifySendMessageOut(accepted=["a@example.com", "b@example.com"])
    (instance,) = _RecordingSmtp.instances
    assert instance.recipients == [["a@example.com", "b@example.com"]]
    (raw,) = instance.sent
    message = email.message_from_bytes(raw)
    assert message["To"] == "a@example.com, b@example.com"


@pytest.mark.asyncio
async def test_no_recipients_skips_the_smtp_connection(monkeypatch: pytest.MonkeyPatch) -> None:
    _install(monkeypatch, _RecordingSmtp, _RecordingSmtpSsl)

    result = await send_notification(_ctx(), _message_input(_config(), to="  "))

    assert result == NotifySendMessageOut(accepted=[])
    assert _RecordingSmtp.instances == []


@pytest.mark.asyncio
async def test_starttls_mode_upgrades_a_plain_smtp_connection(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _install(monkeypatch, _RecordingSmtp, _RecordingSmtpSsl)

    await send_notification(_ctx(), _message_input(_config(mode="starttls", port=587)))

    (instance,) = _RecordingSmtp.instances
    assert instance.kind == "smtp"
    assert len(instance.starttls_contexts) == 1
    assert instance.starttls_contexts[0] is not None


@pytest.mark.asyncio
async def test_plain_mode_never_starts_tls(monkeypatch: pytest.MonkeyPatch) -> None:
    _install(monkeypatch, _RecordingSmtp, _RecordingSmtpSsl)

    await send_notification(_ctx(), _message_input(_config(mode="plain", port=25)))

    (instance,) = _RecordingSmtp.instances
    assert instance.kind == "smtp"
    assert instance.starttls_contexts == []


@pytest.mark.asyncio
async def test_a_failing_server_raises_the_typed_error(monkeypatch: pytest.MonkeyPatch) -> None:
    _install(monkeypatch, _failing_smtp, _failing_smtp)
    ctx = _ctx()
    config = _config()
    inp = _message_input(config)

    with pytest.raises(NotifySmtpError, match=r"smtp\.example\.com:465"):
        await send_notification(ctx, inp)


@pytest.mark.asyncio
async def test_a_hanging_server_raises_the_typed_error(monkeypatch: pytest.MonkeyPatch) -> None:
    _install(monkeypatch, _hanging_smtp, _hanging_smtp)
    ctx = _ctx()
    config = _config()
    inp = _message_input(config)

    with pytest.raises(NotifySmtpError, match="connection timed out"):
        await send_notification(ctx, inp)


@pytest.mark.asyncio
async def test_a_refused_recipient_raises_and_closes_the_connection(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _install(monkeypatch, _RefusingSmtp, _RefusingSmtp)
    ctx = _ctx()
    config = _config()
    inp = _message_input(config)

    with pytest.raises(NotifySmtpError, match="no such user"):
        await send_notification(ctx, inp)

    (instance,) = _RecordingSmtp.instances
    assert instance.quit_called


@pytest.mark.asyncio
async def test_a_partially_refused_message_raises_and_closes_the_connection(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _install(monkeypatch, _PartiallyRefusingSmtp, _PartiallyRefusingSmtp)

    ctx = _ctx()
    message_input = _message_input(_config(), to="a@example.com, b@example.com")
    with pytest.raises(NotifySmtpError) as error:
        await send_notification(ctx, message_input)

    assert "b@example.com" in str(error.value)
    assert "a@example.com" not in str(error.value)
    (instance,) = _RecordingSmtp.instances
    assert instance.quit_called


@pytest.mark.asyncio
async def test_the_resolved_secret_never_reaches_the_logs(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    _install(monkeypatch, _RecordingSmtp, _RecordingSmtpSsl)

    with caplog.at_level(logging.DEBUG, logger="urm_notify_smtp.plugin"):
        await send_notification(_ctx(), _message_input(_config()))

    assert caplog.records
    assert _SECRET not in caplog.text
    assert _SECRET not in json.dumps([record.getMessage() for record in caplog.records])

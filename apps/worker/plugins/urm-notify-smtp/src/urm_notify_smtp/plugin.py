"""Провайдер ``notify.smtp``: отправка одного письма через SMTP.

SMTP-уведомления URM (``docs/ru/connectors.md``). Действие
``notify.send_message`` собирает письмо, шлёт его одним получателям через
SMTPS/STARTTLS/plain и возвращает адрес, принятый сервером. Транспорт —
только стандартный ``smtplib``.

Пароль резолвится через ``ctx.secret(...)`` и не попадает ни в лог, ни в
текст ошибки. Сбой соединения, аутентификации или приёма — включая отказ
части получателей — поднимает ``NotifySmtpError``: типизированную громкую
ошибку вместо тихого пропуска.
"""

from __future__ import annotations

import asyncio
import logging
import re
import smtplib
import ssl
from email.message import EmailMessage
from email.policy import SMTP
from typing import Literal, Self

from pydantic import BaseModel, EmailStr, Field, TypeAdapter, field_validator, model_validator

from urm_worker.plugins import (
    ActionContext,
    Capabilities,
    Provider,
    SecretRef,
    action,
)

_LOGGER = logging.getLogger(__name__)


class NotifySmtpError(RuntimeError):
    """Письмо не отправлено: соединение, аутентификация или получатель отвергнуты."""


class NotifySmtpConfig(BaseModel):
    """``config_schema`` провайдера: транспорт конкретного экземпляра уведомителя."""

    hosts: list[str] = Field(
        min_length=1,
        title="SMTP-хосты",
        description="Список адресов SMTP-серверов (отправка идёт через первый).",
    )
    port: int = Field(
        title="Порт",
        description="TCP-порт SMTP: 465 (SMTPS) или 587 (STARTTLS).",
    )
    mode: Literal["smtps", "starttls", "plain"] = Field(
        title="Режим шифрования",
        description="Защита соединения: SMTPS, STARTTLS или без шифрования (plain).",
    )
    from_address: EmailStr = Field(
        title="Адрес отправителя",
        description="Email-адрес отправителя писем.",
    )
    username: str | None = Field(
        default=None,
        title="Имя пользователя",
        description="Логин SMTP (оставьте пустым, если вход без аутентификации).",
    )
    password_ref: SecretRef | None = Field(
        default=None,
        title="Секрет для аутентификации",
        description="Секрет с паролем для аутентификации на SMTP-сервере.",
    )
    timeout_seconds: int = Field(
        default=30,
        gt=0,
        title="Таймаут, секунды",
        description="Время ожидания ответа SMTP-сервера в секундах.",
    )

    @model_validator(mode="after")
    def _password_ref_follows_username(self) -> Self:
        # Без password_ref логин не пройдёт, а упасть это должно на границе
        # конфигурации, где ошибку видно сразу, а не при первом письме.
        if self.username is not None and self.password_ref is None:
            raise ValueError("password_ref обязателен, когда задан username")
        return self


class NotifySmtp(Provider):
    kind = "notify.smtp"
    config_schema = NotifySmtpConfig

    def capabilities(self) -> Capabilities:
        return Capabilities(actions=("notify.send_message",))


class NotifySendMessageIn(BaseModel):
    source: NotifySmtpConfig = Field(
        title="Параметры подключения к SMTP",
        description="SMTP-сервер и учётные данные отправителя.",
    )
    to: str = Field(
        default="",
        title="Получатель",
        description="Адрес получателя письма или список адресов через запятую.",
    )
    subject: str = Field(
        title="Тема",
        description="Тема письма.",
    )
    body: str = Field(
        title="Текст письма",
        description="Тело письма в виде обычного текста.",
    )

    @field_validator("to")
    @classmethod
    def recipients_are_addresses(cls, value: str) -> str:
        normalized = [
            str(TypeAdapter(EmailStr).validate_python(token))
            for token in re.split(r"[,;\s]+", value)
            if token
        ]
        return ", ".join(normalized)


class NotifySendMessageOut(BaseModel):
    accepted: list[str]


def _tls_context() -> ssl.SSLContext:
    """Контекст TLS для SMTPS и STARTTLS: проверка цепочки и hostname включена.

    Минимум задаётся явно: умолчание зависит от версии Python и настроек
    системы, а требование «не ниже TLS 1.2» должно быть видно в коде, а не
    следовать из чужого умолчания.
    """
    context = ssl.create_default_context()
    context.minimum_version = ssl.TLSVersion.TLSv1_2
    return context


def _connect(source: NotifySmtpConfig) -> smtplib.SMTP:
    host = source.hosts[0]
    timeout = source.timeout_seconds
    # Только адрес и режим: пароль и тело письма в лог не идут.
    _LOGGER.debug("SMTP %s:%s (%s)", host, source.port, source.mode)
    if source.mode == "smtps":
        return smtplib.SMTP_SSL(host, source.port, timeout=timeout, context=_tls_context())
    client = smtplib.SMTP(host, source.port, timeout=timeout)
    if source.mode == "starttls":
        client.starttls(context=_tls_context())
    return client


def _close_quietly(client: smtplib.SMTP) -> None:
    # Закрытие уже оборванного соединения не должно подменять исходную ошибку
    # отправки: quit() поднимает SMTPServerDisconnected — тогда просто close().
    try:
        client.quit()
    except (smtplib.SMTPException, OSError):
        client.close()


def _build_message(
    source: NotifySmtpConfig, recipients: list[str], subject: str, body: str
) -> EmailMessage:
    message = EmailMessage(policy=SMTP)
    message["From"] = str(source.from_address)
    message["To"] = ", ".join(recipients)
    message["Subject"] = subject
    # The text content manager adds a trailing newline. Encode the original
    # bytes instead: MIME transport CRLF must not rewrite the configured text.
    message.set_content(body.encode("utf-8"), maintype="text", subtype="plain", cte="base64")
    message.set_param("charset", "utf-8")
    return message


def _send_sync(
    source: NotifySmtpConfig,
    password: str | None,
    message: EmailMessage,
    recipients: list[str],
) -> list[str]:
    client = _connect(source)
    try:
        if source.username is not None:
            client.login(source.username, password or "")
        try:
            refused = client.sendmail(source.from_address, recipients, message.as_bytes())
        except smtplib.SMTPRecipientsRefused as error:
            raise NotifySmtpError(
                f"SMTP отверг получателей {recipients}: {error.recipients}"
            ) from error
        # sendmail возвращает словарь отвергнутых адресов, когда сервер принял
        # только часть получателей; пустой ответ значит «приняты все».
        if refused:
            raise NotifySmtpError(f"SMTP отверг получателей {sorted(refused)}: {refused}")
    finally:
        _close_quietly(client)
    return recipients


async def _send(
    source: NotifySmtpConfig,
    password: str | None,
    message: EmailMessage,
    recipients: list[str],
) -> list[str]:
    try:
        return await asyncio.to_thread(_send_sync, source, password, message, recipients)
    except (smtplib.SMTPException, OSError) as error:
        raise NotifySmtpError(
            f"SMTP {source.hosts[0]}:{source.port} ({source.mode}): {error}"
        ) from error


async def _resolve_password(ctx: ActionContext, source: NotifySmtpConfig) -> str | None:
    if source.password_ref is None:
        return None
    secret = await ctx.secret(source.password_ref)
    return secret.get_secret_value()


@action(
    "notify.send_message",
    inputs=NotifySendMessageIn,
    outputs=NotifySendMessageOut,
    example_output={"accepted": ["jdoe@example.com"]},
)
async def send_notification(ctx: ActionContext, inp: NotifySendMessageIn) -> NotifySendMessageOut:
    raw_to = str(inp.to).strip()
    if not raw_to:
        _LOGGER.info("notify.send_message: получатели не указаны, отправка пропущена")
        return NotifySendMessageOut(accepted=[])
    recipients = [r.strip() for r in re.split(r"[,;\s]+", raw_to) if r.strip()]
    if not recipients:
        return NotifySendMessageOut(accepted=[])
    password = await _resolve_password(ctx, inp.source)
    message = _build_message(inp.source, recipients, inp.subject, inp.body)
    accepted = await _send(inp.source, password, message, recipients)
    return NotifySendMessageOut(accepted=accepted)

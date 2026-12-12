"""Структурное логирование: stdlib ``logging`` с JSON-форматом.

Одна строка JSON на запись — единственный путь отправки: stdout собирает
Vector и раскладывает поля по VictoriaLogs. Поэтому ``service.name``,
``release``, ``request_id`` и ``exception.*`` пишутся здесь, а не вторым
экспортёром.
"""

from __future__ import annotations

import hashlib
import json
import logging
import os
import re
import sys
from collections.abc import Iterator, Mapping
from contextlib import contextmanager
from contextvars import ContextVar, Token
from datetime import UTC, datetime
from importlib.metadata import PackageNotFoundError, version
from pathlib import Path
from types import TracebackType
from typing import Final

from opentelemetry import trace

SERVICE_NAME: Final = "urm-worker"
RELEASE_ENV: Final = "URM_GIT_REVISION"
REDACTED: Final = "[redacted]"

_FINGERPRINT_LENGTH: Final = 16

type ExcInfo = (
    tuple[type[BaseException], BaseException, TracebackType | None] | tuple[None, None, None]
)

_request_id: ContextVar[str | None] = ContextVar("urm_request_id", default=None)

_RESERVED_RECORD_KEYS = frozenset(logging.LogRecord("", 0, "", 0, "", None, None).__dict__) | {
    "asctime",
    "message",
    "taskName",
}

_UUID = re.compile(r"\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b")
_HEX_ID = re.compile(r"\b[0-9a-f]{8,}\b")
_DIGITS = re.compile(r"\d+")

_BEARER = re.compile(r"(?i)\bbearer\s+\S+")
_JWT = re.compile(r"\beyJ[A-Za-z0-9_-]*\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+")
_SECRET_REF = re.compile(r"(?i)\bsecret://\S+")
_SECRET_VALUE = re.compile(r"(?i)\b(password|secret|token|authorization)=(\S+)")


def release_identity(environ: Mapping[str, str] | None = None) -> str:
    """Ревизия образа (``URM_GIT_REVISION``), иначе версия пакета."""
    env = os.environ if environ is None else environ
    revision = env.get(RELEASE_ENV, "").strip()
    if revision:
        return revision
    try:
        return version("urm-worker")
    except PackageNotFoundError:
        return "unknown"


def normalize_message(message: str) -> str:
    """Нижний регистр; UUID, hex-идентификаторы и числа схлопываются в ``_``.

    Один и тот же класс ошибки в одной точке должен давать одну строку, поэтому
    всё, что меняется от попытки к попытке, из текста уходит.
    """
    normalized = _UUID.sub("_", message.lower())
    normalized = _HEX_ID.sub("_", normalized)
    return _DIGITS.sub("_", normalized)


def error_fingerprint(
    exc_type: type[BaseException] | None,
    exc_value: BaseException | None,
    exc_traceback: TracebackType | None,
) -> str:
    """Стабильный идентификатор ошибки: сервис, тип, нормализованный текст, кадр."""
    type_name = exc_type.__name__ if exc_type is not None else "Exception"
    message = normalize_message(str(exc_value) if exc_value is not None else "")
    material = "|".join((SERVICE_NAME, type_name, message, _frame_site(exc_traceback)))
    return hashlib.sha256(material.encode("utf-8")).hexdigest()[:_FINGERPRINT_LENGTH]


def _frame_site(traceback: TracebackType | None) -> str:
    """Последний кадр стека: имя файла и строка, где ошибка возникла.

    Только имя файла, без каталога установки: отчёт не должен расходиться между
    dev-деревом и образом.
    """
    frame = traceback
    site = ""
    while frame is not None:
        site = f"{Path(frame.tb_frame.f_code.co_filename).name}:{frame.tb_lineno}"
        frame = frame.tb_next
    return site


def scrub_log_text(text: str) -> str:
    """Замаскировать то, что не должно попасть в лог.

    Ссылки ``secret://``, bearer-токены, JWT и значения ``password=``,
    ``secret=``, ``token=``, ``authorization=``.
    """
    scrubbed = _BEARER.sub(f"Bearer {REDACTED}", text)
    scrubbed = _JWT.sub(REDACTED, scrubbed)
    scrubbed = _SECRET_REF.sub(f"secret://{REDACTED}", scrubbed)
    return _SECRET_VALUE.sub(lambda match: f"{match.group(1)}={REDACTED}", scrubbed)


def set_request_id(value: str | None) -> Token[str | None]:
    """Задать request_id текущего контекста; снимается ``reset`` этого token'а."""
    return _request_id.set(value)


@contextmanager
def request_id_scope(value: str | None) -> Iterator[None]:
    """request_id на время блока; выход восстанавливает прежнее значение."""
    token = set_request_id(value)
    try:
        yield
    finally:
        _request_id.reset(token)


def current_request_id() -> str | None:
    """request_id текущего контекста или ``None``, если он не задан."""
    return _request_id.get()


class JsonFormatter(logging.Formatter):
    """Форматирует запись лога одной JSON-строкой."""

    def __init__(self) -> None:
        super().__init__()
        # Ревизия не меняется за время жизни процесса: читаем её один раз на
        # форматтер, а не на каждую запись.
        self._release = release_identity()

    def format(self, record: logging.LogRecord) -> str:
        payload: dict[str, object] = {
            "timestamp": datetime.fromtimestamp(record.created, tz=UTC).isoformat(),
            "level": record.levelname.lower(),
            "logger": record.name,
            "service.name": SERVICE_NAME,
            "release": self._release,
            "message": scrub_log_text(record.getMessage()),
        }
        request_id = current_request_id()
        if request_id:
            payload["request_id"] = request_id
        for key, value in record.__dict__.items():
            if key not in _RESERVED_RECORD_KEYS:
                payload[key] = scrub_log_text(value) if isinstance(value, str) else value
        span_context = trace.get_current_span().get_span_context()
        if span_context.is_valid:
            payload["trace_id"] = format(span_context.trace_id, "032x")
            payload["span_id"] = format(span_context.span_id, "016x")
        if record.exc_info is not None:
            payload.update(self._exception_fields(record.exc_info))
        return json.dumps(payload, ensure_ascii=False, default=str)

    def _exception_fields(self, exc_info: ExcInfo) -> dict[str, str]:
        """``exception.*`` и ``error.fingerprint``: разбор вместо одной строки."""
        exc_type, exc_value, exc_traceback = exc_info
        if exc_type is None or exc_value is None:
            return {}
        return {
            "exception.type": exc_type.__name__,
            "exception.message": scrub_log_text(str(exc_value)),
            "exception.stacktrace": scrub_log_text(self.formatException(exc_info)),
            "error.fingerprint": error_fingerprint(exc_type, exc_value, exc_traceback),
        }


def configure_logging(level: str) -> None:
    """Настроить корневой логгер на JSON-вывод в stdout."""
    handler = logging.StreamHandler(sys.stdout)
    handler.setFormatter(JsonFormatter())
    root = logging.getLogger()
    root.handlers.clear()
    root.addHandler(handler)
    root.setLevel(level.upper())

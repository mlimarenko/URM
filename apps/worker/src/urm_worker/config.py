"""Конфигурация воркера: переменные окружения с префиксом ``URM_WORKER_``."""

from __future__ import annotations

from pathlib import Path
from typing import Annotated, Literal

from pydantic import AfterValidator, AnyHttpUrl, Field, ValidationError
from pydantic_settings import BaseSettings, SettingsConfigDict

MIN_PORT = 0  # 0 — «любой свободный порт», допустимо для адреса прослушивания
MAX_PORT = 65535

LogLevel = Literal["debug", "info", "warning", "error", "critical"]


def split_host_port(value: str) -> tuple[str, int]:
    """Разобрать ``host:port``; поднять ``ValueError`` с внятным текстом."""
    host, separator, port_text = value.rpartition(":")
    if not separator or not host:
        message = f"ожидается 'host:port', получено {value!r}"
        raise ValueError(message)
    try:
        port = int(port_text)
    except ValueError:
        message = f"порт должен быть целым числом, получено {port_text!r}"
        raise ValueError(message) from None
    if not MIN_PORT <= port <= MAX_PORT:
        message = f"порт вне диапазона {MIN_PORT}..{MAX_PORT}: {port}"
        raise ValueError(message)
    return host, port


def _validate_host_port(value: str) -> str:
    split_host_port(value)
    return value


HostPort = Annotated[str, AfterValidator(_validate_host_port)]


class WorkerConfig(BaseSettings):
    """Настройки воркера. Значения читаются при создании экземпляра."""

    model_config = SettingsConfigDict(
        env_prefix="URM_WORKER_",
        case_sensitive=False,
        extra="ignore",
    )

    api_url: AnyHttpUrl = Field(
        default=AnyHttpUrl("http://api:8080"),
        description=(
            "Базовый адрес внутреннего API URM. По умолчанию — http внутри "
            "приватной compose-сети контейнеров: TLS там не настроен, трафик не "
            "покидает узел, поэтому http здесь не ослабление, а факт топологии; "
            "внешняя установка задаёт URM_WORKER_API_URL явно."
        ),
    )
    internal_token: str | None = Field(
        default=None,
        validation_alias="URM_INTERNAL_WORKER_TOKEN",
        description=(
            "Общий bearer-токен для /internal/* — без префикса "
            "URM_WORKER_: тот же секрет, что читает apps/api "
            "(internal::INTERNAL_WORKER_TOKEN_ENV) напрямую из окружения. "
            "Необязателен здесь и всегда есть значение по умолчанию — в "
            "отличие от API, где его отсутствие обязано ронять процесс: "
            "регистрация манифеста деградирует при недоступном "
            "токене/API, а не роняет worker целиком (health-сервер и "
            "Temporal-воркер не должны зависеть от того, настроена ли она)."
        ),
    )
    temporal_address: HostPort = Field(
        default="temporal:7233",
        description="Адрес Temporal frontend",
    )
    temporal_namespace: str = Field(default="default", min_length=1)
    task_queue: str = Field(default="urm", min_length=1)
    health_listen: HostPort = Field(
        default="0.0.0.0:8081",
        description="Адрес health-эндпоинтов воркера",
    )
    log_level: LogLevel = Field(default="info")
    api_timeout_seconds: float = Field(default=30.0, gt=0.0)
    api_ca_file: Path | None = Field(default=None)
    plugin_dir: Path = Field(default=Path("/opt/urm/plugins"))
    max_concurrent_activities: int = Field(default=50, ge=1)
    max_concurrent_workflow_tasks: int = Field(default=50, ge=1)
    max_concurrent_actions: int = Field(default=25, ge=1)
    temporal_tls: bool = Field(default=False)
    temporal_tls_ca_file: Path | None = Field(default=None)
    temporal_tls_cert_file: Path | None = Field(default=None)
    temporal_tls_key_file: Path | None = Field(default=None)

    @property
    def health_endpoint(self) -> tuple[str, int]:
        """Хост и порт health-сервера."""
        return split_host_port(self.health_listen)

    def describe(self) -> dict[str, str]:
        """Безопасное для логов описание конфигурации (без секретов).

        ``internal_token_configured`` — да/нет, никогда сам токен."""
        return {
            "api_url": str(self.api_url),
            "temporal_address": self.temporal_address,
            "temporal_namespace": self.temporal_namespace,
            "task_queue": self.task_queue,
            "health_listen": self.health_listen,
            "log_level": self.log_level,
            "internal_token_configured": str(self.internal_token is not None),
        }


def format_config_error(error: ValidationError) -> str:
    """Собрать читаемое сообщение об ошибке конфигурации."""
    lines = ["Некорректная конфигурация воркера (переменные окружения URM_WORKER_*):"]
    for item in error.errors():
        location = ".".join(str(part) for part in item["loc"]) or "<root>"
        variable = f"URM_WORKER_{location.upper()}"
        lines.append(f"  {variable}: {item['msg']}")
    return "\n".join(lines)


def load_config() -> WorkerConfig:
    """Прочитать конфигурацию из окружения."""
    return WorkerConfig()

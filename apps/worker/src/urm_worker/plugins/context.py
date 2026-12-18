"""``ActionContext``: то, что ``@action``-обработчик получает при вызове.

``secret()`` не знает, откуда берётся значение: контекст получает
``SecretResolver`` — асинхронный вызов «ссылка → ``Secret``». В боевом
worker'е это ``urm_worker.internal_api.secret_resolver`` (``GET
/internal/secrets/{name}``, ``apps/api/crates/urm-api/src/internal.rs``);
в тестах — словарь. Заглушки с синтетическим значением нет: единственный
путь получить секрет — резолвер, который вызывающий обязан передать.

Значение оборачивается в ``pydantic.SecretStr``, а не в собственный класс:
подкласс ``str`` с переопределённым ``__str__`` всё ещё отдаёт настоящее
значение через конкатенацию (``"x" + secret``) и через JSON/``repr``-обходы,
минующие ``__str__`` — измерено отдельно. ``SecretStr`` не наследует ``str``:
конкатенация поднимает ``TypeError``, ``json.dumps`` поднимает ``TypeError``, а
достать значение можно только явным ``get_secret_value()``.

Запуск внешнего инструмента — :meth:`ActionContext.run_tool`: контекст не
имеет собственного исполнителя и запасного вывода, а передаёт обязательные
``tool_log_writer``, ``tool_redactor`` и ``tool_result_sink`` в единую реализацию
:func:`urm_worker.plugins.tools.run_tool`. Секрет, разорванный границей
чтения, закрывается там же (``sensitive_values``).
"""

from __future__ import annotations

import asyncio
import uuid
from collections.abc import Awaitable, Callable, Mapping, Sequence
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path
from typing import TYPE_CHECKING, Any

from pydantic import GetCoreSchemaHandler, GetJsonSchemaHandler, SecretStr
from pydantic_core import core_schema

from urm_worker.access_contract import AccessActionResult, ResolvedAccount
from urm_worker.plugins.artifacts import ArtifactRecord, ToolArtifact, unavailable_artifacts
from urm_worker.plugins.tools import (
    SensitiveValues,
    ToolCancelledError,
    ToolLaunchError,
    ToolLine,
    ToolLogWriter,
    ToolNotConfiguredError,
    ToolRedactor,
    ToolResult,
    ToolResultRecord,
    ToolResultSink,
    ToolTruncation,
    require_sync_sink,
)
from urm_worker.plugins.tools import (
    run_tool as _run_tool,
)
from urm_worker.run_contract import MAX_TOOL_INVOCATION, ToolOutcome

if TYPE_CHECKING:
    from urm_worker.plugins.resources import (
        ResourceExecutionReceipt,
        ResourceOperationIntent,
        ResourcePlanReceipt,
    )

# Псевдоним, а не `type Secret = SecretStr` (PEP 695): та форма создаёт
# `TypeAliasType`, который не годится как конструктор — `Secret(...)` ниже
# должен звать сам класс.
Secret = SecretStr

SECRET_REF_SCHEME = "secret://"


class SecretRef(str):
    """Непрозрачная ссылка на секрет (например, DN пароля bind), не сам секрет.

    Подкласс ``str`` без переопределения схемы pydantic не порождается как
    поле модели («Unable to generate pydantic-core schema»,
    https://errors.pydantic.dev/2.13/u/schema-for-unknown-type) — плагины
    объявляют это поле в собственных pydantic-моделях входа (см.
    ``tests/fixtures/example_plugin``), поэтому схема нужна здесь, а не только
    в тестах."""

    @classmethod
    def __get_pydantic_core_schema__(
        cls,
        _source_type: Any,  # noqa: ANN401 — сигнатура диктуется pydantic
        _handler: GetCoreSchemaHandler,
    ) -> core_schema.CoreSchema:
        return core_schema.no_info_after_validator_function(cls, core_schema.str_schema())

    @classmethod
    def __get_pydantic_json_schema__(
        cls,
        core_schema_obj: core_schema.CoreSchema,
        handler: GetJsonSchemaHandler,
    ) -> dict[str, Any]:
        """Пометить поле в JSON-схеме манифеста как ссылку на секрет, а не
        обычную строку — иначе манифест, который читает UI для построения формы,
        не отличит ``bind_password_ref`` от произвольного текста."""
        json_schema = handler(core_schema_obj)
        json_schema["format"] = "urm-secret-ref"
        return json_schema


def secret_ref(name: str) -> SecretRef:
    """Представить имя записи хранилища в transport-форме для workflow payload'ов."""
    return SecretRef(f"{SECRET_REF_SCHEME}{name}")


def secret_ref_name(value: str) -> str:
    """Вернуть имя из transport-ссылки или прежнее bare имя конфигурации."""
    return value.removeprefix(SECRET_REF_SCHEME)


SecretResolver = Callable[[SecretRef], Awaitable[Secret]]
"""Ссылка → значение. Единственный источник секретов для обработчика действия."""


@dataclass(kw_only=True)
class ActionContext:
    """Контекст одного вызова ``@action``-обработчика."""

    secret_resolver: SecretResolver
    #: Ключ идемпотентности вызова. По умолчанию — свежий UUID на экземпляр:
    #: SDK-контекст не обязан знать журнальную идентичность, а plugin/tool
    #: вызывающие его не меняют. Template-activity передаёт канонический
    #: ``step_idempotency_token`` явно.
    idempotency_key: str = field(default_factory=lambda: str(uuid.uuid4()))
    tool_log_writer: ToolLogWriter | None = None
    tool_redactor: ToolRedactor | None = None
    tool_sensitive_values: SensitiveValues | None = None
    tool_result_sink: ToolResultSink | None = None
    access_action: Callable[[Mapping[str, Any]], Awaitable[AccessActionResult]] | None = None
    account_resolution: Callable[[Mapping[str, Any]], Awaitable[ResolvedAccount]] | None = None
    resource_operation: Callable[[uuid.UUID], Awaitable[ResourceExecutionReceipt]] | None = None
    resource_plan: Callable[[ResourceOperationIntent], Awaitable[ResourcePlanReceipt]] | None = None
    prior_outputs: dict[str, Any] | None = None

    async def secret(self, ref: SecretRef) -> Secret:
        """Разрешить ссылку через резолвер. Значение не логируется здесь и
        не должно логироваться обработчиком — оно доступно только через
        ``get_secret_value()``."""
        return await self.secret_resolver(ref)

    async def run_tool(  # noqa: PLR0913 — mirrors the canonical tool runner SDK
        self,
        argv: Sequence[str],
        *,
        tool: str,
        timeout_seconds: float,
        cwd: Path | None = None,
        env: Mapping[str, str] | None = None,
        artifacts: Sequence[ToolArtifact] = (),
    ) -> ToolResult:
        """Запустить внешний инструмент с живым отредактированным выводом.

        Единственная реализация — :func:`urm_worker.plugins.tools.run_tool`;
        контекст лишь передаёт обязательные ``tool_log_writer``,
        ``tool_redactor`` и ``tool_result_sink``. Нет их — отказ
        (:class:`ToolNotConfiguredError`) до старта процесса, а не тихий вывод в
        консоль. Номер ``invocation`` занимается у приёмника до ожидания
        запуска: параллельные вызовы не переупорядочат идентичность, а вызов
        сверх потолка отвергается до старта. ``tool_sensitive_values`` закрывает
        значения секретов целиком, включая разрыв границей чтения (см.
        ``plugins/tools.py``).
        """
        writer = self.tool_log_writer
        redactor = self.tool_redactor
        sink = self.tool_result_sink
        if writer is None or redactor is None or sink is None:
            message = (
                "ActionContext.run_tool: не заданы tool_log_writer, "
                "tool_redactor и/или tool_result_sink"
            )
            raise ToolNotConfiguredError(message)
        require_sync_sink(sink)
        invocation = _reserve_invocation(sink)
        started_at = datetime.now(tz=UTC)
        try:
            result = await _run_tool(
                argv,
                tool=tool,
                timeout_seconds=timeout_seconds,
                emit=writer,
                redact=redactor,
                cwd=cwd,
                env=env,
                sensitive_values=self.tool_sensitive_values,
                artifacts=artifacts,
            )
        except ToolCancelledError as error:
            # The canonical runner has reaped the group and finished redaction.
            capture = error.result
            sink(
                _record(
                    invocation,
                    tool=tool,
                    started_at=started_at,
                    outcome="canceled",
                    exit_code=None,
                    stdout=capture.stdout,
                    stderr=capture.stderr,
                    truncation=capture.truncation,
                    artifacts=unavailable_artifacts(artifacts, self.tool_sensitive_values),
                )
            )
            # Captured content belongs only to the sink, not Temporal exceptions.
            raise asyncio.CancelledError from None
        except ToolLaunchError:
            sink(
                _record(
                    invocation,
                    tool=tool,
                    started_at=started_at,
                    outcome="launch_failed",
                    exit_code=None,
                    artifacts=unavailable_artifacts(artifacts, self.tool_sensitive_values),
                )
            )
            raise
        sink(
            _record(
                invocation,
                tool=tool,
                started_at=started_at,
                outcome="timed_out" if result.timed_out else "completed",
                exit_code=result.exit_code,
                stdout=result.stdout,
                stderr=result.stderr,
                truncation=result.truncation,
                artifacts=result.artifacts,
            )
        )
        writer(
            ToolLine(
                tool=tool,
                stream="log",
                message=(
                    f"Инструмент завершён: код выхода {result.exit_code}; "
                    f"таймаут: {'да' if result.timed_out else 'нет'}"
                ),
                level="warning" if result.timed_out or result.exit_code != 0 else "info",
            )
        )
        truncation = result.truncation
        if (
            truncation.stdout_truncated
            or truncation.stderr_truncated
            or truncation.redaction_gap
            or truncation.capture_errors
        ):
            writer(
                ToolLine(
                    tool=tool,
                    stream="log",
                    level="warning",
                    message=(
                        "Вывод инструмента доставлен не полностью: "
                        "превышен предел захвата или очистка/доставка недоступна."
                    ),
                )
            )
        return result


def _reserve_invocation(sink: ToolResultSink) -> int:
    """Занять номер и проверить его до запуска процесса.

    Чужой приёмник не должен протащить мусор мимо границы контракта (``bool``,
    не-целое, вне ``1..64``): отказ случается до старта, а не после побочного
    эффекта инструмента.
    """
    invocation = sink.reserve()
    if isinstance(invocation, bool) or not isinstance(invocation, int):
        message = "tool_result_sink.reserve должен вернуть целое число"
        raise TypeError(message)
    if not 1 <= invocation <= MAX_TOOL_INVOCATION:
        message = f"tool_result_sink.reserve вернул номер вне 1..{MAX_TOOL_INVOCATION}"
        raise ValueError(message)
    return invocation


def _record(  # noqa: PLR0913 — агрегация полей записи
    invocation: int,
    *,
    tool: str,
    started_at: datetime,
    outcome: ToolOutcome,
    exit_code: int | None,
    stdout: str = "",
    stderr: str = "",
    truncation: ToolTruncation | None = None,
    artifacts: tuple[ArtifactRecord, ...] = (),
) -> ToolResultRecord:
    """Собрать запись результата: время завершения — момент вызова."""
    return ToolResultRecord(
        invocation=invocation,
        tool=tool,
        started_at=started_at,
        finished_at=datetime.now(tz=UTC),
        outcome=outcome,
        exit_code=exit_code,
        stdout=stdout,
        stderr=stderr,
        truncation=truncation if truncation is not None else ToolTruncation(),
        artifacts=artifacts,
    )

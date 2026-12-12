"""Контракт отчёта о запуске воркфлоу: имя activity и модель, общие для
воркфлоу и activity.

Отдельный модуль по той же причине, что ``sync_contract``: sandbox воркфлоу
переимпортирует модуль, в котором объявлен воркфлоу, и запрещает
недетерминированные модули — сеть живёт в activity (``run_reporting``), а
воркфлоу видит только эту модель и правило допуска (``admit_run``). Импорты
здесь детерминированы (``pydantic``, ``datetime``, ``temporalio``), как и
требует sandbox.
"""

from __future__ import annotations

from collections.abc import Awaitable, Callable
from datetime import datetime, timedelta
from typing import Annotated, Any, Literal

from pydantic import BaseModel, ConfigDict, Field, model_validator
from temporalio import workflow
from temporalio.common import RetryPolicy
from temporalio.exceptions import ApplicationError, CancelledError

#: Имя activity, которой воркфлоу отправляет состояние запуска.
REPORT_RUN_ACTIVITY = "urm.report-run"

#: Имя activity, которой воркфлоу отправляет шаги запуска.
REPORT_RUN_STEPS_ACTIVITY = "urm.report-run-steps"

#: Тип ошибки, которой ``admit_run`` называет недоступный допуск запуска.
ADMISSION_UNAVAILABLE = "RunAdmissionUnavailable"

#: Имя activity, которой короткое расписание заявок применяет запрошенные
#: из портала отмены запусков. Одна activity на весь разбор: клиент Temporal
#: доступен внутри activity (``activity.client()``), а сам воркфлоу остаётся
#: детерминированным.
APPLY_CANCEL_REQUESTS_ACTIVITY = "urm.apply-cancel-requests"
CHECK_RUN_CANCEL_REQUEST_ACTIVITY = "urm.check-run-cancel-request"

#: Тип воркфлоу синхронизации источника — значение колонки
#: ``run.workflow_type`` и одновременно имя воркфлоу.
SYNC_SOURCE_WORKFLOW_TYPE = "urm.sync-source"

#: Состояния запуска, которые принимает API (``internal.rs``'s
#: ``RUN_STATUSES``).
RunStatus = Literal["running", "succeeded", "failed", "canceled"]

#: Состояния реально исполняемого шага; planned используется только dry-run.
RunStepStatus = Literal["running", "succeeded", "failed"]


class RunReport(BaseModel):
    """Один запуск воркфлоу: зеркало тела ``POST /internal/runs`` поле в поле.
    Секретов здесь структурно нет — только идентификаторы, состояние, время и
    текст ошибки."""

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    temporal_workflow_id: str
    temporal_run_id: str
    workflow_type: str
    source_id: str | None = None
    status: RunStatus
    started_at: datetime
    finished_at: datetime | None = None
    error: str | None = None
    #: Планирование исполняет тот же интерпретатор без вызова действий плагинов.
    is_dry_run: bool = False
    #: Шаблон, если прогон запущен из него: имя и ревизия принятой заявки.
    template_name: str | None = None
    template_revision: int | None = Field(default=None, strict=True, ge=1)
    #: UUID неизменяемой заявки; отсутствует только у запусков других типов.
    template_run_request_id: str | None = None
    #: Расписание, если прогон запущен по тику: идентификатор определения.
    schedule_id: str | None = None

    @model_validator(mode="after")
    def _request_provenance(self) -> RunReport:
        metadata = (self.template_name, self.template_revision, self.template_run_request_id)
        if (
            self.workflow_type == "urm.run-template" or any(value is not None for value in metadata)
        ) and any(value is None for value in metadata):
            raise ValueError("template run report requires complete request provenance")
        return self


async def admit_run(report: RunReport, *, timeout: timedelta) -> None:
    """Зарегистрировать запуск в API до первого журнального шага.

    Первый отчёт о запуске — не телеметрия: ``POST /internal/runs`` создаёт
    строку ``run``, по которой ``POST /internal/runs/{id}/journal/open`` находит
    прогон. Потерянный первый отчёт оставлял бы каждый следующий шаг без
    журнала и отвечал бы ``404`` на открытие шага — исход, который выглядит как
    чужая ошибка маршрута, а не как недоступный допуск. Поэтому сбой допуска
    называется явно (``RunAdmissionUnavailable``) и роняет прогон до первого
    шага; терминальные отчёты и отчёты о шагах остаются телеметрией.
    """
    try:
        await workflow.execute_activity(
            REPORT_RUN_ACTIVITY,
            report,
            start_to_close_timeout=timeout,
            retry_policy=RetryPolicy(maximum_attempts=3),
        )
    except CancelledError:
        raise
    except Exception as error:
        message = f"run admission failed: {type(error).__name__}"
        raise ApplicationError(message, type=ADMISSION_UNAVAILABLE) from error


class RunStep(BaseModel):
    """Один шаг запуска для canonical journal open/close. ``detail`` — короткая
    человекочитаемая сводка (счётчики), никогда не payload.

    ``inputs`` и ``outputs`` — безопасные payload'ы шага: секреты в них уже
    заменены воркером на плейсхолдер, API лишь сохраняет их как есть.
    ``None`` — шаг не отчитался ни о входах, ни о выходах.

    ``attempt`` — номер отчитавшейся попытки (у activity действия — номер
    попытки Temporal), ``max_attempts`` — предел попыток из retry-политики
    узла. API отвергает ``attempt > max_attempts``.
    """

    name: str
    #: Явная идентичность стадии; display name не заменяет её.
    node_id: str = Field(min_length=1, strict=True)
    status: RunStepStatus
    started_at: datetime
    finished_at: datetime | None = None
    detail: str | None = None
    inputs: dict[str, Any] | None = None
    outputs: dict[str, Any] | None = None
    attempt: int = Field(default=1, ge=1)
    max_attempts: int = Field(default=1, ge=1)


#: Уровни строки лога шага, которые принимает API
#: (``internal.rs``'s ``STEP_LOG_LEVELS``).
StepLogLevel = Literal["debug", "info", "warning", "error"]
StepLogStream = Literal["log", "stdout", "stderr"]
MAX_STEP_LOG_SOURCE_CHARS = 128


class StepLogLine(BaseModel):
    """Одна строка лога шага: зеркало элемента ``lines`` тела
    ``POST /internal/journal/steps/{step_id}/logs``.

    ``seq`` монотонен от 1 внутри ``(step_id, attempt)`` и служит
    ключом идемпотентности вместе с ними; ``at`` — RFC3339 UTC; ``message``
    уже отредактирован (секреты заменены плейсхолдером) и обрезан до потолка.
    """

    seq: int
    at: datetime
    level: StepLogLevel
    message: str
    stream: StepLogStream = "log"
    tool: str | None = None
    provider: str | None = None
    # Internal monotonic removal only; execution metadata remains immutable.
    suppress_sensitive: bool = False

    @model_validator(mode="after")
    def _check_suppression(self) -> StepLogLine:
        if self.suppress_sensitive and self.message != "[redacted]":
            raise ValueError("suppressed log message must be [redacted]")
        return self


class StepLogBatch(BaseModel):
    """Одна пачка строк лога одной попытки шага."""

    attempt: int
    lines: list[StepLogLine]


#: Исход запуска инструмента, который принимает API (``internal.rs``'s
#: ``TOOL_RESULT_OUTCOMES``).
ToolOutcome = Literal["completed", "timed_out", "canceled", "launch_failed"]

#: Сквозной потолок номера вызова инструмента внутри ``(step_id,
#: attempt)``: дальше строка не создаётся.
MAX_TOOL_INVOCATION = 64

#: Потолок одной пачки результатов в одном POST.
MAX_TOOL_RESULTS_PER_BATCH = 4

#: Потолок одного потока вывода инструмента на провод: байты UTF-8.
MAX_TOOL_OUTPUT_BYTES = 65536

#: Потолок идентификатора инструмента и провайдера на проводе.
MAX_TOOL_ID_CHARS = 64
MAX_TOOL_PROVIDER_CHARS = 128

MAX_TOOL_ARTIFACTS = 4
MAX_TOOL_ARTIFACT_BYTES = 1024 * 1024
MAX_ATTEMPT_ARTIFACT_BYTES = 16 * 1024 * 1024
ArtifactUnavailableReason = Literal[
    "not_found",
    "not_regular",
    "too_large",
    "read_failed",
    "sensitive_content",
    "attempt_limit",
    "not_captured",
]


class CapturedToolArtifact(BaseModel):
    """Internal transport only; never an activity result or Temporal payload."""

    state: Literal["captured"] = "captured"
    name: str = Field(min_length=1, max_length=160, repr=False)
    content_base64: str = Field(repr=False)


class UnavailableToolArtifact(BaseModel):
    """An explicit loss, without partial bytes or exception text."""

    state: Literal["unavailable"] = "unavailable"
    name: str = Field(min_length=1, max_length=160, repr=False)
    reason: ArtifactUnavailableReason


ToolArtifactInput = Annotated[
    CapturedToolArtifact | UnavailableToolArtifact, Field(discriminator="state")
]


class ToolResultInput(BaseModel):
    """Зеркало элемента ``results`` тела
    ``POST /internal/journal/steps/{step_id}/tools`` поле в поле.

    ``invocation`` — сквозной номер вызова инструмента внутри
    ``(run_id, step_name, attempt)``, а не внутри одного инструмента:
    параллельные вызовы не должны столкнуться идентичностью. ``stdout`` и
    ``stderr`` — уже отредактированный текст (не бинарь), каждый не длиннее
    :data:`MAX_TOOL_OUTPUT_BYTES` байт UTF-8 и без NUL. ``exit_code`` обязателен
    для ``completed``/``timed_out`` и пуст для ``canceled``/``launch_failed``;
    ``capture_errors`` — нормированные имена категорий, не текст исключения.
    """

    invocation: int = Field(ge=1, le=MAX_TOOL_INVOCATION)
    tool: str = Field(min_length=1, max_length=MAX_TOOL_ID_CHARS)
    provider: str | None = Field(default=None, max_length=MAX_TOOL_PROVIDER_CHARS)
    started_at: datetime
    finished_at: datetime
    outcome: ToolOutcome
    exit_code: int | None = None
    stdout: str = ""
    stderr: str = ""
    stdout_truncated: bool = False
    stderr_truncated: bool = False
    stdout_line_split: bool = False
    stderr_line_split: bool = False
    redaction_gap: bool = False
    # A monotonic removal, never permission to overwrite execution metadata.
    suppress_sensitive: bool = False
    capture_errors: list[str] = Field(default_factory=list)
    artifacts: list[ToolArtifactInput] = Field(default_factory=list, max_length=MAX_TOOL_ARTIFACTS)

    @model_validator(mode="after")
    def _check_invariants(self) -> ToolResultInput:
        """Держать те же инварианты, что проверяет API, до отправки."""
        if self.finished_at < self.started_at:
            message = "finished_at раньше started_at"
            raise ValueError(message)
        needs_code = self.outcome in ("completed", "timed_out")
        if needs_code and self.exit_code is None:
            message = "exit_code обязателен для completed/timed_out"
            raise ValueError(message)
        if not needs_code and self.exit_code is not None:
            message = "exit_code пуст для canceled/launch_failed"
            raise ValueError(message)
        for name, text in (("stdout", self.stdout), ("stderr", self.stderr)):
            if "\x00" in text:
                message = f"{name} не должен содержать NUL"
                raise ValueError(message)
            if len(text.encode("utf-8")) > MAX_TOOL_OUTPUT_BYTES:
                message = f"{name} длиннее {MAX_TOOL_OUTPUT_BYTES} байт UTF-8"
                raise ValueError(message)
        if self.suppress_sensitive and (
            self.stdout
            or self.stderr
            or not self.redaction_gap
            or any(
                not isinstance(artifact, UnavailableToolArtifact)
                or artifact.name != "Артефакт"
                or artifact.reason != "sensitive_content"
                for artifact in self.artifacts
            )
        ):
            message = "sensitive suppression requires empty streams and unavailable artifacts"
            raise ValueError(message)
        return self


class ToolResultBatch(BaseModel):
    """Одна пачка результатов запусков одной попытки шага (1..4 записи)."""

    attempt: int = Field(ge=1)
    results: list[ToolResultInput] = Field(min_length=1, max_length=MAX_TOOL_RESULTS_PER_BATCH)


class RunStepsReport(BaseModel):
    """Отчёт через canonical journal open/close: шаги одного
    запуска, которые воркфлоу уже выполнил (или на которых упал)."""

    temporal_run_id: str
    steps: list[RunStep]


class DryRunResult(BaseModel):
    """API-owned frozen terminal result, replayed without executing the graph."""

    run: RunReport
    steps: RunStepsReport


class CancelRequestedRun(BaseModel):
    """Один запуск из ``GET /internal/runs/cancel-requested``: зеркало записи
    API поле в поле. ``id`` — внутренний идентификатор строки, которым
    адресуется эндпоинт исхода; пара ``temporal_*`` — то, чем воркфлоу
    адресует исполнение в Temporal."""

    id: str
    temporal_workflow_id: str
    temporal_run_id: str


class CancelOutcome(BaseModel):
    """Итог одной пачки отмен: сколько запусков Temporal подтвердил
    отменёнными и сколько попыток не удалось. Сбой одного запуска не
    отменяет остальные — он виден в счётчике и в логе."""

    canceled: int = 0
    failed: int = 0


async def process_cancel_requests(
    list_requested: Callable[[], Awaitable[list[CancelRequestedRun]]],
    cancel_workflow: Callable[[str, str], Awaitable[bool]],
    report_canceled: Callable[[str], Awaitable[None]],
    on_error: Callable[[CancelRequestedRun, BaseException], None] | None = None,
) -> CancelOutcome:
    """Провести запрошенные отмены: получить список, отменить каждое
    исполнение в Temporal, зафиксировать исход.

    Чистая детерминированная логика без сети: три действия приходят
    вызывающими, а сетевые обращения живут в activities воркфлоу. Так
    поведение «отменяем именно эту пару идентификаторов», «сбой одного не
    останавливает пачку» и «исход фиксируется только после подтверждения»
    проверяются юнит-тестом, а не живым Temporal.

    ``cancel_workflow`` возвращает True, если разбор должен фиксировать исход,
    и False, если воркфлоу сам завершит компенсации и отчитается. Во втором
    случае запуск не считается отменённым в этой пачке.
    Исход фиксируется **только** после успешного ``cancel_workflow``: если
    Temporal отмену не подтвердил, запуск не помечается отменённым — ошибка
    попадает в ``failed`` и в ``on_error``, а не выдаётся за факт.
    """
    outcome = CancelOutcome()
    for run in await list_requested():
        try:
            should_report = await cancel_workflow(run.temporal_workflow_id, run.temporal_run_id)
        except Exception as error:  # один сбой не отменяет остальную пачку
            outcome.failed += 1
            if on_error is not None:
                on_error(run, error)
            continue
        if not should_report:
            continue
        try:
            await report_canceled(run.id)
        except Exception as error:  # исход не записан — запуск повторится на следующем тике
            outcome.failed += 1
            if on_error is not None:
                on_error(run, error)
            continue
        outcome.canceled += 1
    return outcome

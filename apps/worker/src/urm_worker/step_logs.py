"""Захват и доставка лога одного шага запуска.

Во время выполнения действия контекстный ``logging.Handler`` собирает записи
уровня ``INFO`` и выше со всего процесса — включая логгеры плагинов — и отдаёт
их в API. Сбор привязан к контексту задачи (``contextvars``): параллельная
activity той же попытки не подмешивает свои записи. Исполнение и компенсация
используют отдельные step UUID по своей фазе.

Границы — из контракта среза: не больше :data:`MAX_LINES` строк на попытку,
сообщение обрезается до :data:`MAX_MESSAGE_LEN`, ``seq`` монотонен от 1 внутри
``(step_id, attempt)``. Перед отправкой подставленные значения секретов
заменяются тем же плейсхолдером, что и редактирование выходов
(:data:`REDACTED`). Сбой доставки не роняет шаг: пачка повторяется ограниченно,
после чего строка о потере пишется в лог, а шаг продолжается.
"""

from __future__ import annotations

import asyncio
import logging
from collections.abc import Awaitable, Callable, Iterator, Sequence
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass
from datetime import UTC, datetime

from urm_worker.plugins import ActionContext, Secret, SecretRef, SecretResolver
from urm_worker.plugins.tools import ToolResultSink
from urm_worker.run_contract import StepLogLevel, StepLogLine, StepLogStream

_LOGGER = logging.getLogger(__name__)

#: Плейсхолдер вместо секретного значения — тот же, что у редактирования
#: выходов шага: секрет не появляется в строке лога ни при каком уровне.
REDACTED = "[redacted]"

#: Потолок строк лога на одну попытку: дальше записи отбрасываются.
MAX_LINES = 200

#: Потолок длины одного сообщения: более длинное обрезается.
MAX_MESSAGE_LEN = 2048

#: Сколько строк набирать до внеочередной отправки пачки.
BATCH_SIZE = 25

FLUSH_INTERVAL = 1.0

#: Сколько раз повторить одну пачку, прежде чем признать её потерянной.
DELIVERY_ATTEMPTS = 3


#: Ограниченная запись: время, уровень, текст с заменой уже известных секретов.
#: Перед доставкой повторно учитываются секреты, разрешённые после записи.
@dataclass(frozen=True)
class _Entry:
    at: datetime
    level: StepLogLevel
    message: str
    stream: StepLogStream = "log"
    tool: str | None = None
    truncated: bool = False
    secret_count: int = 0


#: Логгеры, чьи записи не собираются: доставка логов и её HTTP-клиент. Без
#: исключения каждая доставка добавляла бы в лог шага строку о себе самой.
_EXCLUDED_LOGGERS = ("httpx", "httpcore", "urm_worker.internal_api", "urm_worker.step_logs")

#: Активный сборщик текущего контекста задачи. Handler'ов на корневом логгере
#: может быть несколько (параллельные activity), поэтому каждый сверяет
#: контекст: чужие записи он не собирает.
_ACTIVE: ContextVar[StepLogCollector | None] = ContextVar("urm_step_log_collector", default=None)

PostLines = Callable[[Sequence[StepLogLine]], Awaitable[None]]


def journal_action_context(
    collector: StepLogCollector,
    tools: ToolResultSink,
    *,
    resolver: SecretResolver,
    token: str,
) -> ActionContext:
    """One redaction path for template phases and source-read activities."""

    async def resolve(ref: SecretRef) -> Secret:
        secret = await resolver(ref)
        collector.observe_secret(secret.get_secret_value())
        return secret

    return ActionContext(
        secret_resolver=resolve,
        idempotency_key=token,
        tool_log_writer=lambda line: collector.append(
            message=line.message,
            level=line.level,
            stream=line.stream,
            tool=line.tool,
        ),
        tool_redactor=collector.redact,
        tool_sensitive_values=collector.sensitive_values,
        tool_result_sink=tools,
    )


def _level_name(levelno: int) -> StepLogLevel:
    """Уровень записи в словаре контракта: ``debug``/``info``/``warning``/``error``."""
    if levelno >= logging.ERROR:
        return "error"
    if levelno >= logging.WARNING:
        return "warning"
    if levelno >= logging.INFO:
        return "info"
    return "debug"


def _redact(message: str, secrets: Sequence[str]) -> str:
    """Заменить каждое подставленное значение секрета плейсхолдером."""
    for secret in secrets:
        if secret:
            message = message.replace(secret, REDACTED)
    return message


def _bounded_message(message: str, secrets: Sequence[str], limit: int) -> str:
    message = _redact(message, sorted(secrets, key=len, reverse=True))
    marker = "… [обрезано]"
    return message if len(message) <= limit else message[: max(0, limit - len(marker))] + marker


class StepLogCollector:
    """Строки лога одной попытки шага: первые ``max_lines`` записей ≥ ``INFO``.

    ``post`` — доставка накопленных строк; ``None`` оставляет сбор без отправки
    (юнит-проверка захвата, отладка). ``seq`` нумерует сохранённые строки от 1,
    сообщения редактируются и обрезаются в :meth:`lines` — к моменту отправки
    набор секретов уже известен.
    """

    def __init__(  # noqa: PLR0913 — сигнатуру задаёт контракт сборщика
        self,
        *,
        post: PostLines | None = None,
        batch_size: int = BATCH_SIZE,
        max_lines: int = MAX_LINES,
        max_message_len: int = MAX_MESSAGE_LEN,
        provider: str | None = None,
        seq_offset: int = 0,
    ) -> None:
        self._post = post
        self._provider = provider
        self._batch_size = batch_size
        #: Уже сохранённые durable-строки этой попытки (``next_seq - 1`` из
        #: ``journal/open``): нумерация продолжается с них, а потолок строк
        #: уменьшается на них — иначе рестарт заново отсчитал бы потолок.
        if isinstance(seq_offset, bool) or not 0 <= seq_offset <= MAX_LINES:
            message = f"seq_offset должен быть в диапазоне 0..{MAX_LINES}"
            raise ValueError(message)
        self._seq_offset = seq_offset
        self._max_lines = max(0, max_lines - seq_offset)
        self._max_message_len = max_message_len
        self._entries: list[_Entry] = []
        self._secrets: list[str] = []
        self._sent = 0
        self._pending: asyncio.Task[None] | None = None
        self._timer: asyncio.TimerHandle | None = None
        self._closing = False
        self._overflow = False
        self._delivery_failed = False
        self._submitted: dict[int, StepLogLine] = {}

    def observe_secret(self, value: str) -> None:
        """Запомнить подставленное в входы значение секрета для редактирования."""
        if value:
            self._secrets.append(value)

    def add(self, record: logging.LogRecord) -> None:
        """Принять запись логгера; сверх потолка строки отбрасываются."""
        self.append(
            message=record.getMessage(),
            level=_level_name(record.levelno),
            at=datetime.fromtimestamp(record.created, tz=UTC),
        )

    def redact(self, message: str) -> str:
        """Редактировать вывод инструмента текущими значениями секретов."""
        return _redact(message, sorted(self._secrets, key=len, reverse=True))

    def sensitive_values(self) -> Sequence[str]:
        """Snapshot for the tool reader's bounded cross-chunk secret masking."""
        return tuple(self._secrets)

    def append(
        self,
        *,
        message: str,
        level: StepLogLevel = "info",
        stream: StepLogStream = "log",
        tool: str | None = None,
        at: datetime | None = None,
    ) -> None:
        """Единая нумерация сообщений плагина и потоков его инструментов."""
        if len(self._entries) >= self._max_lines:
            self._overflow = True
            return
        safe_message = self.redact(message)
        self._entries.append(
            _Entry(
                at=at or datetime.now(tz=UTC),
                level=level,
                message=_bounded_message(safe_message, (), self._max_message_len),
                stream=stream,
                tool=tool,
                truncated=len(safe_message) > self._max_message_len,
                secret_count=len(self._secrets),
            )
        )
        self._schedule()

    def lines(self, *, start: int = 0, stop: int | None = None) -> list[StepLogLine]:
        """Сохранить строки: секреты отредактированы, сообщение обрезано."""
        secrets = tuple(sorted(self._secrets, key=len, reverse=True))
        result = [
            StepLogLine(
                seq=self._seq_offset + index + 1,
                at=entry.at,
                level=entry.level,
                message=(
                    REDACTED
                    if entry.truncated and entry.secret_count < len(self._secrets)
                    else _bounded_message(entry.message, secrets, self._max_message_len)
                ),
                stream=entry.stream,
                tool=entry.tool,
                provider=self._provider,
                suppress_sensitive=entry.truncated and entry.secret_count < len(self._secrets),
            )
            for index, entry in enumerate(self._entries[start:stop], start=start)
        ]
        if self._overflow and result and result[-1].seq == self._seq_offset + len(self._entries):
            result[-1] = result[-1].model_copy(
                update={
                    "level": "warning",
                    "message": "Вывод обрезан: достигнут предел строк журнала",
                    "stream": "log",
                    "tool": None,
                    "suppress_sensitive": False,
                }
            )
        return result

    @property
    def delivery_incomplete(self) -> bool:
        return self._post is not None and self._sent < len(self._entries)

    def _ready_count(self) -> int:
        # Последняя строка резервируется до закрытия для сообщения о переполнении.
        return len(self._entries) if self._closing else min(len(self._entries), self._max_lines - 1)

    def _schedule(self) -> None:
        """Отправлять полную пачку сразу, редкие записи — в течение секунды."""
        if (
            self._post is None
            or self._pending is not None
            or self._closing
            or self._delivery_failed
        ):
            return
        if self._ready_count() == self._sent:
            return
        try:
            loop = asyncio.get_running_loop()
        except RuntimeError:  # сбор вне event loop: остаток доставит aclose
            return
        if self._ready_count() - self._sent >= self._batch_size:
            self._start_flush()
        elif self._timer is None:
            self._timer = loop.call_later(FLUSH_INTERVAL, self._start_flush)

    def _start_flush(self) -> None:
        if self._timer is not None:
            self._timer.cancel()
            self._timer = None
        if self._pending is None and not self._closing:
            self._pending = asyncio.get_running_loop().create_task(self._flush())

    async def _flush(self) -> None:
        try:
            await self._send_ready()
        finally:
            self._pending = None
            self._schedule()

    async def _send_ready(self) -> None:
        if self._post is None or self._sent >= self._ready_count():
            return
        lines = self.lines(start=self._sent, stop=self._ready_count())
        accepted_prefix = await deliver_step_logs(
            lines, self._post_safe, batch_size=self._batch_size
        )
        for line in lines[:accepted_prefix]:
            self._submitted.pop(line.seq, None)
        self._sent += accepted_prefix
        self._delivery_failed = accepted_prefix < len(lines)

    async def _post_safe(self, batch: Sequence[StepLogLine]) -> None:
        """Recheck each physical POST; ambiguous acceptance permits only removal."""
        if self._post is None:
            return
        current = {
            line.seq: line for line in self.lines(start=self._sent, stop=self._ready_count())
        }
        safe: list[StepLogLine] = []
        for item in batch:
            line = current[item.seq]
            previous = self._submitted.get(item.seq)
            if previous is not None and (
                previous.suppress_sensitive or previous.message != line.message
            ):
                # Use the submitted metadata, not a recomputed truncation/overflow
                # notice. A lost response may already have committed this ordinal.
                line = previous.model_copy(update={"message": REDACTED, "suppress_sensitive": True})
            self._submitted[item.seq] = line.model_copy(deep=True)
            safe.append(line)
        await self._post(safe)

    async def aclose(self) -> None:
        """Дождаться запланированной отправки и доставить оставшиеся строки."""
        self._closing = True
        if self._timer is not None:
            self._timer.cancel()
            self._timer = None
        while self._pending is not None:
            await asyncio.gather(self._pending, return_exceptions=True)
        await self._send_ready()


class _StepLogHandler(logging.Handler):
    """Handler корневого логгера: отдаёт запись активному сборщику контекста."""

    def __init__(self, collector: StepLogCollector) -> None:
        super().__init__(level=logging.INFO)
        self._collector = collector

    def emit(self, record: logging.LogRecord) -> None:
        if _ACTIVE.get() is not self._collector:
            return
        if record.name.startswith(_EXCLUDED_LOGGERS):
            return
        self._collector.add(record)


@contextmanager
def capture_step_logs(collector: StepLogCollector) -> Iterator[StepLogCollector]:
    """Собирать записи ≥ ``INFO`` со всего процесса в ``collector``.

    Handler ставится на корневой логгер — туда приходят записи и плагинов, — а
    привязка к контексту задачи делает сбор локальным для текущей activity.
    """
    handler = _StepLogHandler(collector)
    root = logging.getLogger()
    root.addHandler(handler)
    token = _ACTIVE.set(collector)
    try:
        yield collector
    finally:
        _ACTIVE.reset(token)
        root.removeHandler(handler)


async def deliver_step_logs(
    lines: Sequence[StepLogLine],
    post: PostLines,
    *,
    batch_size: int = BATCH_SIZE,
    attempts: int = DELIVERY_ATTEMPTS,
) -> int:
    """Отправить строки пачками по ``batch_size``.

    Пачка повторяется ``attempts`` раз. После окончательного сбоя остаток
    остаётся у сборщика до финального повтора: поздние seq не должны обгонять
    ранние, иначе читатель с курсором пропустит восстановленные строки.
    Ошибка доставки не прерывает само действие.
    """
    accepted_prefix = 0
    for start in range(0, len(lines), batch_size):
        batch = list(lines[start : start + batch_size])
        accepted = await _deliver_batch(batch, post, attempts=attempts)
        if not accepted:
            break
        accepted_prefix += len(batch)
    return accepted_prefix


async def _deliver_batch(batch: Sequence[StepLogLine], post: PostLines, *, attempts: int) -> bool:
    """Повторить пачку ограниченно; окончательный сбой — предупреждение в лог."""
    for number in range(1, attempts + 1):
        try:
            await post(batch)
        except Exception:  # доставка лога не должна ронять шаг
            if number == attempts:
                _LOGGER.warning("step log batch of %d line(s) was not delivered", len(batch))
        else:
            return True
    return False

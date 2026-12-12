"""Сбор и доставка результатов запуска инструментов одного шага запуска.

Результат запуска — сбоку от действия: сетевой сбой доставки не выдаётся за
сбой шага и не запускает повтор инструмента. Поэтому ``append`` приёмника
строго синхронный (только положить запись в ограниченную очередь ≤
:data:`MAX_RESULTS`), а сеть живёт в отдельной асинхронной задаче доставки —
той же формы, что доставка строк лога (:mod:`urm_worker.step_logs`).

``invocation`` занимается :meth:`ToolResultCollector.reserve` до ожидания
запуска: параллельные вызовы инструментов не переупорядочивают идентичность, а
вызов сверх потолка отвергается до старта процесса. Записи уходят пачками не
длиннее :data:`BATCH_SIZE`; пачка повторяется :data:`DELIVERY_ATTEMPTS` раз,
после чего остаётся у сборщика и видна как потеря доставки. Ответ 410 (попытка
очищена) — терминальный отказ: результат не воскрешается и не повторяется.
"""

from __future__ import annotations

import asyncio
import base64
import logging
from collections.abc import Awaitable, Callable, Sequence
from dataclasses import replace
from typing import Literal

from urm_worker.internal_api import ToolResultCleanupGoneError
from urm_worker.plugins.artifacts import ArtifactRecord, safe_artifacts
from urm_worker.plugins.tools import (
    CAPTURE_LIMIT_BYTES,
    REDACTED,
    ToolResultRecord,
    normalize_capture_errors,
)
from urm_worker.run_contract import (
    MAX_ATTEMPT_ARTIFACT_BYTES,
    MAX_TOOL_RESULTS_PER_BATCH,
    CapturedToolArtifact,
    ToolArtifactInput,
    ToolResultBatch,
    ToolResultInput,
    UnavailableToolArtifact,
)

_LOGGER = logging.getLogger(__name__)

#: Потолок результатов инструментов на одну попытку шага.
MAX_RESULTS = 64

#: Сколько записей отправлять одним POST (потолок контракта — 4).
BATCH_SIZE = MAX_TOOL_RESULTS_PER_BATCH

FLUSH_INTERVAL = 1.0

#: Сколько раз повторить одну пачку, прежде чем признать её потерянной.
DELIVERY_ATTEMPTS = 3

PostToolResults = Callable[[ToolResultBatch], Awaitable[None]]

_Delivery = Literal["delivered", "failed", "discarded"]


class ToolResultCapError(RuntimeError):
    """Исчерпан потолок результатов инструмента на попытку шага."""


def _redact(text: str, secrets: Sequence[str]) -> str:
    """Заменить каждое известное значение секрета плейсхолдером."""
    for secret in secrets:
        if secret:
            text = text.replace(secret, REDACTED)
    return text


def _bounded_text(text: str, secrets: Sequence[str]) -> tuple[str, bool]:
    """Отредактировать, снять NUL и обрезать до :data:`CAPTURE_LIMIT_BYTES`.

    Потолок применяется **после** редактирования: плейсхолдер может быть длиннее
    заменённого значения, и текст, помещавшийся до редакции, после неё не
    помещается. Возвращает текст и признак «обрезано здесь».
    """
    masked = _redact(text, secrets).replace("\x00", "")
    encoded = masked.encode("utf-8")
    if len(encoded) <= CAPTURE_LIMIT_BYTES:
        return masked, False
    return encoded[:CAPTURE_LIMIT_BYTES].decode("utf-8", errors="ignore"), True


class ToolResultCollector:
    """Результаты инструментов одной попытки шага: ограниченная очередь ≤64.

    ``reserve`` занимает ``invocation`` синхронно и до запуска процесса.
    ``append`` вызывается через ``__call__`` — синхронно: он лишь кладёт запись
    и планирует отдельную асинхронную доставку, поэтому сбой сети не роняет шаг
    и не превращается в сбой действия.
    """

    def __init__(  # noqa: PLR0913 — сигнатуру задаёт контракт сборщика
        self,
        *,
        attempt: int,
        post: PostToolResults | None = None,
        provider: str | None = None,
        sensitive_values: Callable[[], Sequence[str]] | None = None,
        batch_size: int = BATCH_SIZE,
        max_results: int = MAX_RESULTS,
        invocation_offset: int = 0,
        artifact_bytes: int = 0,
    ) -> None:
        self._attempt = attempt
        self._post = post
        self._provider = provider
        #: Снимок известных секретов — тот же, что у лога шага. Результат
        #: повторно редактируется при сериализации, когда секрет уже разрешён.
        self._sensitive_values = sensitive_values or (lambda: ())
        #: Жёсткие границы, а не тихое усечение: заниженный или завышенный
        #: потолок отвергается до первого запуска, иначе книга ``_sent``
        #: перестаёт сходиться с очередью.
        if isinstance(max_results, bool) or not 1 <= max_results <= MAX_RESULTS:
            message = f"max_results должен быть в диапазоне 1..{MAX_RESULTS}"
            raise ValueError(message)
        if isinstance(batch_size, bool) or not 1 <= batch_size <= MAX_TOOL_RESULTS_PER_BATCH:
            message = f"batch_size должен быть в диапазоне 1..{MAX_TOOL_RESULTS_PER_BATCH}"
            raise ValueError(message)
        self._batch_size = batch_size
        self._max_results = max_results
        #: Уже занятые durable-вызовы этой попытки (``next_invocation - 1`` из
        #: ``journal/open``): нумерация продолжается с них, потолок остаётся
        #: абсолютным — рестарт не выдаёт заново исчерпанный лимит.
        if isinstance(invocation_offset, bool) or not 0 <= invocation_offset <= MAX_RESULTS:
            message = f"invocation_offset должен быть в диапазоне 0..{MAX_RESULTS}"
            raise ValueError(message)
        self._records: list[ToolResultRecord] = []
        self._suppressed: set[int] = set()
        self._submitted: dict[int, ToolResultInput] = {}
        if (
            isinstance(artifact_bytes, bool)
            or not 0 <= artifact_bytes <= MAX_ATTEMPT_ARTIFACT_BYTES
        ):
            message = "artifact_bytes is outside the attempt budget"
            raise ValueError(message)
        self._artifact_bytes = artifact_bytes
        self._next_invocation = invocation_offset
        self._sent = 0
        self._pending: asyncio.Task[None] | None = None
        self._timer: asyncio.TimerHandle | None = None
        self._closing = False
        self._discarded = False
        self._delivery_failed = False

    def reserve(self) -> int:
        """Занять следующий ``invocation`` (1..``max_results``); дальше — отказ."""
        invocation = self._next_invocation + 1
        if invocation > self._max_results:
            message = f"предел {self._max_results} результатов инструмента на попытку шага исчерпан"
            raise ToolResultCapError(message)
        self._next_invocation = invocation
        return invocation

    def __call__(self, record: ToolResultRecord) -> None:
        """Принять запись; сверх потолка или после очистки — отброшена."""
        if self._closing or self._discarded or len(self._records) >= self._max_results:
            return
        artifacts: list[ArtifactRecord] = []
        for artifact in safe_artifacts(record.artifacts, self._sensitive_values):
            size = len(artifact.content) if artifact.content is not None else 0
            if self._artifact_bytes + size > MAX_ATTEMPT_ARTIFACT_BYTES:
                artifacts.append(ArtifactRecord(name=artifact.name, reason="attempt_limit"))
            else:
                self._artifact_bytes += size
                artifacts.append(artifact)
        self._records.append(replace(record, artifacts=tuple(artifacts)))
        self._schedule()

    @property
    def delivery_incomplete(self) -> bool:
        """Есть недоставленные записи: потеря видна, а не выдана за успех."""
        return self._post is not None and not self._discarded and self._sent < len(self._records)

    @property
    def discarded_by_cleanup(self) -> bool:
        """410: доставка отброшена терминально, повтор её не воскрешает."""
        return self._discarded

    def _payload(self, record: ToolResultRecord) -> ToolResultInput:
        """Собрать запись на провод: повторная редакция, потолок, категории."""
        try:
            secrets = tuple(sorted(self._sensitive_values(), key=len, reverse=True))
        except Exception:
            # Unknown safety cannot fail an already completed external effect.
            secrets = ()
            self._suppressed.add(record.invocation)
        artifacts = safe_artifacts(record.artifacts, lambda: secrets)
        suppressed = record.invocation in self._suppressed
        truncation = record.truncation
        if truncation.redaction_gap:
            stdout, stderr = "", ""
            stdout_cut = stderr_cut = False
        else:
            stdout, stdout_cut = _bounded_text(record.stdout, secrets)
            stderr, stderr_cut = _bounded_text(record.stderr, secrets)
        payload = ToolResultInput(
            invocation=record.invocation,
            tool=record.tool,
            provider=self._provider,
            started_at=record.started_at,
            finished_at=record.finished_at,
            outcome=record.outcome,
            exit_code=record.exit_code,
            stdout=stdout,
            stderr=stderr,
            stdout_truncated=truncation.stdout_truncated or stdout_cut,
            stderr_truncated=truncation.stderr_truncated or stderr_cut,
            stdout_line_split=truncation.stdout_line_split,
            stderr_line_split=truncation.stderr_line_split,
            redaction_gap=truncation.redaction_gap,
            capture_errors=list(normalize_capture_errors(truncation.capture_errors)),
            artifacts=[_artifact_payload(artifact) for artifact in artifacts],
        )
        return (
            _suppress_payload(self._submitted.get(record.invocation, payload))
            if suppressed
            else payload
        )

    async def _post_safe(self, batch: ToolResultBatch) -> None:
        """Recheck immediately before each physical POST, including network retries."""
        if self._post is None:
            return
        records = {record.invocation: record for record in self._records}
        results: list[ToolResultInput] = []
        for item in batch.results:
            safe = self._payload(records[item.invocation])
            previous = self._submitted.get(item.invocation)
            if previous is not None and (
                safe.stdout != previous.stdout
                or safe.stderr != previous.stderr
                or safe.artifacts != previous.artifacts
            ):
                self._suppressed.add(item.invocation)
                safe = _suppress_payload(previous)
            self._submitted[item.invocation] = safe
            results.append(safe)
        safe_batch = ToolResultBatch(attempt=batch.attempt, results=results)
        await self._post(safe_batch)

    def _schedule(self) -> None:
        """Отправлять полную пачку сразу, редкие записи — в течение секунды."""
        if (
            self._post is None
            or self._pending is not None
            or self._closing
            or self._discarded
            or self._delivery_failed
        ):
            return
        if self._sent == len(self._records):
            return
        try:
            loop = asyncio.get_running_loop()
        except RuntimeError:  # сбор вне event loop: остаток доставит aclose
            return
        if len(self._records) - self._sent >= self._batch_size:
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
        if self._post is None or self._discarded or self._sent >= len(self._records):
            return
        # Порядок отправки — фактический порядок поступления. ``_sent`` —
        # позиция в этом же списке, поэтому учтённый префикс всегда совпадает с
        # отправленным: сортировка по ``invocation`` здесь развязала бы книгу и
        # очередь и на повторной отправке записала бы уже принятые записи,
        # потеряв остальные. Идентичность стабильна из-за ``reserve`` до
        # ожидания, а по возрастанию ``invocation`` список выравнивает сам API.
        batch = [self._payload(record) for record in self._records[self._sent :]]
        accepted, discarded = await deliver_tool_results(
            batch,
            self._post_safe,
            attempt=self._attempt,
            batch_size=self._batch_size,
        )
        if discarded:
            self._discarded = True
            self._sent = len(self._records)
            self._records = [replace(record, artifacts=()) for record in self._records]
            self._submitted.clear()
            return
        for record in self._records[self._sent : self._sent + accepted]:
            self._submitted.pop(record.invocation, None)
        self._sent += accepted
        self._delivery_failed = accepted < len(batch)

    async def aclose(self) -> None:
        """Дождаться запланированной отправки и доставить оставшиеся результаты."""
        self._closing = True
        if self._timer is not None:
            self._timer.cancel()
            self._timer = None
        while self._pending is not None:
            await asyncio.gather(self._pending, return_exceptions=True)
        await self._send_ready()


def _suppress_payload(payload: ToolResultInput) -> ToolResultInput:
    """Keep submitted execution metadata; only remove potentially sensitive content."""
    return payload.model_copy(
        update={
            "stdout": "",
            "stderr": "",
            "redaction_gap": True,
            "suppress_sensitive": True,
            "artifacts": [
                UnavailableToolArtifact(name="Артефакт", reason="sensitive_content")
                for _ in payload.artifacts
            ],
        }
    )


def _artifact_payload(artifact: ArtifactRecord) -> ToolArtifactInput:
    if artifact.content is None:
        return UnavailableToolArtifact(name=artifact.name, reason=artifact.reason or "not_captured")
    return CapturedToolArtifact(
        name=artifact.name, content_base64=base64.b64encode(artifact.content).decode("ascii")
    )


async def deliver_tool_results(
    results: Sequence[ToolResultInput],
    post: PostToolResults,
    *,
    attempt: int,
    batch_size: int = BATCH_SIZE,
    attempts: int = DELIVERY_ATTEMPTS,
) -> tuple[int, bool]:
    """Отправить результаты пачками ≤``batch_size``.

    Возвращает ``(принято, отброшено_по_410)``. Пачка повторяется ``attempts``
    раз. Ответ 410 — терминально: результат не воскрешается и дальше не
    отправляется. Прочий сбой оставляет остаток у сборщика до финального
    сброса и виден как потеря доставки, а не как сбой действия или повтор.
    """
    accepted = 0
    for start in range(0, len(results), batch_size):
        batch = ToolResultBatch(attempt=attempt, results=list(results[start : start + batch_size]))
        outcome = await _deliver_batch(batch, post, attempts=attempts)
        if outcome == "discarded":
            return accepted, True
        if outcome == "failed":
            return accepted, False
        accepted += len(batch.results)
    return accepted, False


async def _deliver_batch(
    batch: ToolResultBatch, post: PostToolResults, *, attempts: int
) -> _Delivery:
    """Повторить пачку ограниченно; окончательный сбой — предупреждение в лог."""
    for number in range(1, attempts + 1):
        try:
            await post(batch)
        except ToolResultCleanupGoneError:
            _LOGGER.warning(
                "tool result batch of %d record(s) was discarded by attempt cleanup",
                len(batch.results),
            )
            return "discarded"
        except Exception:  # доставка результата не должна ронять шаг
            if number == attempts:
                _LOGGER.warning(
                    "tool result batch of %d record(s) was not delivered",
                    len(batch.results),
                )
        else:
            return "delivered"
    return "failed"

"""Единый контракт запуска внешнего инструмента из плагина-обработчика.

Инструмент — это скрипт, CLI или Ansible-адаптер, установленный оператором
вместе с плагином. ``argv`` задаёт сам доверенный плагин; здесь нет shell, нет
строки, собранной из поля браузера, и нет интерпретации оболочкой — только
:func:`asyncio.create_subprocess_exec`. Продуктовое ядро не знает про Ansible:
адаптер — такой же инструмент со своим ``argv``.

Что гарантирует контракт
------------------------

* **Один путь.** :func:`run_tool` — единственная реализация;
  ``ActionContext.run_tool`` лишь передаёт обязательные ``emit``/``redact`` и
  приёмник результатов ``sink``, и не имеет запасного вывода в консоль. Нет
  ``emit``/``redact``/``sink`` — вызов отвергается до старта процесса.
* **Живой вывод.** stdout/stderr декодируются инкрементально (UTF-8) и
  редактируются *до* эмита: ``emit`` получает :class:`ToolLine` по мере
  поступления строк, пока команда ещё работает.
* **Ограниченная память.** Одно сообщение — не длиннее :data:`MAX_LINE_CHARS`
  символов (длинная строка режется на части, буфер строки не растёт
  бесконечно); захват потока — не больше :data:`CAPTURE_LIMIT_BYTES` байт
  UTF-8. Излишек вычитывается, чтобы не подвесить ребёнка, и помечается
  (:class:`ToolTruncation`).
* **Снятие управляющих символов.** ANSI/VT escape-последовательности и
  C0-контролы убираются до редактирования, инкрементально: последовательность,
  разорванная границей чтения, не просачивается в вывод (``\\n`` и ``\\t``
  сохраняются).
* **Редактирование секретов.** ``redact`` вызывается для каждого эмитируемого
  куска до эмита и до возврата. Значение из ``sensitive_values`` закрывается
  ограниченным переносом (``carry``) длины ``max(len(value)) - 1``: ни одно
  объявленное значение не эмитится и не возвращается частично — даже если оно
  разорвано границей чтения или содержит перевод строки.

Границы контракта (важно)
-------------------------

``redact`` — чёрный ящик: он не сообщает, какие шаблоны и какой длины ловит.
Поэтому **без** ``sensitive_values`` гарантии «секрет не просочится через
границу строки/чтения» нет: ``redact`` применяется к каждому куску, и шаблон,
разорванный границей, может не совпасть. Кто редактирует значения секретов (а
не шаблоны), обязан передать ``sensitive_values`` — тогда перекрытие даёт
указанную гарантию.

Если объявленное значение длиннее :data:`MAX_SENSITIVE_VALUE_CHARS`, гарантию
дать нельзя: вывод удерживается целиком (не эмитится и не возвращается), а
результат помечается ``truncation.redaction_gap`` — отказ в пользу
безопасности, а не тихая утечка.

Ошибки и наблюдаемость. Сбой ``emit``/``redact``/чтения не роняет дочерний
процесс и не выдаётся за полный вывод: он попадает в
``ToolTruncation.capture_errors`` нормированной категорией (без текста
исключения). Сырые ``argv``, stdout/stderr и значения секретов не попадают ни в
одно исключение или диагностическую строку: ``repr`` результата и строки
показывает только длины и признаки.

Таймаут задаёт доверенный плагин явно (``timeout_seconds``), значения по
умолчанию у продукта нет. Таймаут никогда не отчитывается успехом и не
приводит к автоматическому повтору: вызывающий сам решает, что делать с
``timed_out``.
"""

from __future__ import annotations

import asyncio
import codecs
import contextlib
import inspect
import math
import os
import signal
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, field
from datetime import datetime
from pathlib import Path
from types import TracebackType
from typing import Literal, Protocol, Self

from urm_worker.plugins.artifacts import (
    ArtifactRecord,
    ToolArtifact,
    capture_artifacts,
    prepare_artifacts,
    safe_artifacts,
    unavailable_artifacts,
)
from urm_worker.run_contract import StepLogLevel, StepLogStream, ToolOutcome

#: Плейсхолдер вместо значения секрета — тот же, что у редактирования лога шага.
REDACTED = "[redacted]"

#: Потолок длины идентификатора инструмента.
MAX_TOOL_ID_CHARS = 64

#: Потолки argv: сколько аргументов и насколько длинный каждый.
MAX_ARGV_ITEMS = 4096
MAX_ARG_CHARS = 65536

#: Потолок одного эмитируемого сообщения (символы Unicode).
MAX_LINE_CHARS = 2048

#: Потолок захвата одного потока (байты UTF-8).
CAPTURE_LIMIT_BYTES = 64 * 1024

#: Размер чтения из трубы: ограничивает память и частоту эмита.
READ_CHUNK_BYTES = 8192

#: Потолки объявляемых значений секретов.
MAX_SENSITIVE_VALUES = 1024
MAX_SENSITIVE_VALUE_CHARS = 4096

#: Потолок одной escape-последовательности: дольше — считаем мусором.
MAX_ESCAPE_CHARS = 1024

#: Границы кодов ASCII: начало печатной зоны, DEL, финальный байт CSI.
_C0_LIMIT = 0x20
_DEL = 0x7F
_CSI_FINAL_MIN = 0x40
_CSI_FINAL_MAX = 0x7E

#: Сколько ждать закрытия потоков после завершения процесса и сколько давать
#: группе на выход по SIGTERM до SIGKILL.
DRAIN_DEADLINE_SECONDS = 5.0
KILL_GRACE_SECONDS = 2.0

StreamName = Literal["stdout", "stderr"]


@dataclass(frozen=True)
class ToolLine:
    """Строка живого вывода инструмента, уже отредактированная и обрезанная."""

    tool: str
    stream: StepLogStream
    message: str
    level: StepLogLevel = "info"

    def __repr__(self) -> str:
        """Не показывать текст строки: он может нести отредактированный, но
        всё же чувствительный контент, а ``repr`` попадает в диагностику."""
        return (
            f"ToolLine(tool={self.tool!r}, stream={self.stream!r}, "
            f"message=<{len(self.message)} chars>)"
        )


@dataclass(frozen=True)
class ToolTruncation:
    """Что не поместилось или не удалось при захвате вывода инструмента."""

    stdout_truncated: bool = False
    stderr_truncated: bool = False
    stdout_line_split: bool = False
    stderr_line_split: bool = False
    capture_errors: tuple[str, ...] = ()
    redaction_gap: bool = False

    def __repr__(self) -> str:
        """Только признаки и нормированные категории — ни текста, ни значений."""
        return (
            "ToolTruncation("
            f"stdout_truncated={self.stdout_truncated}, "
            f"stderr_truncated={self.stderr_truncated}, "
            f"stdout_line_split={self.stdout_line_split}, "
            f"stderr_line_split={self.stderr_line_split}, "
            f"capture_errors={self.capture_errors!r}, "
            f"redaction_gap={self.redaction_gap})"
        )


@dataclass(frozen=True)
class ToolResult:
    """Итог запуска инструмента: код выхода, таймаут, безопасный вывод."""

    exit_code: int
    timed_out: bool
    stdout: str
    stderr: str
    truncation: ToolTruncation = field(default_factory=ToolTruncation)
    artifacts: tuple[ArtifactRecord, ...] = ()

    def __repr__(self) -> str:
        """Длины вместо текста: вывод уже отредактирован, но ``repr`` не место
        для него — он уходит в диагностику и логи."""
        return (
            f"ToolResult(exit_code={self.exit_code!r}, timed_out={self.timed_out!r}, "
            f"stdout=<{len(self.stdout)} chars>, stderr=<{len(self.stderr)} chars>, "
            f"truncation={self.truncation!r})"
        )


class ToolLaunchError(RuntimeError):
    """Инструмент не удалось запустить (нет файла, нет прав)."""


class ToolCancelledError(asyncio.CancelledError):
    """Cancellation carrying only the bounded, redacted capture for its sink."""

    def __init__(self, result: ToolResult) -> None:
        super().__init__("tool execution canceled")
        self.result = result


class ToolNotConfiguredError(RuntimeError):
    """У контекста нет обязательных ``tool_log_writer``/``tool_redactor``/``tool_result_sink``."""


#: Нормированные категории сбоя захвата вывода. Полный словарь SDK: только они
#: попадают в отчёт. Имя берётся из этого набора, а не из текста исключения;
#: незнакомое имя сворачивается в ``capture_failed``.
CAPTURE_ERROR_CATEGORIES = frozenset(
    {"reader_failed", "drain_timeout", "redact_failed", "emit_failed", "capture_failed"}
)


def normalize_capture_errors(errors: Sequence[str]) -> tuple[str, ...]:
    """Оставить только категории SDK, незнакомое свести к ``capture_failed``.

    Сырое исключение никогда не становится текстом отчёта: функция не читает
    сообщения ошибок, только нормированные имена из
    :data:`CAPTURE_ERROR_CATEGORIES`.
    """
    normalized: list[str] = []
    for error in errors:
        name = error if error in CAPTURE_ERROR_CATEGORIES else "capture_failed"
        if name not in normalized:
            normalized.append(name)
    return tuple(normalized)


@dataclass(frozen=True)
class ToolResultRecord:
    """Результат одного запуска инструмента для журнала шага.

    Отредактирован и ограничен так же, как :class:`ToolResult`, плюс
    ``invocation`` — номер, занятый до ожидания запуска. ``repr`` показывает
    длины, а не текст: он уходит в диагностику и логи.
    """

    invocation: int
    tool: str
    started_at: datetime
    finished_at: datetime
    outcome: ToolOutcome
    exit_code: int | None
    stdout: str = ""
    stderr: str = ""
    truncation: ToolTruncation = field(default_factory=ToolTruncation)
    artifacts: tuple[ArtifactRecord, ...] = ()

    def __repr__(self) -> str:
        return (
            f"ToolResultRecord(invocation={self.invocation!r}, tool={self.tool!r}, "
            f"outcome={self.outcome!r}, exit_code={self.exit_code!r}, "
            f"stdout=<{len(self.stdout)} chars>, stderr=<{len(self.stderr)} chars>, "
            f"truncation={self.truncation!r})"
        )


class ToolResultSink(Protocol):
    """Обязательный синхронный приёмник результатов ``run_tool``.

    ``reserve`` занимает ``invocation`` до ожидания запуска — параллельные
    вызовы сохраняют идентичность, а вызов сверх потолка отвергается до старта
    процесса. ``__call__`` принимает :class:`ToolResultRecord`. Асинхронный
    приёмник отвергается, запасного приёмника нет.
    """

    def reserve(self) -> int: ...

    def __call__(self, record: ToolResultRecord) -> None: ...


def require_sync_sink(sink: object) -> None:
    """Проверить синхронность приёмника результата до запуска процесса."""
    if not callable(sink):
        message = "tool_result_sink должен быть вызываемым"
        raise TypeError(message)
    if not callable(getattr(sink, "reserve", None)):
        message = "tool_result_sink должен уметь занимать invocation (reserve)"
        raise TypeError(message)
    reserve = getattr(sink, "reserve", None)
    if inspect.iscoroutinefunction(reserve):
        message = "tool_result_sink.reserve должен быть синхронным: корутина не awaited"
        raise TypeError(message)
    call = type(sink).__call__
    if inspect.iscoroutinefunction(sink) or inspect.iscoroutinefunction(call):
        message = "tool_result_sink должен быть синхронным: асинхронный приёмник не awaited"
        raise TypeError(message)


ToolLogWriter = Callable[[ToolLine], None]
"""Куда уходит живая строка: контракт — строго синхронный вызов.

Асинхронный приёмник отвергается до запуска процесса: ``run_tool`` не ждёт
чужие корутины, иначе блокирующий приёмник подвесил бы уборку группы после
таймаута. Медленная доставка (сеть, UI) — отдельная задача поверх синхронного
``append`` коллектора, а не ``await`` внутри чтения трубы.
"""

ToolRedactor = Callable[[str], str]
"""Редактирование текста перед эмитом и возвратом (чёрный ящик)."""

SensitiveValues = Callable[[], Sequence[str]]
"""Снимок значений секретов, которые обязаны быть закрыты целиком."""


def _require_sync_emit(emit: object) -> None:
    """Проверить, что ``emit`` — синхронный вызываемый, до запуска процесса."""
    if not callable(emit):
        message = "emit должен быть вызываемым"
        raise TypeError(message)
    call = type(emit).__call__
    if inspect.iscoroutinefunction(emit) or inspect.iscoroutinefunction(call):
        message = "emit должен быть синхронным: асинхронный приёмник не awaited"
        raise TypeError(message)


def _validate_tool(tool: str) -> None:
    if not tool or not tool.strip():
        message = "идентификатор инструмента не должен быть пустым"
        raise ValueError(message)
    if len(tool) > MAX_TOOL_ID_CHARS:
        message = f"идентификатор инструмента длиннее {MAX_TOOL_ID_CHARS} символов"
        raise ValueError(message)
    if any(ch.isspace() or ord(ch) < _C0_LIMIT or ord(ch) == _DEL for ch in tool):
        message = "идентификатор инструмента не должен содержать пробелы и управляющие символы"
        raise ValueError(message)


def _validate_argv(argv: Sequence[str]) -> tuple[str, ...]:
    if isinstance(argv, (str, bytes)):
        message = "argv должен быть последовательностью строк, а не одной строкой"
        raise TypeError(message)
    args = tuple(argv)
    if not args:
        message = "argv не должен быть пустым"
        raise ValueError(message)
    if len(args) > MAX_ARGV_ITEMS:
        message = f"argv содержит больше {MAX_ARGV_ITEMS} элементов"
        raise ValueError(message)
    for index, arg in enumerate(args):
        if not isinstance(arg, str):
            message = f"argv[{index}] должен быть строкой"
            raise TypeError(message)
        if "\x00" in arg:
            message = f"argv[{index}] не должен содержать NUL"
            raise ValueError(message)
        if len(arg) > MAX_ARG_CHARS:
            message = f"argv[{index}] длиннее {MAX_ARG_CHARS} символов"
            raise ValueError(message)
    return args


def _validate_timeout(timeout_seconds: float) -> None:
    if isinstance(timeout_seconds, bool) or not isinstance(timeout_seconds, (int, float)):
        message = "timeout_seconds должен быть числом"
        raise TypeError(message)
    if not math.isfinite(timeout_seconds):
        message = "timeout_seconds должен быть конечным числом"
        raise ValueError(message)
    if timeout_seconds <= 0:
        message = "timeout_seconds должен быть положительным"
        raise ValueError(message)


def _require_callable(callback: object, name: str) -> None:
    if not callable(callback):
        message = f"{name} должен быть вызываемым"
        raise TypeError(message)


def _normalize_sensitive(value: str) -> str:
    """Снять с объявленного значения то же, что снимается с вывода.

    Вывод проходит через снятие ANSI/контролов до редактирования, поэтому
    значение с ``\\r`` или escape-последовательностью обязано быть приведено к
    той же форме — иначе оно не совпадёт с очищенным выводом и утечёт."""
    stripper = _AnsiStripper()
    cleaned = stripper.feed(value)
    stripper.finish()
    return cleaned


def _snapshot_sensitive(sensitive_values: SensitiveValues | None) -> tuple[str, ...]:
    if sensitive_values is None:
        return ()
    collected: list[str] = []
    for value in sensitive_values():
        cleaned = _normalize_sensitive(value)
        if cleaned:
            collected.append(cleaned)
    deduped = tuple(dict.fromkeys(collected))
    if len(deduped) > MAX_SENSITIVE_VALUES:
        message = f"sensitive_values объявляет больше {MAX_SENSITIVE_VALUES} значений"
        raise ValueError(message)
    return deduped


def _overlap_for(values: Sequence[str]) -> tuple[int, bool]:
    """Длина переноса редактирования и признак «гарантию дать нельзя».

    Значение длины ``L`` не разорвётся границей, если удерживать ``L - 1``
    последних символов; для набора берём максимум. Если максимум больше потолка,
    гарантию не дать — это отказ (``redaction_gap``), а не тихий пропуск.
    """
    if not values:
        return 0, False
    longest = max(len(value) for value in values)
    if longest > MAX_SENSITIVE_VALUE_CHARS:
        return 0, True
    return longest - 1, False


def _truncate_utf8(text: str, max_bytes: int) -> str:
    """Обрезать строку до ``max_bytes`` байт UTF-8, не разрезая символ."""
    if max_bytes <= 0:
        return ""
    encoded = text.encode("utf-8")
    if len(encoded) <= max_bytes:
        return text
    return encoded[:max_bytes].decode("utf-8", errors="ignore")


class _AnsiStripper:
    """Инкрементально убирает ANSI/VT escape-последовательности и C0-контролы.

    ``\\n`` и ``\\t`` сохраняются: по ним строится разбивка на строки.
    Незавершённая последовательность на границе чтения удерживается состоянием
    (без буфера символов) и отбрасывается, если так и не завершилась или
    превысила :data:`MAX_ESCAPE_CHARS`.
    """

    _NORMAL = 0
    _ESC = 1
    _CSI = 2
    _OSC = 3
    _OSC_ESC = 4

    def __init__(self) -> None:
        self.finish()

    def feed(self, text: str) -> str:
        out: list[str] = []
        for ch in text:
            self._step(ch, out)
        return "".join(out)

    def finish(self) -> None:
        self._state = self._NORMAL
        self._length = 0

    def _step(self, ch: str, out: list[str]) -> None:
        if self._state == self._NORMAL:
            self._consume_normal(ch, out)
            return
        self._length += 1
        if self._length > MAX_ESCAPE_CHARS:
            self._state = self._NORMAL
            self._consume_normal(ch, out)
            return
        if self._state == self._ESC:
            self._escape(ch, out)
        elif self._state == self._CSI:
            self._consume_csi(ch, out)
        elif self._state == self._OSC:
            self._consume_osc(ch)
        else:
            self._consume_osc_escape(ch, out)

    def _consume_normal(self, ch: str, out: list[str]) -> None:
        code = ord(ch)
        if ch == "\x1b":
            self._state = self._ESC
            self._length = 0
        elif ch in "\n\t":
            out.append(ch)
        elif code < _C0_LIMIT or code == _DEL:
            return  # Discard controls rather than emitting them into the journal.
        else:
            out.append(ch)

    def _escape(self, ch: str, out: list[str]) -> None:
        code = ord(ch)
        if ch == "[":
            self._state = self._CSI
        elif ch == "]":
            self._state = self._OSC
        elif code < _C0_LIMIT or code == _DEL:
            self._state = self._NORMAL
            self._consume_normal(ch, out)
        else:
            self._state = self._NORMAL

    def _consume_csi(self, ch: str, out: list[str]) -> None:
        code = ord(ch)
        if code < _C0_LIMIT or code == _DEL:
            self._state = self._NORMAL
            self._consume_normal(ch, out)
        elif _CSI_FINAL_MIN <= code <= _CSI_FINAL_MAX:
            self._state = self._NORMAL

    def _consume_osc(self, ch: str) -> None:
        if ch == "\x07":
            self._state = self._NORMAL
        elif ch == "\x1b":
            self._state = self._OSC_ESC

    def _consume_osc_escape(self, ch: str, out: list[str]) -> None:
        self._state = self._NORMAL
        if ch != "\\":
            self._consume_normal(ch, out)


class _StreamCapture:
    """Захват одного потока: декодер, снятие ANSI, редактирование, строки.

    Всё состояние локально объекту: параллельные вызовы :func:`run_tool` не
    делят ни буферов, ни метаданных.
    """

    def __init__(  # noqa: PLR0913 — сигнатуру задаёт контракт захвата потока
        self,
        *,
        tool: str,
        stream: StreamName,
        emit: ToolLogWriter,
        redact: ToolRedactor,
        sensitive: Sequence[str],
        overlap: int,
        withheld: bool,
    ) -> None:
        self._tool = tool
        self._stream = stream
        self._emit = emit
        self._redact = redact
        self._sensitive_by_first: dict[str, list[str]] = {}
        for value in sorted(sensitive, key=len, reverse=True):
            self._sensitive_by_first.setdefault(value[0], []).append(value)
        self._overlap = overlap
        self._withheld = withheld
        self._decoder = codecs.getincrementaldecoder("utf-8")("replace")
        self._ansi = _AnsiStripper()
        self._carry = ""
        self._pending = ""
        self._parts: list[str] = []
        self._bytes = 0
        self._capped = False
        self._truncated = False
        self._line_split = False
        self._issues: list[str] = []

    def feed(self, chunk: bytes) -> None:
        text = self._decoder.decode(chunk, final=False)
        if not text:
            return
        cleaned = self._ansi.feed(text)
        if not cleaned:
            return
        self._consume_redacted(self._redact_window(cleaned))

    def finish(self) -> None:
        tail = self._decoder.decode(b"", final=True)
        cleaned = self._ansi.feed(tail) if tail else ""
        self._ansi.finish()
        if cleaned:
            self._consume_redacted(self._redact_window(cleaned))
        flushed = self._flush_carry()
        if flushed:
            self._consume_redacted(flushed)
        if self._pending:
            pending, self._pending = self._pending, ""
            self._consume_line(pending, terminated=False)

    def mark_reader_failure(self) -> None:
        self._add_issue("reader_failed")

    def text(self) -> str:
        return "".join(self._parts)

    @property
    def truncated(self) -> bool:
        return self._truncated

    @property
    def line_split(self) -> bool:
        return self._line_split

    @property
    def issues(self) -> list[str]:
        return list(self._issues)

    def _redact_window(self, text: str) -> str:
        if self._withheld:
            return ""
        buffer = self._carry + text
        if not buffer:
            return ""
        safe, self._carry = self._scan(buffer, self._overlap)
        return self._redact_callback(safe)

    def _flush_carry(self) -> str:
        buffer, self._carry = self._carry, ""
        if not buffer or self._withheld:
            return ""
        safe, _ = self._scan(buffer, 0)
        return self._redact_callback(safe)

    def _scan(self, buffer: str, holdback: int) -> tuple[str, str]:
        """Заменить найденные значения и отложить незавершённый хвост.

        Секрет целиком лежит в окне ``buffer``, поэтому полные совпадения
        заменяются на :data:`REDACTED`. Удерживается только хвост, совпадающий
        с незавершённым префиксом известного секрета; прочий текст, включая
        перевод строки, можно отдать сразу. Длина переноса не превышает
        ``holdback``, а при окончательном flush (0) переноса нет.
        """
        out: list[str] = []
        index = 0
        length = len(buffer)
        while index < length:
            if self._partial_at(buffer, index):
                if holdback > 0:
                    break
                # A process can stop halfway through a secret. Its retained
                # prefix is sensitive too; never flush that raw suffix at EOF.
                out.append(REDACTED)
                index = length
                continue
            matched = self._match_at(buffer, index)
            if matched is not None:
                out.append(REDACTED)
                index += matched
                continue
            out.append(buffer[index])
            index += 1
        return "".join(out), buffer[index:]

    def _partial_at(self, buffer: str, index: int) -> bool:
        remaining = len(buffer) - index
        return any(
            len(value) > remaining and buffer.startswith(value[:remaining], index)
            for value in self._sensitive_by_first.get(buffer[index], ())
        )

    def _match_at(self, buffer: str, index: int) -> int | None:
        for value in self._sensitive_by_first.get(buffer[index], ()):
            if buffer.startswith(value, index):
                return len(value)
        return None

    def _redact_callback(self, text: str) -> str:
        if not text or "redact_failed" in self._issues:
            return ""
        try:
            return self._redact(text)
        except Exception:  # причина: callback плагина; сбой становится категорией, не текстом
            self._add_issue("redact_failed")
            return ""

    def _consume_redacted(self, text: str) -> None:
        if not text:
            return
        self._pending += text
        while (newline := self._pending.find("\n")) != -1:
            line, self._pending = self._pending[:newline], self._pending[newline + 1 :]
            self._consume_line(line, terminated=True)
        while len(self._pending) >= MAX_LINE_CHARS:
            head, self._pending = self._pending[:MAX_LINE_CHARS], self._pending[MAX_LINE_CHARS:]
            self._line_split = True
            self._consume_piece(head, terminated=False)

    def _consume_line(self, line: str, *, terminated: bool) -> None:
        """Отдать строку кусками не длиннее :data:`MAX_LINE_CHARS`.

        Логическая строка может прийти целиком с переводом строки — тогда
        потолок всё равно применяется здесь, а не только на незавершённом
        буфере."""
        while len(line) > MAX_LINE_CHARS:
            self._line_split = True
            self._consume_piece(line[:MAX_LINE_CHARS], terminated=False)
            line = line[MAX_LINE_CHARS:]
            if self._capped:
                return
        self._consume_piece(line, terminated=terminated)

    def _consume_piece(self, line: str, *, terminated: bool) -> None:
        payload = f"{line}\n" if terminated else line
        if self._capped:
            self._truncated = True
            return
        if not payload or self._withheld or "redact_failed" in self._issues:
            return
        remaining = CAPTURE_LIMIT_BYTES - self._bytes
        if len(payload.encode("utf-8")) > remaining:
            payload = _truncate_utf8(payload, remaining)
            self._truncated = True
        if not payload:
            self._capped = True
            return
        self._emit_line(payload)
        self._parts.append(payload)
        self._bytes += len(payload.encode("utf-8"))
        if self._bytes >= CAPTURE_LIMIT_BYTES:
            self._capped = True

    def _emit_line(self, payload: str) -> None:
        if "emit_failed" in self._issues:
            return
        message = payload[:-1] if payload.endswith("\n") else payload
        line = ToolLine(tool=self._tool, stream=self._stream, message=message)
        try:
            outcome: object = self._emit(line)
        except Exception:  # причина: приёмник плагина; сбой не должен вешать ребёнка
            self._add_issue("emit_failed")
            return
        if inspect.iscoroutine(outcome):
            # Приёмник обязан быть синхронным; случайную корутину закрываем,
            # не awaited и без предупреждений об утечке.
            outcome.close()
            self._add_issue("emit_failed")

    def _add_issue(self, name: str) -> None:
        if name not in self._issues:
            self._issues.append(name)


@dataclass
class _ToolExecution:
    """Own process cleanup and its bounded cancellation result together."""

    stdout: _StreamCapture
    stderr: _StreamCapture
    redaction_gap: bool
    process: asyncio.subprocess.Process | None = None
    readers: list[asyncio.Task[None]] = field(default_factory=list)
    drain_issues: list[str] = field(default_factory=list)

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(
        self,
        _error_type: type[BaseException] | None,
        error: BaseException | None,
        _traceback: TracebackType | None,
    ) -> None:
        if isinstance(error, asyncio.CancelledError):
            if self.process is not None:
                # Repeated cleanup cancellation must not replace the bounded
                # partial result; the cleanup leaf still propagates cancellation.
                with contextlib.suppress(asyncio.CancelledError):
                    await _cleanup_on_cancel(self.process, self.readers, self.drain_issues)
            raise ToolCancelledError(self.result(exit_code=-1, timed_out=False)) from None

    def result(
        self,
        *,
        exit_code: int,
        timed_out: bool,
        artifacts: tuple[ArtifactRecord, ...] = (),
    ) -> ToolResult:
        return ToolResult(
            exit_code=exit_code,
            timed_out=timed_out,
            stdout=self.stdout.text(),
            stderr=self.stderr.text(),
            truncation=_build_truncation(
                captures=(self.stdout, self.stderr),
                drain_issues=self.drain_issues,
                redaction_gap=self.redaction_gap,
            ),
            artifacts=artifacts,
        )


async def run_tool(  # noqa: PLR0913 — сигнатуру задаёт контракт запуска инструмента
    argv: Sequence[str],
    *,
    tool: str,
    timeout_seconds: float,
    emit: ToolLogWriter,
    redact: ToolRedactor,
    cwd: Path | None = None,
    env: Mapping[str, str] | None = None,
    sensitive_values: SensitiveValues | None = None,
    artifacts: Sequence[ToolArtifact] = (),
) -> ToolResult:
    """Запустить инструмент и вернуть ограниченный отредактированный итог.

    Единственная реализация; ``ActionContext.run_tool`` делегирует сюда.
    ``emit`` — строго синхронный приёмник :class:`ToolLine`; асинхронный
    отвергается до запуска процесса. ``redact`` редактирует текст до эмита и до
    возврата. ``env`` заменяет окружение целиком (семантика ``subprocess``);
    ``None`` — наследовать родительское.
    """
    args = _validate_argv(argv)
    artifact_paths = prepare_artifacts(artifacts, cwd)
    _validate_tool(tool)
    _validate_timeout(timeout_seconds)
    _require_sync_emit(emit)
    _require_callable(redact, "redact")
    values = _snapshot_sensitive(sensitive_values)
    overlap, redaction_gap = _overlap_for(values)

    stdout = _StreamCapture(
        tool=tool,
        stream="stdout",
        emit=emit,
        redact=redact,
        sensitive=values,
        overlap=overlap,
        withheld=redaction_gap,
    )
    stderr = _StreamCapture(
        tool=tool,
        stream="stderr",
        emit=emit,
        redact=redact,
        sensitive=values,
        overlap=overlap,
        withheld=redaction_gap,
    )
    execution = _ToolExecution(stdout=stdout, stderr=stderr, redaction_gap=redaction_gap)
    timed_out = False
    artifact_records: tuple[ArtifactRecord, ...] = ()
    async with execution:
        process = await _spawn(args, tool=tool, cwd=cwd, env=env)
        execution.process = process
        if process.stdout is None or process.stderr is None:
            message = "инструмент запущен без потоков вывода"
            raise ToolLaunchError(message)
        execution.readers = [
            asyncio.create_task(_pump(process.stdout, stdout)),
            asyncio.create_task(_pump(process.stderr, stderr)),
        ]
        try:
            async with asyncio.timeout(timeout_seconds):
                await process.wait()
        except TimeoutError:
            timed_out = True
            await _terminate(process)
        # The process owns its group even after reaping; no descendant may survive.
        _signal_group(process.pid, signal.SIGKILL)
        await _join_readers(process, execution.readers, execution.drain_issues)
        if artifact_paths:
            artifact_records = await _capture_tool_artifacts(artifact_paths, sensitive_values)
    return execution.result(
        exit_code=process.returncode if process.returncode is not None else -1,
        timed_out=timed_out,
        artifacts=artifact_records,
    )


async def _capture_tool_artifacts(
    artifact_paths: tuple[ToolArtifact, ...], sensitive_values: SensitiveValues | None
) -> tuple[ArtifactRecord, ...]:
    try:
        records = await asyncio.to_thread(capture_artifacts, artifact_paths, None)
    except Exception:
        # The effect has completed. File capture must never make it retryable.
        return unavailable_artifacts(artifact_paths, sensitive_values, reason="read_failed")
    # Plugin callbacks run on their caller's thread, not the file reader's.
    return safe_artifacts(records, sensitive_values)


async def _spawn(
    args: tuple[str, ...],
    *,
    tool: str,
    cwd: Path | None,
    env: Mapping[str, str] | None,
) -> asyncio.subprocess.Process:
    try:
        return await asyncio.create_subprocess_exec(
            *args,
            cwd=cwd,
            env=None if env is None else dict(env),
            stdin=asyncio.subprocess.DEVNULL,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE,
            start_new_session=True,
        )
    except OSError as error:
        # Не эхо-каптурить argv/путь: только errno-класс и имя инструмента.
        message = f"не удалось запустить инструмент '{tool}' (errno={error.errno})"
        raise ToolLaunchError(message) from None


async def _pump(stream: asyncio.StreamReader, capture: _StreamCapture) -> None:
    try:
        while True:
            chunk = await stream.read(READ_CHUNK_BYTES)
            if not chunk:
                break
            capture.feed(chunk)
    except asyncio.CancelledError:
        raise
    except Exception:  # причина: сбой чтения становится категорией, не текстом исключения
        capture.mark_reader_failure()
    finally:
        try:
            capture.finish()
        except Exception:  # причина: сбой дожатия потока тоже становится категорией
            capture.mark_reader_failure()


async def _terminate(process: asyncio.subprocess.Process) -> None:
    """Погасить группу процесса: сначала SIGTERM, затем SIGKILL с потомками."""
    if process.returncode is None:
        _signal_group(process.pid, signal.SIGTERM)
        with contextlib.suppress(TimeoutError):
            async with asyncio.timeout(KILL_GRACE_SECONDS):
                await process.wait()
    if process.returncode is None:
        _signal_group(process.pid, signal.SIGKILL)
        await process.wait()
    # Ребёнок может быть уже собран, а потомки группы — ещё нет: добить группу.
    _signal_group(process.pid, signal.SIGKILL)


def _signal_group(pid: int, sig: int) -> None:
    try:
        os.killpg(pid, sig)
    except ProcessLookupError:
        return


async def _cleanup_on_cancel(
    process: asyncio.subprocess.Process,
    readers: Sequence[asyncio.Task[None]],
    issues: list[str],
) -> None:
    try:
        await _terminate(process)
        await _join_readers(process, readers, issues)
    except asyncio.CancelledError:
        # Повторная отмена во время уборки: добить группу и обязательно отменить
        # и дождаться потоковых задач — иначе останутся висящие задачи.
        issues.append("drain_timeout")
        _signal_group(process.pid, signal.SIGKILL)
        for task in readers:
            task.cancel()
        with contextlib.suppress(asyncio.CancelledError):
            await asyncio.gather(*readers, return_exceptions=True)
        raise


async def _join_readers(
    process: asyncio.subprocess.Process,
    readers: Sequence[asyncio.Task[None]],
    issues: list[str],
) -> None:
    """Дождаться потоковых задач с ограниченным сроком; без висящих задач."""
    if readers:
        _, pending = await asyncio.wait(readers, timeout=DRAIN_DEADLINE_SECONDS)
        if pending:
            _signal_group(process.pid, signal.SIGKILL)
            _, pending = await asyncio.wait(pending, timeout=KILL_GRACE_SECONDS)
        if pending:
            # Caller-owned flags survive cancellation during the following gather.
            issues.append("drain_timeout")
            for task in pending:
                task.cancel()
    await asyncio.gather(*readers, return_exceptions=True)


def _build_truncation(
    *,
    captures: tuple[_StreamCapture, _StreamCapture],
    drain_issues: Sequence[str],
    redaction_gap: bool,
) -> ToolTruncation:
    stdout, stderr = captures
    errors = [*drain_issues, *stdout.issues, *stderr.issues]
    deduped = tuple(dict.fromkeys(errors))
    return ToolTruncation(
        stdout_truncated=stdout.truncated,
        stderr_truncated=stderr.truncated,
        stdout_line_split=stdout.line_split,
        stderr_line_split=stderr.line_split,
        capture_errors=deduped,
        redaction_gap=redaction_gap,
    )

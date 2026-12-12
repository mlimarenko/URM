from __future__ import annotations

import asyncio
import sys
from datetime import UTC, datetime
from pathlib import Path

import pytest

from urm_worker.internal_api import ToolResultCleanupGoneError
from urm_worker.plugins.context import ActionContext, Secret, SecretRef
from urm_worker.plugins.tools import (
    CAPTURE_LIMIT_BYTES,
    REDACTED,
    ToolLaunchError,
    ToolLine,
    ToolNotConfiguredError,
    ToolResultRecord,
    ToolTruncation,
    normalize_capture_errors,
)
from urm_worker.run_contract import (
    MAX_TOOL_OUTPUT_BYTES,
    ToolResultBatch,
    ToolResultInput,
)
from urm_worker.tool_results import (
    BATCH_SIZE,
    DELIVERY_ATTEMPTS,
    ToolResultCapError,
    ToolResultCollector,
)

START = datetime(2026, 1, 1, tzinfo=UTC)

#: Ненулевой код выхода ребёнка в проверках: не 0 и не 1-магия.
NONZERO_EXIT = 7

#: Потолок, взятый меньше контрактного, для проверки отказа до запуска.
SMALL_CAP = 2


async def _resolver(_ref: SecretRef) -> Secret:
    return Secret("unused")


def _identity(text: str) -> str:
    return text


def _python(code: str) -> list[str]:
    return [sys.executable, "-c", code]


class _Lines:
    def __init__(self) -> None:
        self.items: list[ToolLine] = []

    def __call__(self, line: ToolLine) -> None:
        self.items.append(line)


class _Sink:
    """Приёмник результата для контекста: занимает invocation, копит записи."""

    def __init__(self) -> None:
        self.items: list[ToolResultRecord] = []
        self._next = 0

    def reserve(self) -> int:
        self._next += 1
        return self._next

    def __call__(self, record: ToolResultRecord) -> None:
        self.items.append(record)


class _AsyncSink:
    def __init__(self) -> None:
        self._next = 0

    def reserve(self) -> int:
        self._next += 1
        return self._next

    async def __call__(self, record: ToolResultRecord) -> None:
        raise AssertionError(record)


class _AsyncReserveSink:
    """Приёмник с асинхронным ``reserve``: отвергается до запуска."""

    def __init__(self) -> None:
        self.entered = False

    async def reserve(self) -> int:
        self.entered = True
        return 1

    def __call__(self, record: ToolResultRecord) -> None:
        raise AssertionError(record)


class _FixedSink:
    """Приёмник с заданным ``reserve``: проверка границы номера."""

    def __init__(self, value: object) -> None:
        self._value = value

    def reserve(self) -> object:
        return self._value

    def __call__(self, record: ToolResultRecord) -> None:
        raise AssertionError(record)


def _ctx(sink: object) -> ActionContext:
    return ActionContext(
        secret_resolver=_resolver,
        tool_log_writer=_Lines(),
        tool_redactor=_identity,
        tool_result_sink=sink,  # type: ignore[arg-type]
    )


def _record(
    invocation: int,
    *,
    stdout: str = "",
    stderr: str = "",
    truncation: ToolTruncation | None = None,
) -> ToolResultRecord:
    return ToolResultRecord(
        invocation=invocation,
        tool="ctx",
        started_at=START,
        finished_at=START,
        outcome="completed",
        exit_code=0,
        stdout=stdout,
        stderr=stderr,
        truncation=truncation if truncation is not None else ToolTruncation(),
    )


# --- Нормализация категорий --------------------------------------------------


def test_capture_errors_keep_sdk_categories_and_fold_unknown_names() -> None:
    normalized = normalize_capture_errors(
        ["reader_failed", "reader_failed", "raw secret text", "emit_failed"]
    )

    assert normalized == ("reader_failed", "capture_failed", "emit_failed")


# --- Занятие номера и потолок ------------------------------------------------


def test_collector_reserves_ordinals_and_rejects_the_cap_before_launch() -> None:
    collector = ToolResultCollector(attempt=1, max_results=SMALL_CAP)

    assert collector.reserve() == 1
    assert collector.reserve() == SMALL_CAP
    with pytest.raises(ToolResultCapError):
        collector.reserve()


@pytest.mark.parametrize("max_results", [True, 0, 65])
def test_collector_rejects_max_results_outside_1_to_64(max_results: int) -> None:
    with pytest.raises(ValueError, match="max_results"):
        ToolResultCollector(attempt=1, max_results=max_results)


@pytest.mark.parametrize("batch_size", [True, 0, 5])
def test_collector_rejects_batch_size_outside_1_to_4(batch_size: int) -> None:
    with pytest.raises(ValueError, match="batch_size"):
        ToolResultCollector(attempt=1, batch_size=batch_size)


# --- Контекст: обязательный приёмник и метаданные ----------------------------


@pytest.mark.asyncio
async def test_action_context_refuses_without_a_sink_before_launch(
    tmp_path: Path,
) -> None:
    marker = tmp_path / "launched"
    ctx = ActionContext(
        secret_resolver=_resolver,
        tool_log_writer=_Lines(),
        tool_redactor=_identity,
    )

    argv = _python(f"from pathlib import Path; Path({str(marker)!r}).touch()")
    with pytest.raises(ToolNotConfiguredError):
        await ctx.run_tool(
            argv,
            tool="t",
            timeout_seconds=5,
        )

    assert not marker.exists()


@pytest.mark.asyncio
async def test_action_context_refuses_an_async_sink_before_launch(tmp_path: Path) -> None:
    marker = tmp_path / "launched"
    ctx = _ctx(_AsyncSink())

    argv = _python(f"from pathlib import Path; Path({str(marker)!r}).touch()")
    with pytest.raises(TypeError):
        await ctx.run_tool(
            argv,
            tool="t",
            timeout_seconds=5,
        )

    assert not marker.exists()


@pytest.mark.asyncio
async def test_action_context_refuses_an_async_reserve_before_launch(tmp_path: Path) -> None:
    marker = tmp_path / "launched"
    sink = _AsyncReserveSink()
    ctx = _ctx(sink)

    argv = _python(f"from pathlib import Path; Path({str(marker)!r}).touch()")
    with pytest.raises(TypeError):
        await ctx.run_tool(
            argv,
            tool="t",
            timeout_seconds=5,
        )

    assert not marker.exists()
    assert sink.entered is False


@pytest.mark.parametrize("value", [True, "1", 0, 65, 1.0])
@pytest.mark.asyncio
async def test_action_context_rejects_an_invalid_reserved_number_before_launch(
    tmp_path: Path, value: object
) -> None:
    marker = tmp_path / "launched"
    ctx = _ctx(_FixedSink(value))

    argv = _python(f"from pathlib import Path; Path({str(marker)!r}).touch()")
    with pytest.raises((TypeError, ValueError)):
        await ctx.run_tool(
            argv,
            tool="t",
            timeout_seconds=5,
        )

    assert not marker.exists()


@pytest.mark.asyncio
async def test_action_context_records_success_and_nonzero_metadata() -> None:
    sink = _Sink()
    ctx = _ctx(sink)

    result = await ctx.run_tool(
        _python("import sys; sys.stdout.write('out'); sys.stderr.write('err'); sys.exit(7)"),
        tool="ctx",
        timeout_seconds=10,
    )

    assert result.exit_code == NONZERO_EXIT
    record = sink.items[-1]
    assert record.invocation == 1
    assert record.outcome == "completed"
    assert record.exit_code == NONZERO_EXIT
    assert record.stdout == "out"
    assert record.stderr == "err"
    assert record.finished_at >= record.started_at


@pytest.mark.asyncio
async def test_action_context_records_timeout_metadata() -> None:
    sink = _Sink()
    ctx = _ctx(sink)

    result = await ctx.run_tool(
        _python("import time; time.sleep(30)"), tool="ctx", timeout_seconds=0.3
    )

    assert result.timed_out
    record = sink.items[-1]
    assert record.outcome == "timed_out"
    assert record.exit_code is not None


@pytest.mark.asyncio
async def test_action_context_records_launch_failure_and_reraises() -> None:
    sink = _Sink()
    ctx = _ctx(sink)

    with pytest.raises(ToolLaunchError):
        await ctx.run_tool(["/nonexistent/urm-121-no-such-binary"], tool="ctx", timeout_seconds=5)

    record = sink.items[-1]
    assert record.invocation == 1
    assert record.outcome == "launch_failed"
    assert record.exit_code is None
    assert record.stdout == ""
    assert record.stderr == ""


@pytest.mark.asyncio
async def test_cancel_preserves_redacted_partial_streams_in_the_result() -> None:
    sink = _Sink()
    started = asyncio.Event()
    seen: set[str] = set()
    secret = "synthetic-cancel-secret"

    def writer(line: ToolLine) -> None:
        seen.add(line.stream)
        if {"stdout", "stderr"}.issubset(seen):
            started.set()

    ctx = ActionContext(
        secret_resolver=_resolver,
        tool_log_writer=writer,
        tool_redactor=lambda text: text.replace(secret, REDACTED),
        tool_sensitive_values=lambda: (secret,),
        tool_result_sink=sink,
    )
    code = (
        "import os, sys\n"
        f"sys.stdout.write('partial out {secret}\\n'); sys.stdout.flush()\n"
        f"sys.stderr.write('partial err {secret}\\n'); sys.stderr.flush()\n"
        "import threading; threading.Event().wait()\n"
    )
    task = asyncio.create_task(ctx.run_tool(_python(code), tool="ctx", timeout_seconds=30))
    await asyncio.wait_for(started.wait(), timeout=5)
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task

    assert len(sink.items) == 1
    record = sink.items[0]
    assert record.outcome == "canceled"
    assert record.exit_code is None
    assert record.stdout == f"partial out {REDACTED}\n"
    assert record.stderr == f"partial err {REDACTED}\n"
    assert secret not in repr(record)
    assert record.truncation.capture_errors == ()


@pytest.mark.asyncio
async def test_cancel_keeps_capture_bounds_and_truncation_flags() -> None:
    sink = _Sink()
    ready = asyncio.Event()

    def writer(line: ToolLine) -> None:
        if line.stream == "stderr" and line.message == "ready":
            ready.set()

    ctx = ActionContext(
        secret_resolver=_resolver,
        tool_log_writer=writer,
        tool_redactor=_identity,
        tool_result_sink=sink,
    )
    code = (
        "import sys, threading\n"
        f"sys.stdout.write('a' * {CAPTURE_LIMIT_BYTES * 2}); sys.stdout.flush()\n"
        "sys.stderr.write('ready\\n'); sys.stderr.flush()\n"
        "threading.Event().wait()\n"
    )
    task = asyncio.create_task(ctx.run_tool(_python(code), tool="ctx", timeout_seconds=30))
    await asyncio.wait_for(ready.wait(), timeout=5)
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task

    record = sink.items[0]
    assert record.outcome == "canceled"
    assert len(record.stdout.encode()) <= CAPTURE_LIMIT_BYTES
    assert record.truncation.stdout_truncated
    assert record.truncation.stdout_line_split
    assert record.stderr == "ready\n"


@pytest.mark.asyncio
async def test_cancel_finishes_masking_an_incomplete_secret_prefix() -> None:
    sink = _Sink()
    ready = asyncio.Event()
    secret = "synthetic-private-prefix-at-cancel"
    prefix = secret[:18]

    def writer(line: ToolLine) -> None:
        if line.stream == "stderr":
            ready.set()

    ctx = ActionContext(
        secret_resolver=_resolver,
        tool_log_writer=writer,
        tool_redactor=lambda text: text.replace(secret, REDACTED),
        tool_sensitive_values=lambda: (secret,),
        tool_result_sink=sink,
    )
    code = (
        "import sys, threading\n"
        f"sys.stdout.write('safe before\\n{prefix}'); sys.stdout.flush()\n"
        "sys.stderr.write('safe stderr\\n'); sys.stderr.flush()\n"
        "threading.Event().wait()\n"
    )
    task = asyncio.create_task(ctx.run_tool(_python(code), tool="ctx", timeout_seconds=30))
    await asyncio.wait_for(ready.wait(), timeout=5)
    task.cancel()
    with pytest.raises(asyncio.CancelledError) as canceled:
        await task

    record = sink.items[0]
    assert record.stdout == f"safe before\n{REDACTED}"
    assert record.stderr == "safe stderr\n"
    assert prefix not in record.stdout
    assert prefix not in repr(canceled.value)
    assert canceled.value.args == ()


@pytest.mark.asyncio
async def test_action_context_records_cancel_metadata_and_reraises() -> None:
    sink = _Sink()
    ctx = _ctx(sink)
    task = asyncio.create_task(
        ctx.run_tool(_python("import time; time.sleep(30)"), tool="ctx", timeout_seconds=30)
    )

    await asyncio.sleep(0.3)
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task

    record = sink.items[-1]
    assert record.outcome == "canceled"
    assert record.exit_code is None
    assert record.stdout == ""


@pytest.mark.asyncio
async def test_parallel_calls_keep_stable_ordinals_when_one_finishes_first() -> None:
    sink = _Sink()
    ctx = _ctx(sink)

    slow = asyncio.create_task(
        ctx.run_tool(_python("import time; time.sleep(0.4)"), tool="a", timeout_seconds=10)
    )
    fast = asyncio.create_task(
        ctx.run_tool(_python("import sys; sys.stdout.write('b')"), tool="b", timeout_seconds=10)
    )
    await asyncio.gather(slow, fast)

    by_tool = {record.tool: record.invocation for record in sink.items}
    assert by_tool == {"a": 1, "b": 2}


# --- Сериализация: потолок, редакция, NUL ------------------------------------


def _single_payload(collector: ToolResultCollector, record: ToolResultRecord) -> ToolResultInput:
    collector.reserve()
    collector(record)
    return collector._payload(collector._records[0])


def test_payload_caps_after_redaction_expansion_without_leaking_the_secret() -> None:
    secret = "ab"
    collector = ToolResultCollector(attempt=1, sensitive_values=lambda: [secret])

    payload = _single_payload(collector, _record(1, stdout=secret * 50000))

    assert payload.stdout_truncated is True
    assert secret not in payload.stdout
    assert len(payload.stdout.encode("utf-8")) <= MAX_TOOL_OUTPUT_BYTES


def test_payload_withholds_text_on_redaction_gap_and_keeps_categories() -> None:
    collector = ToolResultCollector(attempt=1)

    payload = _single_payload(
        collector,
        _record(
            1,
            stdout="leaked",
            truncation=ToolTruncation(
                redaction_gap=True, capture_errors=("reader_failed", "raw text")
            ),
        ),
    )

    assert payload.stdout == ""
    assert payload.redaction_gap is True
    assert payload.capture_errors == ["reader_failed", "capture_failed"]


def test_payload_remasks_a_secret_known_only_after_capture() -> None:
    secrets: list[str] = []
    collector = ToolResultCollector(attempt=1, sensitive_values=lambda: secrets)
    collector.reserve()
    collector(_record(1, stdout="value=late-secret\n"))
    secrets.append("late-secret")

    payload = collector._payload(collector._records[0])

    assert payload.stdout == f"value={REDACTED}\n"


def test_payload_strips_nul_but_keeps_the_rest_of_the_text() -> None:
    collector = ToolResultCollector(attempt=1)

    payload = _single_payload(collector, _record(1, stdout="a\x00b"))

    assert payload.stdout == "ab"


def test_provider_is_stamped_on_every_payload() -> None:
    collector = ToolResultCollector(attempt=1, provider="ldap")

    payload = _single_payload(collector, _record(1))

    assert payload.provider == "ldap"


# --- Доставка: порядок, повторы, 410, финальный слив -------------------------


@pytest.mark.asyncio
async def test_aclose_delivers_in_append_order_and_keeps_stable_identity() -> None:
    sent: list[list[int]] = []

    async def post(batch: ToolResultBatch) -> None:
        sent.append([record.invocation for record in batch.results])

    collector = ToolResultCollector(attempt=1, post=post)
    for _ in range(6):
        collector.reserve()
    # Записи приходят не по порядку: identity стабильна из-за reserve, а
    # отправка идёт фактическим порядком поступления — выравнивает сам API.
    for invocation in (5, 3, 1, 6, 4, 2):
        collector(_record(invocation))

    await collector.aclose()

    assert sent == [[5, 3, 1, 6], [4, 2]]
    assert sorted(inv for batch in sent for inv in batch) == [1, 2, 3, 4, 5, 6]
    assert not collector.delivery_incomplete


@pytest.mark.asyncio
async def test_a_failed_tail_resumes_only_unsent_records_in_append_order() -> None:
    """Красный до правки ``_send_ready``: книга ``_sent`` считалась по
    отсортированному списку, а срез — по списку поступления, поэтому повтор
    отправлял уже принятые записи и навсегда терял хвост."""
    accepted: list[int] = []
    calls = 0

    async def post(batch: ToolResultBatch) -> None:
        nonlocal calls
        calls += 1
        # Первая пачка (первые четыре по поступлению) принята; вторая пачка
        # падает три раза подряд, затем финальный сброс доставляет её.
        if calls in (2, 3, 4):
            message = "network down"
            raise RuntimeError(message)
        accepted.extend(record.invocation for record in batch.results)

    collector = ToolResultCollector(attempt=1, post=post)
    for _ in range(8):
        collector.reserve()
    # Порядок поступления обратен номеру: 8..1.
    for invocation in (8, 7, 6, 5, 4, 3, 2, 1):
        collector(_record(invocation))

    await collector.aclose()

    assert sorted(accepted) == [1, 2, 3, 4, 5, 6, 7, 8]
    assert len(accepted) == len(set(accepted))
    assert not collector.delivery_incomplete


@pytest.mark.asyncio
async def test_delivery_retries_a_failing_batch_bounded_then_reports_loss() -> None:
    calls = 0

    async def post(_batch: ToolResultBatch) -> None:
        nonlocal calls
        calls += 1
        message = "network down"
        raise RuntimeError(message)

    collector = ToolResultCollector(attempt=1, post=post)
    collector.reserve()
    collector(_record(1))

    await collector.aclose()

    assert calls == DELIVERY_ATTEMPTS
    assert collector.delivery_incomplete


@pytest.mark.asyncio
async def test_a_410_is_terminal_and_never_resurrected() -> None:
    calls = 0

    async def post(_batch: ToolResultBatch) -> None:
        nonlocal calls
        calls += 1
        raise ToolResultCleanupGoneError("gone")

    collector = ToolResultCollector(attempt=1, post=post)
    collector.reserve()
    collector(_record(1))

    await collector.aclose()

    assert calls == 1
    assert collector.discarded_by_cleanup
    assert not collector.delivery_incomplete


@pytest.mark.asyncio
async def test_delivery_stops_after_the_first_failed_batch() -> None:
    delivered: list[int] = []

    async def post(batch: ToolResultBatch) -> None:
        if batch.results[0].invocation <= BATCH_SIZE:
            delivered.append(len(batch.results))
            return
        message = "network down"
        raise RuntimeError(message)

    collector = ToolResultCollector(attempt=1, post=post)
    for _ in range(6):
        collector.reserve()
    for invocation in range(1, 7):
        collector(_record(invocation))

    await collector.aclose()

    assert delivered == [4]
    assert collector.delivery_incomplete


@pytest.mark.asyncio
async def test_a_collector_without_post_only_accumulates() -> None:
    collector = ToolResultCollector(attempt=1)

    _single_payload(collector, _record(1))
    await collector.aclose()

    assert not collector.delivery_incomplete

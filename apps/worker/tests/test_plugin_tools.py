from __future__ import annotations

import asyncio
import os
import signal
import sys
import time
from collections.abc import Sequence
from pathlib import Path
from typing import cast

import pytest

from urm_worker.plugins import tools
from urm_worker.plugins.context import ActionContext, Secret, SecretRef
from urm_worker.plugins.tools import (
    CAPTURE_LIMIT_BYTES,
    MAX_LINE_CHARS,
    MAX_SENSITIVE_VALUE_CHARS,
    REDACTED,
    ToolCancelledError,
    ToolLaunchError,
    ToolLine,
    ToolLogWriter,
    ToolNotConfiguredError,
    ToolRedactor,
    ToolResult,
    ToolResultRecord,
    run_tool,
)
from urm_worker.tool_results import ToolResultCapError


async def _resolver(_ref: SecretRef) -> Secret:
    return Secret("unused-by-tool-tests")


#: Ненулевой код выхода ребёнка в проверках: не 0 и не 1-магия.
NONZERO_EXIT = 7


async def _no_secret(_ref: SecretRef) -> Secret:
    message = "run_tool не должен разрешать секреты"
    raise AssertionError(message)


class _Lines:
    """Приёмник живых строк: копит их для проверок."""

    def __init__(self) -> None:
        self.items: list[ToolLine] = []

    def __call__(self, line: ToolLine) -> None:
        self.items.append(line)


def _identity(text: str) -> str:
    return text


class _Sink:
    """Приёмник результатов: занимает invocation и копит записи для проверок."""

    def __init__(self, *, limit: int = 64) -> None:
        self.items: list[ToolResultRecord] = []
        self._next = 0
        self._limit = limit

    def reserve(self) -> int:
        invocation = self._next + 1
        if invocation > self._limit:
            message = "предел исчерпан"
            raise ToolResultCapError(message)
        self._next = invocation
        return invocation

    def __call__(self, record: ToolResultRecord) -> None:
        self.items.append(record)


def _python(code: str, *extra: str) -> list[str]:
    return [sys.executable, "-c", code, *extra]


def _process_running(pid: int) -> bool:
    try:
        stat = Path(f"/proc/{pid}/stat").read_text()
    except OSError:
        return False
    state = stat.rsplit(")", 1)[1].split()[0]
    return state not in {"Z", "X", "x"}


async def _wait_process_dead(pid: int, *, timeout: float = 3.0) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if not _process_running(pid):
            return True
        await asyncio.sleep(0.02)
    return not _process_running(pid)


def _group_alive(pgid: int) -> bool:
    try:
        os.killpg(pgid, 0)
    except ProcessLookupError:
        return False
    return True


async def _wait_group_dead(pgid: int, *, timeout: float = 3.0) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if not _group_alive(pgid):
            return True
        await asyncio.sleep(0.02)
    return not _group_alive(pgid)


async def _wait_no_pending_tasks(*, timeout: float = 3.0) -> bool:
    """После отмены не должно оставаться незавершённых задач (нет висящих pump)."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        pending = [
            task
            for task in asyncio.all_tasks()
            if task is not asyncio.current_task() and not task.done()
        ]
        if not pending:
            return True
        await asyncio.sleep(0.02)
    return False


# --- Валидация входа: отказ до запуска -------------------------------------


@pytest.mark.asyncio
async def test_run_tool_rejects_an_empty_argv() -> None:
    emit = _Lines()
    with pytest.raises(ValueError, match="argv"):
        await run_tool([], tool="t", timeout_seconds=1, emit=emit, redact=_identity)


@pytest.mark.asyncio
async def test_run_tool_rejects_a_single_string_argv() -> None:
    argv = cast(Sequence[str], "echo")
    emit = _Lines()
    with pytest.raises(TypeError):
        await run_tool(
            argv,
            tool="t",
            timeout_seconds=1,
            emit=emit,
            redact=_identity,
        )


@pytest.mark.asyncio
async def test_run_tool_rejects_a_non_string_argument_before_spawning() -> None:
    argv = cast(Sequence[str], [123])
    emit = _Lines()
    with pytest.raises(TypeError):
        await run_tool(
            argv,
            tool="t",
            timeout_seconds=1,
            emit=emit,
            redact=_identity,
        )


@pytest.mark.asyncio
async def test_run_tool_rejects_a_blank_tool_identifier() -> None:
    emit = _Lines()
    with pytest.raises(ValueError, match="идентификатор"):
        await run_tool(["true"], tool="   ", timeout_seconds=1, emit=emit, redact=_identity)


@pytest.mark.asyncio
async def test_run_tool_rejects_an_overlong_tool_identifier() -> None:
    emit = _Lines()
    with pytest.raises(ValueError, match="идентификатор"):
        await run_tool(["true"], tool="x" * 65, timeout_seconds=1, emit=emit, redact=_identity)


@pytest.mark.asyncio
async def test_run_tool_rejects_a_tool_identifier_with_control_characters() -> None:
    emit = _Lines()
    with pytest.raises(ValueError, match="идентификатор"):
        await run_tool(["true"], tool="bad\tname", timeout_seconds=1, emit=emit, redact=_identity)


@pytest.mark.asyncio
async def test_run_tool_rejects_a_non_positive_timeout() -> None:
    emit = _Lines()
    with pytest.raises(ValueError, match="timeout_seconds"):
        await run_tool(["true"], tool="t", timeout_seconds=0, emit=emit, redact=_identity)


@pytest.mark.asyncio
async def test_run_tool_rejects_a_non_callable_redactor() -> None:
    emit = _Lines()
    redact = cast(ToolRedactor, None)
    with pytest.raises(TypeError):
        await run_tool(
            ["true"],
            tool="t",
            timeout_seconds=1,
            emit=emit,
            redact=redact,
        )


@pytest.mark.asyncio
async def test_run_tool_rejects_an_async_emit_before_launch(tmp_path: Path) -> None:
    """Асинхронный приёмник отвергается до запуска: иначе уборка после таймаута
    ждала бы чужую корутину и повисла бы. Маркер доказывает, что процесс не стартовал."""
    marker = tmp_path / "spawned"
    code = f"import pathlib; pathlib.Path({str(marker)!r}).write_text('x')"

    async def async_emit(_line: ToolLine) -> None:
        return None

    class AsyncSink:
        async def __call__(self, _line: ToolLine) -> None:
            return None

    for sink in (async_emit, AsyncSink()):
        argv = _python(code)
        emit = cast(ToolLogWriter, sink)
        with pytest.raises(TypeError, match="синхронным"):
            await run_tool(
                argv,
                tool="async-emit",
                timeout_seconds=5,
                emit=emit,
                redact=_identity,
            )

    assert not marker.exists()


@pytest.mark.asyncio
async def test_run_tool_rejects_a_non_finite_timeout_without_spawning(tmp_path: Path) -> None:
    marker = tmp_path / "spawned"
    code = f"import pathlib; pathlib.Path({str(marker)!r}).write_text('x')"

    for bad in (float("nan"), float("inf"), float("-inf")):
        argv = _python(code)
        emit = _Lines()
        with pytest.raises(ValueError, match="конечным"):
            await run_tool(argv, tool="t", timeout_seconds=bad, emit=emit, redact=_identity)

    assert not marker.exists()


# --- Запуск и захват потоков ------------------------------------------------


@pytest.mark.asyncio
async def test_run_tool_captures_and_emits_both_streams() -> None:
    lines = _Lines()
    code = "import sys; sys.stdout.write('out\\n'); sys.stderr.write('err\\n')"

    result = await run_tool(
        _python(code), tool="demo", timeout_seconds=10, emit=lines, redact=_identity
    )

    assert result.exit_code == 0
    assert result.timed_out is False
    assert result.stdout == "out\n"
    assert result.stderr == "err\n"
    assert {(line.stream, line.message) for line in lines.items} == {
        ("stdout", "out"),
        ("stderr", "err"),
    }
    assert {line.tool for line in lines.items} == {"demo"}
    assert result.truncation.capture_errors == ()


@pytest.mark.asyncio
async def test_run_tool_emits_live_while_the_child_is_still_running(tmp_path: Path) -> None:
    """Ребёнок блокируется до появления файла, который создаёт приёмник строки:
    значит, строка ушла к приёмнику, пока команда ещё работала, а не в конце."""
    sentinel = tmp_path / "seen"
    lines = _Lines()

    def emit(line: ToolLine) -> None:
        lines(line)
        if line.message == "first":
            sentinel.write_text("ok")

    code = (
        "import os, sys, time\n"
        "sys.stdout.write('first\\n'); sys.stdout.flush()\n"
        "deadline = time.monotonic() + 5\n"
        "while not os.path.exists(sys.argv[1]):\n"
        "    if time.monotonic() > deadline: raise SystemExit(3)\n"
        "    time.sleep(0.01)\n"
        "sys.stdout.write('second\\n'); sys.stdout.flush()\n"
    )

    result = await run_tool(
        _python(code, str(sentinel)), tool="live", timeout_seconds=10, emit=emit, redact=_identity
    )

    assert result.exit_code == 0
    assert [line.message for line in lines.items] == ["first", "second"]


@pytest.mark.asyncio
async def test_redacted_low_volume_line_is_emitted_before_the_child_exits() -> None:
    # The child exits only when its already-cleaned line reaches the receiver.
    # Holding an unrelated newline behind a fixed secret-length suffix deadlocks it.
    lines = _Lines()

    def emit(line: ToolLine) -> None:
        lines(line)
        if line.stream == "stdout" and REDACTED in line.message:
            os.kill(int(line.message.split()[0]), signal.SIGUSR1)

    code = (
        "import os,sys,signal\n"
        "signal.signal(signal.SIGUSR1, lambda *_: sys.exit(0))\n"
        "print(str(os.getpid()) + ' first ' + os.environ['CANARY'], flush=True)\n"
        "signal.pause()\n"
    )
    result = await run_tool(
        _python(code),
        tool="redacted.live",
        timeout_seconds=2,
        emit=emit,
        redact=_identity,
        sensitive_values=lambda: ["long-secret-canary"],
        env={"CANARY": "long-secret-canary"},
    )
    assert not result.timed_out
    assert result.exit_code == 0
    assert len(lines.items) == 1
    assert "long-secret-canary" not in lines.items[0].message


@pytest.mark.asyncio
async def test_an_incomplete_secret_prefix_is_hidden_at_eof() -> None:
    lines = _Lines()
    result = await run_tool(
        _python("import sys; sys.stdout.write('before long-secret-')"),
        tool="redacted.eof",
        timeout_seconds=2,
        emit=lines,
        redact=_identity,
        sensitive_values=lambda: ["long-secret-canary"],
    )
    assert result.exit_code == 0
    assert result.stdout == f"before {REDACTED}"
    assert [line.message for line in lines.items] == [f"before {REDACTED}"]


@pytest.mark.asyncio
async def test_run_tool_preserves_a_nonzero_exit_code_without_timeout() -> None:
    code = f"import sys; sys.stderr.write('boom\\n'); sys.exit({NONZERO_EXIT})"

    result = await run_tool(
        _python(code), tool="fail", timeout_seconds=10, emit=_Lines(), redact=_identity
    )

    assert result.exit_code == NONZERO_EXIT
    assert result.timed_out is False
    assert result.stderr == "boom\n"


@pytest.mark.asyncio
async def test_run_tool_bounds_huge_no_newline_output() -> None:
    lines = _Lines()
    code = "import sys; sys.stdout.write('a' * 200000); sys.stdout.flush(); sys.stdout.write('\\n')"

    result = await run_tool(
        _python(code), tool="big", timeout_seconds=20, emit=lines, redact=_identity
    )

    assert result.exit_code == 0
    assert len(result.stdout.encode("utf-8")) <= CAPTURE_LIMIT_BYTES
    assert len(result.stdout) > CAPTURE_LIMIT_BYTES - MAX_LINE_CHARS
    assert result.truncation.stdout_truncated is True
    assert result.truncation.stdout_line_split is True
    assert lines.items
    assert all(len(line.message) <= MAX_LINE_CHARS for line in lines.items)


@pytest.mark.asyncio
async def test_run_tool_splits_a_long_line_without_truncating_below_the_cap() -> None:
    lines = _Lines()
    code = "import sys; sys.stdout.write('b' * 5000 + '\\n')"

    result = await run_tool(
        _python(code), tool="long", timeout_seconds=10, emit=lines, redact=_identity
    )

    assert result.exit_code == 0
    assert result.truncation.stdout_truncated is False
    assert result.truncation.stdout_line_split is True
    assert result.stdout == "b" * 5000 + "\n"
    assert lines.items
    assert all(len(line.message) <= MAX_LINE_CHARS for line in lines.items)


@pytest.mark.asyncio
async def test_run_tool_uses_the_given_cwd_and_env(tmp_path: Path) -> None:
    code = "import os, sys\nsys.stdout.write(os.getcwd() + '|' + os.environ['URM121'] + '\\n')\n"

    result = await run_tool(
        _python(code),
        tool="env",
        timeout_seconds=10,
        emit=_Lines(),
        redact=_identity,
        cwd=tmp_path,
        env={"URM121": "value"},
    )

    assert result.exit_code == 0
    assert result.stdout == f"{tmp_path}|value\n"


@pytest.mark.asyncio
async def test_run_tool_strips_ansi_and_control_characters() -> None:
    code = "import sys; sys.stdout.write('\\x1b[31mred\\x1b[0m\\n\\x00tab\\tkeep\\n')"

    result = await run_tool(
        _python(code), tool="ansi", timeout_seconds=10, emit=_Lines(), redact=_identity
    )

    assert result.stdout == "red\ntab\tkeep\n"


@pytest.mark.asyncio
async def test_run_tool_handles_ansi_and_multibyte_split_across_reads() -> None:
    code = (
        "import os, time\n"
        "os.write(1, b'\\x1b['); time.sleep(0.05)\n"
        "os.write(1, b'31m'); time.sleep(0.05)\n"
        "os.write(1, b'red\\n'); time.sleep(0.05)\n"
        "encoded = '\\u00e9'.encode()\n"
        "os.write(1, encoded[:1]); time.sleep(0.05)\n"
        "os.write(1, encoded[1:] + b'\\n'); time.sleep(0.05)\n"
    )

    result = await run_tool(
        _python(code), tool="split", timeout_seconds=10, emit=_Lines(), redact=_identity
    )

    assert result.stdout == "red\n\u00e9\n"


# --- Редактирование секретов ------------------------------------------------


@pytest.mark.asyncio
async def test_run_tool_redacts_a_known_secret_value() -> None:
    result = await run_tool(
        _python("import sys; sys.stdout.write('pw=hunter2\\n')"),
        tool="sec",
        timeout_seconds=10,
        emit=_Lines(),
        redact=_identity,
        sensitive_values=lambda: ["hunter2"],
    )

    assert result.stdout == f"pw={REDACTED}\n"


@pytest.mark.asyncio
async def test_run_tool_closes_a_multiline_secret_in_one_chunk() -> None:
    secret = "SECRET\nTOKEN"

    result = await run_tool(
        _python("import sys; sys.stdout.write('before SECRET\\nTOKEN after\\n')"),
        tool="sec",
        timeout_seconds=10,
        emit=_Lines(),
        redact=_identity,
        sensitive_values=lambda: [secret],
    )

    assert secret not in result.stdout
    assert "SECRET" not in result.stdout
    assert "TOKEN" not in result.stdout
    assert result.stdout == f"before {REDACTED} after\n"


@pytest.mark.asyncio
async def test_sensitive_values_close_a_secret_split_across_reads() -> None:
    secret = "SECRET\nTOKEN"
    code = "import os, time\nos.write(1, b'SECRET\\n'); time.sleep(0.1)\nos.write(1, b'TOKEN\\n')\n"

    result = await run_tool(
        _python(code),
        tool="sec",
        timeout_seconds=10,
        emit=_Lines(),
        redact=_identity,
        sensitive_values=lambda: [secret],
    )

    assert result.exit_code == 0
    assert "SECRET" not in result.stdout
    assert "TOKEN" not in result.stdout
    assert REDACTED in result.stdout


@pytest.mark.parametrize("raw_value", ["canary-se\rcret", "canary-se\x1b[31mcret"])
@pytest.mark.asyncio
async def test_sensitive_values_are_normalized_like_output(raw_value: str) -> None:
    """Значение с ``\\r`` или escape обязано совпасть с уже очищенным выводом.

    Вывод проходит снятие ANSI/контролов; без такой же нормализации самого
    значения оно не совпало бы и утекло. Строка-канарейка — фиктивная."""
    code = (
        "import os, sys, time\n"
        "value = sys.argv[1].encode()\n"
        "os.write(1, b'prefix ' + value[:9]); time.sleep(0.1)\n"
        "os.write(1, value[9:] + b' suffix\\n')\n"
    )

    result = await run_tool(
        _python(code, raw_value),
        tool="norm",
        timeout_seconds=10,
        emit=_Lines(),
        redact=_identity,
        sensitive_values=lambda: [raw_value],
    )

    assert result.exit_code == 0
    assert "canary-secret" not in result.stdout
    assert REDACTED in result.stdout
    assert result.stdout == f"prefix {REDACTED} suffix\n"


@pytest.mark.asyncio
async def test_blackbox_redactor_alone_cannot_guarantee_cross_boundary_redaction(
    tmp_path: Path,
) -> None:
    """Граница контракта: ``redact`` — чёрный ящик и видит только куски.

    Секрет ``SECRET\\nTOKEN`` разорван границей чтения; синхронизатор — сам
    редактор: он будит ребёнка после первого куска, так что второй кусок он
    получит отдельно. Без ``sensitive_values`` значение целиком не закрывается.
    Кто редактирует значения, обязан передать ``sensitive_values`` (соседний
    тест это доказывает).
    """
    secret = "SECRET\nTOKEN"
    sentinel = tmp_path / "redactor-seen"
    code = (
        "import os, sys, time\n"
        "os.write(1, b'SECRET\\n')\n"
        "deadline = time.monotonic() + 5\n"
        "while not os.path.exists(sys.argv[1]):\n"
        "    if time.monotonic() > deadline: raise SystemExit(3)\n"
        "    time.sleep(0.01)\n"
        "os.write(1, b'TOKEN\\n')\n"
    )

    def redact(text: str) -> str:
        if "SECRET" in text:
            sentinel.write_text("seen")
        return text.replace(secret, REDACTED)

    result = await run_tool(
        _python(code, str(sentinel)),
        tool="bb",
        timeout_seconds=10,
        emit=_Lines(),
        redact=redact,
    )

    assert result.exit_code == 0
    assert REDACTED not in result.stdout
    assert result.stdout == "SECRET\nTOKEN\n"


@pytest.mark.asyncio
async def test_unboundable_secret_fails_closed() -> None:
    huge = "x" * (MAX_SENSITIVE_VALUE_CHARS + 2)

    result = await run_tool(
        _python("import sys; sys.stdout.write('leak\\n')"),
        tool="gap",
        timeout_seconds=10,
        emit=_Lines(),
        redact=_identity,
        sensitive_values=lambda: [huge],
    )

    assert result.exit_code == 0
    assert result.truncation.redaction_gap is True
    assert result.stdout == ""
    assert result.stderr == ""


# --- Ошибки обратных вызовов ------------------------------------------------


@pytest.mark.asyncio
async def test_sync_emit_failure_drains_and_does_not_claim_success() -> None:
    """Сбой синхронного приёмника не останавливает чтение: ребёнок с большим
    выводом не блокируется на полной трубе, завершается сам, а результат несёт
    ``emit_failed`` вместо иллюзии полного вывода."""
    seen = "секрет-в-исключении"

    def emit(_line: ToolLine) -> None:
        raise RuntimeError(seen)

    result = await run_tool(
        _python("import sys; sys.stdout.write('x' * 200000 + '\\n')"),
        tool="emitfail",
        timeout_seconds=10,
        emit=emit,
        redact=_identity,
    )

    assert result.exit_code == 0
    assert result.timed_out is False
    assert "emit_failed" in result.truncation.capture_errors
    assert result.truncation.stdout_truncated is True
    assert result.stdout
    assert seen not in repr(result)


@pytest.mark.asyncio
async def test_redact_failure_withholds_output_and_reports_it() -> None:
    def redact(_text: str) -> str:
        raise RuntimeError("журнал-редактора-недоступен")

    result = await run_tool(
        _python("import sys; sys.stdout.write('secret-value\\n')"),
        tool="redactfail",
        timeout_seconds=10,
        emit=_Lines(),
        redact=redact,
    )

    assert result.exit_code == 0
    assert "redact_failed" in result.truncation.capture_errors
    assert result.stdout == ""
    assert "secret-value" not in repr(result)


# --- Таймаут, отмена, потомки -----------------------------------------------


_TIMEOUT_CHILD = (
    "import os, subprocess, sys, time\n"
    "grandchild = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)'])\n"
    "open(sys.argv[1], 'w').write(f'{os.getpid()} {grandchild.pid}')\n"
    "sys.stdout.write('started\\n'); sys.stdout.flush()\n"
    "time.sleep(60)\n"
)


@pytest.mark.asyncio
async def test_run_tool_timeout_kills_the_process_group(tmp_path: Path) -> None:
    pidfile = tmp_path / "pids"

    result = await run_tool(
        _python(_TIMEOUT_CHILD, str(pidfile)),
        tool="slow",
        timeout_seconds=2,
        emit=_Lines(),
        redact=_identity,
    )

    assert result.timed_out is True
    assert result.exit_code < 0
    assert "started" in result.stdout
    parent_pid, grandchild_pid = (int(part) for part in pidfile.read_text().split())
    assert await _wait_process_dead(grandchild_pid)
    assert await _wait_group_dead(parent_pid)


@pytest.mark.asyncio
async def test_run_tool_cancellation_kills_the_process_group(tmp_path: Path) -> None:
    pidfile = tmp_path / "pids"
    started = asyncio.Event()

    def emit(line: ToolLine) -> None:
        if line.message == "started":
            started.set()

    task = asyncio.create_task(
        run_tool(
            _python(_TIMEOUT_CHILD, str(pidfile)),
            tool="cancel",
            timeout_seconds=60,
            emit=emit,
            redact=_identity,
        )
    )
    await asyncio.wait_for(started.wait(), timeout=5)
    task.cancel()

    with pytest.raises(asyncio.CancelledError):
        await task

    parent_pid, grandchild_pid = (int(part) for part in pidfile.read_text().split())
    assert await _wait_process_dead(grandchild_pid)
    assert await _wait_group_dead(parent_pid)


@pytest.mark.asyncio
async def test_run_tool_leaves_no_descendant_after_a_clean_exit(tmp_path: Path) -> None:
    """Ребёнок выходит с нулём, но оставляет потомка с собственным DEVNULL:
    группа гасится и на успешном пути, иначе потомок остался бы сиротой."""
    pidfile = tmp_path / "pids"
    code = (
        "import os, subprocess, sys\n"
        "grandchild = subprocess.Popen(\n"
        "    [sys.executable, '-c', 'import time; time.sleep(60)'],\n"
        "    stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,\n"
        ")\n"
        "open(sys.argv[1], 'w').write(f'{os.getpid()} {grandchild.pid}')\n"
        "sys.stdout.write('done\\n')\n"
    )

    result = await run_tool(
        _python(code, str(pidfile)),
        tool="clean",
        timeout_seconds=10,
        emit=_Lines(),
        redact=_identity,
    )

    assert result.exit_code == 0
    assert result.timed_out is False
    assert result.stdout == "done\n"
    parent_pid, grandchild_pid = (int(part) for part in pidfile.read_text().split())
    assert await _wait_process_dead(grandchild_pid)
    assert await _wait_group_dead(parent_pid)


@pytest.mark.asyncio
async def test_double_cancellation_leaves_no_pending_tasks(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Повторная отмена во время уборки не оставляет висящих потоковых задач."""
    pidfile = tmp_path / "pids"
    started = asyncio.Event()
    cleanup_started = asyncio.Event()
    terminate = tools._terminate

    async def observed_terminate(process: asyncio.subprocess.Process) -> None:
        cleanup_started.set()
        await terminate(process)

    monkeypatch.setattr(tools, "_terminate", observed_terminate)

    def emit(line: ToolLine) -> None:
        if line.message == "started":
            started.set()

    code = (
        "import os, signal, subprocess, sys, time\n"
        "signal.signal(signal.SIGTERM, signal.SIG_IGN)\n"
        "grandchild = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)'])\n"
        "open(sys.argv[1], 'w').write(f'{os.getpid()} {grandchild.pid}')\n"
        "sys.stdout.write('started\\n'); sys.stdout.flush()\n"
        "time.sleep(60)\n"
    )

    task = asyncio.create_task(
        run_tool(
            _python(code, str(pidfile)),
            tool="double",
            timeout_seconds=60,
            emit=emit,
            redact=_identity,
        )
    )
    await asyncio.wait_for(started.wait(), timeout=5)
    task.cancel()
    await asyncio.wait_for(cleanup_started.wait(), timeout=5)
    task.cancel()

    with pytest.raises(ToolCancelledError) as canceled:
        await task

    assert canceled.value.result.stdout == "started\n"
    assert canceled.value.result.timed_out is False
    assert canceled.value.result.truncation.capture_errors == ("drain_timeout",)
    assert canceled.value.result.artifacts == ()
    parent_pid, grandchild_pid = (int(part) for part in pidfile.read_text().split())
    assert await _wait_process_dead(grandchild_pid)
    assert await _wait_group_dead(parent_pid)
    assert await _wait_no_pending_tasks()


# --- Параллельные вызовы ----------------------------------------------------


@pytest.mark.asyncio
async def test_concurrent_tool_calls_do_not_cross_metadata() -> None:
    lines_a, lines_b = _Lines(), _Lines()
    code_a = (
        "import sys\nfor _ in range(20): sys.stdout.write('alpha\\n')\nsys.stderr.write('aerr\\n')"
    )
    code_b = (
        "import sys\nfor _ in range(20): sys.stdout.write('beta\\n')\nsys.stderr.write('berr\\n')"
    )

    result_a, result_b = await asyncio.gather(
        run_tool(_python(code_a), tool="A", timeout_seconds=10, emit=lines_a, redact=_identity),
        run_tool(_python(code_b), tool="B", timeout_seconds=10, emit=lines_b, redact=_identity),
    )

    assert {line.tool for line in lines_a.items} == {"A"}
    assert {line.tool for line in lines_b.items} == {"B"}
    assert {line.message for line in lines_a.items if line.stream == "stdout"} == {"alpha"}
    assert {line.message for line in lines_b.items if line.stream == "stdout"} == {"beta"}
    assert "beta" not in result_a.stdout
    assert "alpha" not in result_b.stdout


# --- Запуск не удался -------------------------------------------------------


@pytest.mark.asyncio
async def test_run_tool_reports_a_launch_failure_without_echoing_argv() -> None:
    missing = "/no/such/urm121-tool-binary"

    emit = _Lines()
    with pytest.raises(ToolLaunchError) as error:
        await run_tool([missing], tool="missing", timeout_seconds=1, emit=emit, redact=_identity)

    assert missing not in str(error.value)


# --- Безопасность диагностики -----------------------------------------------


def test_repr_never_exposes_capture_text() -> None:
    line = ToolLine(tool="t", stream="stdout", message="secret-value")
    result = ToolResult(exit_code=0, timed_out=False, stdout="secret-value", stderr="secret-value")

    assert "secret-value" not in repr(line)
    assert "secret-value" not in repr(result)


# --- Контекст действия ------------------------------------------------------


@pytest.mark.asyncio
async def test_action_context_refuses_to_run_without_writer_and_redactor() -> None:
    ctx = ActionContext(secret_resolver=_no_secret)

    with pytest.raises(ToolNotConfiguredError):
        await ctx.run_tool(["true"], tool="t", timeout_seconds=1)


@pytest.mark.asyncio
async def test_action_context_delegates_to_the_shared_helper() -> None:
    lines = _Lines()
    ctx = ActionContext(
        secret_resolver=_resolver,
        tool_log_writer=lines,
        tool_redactor=_identity,
        tool_result_sink=_Sink(),
    )

    result = await ctx.run_tool(
        _python("import sys; sys.stdout.write('ok\\n')"), tool="ctx", timeout_seconds=10
    )

    assert result.stdout == "ok\n"
    assert [line.tool for line in lines.items] == ["ctx", "ctx"]
    assert [line.stream for line in lines.items] == ["stdout", "log"]
    assert "код выхода 0" in lines.items[-1].message


@pytest.mark.asyncio
async def test_action_context_records_a_visible_capture_limit_marker() -> None:
    lines = _Lines()
    ctx = ActionContext(
        secret_resolver=_resolver,
        tool_log_writer=lines,
        tool_redactor=_identity,
        tool_result_sink=_Sink(),
    )
    result = await ctx.run_tool(
        _python(f"import sys; sys.stdout.write('x' * {CAPTURE_LIMIT_BYTES * 2})"),
        tool="ctx",
        timeout_seconds=10,
    )
    assert result.truncation.stdout_truncated
    assert lines.items[-1].stream == "log"
    assert lines.items[-1].level == "warning"
    assert "не полностью" in lines.items[-1].message


@pytest.mark.asyncio
async def test_action_context_passes_sensitive_values() -> None:
    ctx = ActionContext(
        secret_resolver=_resolver,
        tool_log_writer=_Lines(),
        tool_redactor=_identity,
        tool_sensitive_values=lambda: ["hunter2"],
        tool_result_sink=_Sink(),
    )

    result = await ctx.run_tool(
        _python("import sys; sys.stdout.write('pw=hunter2\\n')"), tool="ctx", timeout_seconds=10
    )

    assert result.stdout == f"pw={REDACTED}\n"


def test_action_context_new_fields_default_to_none() -> None:
    ctx = ActionContext(secret_resolver=_resolver)

    assert ctx.tool_log_writer is None
    assert ctx.tool_redactor is None
    assert ctx.tool_sensitive_values is None
    assert ctx.tool_result_sink is None

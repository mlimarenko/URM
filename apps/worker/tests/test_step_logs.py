"""Захват, редактирование и доставка лога шага (URM-121).

Проверяются границы контракта: записи ``INFO`` и выше со всего процесса
(включая логгер плагина) становятся строками с монотонным ``seq``; сверх 200
строк записи отбрасываются, сообщение обрезается до 2048; подставленное
значение секрета заменяется тем же плейсхолдером, что и выходы, и не доезжает
до тела запроса; пачка строк уходит по 25, сбой пачки повторяется ограниченно
и не роняет шаг.
"""

from __future__ import annotations

import asyncio
import json
import logging
import sys
from collections.abc import Iterator, Sequence
from dataclasses import replace
from datetime import UTC, datetime
from typing import cast

import pytest
from execution_fixtures import command_pin, pin_for_spec
from pydantic import BaseModel, SecretStr
from temporalio.common import RetryPolicy
from temporalio.testing import ActivityEnvironment

from urm_worker import template_activities
from urm_worker.config import WorkerConfig
from urm_worker.plugins import ActionContext, ActionSpec, Secret, SecretRef, SecretResolver
from urm_worker.run_contract import StepLogBatch, StepLogLine
from urm_worker.step_logs import (
    DELIVERY_ATTEMPTS,
    MAX_LINES,
    MAX_MESSAGE_LEN,
    REDACTED,
    StepLogCollector,
    capture_step_logs,
    deliver_step_logs,
)
from urm_worker.template_contract import (
    ExecuteActionInput,
    ExecuteActionResult,
    JournalStepOpen,
    JournalStepOpened,
    step_idempotency_token,
)

_PLUGIN_LOGGER = "urm_worker.test.plugin"
_WORKER_LOGGER = "urm_worker.test.worker"
_ATTEMPT = 2


async def _accept_close(*_args: object, **_kwargs: object) -> None:
    """Приёмник закрытия попытки для тестов, которым важен только открытый шаг."""
    return None


@pytest.fixture(autouse=True)
def restore_logger_levels() -> Iterator[None]:
    # Capture tests enable child loggers; they must not suppress DEBUG in later
    # credential-leak tests that configure only the root logger via caplog.
    names = (
        _PLUGIN_LOGGER,
        _WORKER_LOGGER,
        "httpx",
        "httpcore",
        "urm_worker.internal_api",
        "urm_worker.step_logs",
    )
    levels = {name: logging.getLogger(name).level for name in names}
    yield
    for name, level in levels.items():
        logging.getLogger(name).setLevel(level)


def _enable(*names: str) -> None:
    """Разрешить ``INFO`` у названных логгеров: корень pytest стоит на ``WARNING``."""
    for name in names:
        logging.getLogger(name).setLevel(logging.INFO)


def _lines(count: int) -> list[StepLogLine]:
    return [
        StepLogLine(
            seq=index + 1,
            at=datetime(2026, 1, 1, tzinfo=UTC),
            level="info",
            message=f"line {index}",
        )
        for index in range(count)
    ]


@pytest.mark.parametrize("message", ["replacement text", ""])
def test_log_suppression_validator_is_called_by_pydantic(message: str) -> None:
    invalid = _lines(1)[0].model_dump()
    invalid.update(message=message, suppress_sensitive=True)
    with pytest.raises(ValueError, match="suppressed log message"):
        StepLogLine.model_validate(invalid)
    invalid["message"] = REDACTED
    accepted = StepLogLine.model_validate(invalid)
    assert accepted.message == REDACTED
    assert accepted.suppress_sensitive


@pytest.mark.asyncio
@pytest.mark.parametrize("truncated", [False, True])
async def test_every_physical_log_post_rechecks_a_secret_resolved_during_failure(
    truncated: bool,
) -> None:
    submitted: list[list[StepLogLine]] = []
    canary = "fixture-late-log-value" * (4 if truncated else 1)

    async def post(lines: Sequence[StepLogLine]) -> None:
        submitted.append([line.model_copy(deep=True) for line in lines])
        if len(submitted) == 1:
            collector.observe_secret(canary)
            raise ConnectionError("response unavailable")

    collector = StepLogCollector(post=post, max_message_len=64)
    collector.append(message=f"value={canary}", stream="stdout", tool="fixture")
    await collector.aclose()
    assert [len(batch) for batch in submitted] == [1, 1]
    assert submitted[-1][0].message == REDACTED
    assert submitted[-1][0].model_dump()["suppress_sensitive"]
    assert not collector.delivery_incomplete


@pytest.mark.asyncio
async def test_queued_truncated_log_is_suppressed_when_secret_knowledge_changes() -> None:
    submitted: list[StepLogLine] = []

    async def post(lines: Sequence[StepLogLine]) -> None:
        submitted.extend(line.model_copy(deep=True) for line in lines)

    collector = StepLogCollector(post=post, max_message_len=64)
    canary = "fixture-late-log-value" * 4
    collector.append(message=canary)
    collector.observe_secret(canary)
    await collector.aclose()
    assert submitted[0].message == REDACTED
    assert submitted[0].suppress_sensitive


@pytest.mark.asyncio
async def test_lost_log_responses_then_late_secret_suppress_prefix_and_deliver_tail() -> None:
    failed = asyncio.Event()
    stored: dict[int, StepLogLine] = {}
    calls = 0

    async def post(lines: Sequence[StepLogLine]) -> None:
        nonlocal calls
        calls += 1
        for line in lines:
            previous = stored.get(line.seq)
            if previous is not None:
                metadata = previous.model_dump(exclude={"message", "suppress_sensitive"})
                assert metadata == line.model_dump(exclude={"message", "suppress_sensitive"})
                if previous.message != line.message and not line.model_dump().get(
                    "suppress_sensitive"
                ):
                    raise RuntimeError("immutable log ordinal conflict")
            stored[line.seq] = line.model_copy(deep=True)
        if calls <= DELIVERY_ATTEMPTS:
            if calls == DELIVERY_ATTEMPTS:
                failed.set()
            raise ConnectionError("committed response lost")

    collector = StepLogCollector(post=post, batch_size=1, provider="fixture.provider")
    collector.append(message="fixture-late-log-value", stream="stderr", tool="fixture.tool")
    await asyncio.wait_for(failed.wait(), timeout=5)
    collector.observe_secret("fixture-late-log-value")
    collector.append(message="tail")
    await collector.aclose()
    assert set(stored) == {1, 2}
    assert stored[1].message == REDACTED
    assert stored[1].model_dump()["suppress_sensitive"]
    assert stored[2].message == "tail"
    assert not collector.delivery_incomplete


@pytest.mark.asyncio
async def test_acknowledged_log_history_is_not_retroactively_resubmitted() -> None:
    accepted = asyncio.Event()
    submitted: list[list[StepLogLine]] = []

    async def post(lines: Sequence[StepLogLine]) -> None:
        submitted.append([line.model_copy(deep=True) for line in lines])
        accepted.set()

    collector = StepLogCollector(post=post, batch_size=1)
    collector.append(message="fixture-late-log-value")
    await asyncio.wait_for(accepted.wait(), timeout=5)
    collector.observe_secret("fixture-late-log-value")
    collector.append(message="tail")
    await collector.aclose()
    assert [line.seq for batch in submitted for line in batch] == [1, 2]
    assert submitted[0][0].message == "fixture-late-log-value"
    assert submitted[-1][0].message == "tail"


# ---------------------------------------------------------------------------
# Захват
# ---------------------------------------------------------------------------


def test_plugin_and_worker_records_are_captured_in_order() -> None:
    _enable(_PLUGIN_LOGGER, _WORKER_LOGGER)
    collector = StepLogCollector()

    with capture_step_logs(collector):
        logging.getLogger(_PLUGIN_LOGGER).info("plugin line %d", 1)
        logging.getLogger(_WORKER_LOGGER).warning("worker warning")
        logging.getLogger(_WORKER_LOGGER).error("worker error")
        logging.getLogger(_WORKER_LOGGER).debug("below info")

    lines = collector.lines()

    assert [line.seq for line in lines] == [1, 2, 3]
    assert [line.level for line in lines] == ["info", "warning", "error"]
    assert lines[0].message == "plugin line 1"
    assert lines[1].message == "worker warning"
    assert all(line.at.tzinfo is not None for line in lines)


def test_tool_streams_share_a_cursor_without_losing_their_sources() -> None:
    collector = StepLogCollector(provider="fixture.provider")
    collector.observe_secret("stream-canary")
    collector.append(message="started")
    collector.append(message="out stream-canary", stream="stdout", tool="fixture.tool")
    collector.append(message="err", stream="stderr", tool="fixture.tool")
    lines = collector.lines()
    assert [line.seq for line in lines] == [1, 2, 3]
    assert [line.stream for line in lines] == ["log", "stdout", "stderr"]
    assert [line.tool for line in lines] == [None, "fixture.tool", "fixture.tool"]
    assert all(line.provider == "fixture.provider" for line in lines)
    assert lines[1].message == f"out {REDACTED}"


def test_stream_overflow_is_a_journal_marker_not_forged_child_output() -> None:
    cap = 2
    collector = StepLogCollector(max_lines=cap)
    for _ in range(cap + 1):
        collector.append(message="output", stream="stdout", tool="fixture.tool")
    lines = collector.lines()
    assert len(lines) == cap
    assert lines[-1].stream == "log"
    assert lines[-1].tool is None
    assert lines[-1].level == "warning"
    assert "Вывод обрезан" in lines[-1].message


def test_delivery_and_http_records_are_not_collected() -> None:
    """Доставка лога и её HTTP-клиент не попадают в собственный лог шага:
    иначе каждая пачка добавляла бы строку о себе и подкармливала себя."""
    _enable("httpx", "httpcore", "urm_worker.internal_api", "urm_worker.step_logs", _WORKER_LOGGER)
    collector = StepLogCollector()

    with capture_step_logs(collector):
        logging.getLogger("httpx").info("HTTP Request: POST http://api/... 200 OK")
        logging.getLogger("httpcore").info("connection pool")
        logging.getLogger("urm_worker.internal_api").warning("batch retry")
        logging.getLogger("urm_worker.step_logs").warning("delivery failed")
        logging.getLogger(_WORKER_LOGGER).info("worker line")

    assert [line.message for line in collector.lines()] == ["worker line"]


def test_records_outside_the_capture_are_not_collected() -> None:
    _enable(_WORKER_LOGGER)
    collector = StepLogCollector()
    logging.getLogger(_WORKER_LOGGER).info("before")

    with capture_step_logs(collector):
        logging.getLogger(_WORKER_LOGGER).info("inside")

    logging.getLogger(_WORKER_LOGGER).info("after")

    assert [line.message for line in collector.lines()] == ["inside"]


# ---------------------------------------------------------------------------
# Границы
# ---------------------------------------------------------------------------


def test_more_than_the_ceiling_keeps_the_first_lines() -> None:
    _enable(_WORKER_LOGGER)
    collector = StepLogCollector()

    with capture_step_logs(collector):
        for index in range(MAX_LINES + 25):
            logging.getLogger(_WORKER_LOGGER).info("line %d", index)

    lines = collector.lines()

    assert len(lines) == MAX_LINES
    assert lines[0].message == "line 0"
    assert "Вывод обрезан" in lines[-1].message
    assert lines[-1].level == "warning"
    assert lines[-1].seq == MAX_LINES


def test_a_long_message_is_truncated_to_the_ceiling() -> None:
    _enable(_WORKER_LOGGER)
    collector = StepLogCollector()

    with capture_step_logs(collector):
        logging.getLogger(_WORKER_LOGGER).info("%s", "x" * 5000)

    lines = collector.lines()

    assert len(lines[0].message) == MAX_MESSAGE_LEN
    assert lines[0].message.endswith("[обрезано]")


# ---------------------------------------------------------------------------
# Редактирование секретов
# ---------------------------------------------------------------------------


def test_a_resolved_secret_is_replaced_by_the_placeholder() -> None:
    _enable(_WORKER_LOGGER)
    secret_value = "canary-not-a-real-secret"
    collector = StepLogCollector()

    with capture_step_logs(collector):
        collector.observe_secret(secret_value)
        logging.getLogger(_WORKER_LOGGER).info("bind with %s now", secret_value)

    line = collector.lines()[0]

    assert line.message == f"bind with {REDACTED} now"
    assert secret_value not in line.message


# ---------------------------------------------------------------------------
# Доставка
# ---------------------------------------------------------------------------


@pytest.mark.asyncio
async def test_one_line_is_delivered_while_the_action_is_still_running() -> None:
    delivered = asyncio.Event()
    messages: list[str] = []

    async def post(batch: Sequence[StepLogLine]) -> None:
        messages.extend(line.message for line in batch)
        delivered.set()

    _enable(_WORKER_LOGGER)
    collector = StepLogCollector(post=post)
    try:
        with capture_step_logs(collector):
            logging.getLogger(_WORKER_LOGGER).info("still running")
            await asyncio.wait_for(delivered.wait(), timeout=2)
            assert messages == ["still running"]
    finally:
        await collector.aclose()


@pytest.mark.asyncio
async def test_sixty_lines_are_split_into_batches_of_twenty_five() -> None:
    batches: list[list[int]] = []

    async def post(batch: Sequence[StepLogLine]) -> None:
        batches.append([line.seq for line in batch])

    await deliver_step_logs(_lines(60), post)

    assert [len(batch) for batch in batches] == [25, 25, 10]
    assert batches[-1] == list(range(51, 61))


@pytest.mark.asyncio
async def test_failed_streaming_batch_is_retained_for_final_retry() -> None:
    failures = 3
    delivered: list[int] = []
    tried = asyncio.Event()

    async def post(batch: Sequence[StepLogLine]) -> None:
        nonlocal failures
        if failures:
            failures -= 1
            tried.set()
            raise RuntimeError("offline")
        delivered.extend(line.seq for line in batch)

    _enable(_WORKER_LOGGER)
    collector = StepLogCollector(post=post, batch_size=1)
    with capture_step_logs(collector):
        logging.getLogger(_WORKER_LOGGER).info("first")
        await asyncio.wait_for(tried.wait(), timeout=2)
    await collector.aclose()
    assert delivered == [1]
    assert not collector.delivery_incomplete


@pytest.mark.asyncio
async def test_activity_reports_cumulative_attempt_before_invocation(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    opened: list[JournalStepOpen] = []
    offset = 3
    allowance = 3

    async def open_step(
        _run: str, payload: JournalStepOpen, **_kwargs: object
    ) -> JournalStepOpened:
        opened.append(payload)
        return JournalStepOpened(
            step_id="step-uuid",
            attempt_id="attempt-uuid",
            next_seq=1,
            next_invocation=1,
            artifact_bytes=0,
        )

    async def invoke(_request: ExecuteActionInput, **kwargs: object) -> ExecuteActionResult:
        assert opened[0].attempt == offset + 1
        assert opened[0].max_attempts == offset + allowance
        assert opened[0].node_id == "node"
        return ExecuteActionResult(detail="ok", outputs={}, attempt=cast("int", kwargs["attempt"]))

    monkeypatch.setattr(template_activities, "open_journal_step", open_step)
    monkeypatch.setattr(template_activities, "close_journal_attempt", _accept_close)
    monkeypatch.setattr(template_activities, "run_action", invoke)
    env = ActivityEnvironment()
    env.info = replace(
        env.info,
        workflow_run_id="run",
        attempt=1,
        retry_policy=RetryPolicy(maximum_attempts=allowance),
    )
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "token")
    activities = template_activities.TemplateActivities(WorkerConfig(health_listen="127.0.0.1:0"))
    await env.run(
        activities.execute_action,
        ExecuteActionInput(
            occurrence=1,
            node_id="node",
            action="tests.action",
            pin=command_pin("tests.action"),
            inputs={},
            attempt_offset=offset,
            max_attempts=offset + allowance,
        ),
    )


@pytest.mark.asyncio
async def test_recovered_batch_precedes_later_batches() -> None:
    seen: list[list[int]] = []
    failed_once = False

    async def post(batch: Sequence[StepLogLine]) -> None:
        nonlocal failed_once
        seen.append([line.seq for line in batch])
        if batch[0].seq == 1 and not failed_once:
            failed_once = True
            message = "transient"
            raise RuntimeError(message)

    await deliver_step_logs(_lines(60), post)

    assert seen[0] == list(range(1, 26))
    assert seen[1] == list(range(1, 26))
    assert seen[-1] == list(range(51, 61))


@pytest.mark.asyncio
async def test_failed_prefix_never_hides_recovered_lines_from_a_forward_cursor() -> None:
    failures = 3
    stored: dict[int, StepLogLine] = {}
    visible: list[int] = []
    cursor = 0

    async def post(batch: Sequence[StepLogLine]) -> None:
        nonlocal failures, cursor
        if batch[0].seq == 1 and failures:
            failures -= 1
            raise RuntimeError("offline")
        stored.update((line.seq, line) for line in batch)
        page = sorted(seq for seq in stored if seq > cursor)
        visible.extend(page)
        if page:
            cursor = page[-1]

    lines = _lines(4)
    assert await deliver_step_logs(lines, post, batch_size=2) == 0
    assert not stored  # no later seq may overtake the failed prefix
    assert await deliver_step_logs(lines, post, batch_size=2) == len(lines)
    assert visible == [1, 2, 3, 4]


@pytest.mark.asyncio
async def test_delivery_never_raises_when_every_batch_fails() -> None:
    calls = 0

    async def post(_batch: Sequence[StepLogLine]) -> None:
        nonlocal calls
        calls += 1
        message = "endpoint is down"
        raise RuntimeError(message)

    await deliver_step_logs(_lines(60), post)

    assert calls == DELIVERY_ATTEMPTS  # later seqs must not overtake the failed prefix


# ---------------------------------------------------------------------------
# Действие собирает и отправляет лог
# ---------------------------------------------------------------------------


class _PlainOutput(BaseModel):
    ok: bool = True


class _PlainInput(BaseModel):
    pass


@pytest.mark.asyncio
async def test_context_resolved_source_credential_is_redacted(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    secret_value = "source-credential-canary"
    captured: list[StepLogLine] = []

    async def handler(ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
        credential = await ctx.secret(SecretRef("corp-directory-bind"))
        _enable(_PLUGIN_LOGGER)
        logging.getLogger(_PLUGIN_LOGGER).info("bind %s", credential.get_secret_value())
        return _PlainOutput()

    async def capture(_step_id: str, batch: StepLogBatch, **_kwargs: object) -> None:
        captured.extend(batch.lines)

    spec = ActionSpec(name="tests.bind", inputs=_PlainInput, outputs=_PlainOutput, handler=handler)
    monkeypatch.setattr(template_activities, "find_action", lambda _name, **_kwargs: spec)
    monkeypatch.setattr(
        template_activities, "secret_resolver", lambda **_kwargs: _secret_resolver(secret_value)
    )
    monkeypatch.setattr(template_activities, "report_step_logs", capture)
    await template_activities.run_action(
        ExecuteActionInput(
            occurrence=1,
            node_id="bind",
            action=spec.name,
            inputs={},
            pin=pin_for_spec(spec),
            max_attempts=1,
        ),
        api_url="http://api.invalid",
        token=step_idempotency_token(temporal_run_id="run", node_id="fixture", phase="execution"),
        internal_token="token",
        temporal_run_id="run",
        step_id="step-uuid",
    )
    assert [line.message for line in captured] == [f"bind {REDACTED}"]


@pytest.mark.asyncio
async def test_action_tool_output_reaches_the_existing_journal_with_sources_and_redaction(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    secret_value = "tool-output-canary"
    captured: list[StepLogLine] = []

    async def handler(ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
        credential = await ctx.secret(SecretRef("fixture-secret"))
        result = await ctx.run_tool(
            [
                sys.executable,
                "-c",
                "import os,sys; print(os.environ['FIXTURE']); print('warning', file=sys.stderr)",
            ],
            tool="fixture.command",
            timeout_seconds=5,
            env={"FIXTURE": credential.get_secret_value()},
        )
        assert result.exit_code == 0
        assert not result.timed_out
        assert secret_value not in result.stdout
        return _PlainOutput()

    async def capture(_step_id: str, batch: StepLogBatch, **_kwargs: object) -> None:
        captured.extend(batch.lines)

    spec = ActionSpec(
        name="tests.tool",
        inputs=_PlainInput,
        outputs=_PlainOutput,
        handler=handler,
        provider="fixture.provider",
    )
    monkeypatch.setattr(template_activities, "find_action", lambda _name, **_kwargs: spec)
    monkeypatch.setattr(
        template_activities, "secret_resolver", lambda **_kwargs: _secret_resolver(secret_value)
    )
    monkeypatch.setattr(template_activities, "report_step_logs", capture)
    await template_activities.run_action(
        ExecuteActionInput(
            occurrence=1,
            node_id="tool",
            action=spec.name,
            inputs={},
            pin=pin_for_spec(spec),
            max_attempts=1,
        ),
        api_url="http://api.invalid",
        token=step_idempotency_token(temporal_run_id="run", node_id="fixture", phase="execution"),
        internal_token="token",
        temporal_run_id="run",
        step_id="step-uuid",
    )
    output = {line.stream: line.message for line in captured}
    assert output["stdout"] == REDACTED
    assert output["stderr"] == "warning"
    assert all(line.tool == "fixture.command" for line in captured)
    assert all(line.provider == "fixture.provider" for line in captured)
    assert [line.seq for line in captured] == list(range(1, len(captured) + 1))


class _LoginInput(BaseModel):
    login: str
    password: SecretStr


async def _login_handler(_ctx: ActionContext, parsed: BaseModel) -> BaseModel:
    _enable(_PLUGIN_LOGGER)
    password = cast("_LoginInput", parsed).password.get_secret_value()
    logging.getLogger(_PLUGIN_LOGGER).info("resolved %s", password)
    return _PlainOutput()


def _secret_resolver(value: str) -> SecretResolver:
    async def resolve(_ref: object) -> Secret:
        return Secret(value)

    return resolve


def _patch_action(monkeypatch: pytest.MonkeyPatch, *, value: str) -> ActionSpec:
    spec = ActionSpec(
        name="tests.login", inputs=_LoginInput, outputs=_PlainOutput, handler=_login_handler
    )
    monkeypatch.setattr(template_activities, "find_action", lambda _name, **_kwargs: spec)
    monkeypatch.setattr(
        template_activities, "secret_resolver", lambda **_kwargs: _secret_resolver(value)
    )
    return spec


def _login_request(spec: ActionSpec) -> ExecuteActionInput:
    return ExecuteActionInput(
        occurrence=1,
        node_id="login",
        max_attempts=1,
        action="tests.login",
        pin=pin_for_spec(spec),
        inputs={"login": "jdoe", "password": "secret://db-password"},
    )


@pytest.mark.asyncio
async def test_a_resolved_secret_never_appears_in_the_log_request_payload(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    secret_value = "canary-not-a-real-secret"
    spec = _patch_action(monkeypatch, value=secret_value)
    captured: list[StepLogBatch] = []

    async def capture(_step_id: str, batch: StepLogBatch, **_kwargs: object) -> None:
        captured.append(batch)

    monkeypatch.setattr(template_activities, "report_step_logs", capture)

    result = await template_activities.run_action(
        _login_request(spec),
        api_url="http://api.invalid",
        token=step_idempotency_token(temporal_run_id="run", node_id="fixture", phase="execution"),
        internal_token="token",
        attempt=_ATTEMPT,
        temporal_run_id="run-1",
        step_id="step-uuid",
    )

    assert captured, "the log batch should have been delivered"
    assert captured[0].attempt == _ATTEMPT
    payload = json.dumps(
        [{"lines": [line.model_dump(mode="json") for line in batch.lines]} for batch in captured]
    )
    assert result.attempt == _ATTEMPT
    assert secret_value not in payload
    assert REDACTED in payload


@pytest.mark.asyncio
async def test_the_action_succeeds_when_log_delivery_always_fails(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    spec = _patch_action(monkeypatch, value="canary-not-a-real-secret")

    async def failing(*_args: object, **_kwargs: object) -> None:
        message = "log endpoint is down"
        raise RuntimeError(message)

    monkeypatch.setattr(template_activities, "report_step_logs", failing)

    result = await template_activities.run_action(
        _login_request(spec),
        api_url="http://api.invalid",
        token=step_idempotency_token(temporal_run_id="run", node_id="fixture", phase="execution"),
        internal_token="token",
        temporal_run_id="run-1",
        step_id="step-uuid",
    )

    assert result.outputs == {"ok": True}
    assert result.detail.startswith("tests.login")
    assert "журнал шага доставлен не полностью" in result.detail

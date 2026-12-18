"""Журнал activity действия: отказ до handler, честное закрытие, разрывы.

Проверяются границы, которые владеет worker: отсутствие ``node_id`` отсекается
до открытия шага и до обработчика; падение обработчика закрывает попытку
``failed`` до re-raise; сбой доставки закрытия не повторяет уже успешный
внешний side effect; входы закрытия замаскированы.
"""

from __future__ import annotations

import asyncio
import sys
from dataclasses import replace
from datetime import timedelta
from pathlib import Path

import pytest
from execution_fixtures import command_pin
from pydantic import BaseModel, Field, ValidationError
from temporalio.exceptions import ApplicationError
from temporalio.testing import ActivityEnvironment

from urm_worker import template_activities
from urm_worker.config import WorkerConfig
from urm_worker.internal_api import JournalCloseError, StepSecretWrite
from urm_worker.plugins import ActionContext, ActionSpec, ToolArtifact
from urm_worker.run_contract import (
    MAX_ATTEMPT_ARTIFACT_BYTES,
    CapturedToolArtifact,
    ToolResultBatch,
    UnavailableToolArtifact,
)
from urm_worker.template_activities import TemplateActivities
from urm_worker.template_contract import (
    ActionExecutable,
    ActionPin,
    ExecuteActionInput,
    ExecuteActionResult,
    JournalStepOpen,
    JournalStepOpened,
)


class ArtifactProof(BaseModel):
    n: int


class PayloadProof(BaseModel):
    opaque: str = Field(json_schema_extra={"writeOnly": True})


@pytest.mark.asyncio
@pytest.mark.parametrize("compensate", [False, True])
@pytest.mark.parametrize("attempt", [1, 3])
async def test_secret_output_is_owned_by_the_opened_phase_step_and_temporal_attempt(
    monkeypatch: pytest.MonkeyPatch,
    compensate: bool,
    attempt: int,
) -> None:
    phase = "compensation" if compensate else "execution"
    calls: list[tuple[str, int, str]] = []
    closed: list[object] = []

    async def open_step(
        _run: str, request: JournalStepOpen, **_kwargs: object
    ) -> JournalStepOpened:
        assert request.phase == phase
        assert request.attempt == attempt
        return JournalStepOpened(
            step_id=f"durable-{phase}",
            attempt_id="durable-attempt",
            next_seq=1,
            next_invocation=1,
            artifact_bytes=0,
        )

    async def store(step_id: str, write: StepSecretWrite, **_kwargs: object) -> None:
        calls.append((step_id, write.attempt, write.name))

    async def close(_step: str, ordinal: int, payload: object, **_kwargs: object) -> None:
        assert ordinal == attempt
        closed.append(payload)

    async def ignore(*_args: object, **_kwargs: object) -> None:
        return None

    async def handler(_ctx: ActionContext, _inputs: BaseModel) -> BaseModel:
        return PayloadProof(opaque="synthetic-output")

    spec = ActionSpec(
        name="fixture.payload", inputs=ArtifactProof, outputs=PayloadProof, handler=handler
    )
    identity = ActionExecutable(
        name=spec.name,
        package="fixture",
        content_digest="sha256:" + "1" * 64,
        inputs_schema=ArtifactProof.model_json_schema(),
        outputs_schema=PayloadProof.model_json_schema(),
        form_check=False,
    )
    monkeypatch.setattr(template_activities, "open_journal_step", open_step)
    monkeypatch.setattr(template_activities, "store_step_secret", store)
    monkeypatch.setattr(template_activities, "close_journal_attempt", close)
    monkeypatch.setattr(template_activities, "report_step_tools", ignore)
    monkeypatch.setattr(template_activities, "report_step_logs", ignore)

    async def _fake_pinned_action(_request: ExecuteActionInput) -> ActionSpec:
        return spec

    async def _fake_pinned_undo(_expected: ActionExecutable) -> ActionSpec:
        return spec

    monkeypatch.setattr(template_activities, "_pinned_action_async", _fake_pinned_action)
    monkeypatch.setattr(template_activities, "_pinned_undo_async", _fake_pinned_undo)
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "token")
    request = ExecuteActionInput(
        occurrence=1,
        node_id="payload-node",
        action=spec.name,
        max_attempts=3,
        inputs={"n": 1},
        pin=ActionPin(**identity.model_dump(), undo=identity),
    )
    env = _env()
    env.info = replace(env.info, attempt=attempt)
    activity = _activities().compensate_action if compensate else _activities().execute_action
    result = await env.run(activity, request)
    assert len(calls) == 1
    step_id, ordinal, name = calls[0]
    assert (step_id, ordinal) == (f"durable-{phase}", attempt)
    assert result.outputs == {"opaque": f"secret://{name}"}
    assert len(closed) == 1


@pytest.mark.asyncio
@pytest.mark.parametrize("compensate", [False, True])
@pytest.mark.parametrize("remaining_bytes", [0, 3])
async def test_action_and_compensation_constructors_resume_the_durable_artifact_budget(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    compensate: bool,
    remaining_bytes: int,
) -> None:
    batches: list[ToolResultBatch] = []
    phase = "compensation" if compensate else "execution"
    report = tmp_path / "report.bin"
    report.write_bytes(b"abc")

    async def open_step(
        _run: str, request: JournalStepOpen, **_kwargs: object
    ) -> JournalStepOpened:
        assert request.phase == phase
        return JournalStepOpened(
            step_id="durable-step",
            attempt_id="durable-attempt",
            next_seq=1,
            next_invocation=4,
            artifact_bytes=MAX_ATTEMPT_ARTIFACT_BYTES - remaining_bytes,
        )

    async def close(*_args: object, **_kwargs: object) -> None:
        return None

    async def post(step: str, batch: ToolResultBatch, **_kwargs: object) -> None:
        assert step == "durable-step"
        batches.append(batch)

    async def handler(ctx: ActionContext, inputs: BaseModel) -> BaseModel:
        proof = ArtifactProof.model_validate(inputs)
        for _ in range(proof.n):
            await ctx.run_tool(
                [sys.executable, "-c", "pass"],
                tool="fixture.budget",
                timeout_seconds=5,
                artifacts=[ToolArtifact(name="report", path=report)],
            )
        return proof

    spec = ActionSpec(
        name="fixture.budget", inputs=ArtifactProof, outputs=ArtifactProof, handler=handler
    )
    identity = ActionExecutable(
        name=spec.name,
        package="fixture",
        content_digest="sha256:" + "1" * 64,
        inputs_schema=ArtifactProof.model_json_schema(),
        outputs_schema=ArtifactProof.model_json_schema(),
        form_check=False,
    )
    monkeypatch.setattr(template_activities, "open_journal_step", open_step)
    monkeypatch.setattr(template_activities, "close_journal_attempt", close)
    monkeypatch.setattr(template_activities, "report_step_tools", post)
    monkeypatch.setattr(template_activities, "report_step_logs", close)

    async def _fake_pinned_action(_request: ExecuteActionInput) -> ActionSpec:
        return spec

    async def _fake_pinned_undo(_expected: ActionExecutable) -> ActionSpec:
        return spec

    monkeypatch.setattr(template_activities, "_pinned_action_async", _fake_pinned_action)
    monkeypatch.setattr(template_activities, "_pinned_undo_async", _fake_pinned_undo)
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "token")
    request = ExecuteActionInput(
        occurrence=1,
        node_id="fixture-budget-node",
        action=spec.name,
        max_attempts=1,
        inputs={"n": 2},
        pin=ActionPin(**identity.model_dump(), undo=identity),
    )
    activity = _activities().compensate_action if compensate else _activities().execute_action
    await _env().run(activity, request)
    results = [item for batch in batches for item in batch.results]
    assert [item.invocation for item in results] == [4, 5]
    first, second = (item.artifacts[0] for item in results)
    if remaining_bytes:
        assert isinstance(first, CapturedToolArtifact)
    else:
        assert isinstance(first, UnavailableToolArtifact)
        assert first.reason == "attempt_limit"
    assert isinstance(second, UnavailableToolArtifact)
    assert second.reason == "attempt_limit"


def _activities() -> TemplateActivities:
    return TemplateActivities(WorkerConfig(health_listen="127.0.0.1:0"))


def _env() -> ActivityEnvironment:
    env = ActivityEnvironment()
    env.info = replace(env.info, workflow_run_id="run", attempt=1)
    return env


async def _open(_run: str, _payload: object, **_kwargs: object) -> JournalStepOpened:
    return JournalStepOpened(
        step_id="step-uuid",
        attempt_id="attempt-uuid",
        next_seq=1,
        next_invocation=1,
        artifact_bytes=0,
    )


def _install(
    monkeypatch: pytest.MonkeyPatch,
    *,
    open_step: object,
    close_step: object,
    run_step: object,
) -> None:
    monkeypatch.setattr(template_activities, "open_journal_step", open_step)
    monkeypatch.setattr(template_activities, "close_journal_attempt", close_step)
    monkeypatch.setattr(template_activities, "run_action", run_step)
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "token")


@pytest.mark.asyncio
@pytest.mark.parametrize("compensate", [False, True])
async def test_refused_journal_open_never_invokes_action_or_compensation(
    monkeypatch: pytest.MonkeyPatch, compensate: bool
) -> None:
    invoked: list[str] = []

    async def refused(*_args: object, **_kwargs: object) -> JournalStepOpened:
        raise RuntimeError("execution authority denied")

    async def invoke(*_args: object, **_kwargs: object) -> ExecuteActionResult:
        invoked.append("handler")
        raise AssertionError("handler must not run")

    monkeypatch.setattr(template_activities, "open_journal_step", refused)
    monkeypatch.setattr(template_activities, "_invoke_action", invoke)
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "token")
    request = ExecuteActionInput(
        node_id="n", occurrence=1, action="x", inputs={}, pin=command_pin("x"), max_attempts=1
    )
    activity = _activities().compensate_action if compensate else _activities().execute_action
    env = _env()
    with pytest.raises(RuntimeError, match="execution authority denied"):
        await env.run(activity, request)
    assert not invoked


@pytest.mark.parametrize("missing", ["node_id", "occurrence", "pin", "max_attempts"])
def test_action_identity_is_required_at_decode_boundary(missing: str) -> None:
    payload = {
        "node_id": "n",
        "occurrence": 1,
        "action": "x",
        "inputs": {},
        "pin": command_pin("x").model_dump(),
        "max_attempts": 1,
    }
    payload.pop(missing)
    with pytest.raises(ValidationError, match=missing):
        ExecuteActionInput.model_validate(payload)


@pytest.mark.parametrize("allowance", [None, 0, True, "1"])
def test_action_allowance_rejects_noncanonical_values(allowance: object) -> None:
    payload = {
        "node_id": "n",
        "occurrence": 1,
        "action": "x",
        "inputs": {},
        "pin": command_pin("x").model_dump(),
        "max_attempts": allowance,
    }
    with pytest.raises(ValidationError, match="max_attempts"):
        ExecuteActionInput.model_validate(payload)


def test_action_payload_rejects_removed_step_key() -> None:
    payload = {
        "node_id": "n",
        "occurrence": 1,
        "action": "x",
        "inputs": {},
        "run_step_id": "old-key",
        "pin": command_pin("x").model_dump(),
        "max_attempts": 1,
    }
    with pytest.raises(ValidationError, match="run_step_id"):
        ExecuteActionInput.model_validate(payload)


@pytest.mark.asyncio
async def test_active_action_heartbeats_without_payload_and_stops_after_completion(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    heartbeat_seen = asyncio.Event()
    expected_beats = 2
    release = asyncio.Event()
    heartbeats: list[tuple[object, ...]] = []

    def heartbeat(*details: object) -> None:
        heartbeats.append(details)
        if len(heartbeats) >= expected_beats:
            heartbeat_seen.set()

    async def blocked(*_args: object, **_kwargs: object) -> ExecuteActionResult:
        await release.wait()
        return ExecuteActionResult(detail="ok", outputs={}, attempt=1)

    async def close(*_args: object, **_kwargs: object) -> None:
        return None

    _install(monkeypatch, open_step=_open, close_step=close, run_step=blocked)
    monkeypatch.setattr(
        template_activities, "ACTION_HEARTBEAT_INTERVAL", timedelta(milliseconds=10)
    )
    env = _env()
    env.on_heartbeat = heartbeat
    task = asyncio.create_task(
        env.run(
            _activities().execute_action,
            ExecuteActionInput(
                occurrence=1,
                node_id="n",
                action="x",
                pin=command_pin("x"),
                max_attempts=1,
                inputs={},
            ),
        )
    )
    try:
        await asyncio.wait_for(heartbeat_seen.wait(), timeout=2)
    finally:
        release.set()
    result = await task

    assert result.detail == "ok"
    assert all(details == () for details in heartbeats)
    assert not any(pending.get_name() == "urm-action-heartbeat" for pending in asyncio.all_tasks())


@pytest.mark.asyncio
@pytest.mark.parametrize("error_type", [RuntimeError, asyncio.CancelledError])
async def test_failure_closes_attempt_failed_and_masks_inputs_before_reraise(
    monkeypatch: pytest.MonkeyPatch,
    error_type: type[BaseException],
) -> None:
    closed: list[object] = []

    async def close_step(_step_id: str, _attempt: int, close: object, **_kwargs: object) -> None:
        closed.append(close)

    async def boom(*_args: object, **_kwargs: object) -> ExecuteActionResult:
        message = "handler boom canary"
        raise error_type(message)

    _install(monkeypatch, open_step=_open, close_step=close_step, run_step=boom)

    env = _env()
    execute = _activities().execute_action
    request = ExecuteActionInput(
        occurrence=1,
        node_id="n",
        action="x",
        pin=command_pin("x"),
        max_attempts=1,
        inputs={"password": "canary"},
    )
    with pytest.raises(error_type, match="handler boom"):
        await env.run(
            execute,
            request,
        )

    assert len(closed) == 1
    close = closed[0]
    assert close.status == "failed"  # type: ignore[attr-defined]
    assert close.detail == f"Действие не завершилось: {error_type.__name__}"  # type: ignore[attr-defined]
    assert "canary" not in str(close)
    assert close.inputs == {"password": "[redacted]"}  # type: ignore[attr-defined]


@pytest.mark.asyncio
async def test_application_error_type_is_persisted_without_its_message(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    closed: list[object] = []

    async def close_step(_step_id: str, _attempt: int, close: object, **_kwargs: object) -> None:
        closed.append(close)

    async def boom(*_args: object, **_kwargs: object) -> ExecuteActionResult:
        raise ApplicationError("handler secret canary", type="AccessEffectUncertain")

    _install(monkeypatch, open_step=_open, close_step=close_step, run_step=boom)
    request = ExecuteActionInput(
        occurrence=1, node_id="n", action="x", pin=command_pin("x"), max_attempts=1, inputs={}
    )
    env = _env()
    execute_action = _activities().execute_action
    with pytest.raises(ApplicationError, match="handler secret canary"):
        await env.run(execute_action, request)

    (close,) = closed
    assert close.detail == "Действие не завершилось: AccessEffectUncertain"  # type: ignore[attr-defined]
    assert "canary" not in str(close)


@pytest.mark.asyncio
async def test_cancel_during_success_close_preserves_completed_action_result(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    closing = asyncio.Event()
    release = asyncio.Event()
    closed: list[object] = []
    executions = 0

    async def succeeded(*_args: object, **_kwargs: object) -> ExecuteActionResult:
        nonlocal executions
        executions += 1
        return ExecuteActionResult(detail="completed effect", outputs={"n": 1}, attempt=1)

    async def close(_step: str, _attempt: int, payload: object, **_kwargs: object) -> None:
        closing.set()
        await release.wait()
        closed.append(payload)

    _install(monkeypatch, open_step=_open, close_step=close, run_step=succeeded)
    task = asyncio.create_task(
        _env().run(
            _activities().execute_action,
            ExecuteActionInput(
                occurrence=1,
                node_id="n",
                action="x",
                pin=command_pin("x"),
                max_attempts=1,
                inputs={},
            ),
        )
    )
    await asyncio.wait_for(closing.wait(), timeout=2)
    task.cancel()
    release.set()
    result = await task

    assert result.detail == "completed effect"
    assert result.outputs == {"n": 1}
    assert executions == 1
    assert len(closed) == 1
    assert closed[0].status == "succeeded"  # type: ignore[attr-defined]


@pytest.mark.asyncio
async def test_repeated_cancel_during_success_delivery_propagates(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    closing_started = asyncio.Event()
    cleanup_started = asyncio.Event()
    close_canceled = asyncio.Event()
    owner_exit = template_activities._CompletedActionDelivery.__aexit__

    async def observe_exit(
        owner: template_activities._CompletedActionDelivery,
        error_type: type[BaseException] | None,
        error: BaseException | None,
        _traceback: object,
    ) -> bool:
        assert isinstance(error, asyncio.CancelledError)
        cleanup_started.set()
        return await owner_exit(owner, error_type, error, None)

    async def succeeded(*_args: object, **_kwargs: object) -> ExecuteActionResult:
        return ExecuteActionResult(detail="completed effect", outputs={"n": 1}, attempt=1)

    async def close(*_args: object, **_kwargs: object) -> None:
        closing_started.set()
        try:
            await asyncio.Event().wait()
        finally:
            close_canceled.set()

    monkeypatch.setattr(template_activities._CompletedActionDelivery, "__aexit__", observe_exit)
    _install(monkeypatch, open_step=_open, close_step=close, run_step=succeeded)
    task = asyncio.create_task(
        _env().run(
            _activities().execute_action,
            ExecuteActionInput(
                occurrence=1,
                node_id="n",
                action="x",
                pin=command_pin("x"),
                max_attempts=1,
                inputs={},
            ),
        )
    )
    try:
        await asyncio.wait_for(closing_started.wait(), timeout=2)
        task.cancel()
        await asyncio.wait_for(cleanup_started.wait(), timeout=2)
        task.cancel()
        with pytest.raises(asyncio.CancelledError):
            await task
        assert close_canceled.is_set()
    finally:
        if not task.done():
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)


@pytest.mark.asyncio
async def test_close_delivery_failure_does_not_repeat_the_handler(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    runs = {"n": 0}

    async def close_step(*_args: object, **_kwargs: object) -> None:
        message = "close endpoint down"
        raise JournalCloseError(message)

    async def ok(*_args: object, **_kwargs: object) -> ExecuteActionResult:
        runs["n"] += 1
        return ExecuteActionResult(detail="ok", outputs={}, attempt=1)

    _install(monkeypatch, open_step=_open, close_step=close_step, run_step=ok)

    result = await _env().run(
        _activities().execute_action,
        ExecuteActionInput(
            occurrence=1, node_id="n", action="x", pin=command_pin("x"), max_attempts=1, inputs={}
        ),
    )

    assert runs["n"] == 1
    assert result.detail == "ok"

"""A failed undo still flushes its own phase's collected output."""

import logging
from datetime import UTC, datetime

import pytest
from pydantic import BaseModel
from temporalio import activity as temporal_activity
from temporalio.common import Priority
from temporalio.exceptions import ApplicationError

from urm_worker import template_activities
from urm_worker.plugins import ActionSpec
from urm_worker.run_contract import StepLogBatch
from urm_worker.template_contract import (
    ActionExecutable,
    ActionPin,
    ExecuteActionInput,
    JournalAttemptClose,
    JournalStepOpen,
    JournalStepOpened,
)


class Input(BaseModel):
    n: int


class Output(BaseModel):
    n: int


def _activity_info() -> temporal_activity.Info:
    now = datetime.now(tz=UTC)
    return temporal_activity.Info(
        activity_id="compensation-activity",
        activity_type="urm.compensate-action",
        attempt=1,
        current_attempt_scheduled_time=now,
        heartbeat_details=[],
        heartbeat_timeout=None,
        is_local=False,
        namespace="default",
        schedule_to_close_timeout=None,
        scheduled_time=now,
        start_to_close_timeout=None,
        started_time=now,
        task_queue="q",
        task_token=b"",
        workflow_id="template-run-x",
        workflow_namespace="default",
        workflow_run_id="run-1",
        workflow_type="urm.run-template",
        priority=Priority(),
        retry_policy=None,
    )


def _forward_pin(*, undo: ActionExecutable | None) -> ActionPin:
    identity = ActionExecutable(
        name="fixture.forward",
        package="fixture",
        content_digest="sha256:" + "1" * 64,
        inputs_schema=Input.model_json_schema(),
        outputs_schema=Output.model_json_schema(),
        form_check=False,
    )
    return ActionPin(**identity.model_dump(exclude={"name"}), name="fixture.forward", undo=undo)


@pytest.mark.asyncio
async def test_compensation_without_undo_closes_a_failed_compensation_attempt(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """An irreversible action stays a visible failed compensation phase.

    The journal is the canonical cancellation summary for the UI: the phase is
    ``compensation``, the attempt is ``failed`` and the detail carries the
    ``CompensationUnavailable`` type; no success is fabricated and no second
    decision status is invented.
    """
    opened: list[JournalStepOpen] = []
    closed: list[tuple[int, JournalAttemptClose]] = []

    async def open_step(
        _run_id: str, opening: JournalStepOpen, **_kwargs: object
    ) -> JournalStepOpened:
        opened.append(opening)
        return JournalStepOpened(
            step_id="step-c",
            attempt_id="attempt-c",
            next_seq=1,
            next_invocation=1,
            artifact_bytes=0,
        )

    async def close_step(
        _step_id: str, attempt: int, payload: JournalAttemptClose, **_kwargs: object
    ) -> None:
        closed.append((attempt, payload))

    monkeypatch.setattr(template_activities, "open_journal_step", open_step)
    monkeypatch.setattr(template_activities, "close_journal_attempt", close_step)
    request = ExecuteActionInput(
        occurrence=1,
        max_attempts=1,
        node_id="irreversible",
        action="fixture.forward",
        inputs={"n": 1},
        pin=_forward_pin(undo=None),
    )

    info = _activity_info()
    with pytest.raises(ApplicationError) as refused:
        await template_activities._journaled_action(
            request,
            info=info,
            attempt=1,
            max_attempts=1,
            api_url="http://fixture.invalid",
            internal_token="fixture",
            phase="compensation",
            compensate=True,
        )

    assert refused.value.type == "CompensationUnavailable"
    assert refused.value.non_retryable is True
    assert [(step.phase, step.node_id) for step in opened] == [("compensation", "irreversible")]
    assert len(closed) == 1
    attempt, close = closed[0]
    assert attempt == 1
    assert close.status == "failed"
    assert close.detail == "Действие не завершилось: CompensationUnavailable"
    assert close.outputs is None


@pytest.mark.asyncio
async def test_failing_compensation_flushes_before_propagating(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    batches: list[StepLogBatch] = []

    async def fail(*_args: object) -> Output:
        logging.getLogger("proof.undo").warning("compensation began before failure")
        raise RuntimeError("synthetic error")

    async def post(_step: str, batch: StepLogBatch, **_kwargs: object) -> None:
        batches.append(batch)

    undo = ActionSpec(name="fixture.undo", inputs=Input, outputs=Output, handler=fail)

    async def _fake_pinned_undo(_expected: ActionExecutable) -> ActionSpec:
        return undo

    monkeypatch.setattr(template_activities, "_pinned_undo_async", _fake_pinned_undo)
    monkeypatch.setattr(template_activities, "report_step_logs", post)
    identity = ActionExecutable(
        name=undo.name,
        package="fixture",
        content_digest="sha256:" + "1" * 64,
        inputs_schema=Input.model_json_schema(),
        outputs_schema=Output.model_json_schema(),
        form_check=False,
    )
    request = ExecuteActionInput(
        occurrence=1,
        max_attempts=1,
        node_id="x:undo",
        action="fixture.forward",
        inputs={"n": 1},
        pin=ActionPin(
            **identity.model_dump(exclude={"name"}), name="fixture.forward", undo=identity
        ),
    )
    with pytest.raises(RuntimeError, match="synthetic error"):
        await template_activities.run_compensation(
            request,
            api_url="http://fixture.invalid",
            internal_token="fixture",
            temporal_run_id="run",
            step_id="server-uuid",
            token="canonical-token",
        )
    assert [line.message for batch in batches for line in batch.lines] == [
        "compensation began before failure"
    ]

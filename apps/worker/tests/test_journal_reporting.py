"""A stage's terminal metadata must not change its immutable opening request."""

import json
from dataclasses import replace
from datetime import UTC, datetime, timedelta

import httpx
import pytest
from execution_fixtures import command_pin
from pydantic import ValidationError
from temporalio.testing import ActivityEnvironment

from urm_worker import template_activities
from urm_worker.config import WorkerConfig
from urm_worker.dry_run import DryRunOutcome
from urm_worker.graph import Graph
from urm_worker.internal_api import report_run_steps
from urm_worker.run_contract import RunStep, RunStepsReport
from urm_worker.template_contract import (
    ExecuteActionInput,
    ExecuteActionResult,
    JournalStepOpen,
    JournalStepOpened,
    StepTrace,
    step_idempotency_token,
)


@pytest.mark.asyncio
async def test_running_then_terminal_uses_identical_open_payload() -> None:
    opens: list[dict[str, object]] = []
    closes: list[dict[str, object]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        payload = json.loads(request.content)
        if request.url.path.endswith("/journal/open"):
            opens.append(payload)
            return httpx.Response(
                200,
                json={
                    "step_id": "server-uuid",
                    "attempt_id": "attempt-uuid",
                    "next_seq": 1,
                    "next_invocation": 1,
                    "artifact_bytes": 0,
                },
            )
        closes.append(payload)
        return httpx.Response(204)

    started = datetime(2026, 10, 1, tzinfo=UTC)
    running = RunStep(name="display", node_id="opaque:undo", status="running", started_at=started)
    completed = running.model_copy(
        update={
            "status": "succeeded",
            "finished_at": started + timedelta(seconds=1),
            "detail": "new summary",
            "inputs": {"masked": "[redacted]"},
            "outputs": {"count": 3},
        }
    )
    for stage in (running, completed, completed):
        await report_run_steps(
            RunStepsReport(temporal_run_id="run", steps=[stage]),
            api_url="http://fixture.invalid",
            internal_token="fixture",
            transport=httpx.MockTransport(handler),
        )
    assert opens[0] == opens[1] == opens[2]
    assert closes[0] == closes[1]
    assert closes[0]["detail"] == "new summary"
    assert closes[0]["inputs"] == {"masked": "[redacted]"}
    assert opens[0]["node_id"] == "opaque:undo"


def test_absent_node_identity_is_rejected_at_decode_boundary() -> None:
    payload = {
        "name": "not-an-identity:undo",
        "status": "running",
        "started_at": datetime(2026, 10, 1, tzinfo=UTC),
    }
    with pytest.raises(ValidationError, match="node_id"):
        RunStep.model_validate(payload)


@pytest.mark.asyncio
async def test_first_attempt_does_not_guess_the_limit_from_temporal_info(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    opened: list[JournalStepOpen] = []

    async def capture(_run: str, body: JournalStepOpen, **_kwargs: object) -> JournalStepOpened:
        opened.append(body)
        return JournalStepOpened(
            step_id="step", attempt_id="attempt", next_seq=1, next_invocation=1, artifact_bytes=0
        )

    async def invoke(*_args: object, **_kwargs: object) -> ExecuteActionResult:
        return ExecuteActionResult(detail="ok", outputs={})

    async def close(*_args: object, **_kwargs: object) -> None:
        pass

    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "journal-fixture-token")
    monkeypatch.setattr(template_activities, "open_journal_step", capture)
    monkeypatch.setattr(template_activities, "_invoke_action", invoke)
    monkeypatch.setattr(template_activities, "close_journal_attempt", close)
    env = ActivityEnvironment()
    env.info = replace(env.info, workflow_run_id="run", attempt=1, retry_policy=None)
    actions = template_activities.TemplateActivities(WorkerConfig(health_listen="127.0.0.1:0"))
    request = ExecuteActionInput(
        occurrence=1,
        node_id="node",
        action="fixture",
        inputs={},
        max_attempts=3,
        pin=command_pin("fixture"),
    )
    await env.run(actions.execute_action, request)
    assert (opened[0].attempt, opened[0].max_attempts) == (1, 3)
    resumed = request.model_copy(update={"attempt_offset": 5, "max_attempts": 8})
    env.info = replace(env.info, attempt=2)
    await env.run(actions.execute_action, resumed)
    assert (opened[1].attempt, opened[1].max_attempts) == (7, 8)


@pytest.mark.asyncio
@pytest.mark.parametrize("compensation", [False, True])
async def test_graph_label_reaches_journal_not_side_effect_identity(
    monkeypatch: pytest.MonkeyPatch, *, compensation: bool
) -> None:
    opened: list[JournalStepOpen] = []
    tokens: list[object] = []

    async def capture(_run: str, body: JournalStepOpen, **_kwargs: object) -> JournalStepOpened:
        opened.append(body)
        return JournalStepOpened(
            step_id="step", attempt_id="attempt", next_seq=1, next_invocation=1, artifact_bytes=0
        )

    async def invoke(_request: ExecuteActionInput, **kwargs: object) -> ExecuteActionResult:
        tokens.append(kwargs["token"])
        return ExecuteActionResult(detail="ok", outputs={})

    async def close(*_args: object, **_kwargs: object) -> None:
        pass

    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "fixture")
    monkeypatch.setattr(template_activities, "open_journal_step", capture)
    monkeypatch.setattr(template_activities, "_invoke_action", invoke)
    monkeypatch.setattr(template_activities, "close_journal_attempt", close)
    env = ActivityEnvironment()
    env.info = replace(env.info, workflow_run_id="run", attempt=1)
    activities = template_activities.TemplateActivities(WorkerConfig(health_listen="127.0.0.1:0"))
    call = activities.compensate_action if compensation else activities.execute_action
    request = ExecuteActionInput(
        occurrence=1,
        node_id="opaque:undo",
        name="Создать почту",
        action="fixture.action",
        inputs={},
        pin=command_pin("fixture.action"),
        max_attempts=1,
    )
    await env.run(call, request)
    phase = "compensation" if compensation else "execution"
    assert opened[0].name == "Создать почту"
    assert opened[0].node_id == "opaque:undo"
    assert opened[0].phase == phase
    assert tokens == [
        step_idempotency_token(temporal_run_id="run", node_id="opaque:undo", phase=phase)
    ]


def test_dry_run_journal_uses_snapshot_names_not_ids() -> None:
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "opaque",
            "nodes": [{"id": "opaque", "type": "set", "name": "Готово", "values": {}}],
            "edges": [],
        }
    )
    outcome = DryRunOutcome(
        status="succeeded", trace=[StepTrace(node_id="opaque", node_type="set", status="succeeded")]
    )
    step = template_activities._dry_run_steps(outcome, graph)[0]
    assert step.name == "Готово"
    assert step.node_id == "opaque"

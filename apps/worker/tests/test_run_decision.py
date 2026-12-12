"""Durable decision waits: API boundary, reject and repeated node occurrences.

The workflow no longer accepts ``approve``/``resume``/``skip`` signals: it opens
a wait through the internal API, polls the persisted state with a deterministic
timer and acknowledges consumption before advancing. These tests cover the HTTP
contract field for field, the reject outcome, a stale earlier wait that must not
decide a later pause, and replay of a recorded decision history.

Approve/resume/skip outcomes and cancellation/expiry live in
``test_run_template_failures.py``; the fixture of this module reuses that
module's graph, request and fake-activity helpers instead of a second stand.
"""

from __future__ import annotations

import json
from collections.abc import Callable
from typing import Any

import httpx
import pytest
import test_form_activities as form_http
import test_run_template_failures as failures
from temporalio.client import WorkflowHistory
from temporalio.testing import ActivityEnvironment, WorkflowEnvironment
from temporalio.worker import Replayer

from urm_worker import run_template
from urm_worker.config import WorkerConfig
from urm_worker.graph import ApprovalNode
from urm_worker.internal_api import InternalApiError
from urm_worker.run_template import RunTemplate
from urm_worker.template_activities import TemplateActivities
from urm_worker.template_contract import (
    COMPLETE_RUN_DECISION_ACTIVITY,
    GET_RUN_DECISION_ACTIVITY,
    OPEN_RUN_DECISION_ACTIVITY,
    CompleteRunDecision,
    OpenRunDecision,
)
from urm_worker.temporal import DATA_CONVERTER
from urm_worker.temporal import activities as registered_activities

_WORKFLOW_TIMEOUT_SECONDS = 20
_WAIT_ID = "wait-1"

# The API transport fixture belongs to the form activity tests; reuse it rather
# than duplicating the `_Endpoint` override.
worker_config = form_http.config
install_transport = form_http.install_http


def _payload(wait_id: str = _WAIT_ID, **changes: object) -> dict[str, Any]:
    state: dict[str, Any] = {
        "wait_id": wait_id,
        "run_id": "run-1",
        "node_id": "approve",
        "occurrence": 1,
        "kind": "approval",
        "status": "waiting",
        "revision": 1,
        "action": None,
        "opened_at": "2026-01-01T00:00:00Z",
        "deadline_at": None,
    }
    state.update(changes)
    return state


def test_decision_activities_are_registered() -> None:
    """A wait the workflow plans must be served by the same worker."""
    registered = {
        function.__temporal_activity_definition.name  # type: ignore[attr-defined]
        for function in registered_activities(WorkerConfig(health_listen="127.0.0.1:0"))
    }

    assert {
        OPEN_RUN_DECISION_ACTIVITY,
        GET_RUN_DECISION_ACTIVITY,
        COMPLETE_RUN_DECISION_ACTIVITY,
    } <= registered


@pytest.mark.parametrize(("literal", "seconds"), [("PT0.5S", 0.5), ("1.25s", 1.25)])
def test_a_fractional_approval_timeout_is_preserved(literal: str, seconds: float) -> None:
    """The durable API keeps the duration accepted by the graph interpreter."""
    node = ApprovalNode.model_validate(
        {"id": "approve", "type": "approval", "assignees": "role:ops", "timeout": literal}
    )

    timeout = run_template._approval_timeout_seconds(node)
    assert timeout == seconds
    opening = OpenRunDecision(
        run_id="temporal-run",
        node_id=node.id,
        occurrence=1,
        kind="approval",
        assignees=node.assignees,
        timeout_seconds=timeout,
    )
    assert opening.model_dump(mode="json")["timeout_seconds"] == seconds


@pytest.mark.asyncio(loop_scope="session")
async def test_decision_activities_use_the_fixed_internal_contract(
    worker_config: WorkerConfig,
    install_transport: Callable[[Callable[[httpx.Request], httpx.Response]], None],
) -> None:
    calls: list[tuple[str, str, dict[str, Any] | None]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        body = json.loads(request.content) if request.content else None
        calls.append((request.method, request.url.path, body))
        if request.url.path == "/internal/runs/run-1/decisions/open":
            # A duplicated open returns the same wait.
            return httpx.Response(200, json=_payload())
        if request.url.path == f"/internal/run-decisions/{_WAIT_ID}":
            return httpx.Response(
                200, json=_payload(status="decided", revision=2, action="approve")
            )
        if request.url.path == f"/internal/run-decisions/{_WAIT_ID}/complete":
            return httpx.Response(
                200,
                json=_payload(status="completed", revision=3, action="approve"),
            )
        raise AssertionError(request.url.path)

    install_transport(handler)
    activities = TemplateActivities(worker_config)
    opening = OpenRunDecision(
        run_id="run-1",
        node_id="approve",
        occurrence=1,
        kind="approval",
        assignees="role:ops,principal:jdoe",
        timeout_seconds=60,
    )

    env = ActivityEnvironment()
    first = await env.run(activities.open_run_decision, opening)
    second = await env.run(activities.open_run_decision, opening)
    state = await env.run(activities.get_run_decision, _WAIT_ID)
    completed = await env.run(
        activities.complete_run_decision,
        CompleteRunDecision(wait_id=_WAIT_ID, revision=2, outcome="consumed"),
    )

    assert first["wait_id"] == second["wait_id"] == _WAIT_ID
    assert state["status"] == "decided"
    assert completed["status"] == "completed"
    assert calls == [
        (
            "POST",
            "/internal/runs/run-1/decisions/open",
            {
                "node_id": "approve",
                "occurrence": 1,
                "kind": "approval",
                "assignees": "role:ops,principal:jdoe",
                "timeout_seconds": 60,
            },
        ),
        (
            "POST",
            "/internal/runs/run-1/decisions/open",
            {
                "node_id": "approve",
                "occurrence": 1,
                "kind": "approval",
                "assignees": "role:ops,principal:jdoe",
                "timeout_seconds": 60,
            },
        ),
        ("GET", f"/internal/run-decisions/{_WAIT_ID}", None),
        (
            "POST",
            f"/internal/run-decisions/{_WAIT_ID}/complete",
            {"revision": 2, "outcome": "consumed"},
        ),
    ]


@pytest.mark.asyncio(loop_scope="session")
async def test_a_conflicting_completion_reads_the_stored_result(
    worker_config: WorkerConfig,
    install_transport: Callable[[Callable[[httpx.Request], httpx.Response]], None],
) -> None:
    """A replay of the same completion must not become an error or a second consume."""

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == f"/internal/run-decisions/{_WAIT_ID}/complete":
            return httpx.Response(409)
        assert request.url.path == f"/internal/run-decisions/{_WAIT_ID}"
        return httpx.Response(200, json=_payload(status="completed", revision=3, action="approve"))

    install_transport(handler)
    activities = TemplateActivities(worker_config)

    state = await ActivityEnvironment().run(
        activities.complete_run_decision,
        CompleteRunDecision(wait_id=_WAIT_ID, revision=2, outcome="consumed"),
    )

    assert state["status"] == "completed"
    assert state["action"] == "approve"


@pytest.mark.asyncio(loop_scope="session")
async def test_an_unknown_wait_status_is_not_a_decision(
    worker_config: WorkerConfig,
    install_transport: Callable[[Callable[[httpx.Request], httpx.Response]], None],
) -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(200, json=_payload(status="maybe"))

    install_transport(handler)
    activities = TemplateActivities(worker_config)

    environment = ActivityEnvironment()
    with pytest.raises(InternalApiError):
        await environment.run(activities.get_run_decision, _WAIT_ID)


@pytest.mark.asyncio(loop_scope="session")
async def test_reject_fails_the_approval_with_explicit_detail(
    temporal_env: WorkflowEnvironment,
) -> None:
    graph = failures._graph(
        start="a",
        nodes=[failures._action("a"), failures._approval("approve", timeout="PT1S")],
        edges=[{"from": "a", "to": "approve"}, {"from": "approve", "to": None}],
    )
    recorder = failures._Recorder()

    async with failures._run_scope(
        temporal_env,
        failures._request(graph),
        recorder,
        decisions=failures._DecisionScript(actions={"approve": ["reject"]}),
    ) as handle:
        result = await failures._result(handle)

    assert result.status == "failed"
    rejected = failures._last_trace(result, "approve")
    assert (rejected.status, rejected.detail) == ("failed", "согласование отклонено")
    assert recorder.reports[-1].status == "failed"
    assert recorder.reports[-1].error == "узел 'approve': согласование отклонено"
    assert recorder.compensated == [], "reject does not pretend earlier effects were rolled back"
    assert [(item.wait_id, item.outcome) for item in recorder.completed_decisions] == [
        ("wait-approve-1", "consumed")
    ]


@pytest.mark.asyncio(loop_scope="session")
async def test_the_api_run_uuid_is_not_the_temporal_execution_id(
    temporal_env: WorkflowEnvironment,
) -> None:
    """The open path is addressed by Temporal ID; the response run_id is the API run UUID."""
    graph = failures._graph(
        start="approve",
        nodes=[failures._approval("approve")],
        edges=[{"from": "approve", "to": None}],
    )
    recorder = failures._Recorder()
    api_run_id = "7f7c1f9e-4a2b-4c3d-8e5f-0123456789ab"

    async with failures._run_scope(
        temporal_env,
        failures._request(graph),
        recorder,
        decisions=failures._DecisionScript(actions={"approve": ["approve"]}, api_run_id=api_run_id),
    ) as handle:
        result = await failures._result(handle)

    assert result.status == "succeeded"
    # The workflow addressed the wait by its Temporal execution ID, never by the
    # API run UUID returned in the response.
    assert recorder.opened[0].run_id != api_run_id


@pytest.mark.asyncio(loop_scope="session")
async def test_a_foreign_wait_identity_is_not_read_or_consumed(
    temporal_env: WorkflowEnvironment,
) -> None:
    graph = failures._graph(
        start="a",
        nodes=[failures._action("a"), failures._approval("approve")],
        edges=[{"from": "a", "to": "approve"}, {"from": "approve", "to": None}],
    )
    recorder = failures._Recorder()

    async with failures._run_scope(
        temporal_env,
        failures._request(graph),
        recorder,
        decisions=failures._DecisionScript(actions={"approve": ["approve"]}, foreign_wait=True),
    ) as handle:
        result = await failures._result(handle)

    assert result.status == "failed"
    assert "другое ожидание" in (recorder.reports[-1].error or "")
    assert recorder.completed_decisions == [], "a foreign wait must never be consumed"
    assert recorder.executed == ["a"], "the graph must not advance on a foreign wait"


@pytest.mark.asyncio(loop_scope="session")
async def test_a_changed_decision_action_is_not_consumed(
    temporal_env: WorkflowEnvironment,
) -> None:
    graph = failures._graph(
        start="a",
        nodes=[failures._action("a"), failures._approval("approve")],
        edges=[{"from": "a", "to": "approve"}, {"from": "approve", "to": None}],
    )
    recorder = failures._Recorder()

    async with failures._run_scope(
        temporal_env,
        failures._request(graph),
        recorder,
        decisions=failures._DecisionScript(actions={"approve": ["approve"]}, foreign_action=True),
    ) as handle:
        result = await failures._result(handle)

    assert result.status == "failed"
    assert "другое действие" in (recorder.reports[-1].error or "")
    assert failures._last_trace(result, "approve").status == "failed"
    assert recorder.executed == ["a"], "a changed action must not advance the graph"


@pytest.mark.asyncio(loop_scope="session")
async def test_a_second_pause_occurrence_ignores_the_stale_decision(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Resume retries the node as a new occurrence; only its own decision counts."""
    graph = failures._graph(
        start="a",
        nodes=[
            failures._action("a"),
            failures._action("b", on_fail="pause"),
            failures._action("c"),
        ],
        edges=[
            {"from": "a", "to": "b"},
            {"from": "b", "to": "c"},
            {"from": "c", "to": None},
        ],
    )
    recorder = failures._Recorder()

    async with failures._run_scope(
        temporal_env,
        failures._request(graph),
        recorder,
        execute=failures._failing("b"),
        decisions=failures._DecisionScript(actions={"b": ["resume", "skip"]}),
    ) as handle:
        result = await failures._result(handle)

    assert [(opened.node_id, opened.occurrence) for opened in recorder.opened] == [
        ("b", 1),
        ("b", 2),
    ]
    assert [(item.wait_id, item.outcome) for item in recorder.completed_decisions] == [
        ("wait-b-1", "consumed"),
        ("wait-b-2", "consumed"),
    ]
    assert recorder.executed == ["a", "b", "b", "c"]
    assert failures._last_trace(result, "b").status == "skipped"
    assert result.status == "succeeded"


@pytest.mark.asyncio(loop_scope="session")
async def test_a_recorded_decision_history_replays_without_nondeterminism(
    temporal_env: WorkflowEnvironment,
) -> None:
    """The poll timers and consumed decision are engine state, not wall-clock."""
    graph = failures._graph(
        start="approve",
        nodes=[failures._approval("approve")],
        edges=[{"from": "approve", "to": None}],
    )
    recorder = failures._Recorder()

    async with failures._run_scope(
        temporal_env,
        failures._request(graph),
        recorder,
        decisions=failures._DecisionScript(actions={"approve": ["approve"]}),
    ) as handle:
        result = await failures._result(handle)
        history: WorkflowHistory = await handle.fetch_history()

    assert result.status == "succeeded"
    assert failures._last_trace(result, "approve").status == "succeeded"
    scheduled = [
        event.activity_task_scheduled_event_attributes.activity_type.name
        for event in history.events
        if event.HasField("activity_task_scheduled_event_attributes")
    ]
    assert scheduled.count(OPEN_RUN_DECISION_ACTIVITY) == 1
    assert scheduled.count(COMPLETE_RUN_DECISION_ACTIVITY) == 1

    replayer = Replayer(workflows=[RunTemplate], data_converter=DATA_CONVERTER)
    replayed = await replayer.replay_workflow(history, raise_on_replay_failure=False)

    assert replayed.replay_failure is None, f"реплей истории упал: {replayed.replay_failure!r}"

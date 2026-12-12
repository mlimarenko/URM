"""Контракты интерпретатора прогона шаблона, вскрытые разбором URM-133.

Разбор URM-133 разложил монолитный ``RunTemplate.run`` на обработчики узлов.
Здесь закреплено, что разбиение не изменило контракты: политика отказа
``rollback``, сигнал ``cancel`` и ожидание ``wait`` сохраняются, побочные
эффекты не меняются. Реплей истории — общий гейт в
``test_run_template_replay.py``.
"""

from __future__ import annotations

import asyncio
import uuid
from collections.abc import AsyncIterator, Awaitable, Callable
from contextlib import asynccontextmanager, suppress
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from typing import Any

import pytest
from execution_fixtures import manifest_from_test_specs
from pydantic import BaseModel
from temporalio import activity
from temporalio.client import WorkflowHandle
from temporalio.testing import WorkflowEnvironment
from temporalio.worker import Worker

from urm_worker import dry_run, run_template, template_activities
from urm_worker.expressions import ExpressionEngine
from urm_worker.graph import Graph, WaitNode
from urm_worker.plugins import ActionContext, ActionSpec, SecretRef
from urm_worker.run_contract import REPORT_RUN_ACTIVITY, RunReport
from urm_worker.run_template import RunTemplate
from urm_worker.template_contract import (
    COMPENSATE_ACTION_ACTIVITY,
    EXECUTE_ACTION_ACTIVITY,
    FINISH_TEMPLATE_RUN_ACTIVITY,
    ExecuteActionInput,
    ExecuteActionResult,
    FinishTemplateRun,
    RunTemplateInput,
    RunTemplateResult,
)

_WORKFLOW_TIMEOUT_SECONDS = 20


# ---------------------------------------------------------------------------
# Dry-run: отказ вместо секрета и вычисление задержки без сна
# ---------------------------------------------------------------------------


def test_dry_run_secret_resolver_raises_synchronously() -> None:
    """Dry-run не разрешает секрет: отказ виден на месте вызова."""
    secret_ref = SecretRef("secret-ref:token")

    with pytest.raises(AssertionError, match="dry-run не разрешает секреты"):
        dry_run._forbidden_secret(secret_ref)


@pytest.mark.asyncio
async def test_advance_node_wait_does_not_await_a_sync_sleeper() -> None:
    """``_advance_node`` ждёт, только если ``sleep`` вернул awaitable.

    Dry-run передаёт синхронный ``_no_wait``: до разбора контракта ожидания
    ``await`` над ``None`` ронял узел ``wait`` в TypeError.
    """
    clock = datetime(2030, 1, 1, tzinfo=UTC)
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "wait",
            "nodes": [
                {"id": "wait", "type": "wait", "until": "PT1H"},
            ],
            "edges": [{"from": "wait", "to": None}],
        }
    )
    waited: list[timedelta] = []

    def no_wait(delay: timedelta) -> None:
        waited.append(delay)

    context: dict[str, Any] = {
        "vars": {},
        "form": {},
        "steps": {},
        "run": {"id": "run-1", "now": clock.isoformat()},
    }
    engine = ExpressionEngine(salt="run-1")
    wait_node = graph.node("wait")
    assert isinstance(wait_node, WaitNode)
    trace, next_id = await run_template._advance_node(
        wait_node,
        graph,
        engine,
        context,
        now=lambda: clock,
        sleep=no_wait,
    )

    assert next_id is None
    assert trace.status == "succeeded"
    assert waited == [timedelta(hours=1)]


@pytest.mark.asyncio
async def test_dry_run_wait_does_not_sleep(monkeypatch: pytest.MonkeyPatch) -> None:
    """Dry-run вычисляет задержку без сна, а нетипизированный trace маскирует."""
    waited: list[timedelta] = []
    monkeypatch.setattr(dry_run, "_no_wait", waited.append)
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "wait",
            "nodes": [
                {"id": "wait", "type": "wait", "until": "PT1H"},
            ],
            "edges": [{"from": "wait", "to": None}],
        }
    )
    clock = datetime(2030, 1, 1, tzinfo=UTC)
    outcome = await dry_run.run_dry_run(_request(graph), now=lambda: clock)

    assert outcome.status == "succeeded"
    assert [step.node_id for step in outcome.trace] == ["wait"]
    assert waited == [timedelta(hours=1)]
    assert outcome.trace[0].inputs == {"until": "[redacted]"}


# ---------------------------------------------------------------------------
# Прогон на time-skipping test server: реплей, отказ, отмена, ожидание
# ---------------------------------------------------------------------------


def _graph(
    *,
    start: str,
    nodes: list[dict[str, Any]],
    edges: list[dict[str, Any]],
) -> Graph:
    return Graph.model_validate(
        {"schema_version": 1, "start": start, "nodes": nodes, "edges": edges}
    )


def _action(node_id: str, *, on_fail: str | None = None) -> dict[str, Any]:
    node: dict[str, Any] = {"id": node_id, "type": "action", "action": f"tests.{node_id}"}
    node["inputs"] = {}
    if on_fail is not None:
        node["on_fail"] = on_fail
    return node


class _StubInput(BaseModel):
    pass


class _StubOutput(BaseModel):
    pass


async def _stub_handler(_ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
    return _StubOutput()


def _stub_action(name: str) -> ActionSpec:
    return ActionSpec(name=name, inputs=_StubInput, outputs=_StubOutput, handler=_stub_handler)


def _request(graph: Graph, *, run_id: str = "run-1") -> RunTemplateInput:
    snapshot = template_activities.build_snapshot(
        graph,
        template_run_request_id=run_id,
        execution_manifest=manifest_from_test_specs(graph, _stub_action),
    )
    return RunTemplateInput(
        id=run_id,
        template_name="deploy",
        template_revision=1,
        snapshot=snapshot,
        variables={},
    )


@dataclass
class _Recorder:
    executed: list[str] = field(default_factory=list)
    compensated: list[str] = field(default_factory=list)
    reports: list[RunReport] = field(default_factory=list)
    finishes: list[FinishTemplateRun] = field(default_factory=list)


async def _ok(_request: ExecuteActionInput) -> ExecuteActionResult:
    return ExecuteActionResult(detail="ok", outputs={})


async def _ok_compensation(_request: ExecuteActionInput) -> ExecuteActionResult:
    return ExecuteActionResult(detail="undo ok", outputs={})


def _node_of(request: ExecuteActionInput) -> str:
    return request.node_id or ""


def _failing(*node_ids: str) -> Callable[[ExecuteActionInput], Awaitable[ExecuteActionResult]]:
    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        if _node_of(request) in node_ids:
            message = f"{_node_of(request)} failed"
            raise RuntimeError(message)
        return await _ok(request)

    return execute


@asynccontextmanager
async def _run_scope(
    temporal_env: WorkflowEnvironment,
    request: RunTemplateInput,
    recorder: _Recorder,
    *,
    execute: Callable[[ExecuteActionInput], Awaitable[ExecuteActionResult]] = _ok,
    compensate: Callable[[ExecuteActionInput], Awaitable[ExecuteActionResult]] = _ok_compensation,
) -> AsyncIterator[WorkflowHandle[RunTemplate, RunTemplateResult]]:
    """Поднять воркер с фиктивными activities и отдать handle прогона."""
    task_queue = f"urm-run-template-sonar-{uuid.uuid4()}"

    @activity.defn(name=EXECUTE_ACTION_ACTIVITY)
    async def execute_action(request_: ExecuteActionInput) -> ExecuteActionResult:
        recorder.executed.append(_node_of(request_))
        heartbeat = asyncio.create_task(template_activities._heartbeat_action())
        try:
            return await execute(request_)
        finally:
            heartbeat.cancel()
            with suppress(asyncio.CancelledError):
                await heartbeat

    @activity.defn(name=COMPENSATE_ACTION_ACTIVITY)
    async def compensate_action(request_: ExecuteActionInput) -> ExecuteActionResult:
        recorder.compensated.append(_node_of(request_))
        return await compensate(request_)

    @activity.defn(name=REPORT_RUN_ACTIVITY)
    async def report_run(report: RunReport) -> None:
        recorder.reports.append(report)

    @activity.defn(name=FINISH_TEMPLATE_RUN_ACTIVITY)
    async def finish_run(finish: FinishTemplateRun) -> None:
        recorder.finishes.append(finish)

    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[RunTemplate],
        activities=[execute_action, compensate_action, report_run, finish_run],
        max_heartbeat_throttle_interval=timedelta(seconds=1),
    ):
        handle = await temporal_env.client.start_workflow(
            RunTemplate.run,
            request,
            id=f"template-run-{uuid.uuid4()}",
            task_queue=task_queue,
        )
        yield handle


async def _result(
    handle: WorkflowHandle[RunTemplate, RunTemplateResult],
) -> RunTemplateResult:
    raw = await asyncio.wait_for(handle.result(), timeout=_WORKFLOW_TIMEOUT_SECONDS)
    return RunTemplateResult.model_validate(raw)


@pytest.mark.asyncio(loop_scope="session")
async def test_failure_policy_rollback_compensates_in_reverse(
    temporal_env: WorkflowEnvironment,
) -> None:
    graph = _graph(
        start="a",
        nodes=[
            _action("a"),
            _action("b"),
            _action("c", on_fail="rollback"),
        ],
        edges=[
            {"from": "a", "to": "b"},
            {"from": "b", "to": "c"},
            {"from": "c", "to": None},
        ],
    )
    recorder = _Recorder()

    async with _run_scope(temporal_env, _request(graph), recorder, execute=_failing("c")) as handle:
        result = await _result(handle)

    assert result.status == "failed"
    assert recorder.compensated == ["b", "a"]


@pytest.mark.asyncio(loop_scope="session")
async def test_cancel_signal_compensates_like_rollback(
    temporal_env: WorkflowEnvironment,
) -> None:
    graph = _graph(
        start="a",
        nodes=[_action("a"), _action("b"), _action("c")],
        edges=[
            {"from": "a", "to": "b"},
            {"from": "b", "to": "c"},
            {"from": "c", "to": None},
        ],
    )
    recorder = _Recorder()
    started = asyncio.Event()
    canceled = asyncio.Event()

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        if _node_of(request) == "c":
            started.set()
            try:
                await asyncio.Event().wait()
            except asyncio.CancelledError:
                canceled.set()
                raise
        return await _ok(request)

    async with _run_scope(temporal_env, _request(graph), recorder, execute=execute) as handle:
        await asyncio.wait_for(started.wait(), timeout=_WORKFLOW_TIMEOUT_SECONDS)
        await handle.signal("cancel")
        await asyncio.wait_for(canceled.wait(), timeout=_WORKFLOW_TIMEOUT_SECONDS)
        result = await _result(handle)

    assert result.status == "canceled"
    assert recorder.executed == ["a", "b", "c"]
    assert recorder.compensated == ["b", "a"]
    assert [(step.node_id, step.status) for step in result.trace[:3]] == [
        ("a", "succeeded"),
        ("b", "succeeded"),
        ("c", "failed"),
    ]


@pytest.mark.asyncio(loop_scope="session")
async def test_wait_node_still_sleeps_in_the_workflow(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Боевой путь по-прежнему передаёт ``workflow.sleep``: time-skipping идёт."""
    graph = _graph(
        start="a",
        nodes=[
            _action("a"),
            {"id": "pause", "type": "wait", "until": "PT1H"},
        ],
        edges=[{"from": "a", "to": "pause"}, {"from": "pause", "to": None}],
    )
    recorder = _Recorder()

    async with _run_scope(temporal_env, _request(graph), recorder) as handle:
        result = await _result(handle)

    assert result.status == "succeeded"
    assert [step.node_id for step in result.trace] == ["a", "pause"]

"""Политика отказа ``on_fail`` и сигналы управления запуском.

Сценарии гоняются на time-skipping test server: пауза, ожидание ``approval`` и
таймаут не спят реальным временем. Activities фиктивны — они записывают
исполнение и компенсацию и управляют падением узла; так проверяется само решение
воркфлоу (какую политику применить, в каком порядке откатывать, когда
остановиться), а не плагин.

Отдельно проверяется activity компенсации: ``undo`` берётся из манифеста
действия и вызывается с каноническим токеном фазы ``compensation``, поэтому откат
идемпотентен и не путается с прямым вызовом шага.
"""

from __future__ import annotations

import asyncio
import json
import uuid
from collections.abc import AsyncIterator, Awaitable, Callable
from contextlib import asynccontextmanager, suppress
from copy import deepcopy
from dataclasses import dataclass, field
from datetime import timedelta
from functools import partial
from typing import Any

import httpx
import pytest
from execution_fixtures import manifest_from_test_specs, pin_for_spec
from pydantic import BaseModel
from temporalio import activity, workflow
from temporalio.client import WorkflowFailureError, WorkflowHandle
from temporalio.exceptions import ApplicationError
from temporalio.testing import ActivityEnvironment, WorkflowEnvironment
from temporalio.worker import Replayer, Worker

from urm_worker import template_activities
from urm_worker.config import WorkerConfig
from urm_worker.graph import ActionNode, Graph
from urm_worker.internal_api import mark_template_run_finished
from urm_worker.plugins import ActionContext, ActionSpec
from urm_worker.run_contract import (
    REPORT_RUN_ACTIVITY,
    REPORT_RUN_STEPS_ACTIVITY,
    RunReport,
    RunStep,
    RunStepsReport,
)
from urm_worker.run_template import RunTemplate, _Walk
from urm_worker.template_activities import run_compensation
from urm_worker.template_contract import (
    ACTION_HEARTBEAT_TIMEOUT,
    COMPENSATE_ACTION_ACTIVITY,
    COMPLETE_RUN_DECISION_ACTIVITY,
    EXECUTE_ACTION_ACTIVITY,
    FINISH_TEMPLATE_RUN_ACTIVITY,
    GET_RUN_DECISION_ACTIVITY,
    MARK_TEMPLATE_RUN_STARTED_ACTIVITY,
    MATERIALIZE_SUBFLOW_ACTIVITY,
    OPEN_RUN_DECISION_ACTIVITY,
    RUN_TEMPLATE_WORKFLOW,
    CompleteRunDecision,
    ExecuteActionInput,
    ExecuteActionResult,
    FinishTemplateRun,
    JournalStepOpened,
    MaterializeSubflow,
    OpenRunDecision,
    RunTemplateInput,
    RunTemplateResult,
    StepTrace,
    TemplateRunStarted,
    step_idempotency_token,
)
from urm_worker.temporal import DATA_CONVERTER
from urm_worker.temporal import activities as registered_activities

_WORKFLOW_TIMEOUT_SECONDS = 20
_TOKEN = "token"
_API_URL = "http://127.0.0.1:9"


def _graph(
    *,
    start: str,
    nodes: list[dict[str, Any]],
    edges: list[dict[str, Any]],
) -> Graph:
    return Graph.model_validate(
        {"schema_version": 1, "start": start, "nodes": nodes, "edges": edges}
    )


def _action(
    node_id: str, *, on_fail: str | None = None, retry: int | None = None
) -> dict[str, Any]:
    node: dict[str, Any] = {"id": node_id, "type": "action", "action": f"tests.{node_id}"}
    node["inputs"] = {}
    if on_fail is not None:
        node["on_fail"] = on_fail
    if retry is not None:
        node["retry"] = {"attempts": retry}
    return node


def _approval(node_id: str, *, timeout: str | None = None) -> dict[str, Any]:
    node: dict[str, Any] = {"id": node_id, "type": "approval", "assignees": "ops"}
    if timeout is not None:
        node["timeout"] = timeout
    return node


class _StubInput(BaseModel):
    pass


class _StubOutput(BaseModel):
    pass


async def _stub_handler(_ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
    return _StubOutput()


# The test module imports HTTP/activity fixtures; only this observer is unsandboxed.
# Production sandbox and deterministic commands are exercised by replay tests.
@workflow.defn(name=RUN_TEMPLATE_WORKFLOW, sandboxed=False)
class _ObservedRunTemplate(RunTemplate):
    """Test-only durable checkpoint; no timing assumptions about activities."""

    def __init__(self) -> None:
        super().__init__()
        self._checkpoint = ""

    @workflow.run
    async def run(self, request: RunTemplateInput) -> RunTemplateResult:
        return await super().run(request)

    async def _walk_node(self, walk: _Walk) -> bool:
        self._checkpoint = walk.node_id
        return await super()._walk_node(walk)

    async def _pause(self, node: ActionNode, walk: _Walk) -> str:
        self._checkpoint = "paused"
        return await super()._pause(node, walk)

    @workflow.update
    async def checkpoint(self, expected: str) -> None:
        await workflow.wait_condition(lambda: self._checkpoint == expected)

    @workflow.query
    def current_checkpoint(self) -> str:
        return self._checkpoint


async def _checkpoint(
    handle: WorkflowHandle[RunTemplate, RunTemplateResult], expected: str
) -> None:
    await asyncio.wait_for(
        handle.execute_update("checkpoint", expected), timeout=_WORKFLOW_TIMEOUT_SECONDS
    )


async def _repeat_cancel_during_cleanup(
    handle: WorkflowHandle[RunTemplate, RunTemplateResult], recorder: _Recorder
) -> None:
    await handle.signal("cancel")
    await handle.signal("cancel")
    await _checkpoint(handle, "b")
    assert not recorder.finishes, "terminal reporting must wait for cleanup and compensation"


def _stub_action(name: str, **_kwargs: object) -> ActionSpec:
    """Действие-заглушка: снимок фиксирует манифест любого названного действия."""
    return ActionSpec(name=name, inputs=_StubInput, outputs=_StubOutput, handler=_stub_handler)


@pytest.fixture(autouse=True)
def _stub_plugin_registry(monkeypatch: pytest.MonkeyPatch) -> None:
    """Снимок резолвит действия через манифест; тест подменяет его заглушкой."""
    monkeypatch.setattr(template_activities, "find_action", _stub_action)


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
    """Что реально сделали activities одного прогона."""

    executed: list[str] = field(default_factory=list)
    compensated: list[str] = field(default_factory=list)
    reports: list[RunReport] = field(default_factory=list)
    finishes: list[FinishTemplateRun] = field(default_factory=list)
    fail_canceled_report: bool = False
    #: Первый (running) отчёт о запуске не доходит до API: допуск недоступен.
    fail_running_report: bool = False
    opened: list[OpenRunDecision] = field(default_factory=list)
    completed_decisions: list[CompleteRunDecision] = field(default_factory=list)
    subflow_steps: list[RunStep] = field(default_factory=list)
    materialized: list[MaterializeSubflow] = field(default_factory=list)
    started: list[TemplateRunStarted] = field(default_factory=list)


@dataclass
class _DecisionScript:
    """Сценарные решения API: по действию на визит узла и истёкшие сроки."""

    actions: dict[str, list[str]] = field(default_factory=dict)
    expired: set[str] = field(default_factory=set)
    #: UUID запуска в ответе API; по умолчанию отличается от Temporal ID, как в
    #: реальном контракте.
    api_run_id: str | None = None
    #: GET возвращает чужой wait_id: граф не должен ни прочитать, ни потребить его.
    foreign_wait: bool = False
    #: complete возвращает другое действие, чем прочитанное decided.
    foreign_action: bool = False


def _decision_state(wait_id: str, request: OpenRunDecision, run_id: str) -> dict[str, Any]:
    return {
        "wait_id": wait_id,
        "run_id": run_id,
        "node_id": request.node_id,
        "occurrence": request.occurrence,
        "kind": request.kind,
        "status": "waiting",
        "revision": 1,
        "action": None,
        "opened_at": "2026-01-01T00:00:00Z",
        "deadline_at": None,
    }


async def _ok(_request: ExecuteActionInput) -> ExecuteActionResult:
    return ExecuteActionResult(detail="ok", outputs={})


async def _ok_compensation(_request: ExecuteActionInput) -> ExecuteActionResult:
    return ExecuteActionResult(detail="undo ok", outputs={})


def _node_of(request: ExecuteActionInput) -> str:
    return request.node_id or ""


def _failing(*node_ids: str) -> Callable[[ExecuteActionInput], Awaitable[ExecuteActionResult]]:
    """Исполнитель, падающий на названных узлах и успешный на остальных."""

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        if _node_of(request) in node_ids:
            message = f"{_node_of(request)} failed"
            raise RuntimeError(message)
        return await _ok(request)

    return execute


@asynccontextmanager
async def _run_scope(  # noqa: PLR0913, PLR0915 — один воркер со всеми фиктивными activities
    temporal_env: WorkflowEnvironment,
    request: RunTemplateInput,
    recorder: _Recorder,
    *,
    execute: Callable[[ExecuteActionInput], Awaitable[ExecuteActionResult]] = _ok,
    compensate: Callable[[ExecuteActionInput], Awaitable[ExecuteActionResult]] = _ok_compensation,
    decisions: _DecisionScript | None = None,
    materialize: Callable[[MaterializeSubflow], Awaitable[dict[str, Any]]] | None = None,
) -> AsyncIterator[WorkflowHandle[RunTemplate, RunTemplateResult]]:
    """Поднять воркер с фиктивными activities и отдать handle запущенного прогона.

    Handle нужен, чтобы тест доставил ``cancel``, пока воркфлоу ждёт: отмена
    ожидания решения проверяется именно этим, а не постфактум.
    """
    task_queue = f"urm-run-failures-{uuid.uuid4()}"
    script = decisions or _DecisionScript()
    waits: dict[str, dict[str, Any]] = {}

    @activity.defn(name=OPEN_RUN_DECISION_ACTIVITY)
    async def open_decision(opening: OpenRunDecision) -> dict[str, Any]:
        recorder.opened.append(opening)
        wait_id = f"wait-{opening.node_id}-{opening.occurrence}"
        run_id = script.api_run_id or str(uuid.uuid4())
        waits[wait_id] = _decision_state(wait_id, opening, run_id)
        return dict(waits[wait_id])

    @activity.defn(name=GET_RUN_DECISION_ACTIVITY)
    async def get_decision(wait_id: str) -> dict[str, Any]:
        state = waits[wait_id]
        if state["status"] == "waiting":
            if state["node_id"] in script.expired:
                state.update(status="expired", revision=state["revision"] + 1)
            else:
                queue = script.actions.get(state["node_id"], [])
                if queue:
                    state.update(
                        status="decided", revision=state["revision"] + 1, action=queue.pop(0)
                    )
        if script.foreign_wait:
            return {**state, "wait_id": f"foreign-{wait_id}"}
        return dict(state)

    @activity.defn(name=COMPLETE_RUN_DECISION_ACTIVITY)
    async def complete_decision(completion: CompleteRunDecision) -> dict[str, Any]:
        recorder.completed_decisions.append(completion)
        state = waits[completion.wait_id]
        if state["status"] in {"completed", "canceled", "expired"}:
            return dict(state)
        assert completion.revision == state["revision"]
        status = {
            "consumed": "completed",
            "canceled": "canceled",
            "expired": "expired",
        }[completion.outcome]
        state.update(
            status=status,
            revision=state["revision"] + 1,
            action=state["action"] if completion.outcome == "consumed" else None,
        )
        if script.foreign_action and completion.outcome == "consumed":
            state["action"] = "reject" if state["action"] == "approve" else "skip"
        return dict(state)

    @activity.defn(name=REPORT_RUN_STEPS_ACTIVITY)
    async def report_steps(report: RunStepsReport) -> None:
        recorder.subflow_steps.extend(report.steps)

    @activity.defn(name=MARK_TEMPLATE_RUN_STARTED_ACTIVITY)
    async def mark_started(started: TemplateRunStarted) -> None:
        recorder.started.append(started)

    @activity.defn(name=MATERIALIZE_SUBFLOW_ACTIVITY)
    async def materialize_subflow(opening: MaterializeSubflow) -> dict[str, Any]:
        recorder.materialized.append(opening)
        if materialize is None:
            raise RuntimeError("no subflow materialization configured")
        return await materialize(opening)

    @activity.defn(name=EXECUTE_ACTION_ACTIVITY)
    async def execute_action(request_: ExecuteActionInput) -> ExecuteActionResult:
        recorder.executed.append(_node_of(request_))
        heartbeat = asyncio.create_task(template_activities._heartbeat_action())
        try:
            result = await execute(request_)
        finally:
            heartbeat.cancel()
            with suppress(asyncio.CancelledError):
                await heartbeat
        return result.model_copy(
            update={"attempt": request_.attempt_offset + activity.info().attempt}
        )

    @activity.defn(name=COMPENSATE_ACTION_ACTIVITY)
    async def compensate_action(request_: ExecuteActionInput) -> ExecuteActionResult:
        recorder.compensated.append(_node_of(request_))
        return await compensate(request_)

    @activity.defn(name=REPORT_RUN_ACTIVITY)
    async def report_run(report: RunReport) -> None:
        recorder.reports.append(report)
        if recorder.fail_running_report and report.status == "running":
            raise RuntimeError("run admission unavailable")
        if recorder.fail_canceled_report and report.status == "canceled":
            raise RuntimeError("run report unavailable")

    @activity.defn(name=FINISH_TEMPLATE_RUN_ACTIVITY)
    async def finish_run(finish: FinishTemplateRun) -> None:
        recorder.finishes.append(finish)

    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[_ObservedRunTemplate],
        activities=[
            execute_action,
            compensate_action,
            report_run,
            finish_run,
            open_decision,
            get_decision,
            complete_decision,
            report_steps,
            mark_started,
            materialize_subflow,
        ],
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


def _last_trace(result: RunTemplateResult, node_id: str) -> StepTrace:
    """Последняя запись трассы об узле: у ``continue``/``skip`` их две."""
    entries = [trace for trace in result.trace if trace.node_id == node_id]
    assert entries, f"no trace entry for {node_id}"
    return entries[-1]


def test_compensation_activity_is_registered() -> None:
    """Класс дефекта: компенсацию планирует воркфлоу, а воркер её не обслуживает."""
    registered = {
        function.__temporal_activity_definition.name  # type: ignore[attr-defined]
        for function in registered_activities(WorkerConfig(health_listen="127.0.0.1:0"))
    }

    assert COMPENSATE_ACTION_ACTIVITY in registered


@pytest.mark.asyncio(loop_scope="session")
async def test_canceled_finish_activity_preserves_status_on_the_api_wire(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    bodies: list[dict[str, Any]] = []

    async def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.path == "/internal/template-runs/run-1/finished"
        bodies.append(json.loads(request.content))
        return httpx.Response(200)

    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "test-only")
    monkeypatch.setattr(
        template_activities,
        "mark_template_run_finished",
        partial(mark_template_run_finished, transport=httpx.MockTransport(handler)),
    )
    finish = FinishTemplateRun.model_validate(
        {"run_id": "run-1", "status": "canceled", "error": "cancel signal"}
    )
    activities = template_activities.TemplateActivities(WorkerConfig(health_listen="127.0.0.1:0"))
    await ActivityEnvironment().run(activities.finish_template_run, finish)

    assert bodies == [{"status": "canceled", "error": "cancel signal"}]


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("on_fail", [None, "fail", "pause", "continue", "rollback"])
async def test_cancel_signal_interrupts_active_action_before_its_failure_policy(
    temporal_env: WorkflowEnvironment,
    on_fail: str | None,
) -> None:
    graph = _graph(
        start="a",
        nodes=[_action("a"), _action("b", retry=2, on_fail=on_fail)],
        edges=[{"from": "a", "to": "b"}, {"from": "b", "to": None}],
    )
    recorder = _Recorder()
    started = asyncio.Event()
    canceled = asyncio.Event()
    release = asyncio.Event()
    cleanup_finished = asyncio.Event()
    undo_started = asyncio.Event()
    undo_release = asyncio.Event()

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        if _node_of(request) != "b":
            return await _ok(request)
        started.set()
        try:
            await release.wait()
        except asyncio.CancelledError:
            canceled.set()
            await release.wait()
            cleanup_finished.set()
            raise
        raise ApplicationError("active action timed out", non_retryable=True)

    async def compensate(request: ExecuteActionInput) -> ExecuteActionResult:
        assert cleanup_finished.is_set(), "compensation must wait for action cleanup"
        undo_started.set()
        await undo_release.wait()
        return await _ok_compensation(request)

    async with _run_scope(
        temporal_env, _request(graph), recorder, execute=execute, compensate=compensate
    ) as handle:
        await asyncio.wait_for(started.wait(), timeout=_WORKFLOW_TIMEOUT_SECONDS)
        await handle.signal("cancel")
        await handle.signal("cancel")
        try:
            await asyncio.wait_for(
                canceled.wait(), timeout=ACTION_HEARTBEAT_TIMEOUT.total_seconds()
            )
            # A later activation, after SDK uncancel(), must not cancel cleanup again.
            await _repeat_cancel_during_cleanup(handle, recorder)
        except TimeoutError:
            pass
        finally:
            release.set()
        if canceled.is_set():
            try:
                await asyncio.wait_for(undo_started.wait(), timeout=_WORKFLOW_TIMEOUT_SECONDS)
                await _repeat_cancel_during_cleanup(handle, recorder)
            finally:
                undo_release.set()
        result = await _result(handle)

    assert canceled.is_set(), "cancel must reach the running activity before its timeout"
    assert result.status == "canceled"
    assert recorder.executed == ["a", "b"], "cancellation must not retry the interrupted action"
    assert recorder.compensated == ["a"], "only completed actions are compensated"
    assert recorder.finishes[-1].status == "canceled"


@pytest.mark.asyncio(loop_scope="session")
async def test_cancel_during_success_journal_delivery_compensates_completed_action(
    temporal_env: WorkflowEnvironment,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    graph = _graph(
        start="a",
        nodes=[_action("a")],
        edges=[{"from": "a", "to": None}],
    )
    recorder = _Recorder()
    closing = asyncio.Event()
    canceled = asyncio.Event()
    release = asyncio.Event()
    closed: list[object] = []

    async def open_step(*_args: object, **_kwargs: object) -> JournalStepOpened:
        return JournalStepOpened(
            step_id="completed-step",
            attempt_id="completed-attempt",
            next_seq=1,
            next_invocation=1,
            artifact_bytes=0,
        )

    async def close(_step: str, _attempt: int, payload: object, **_kwargs: object) -> None:
        closing.set()
        await release.wait()
        closed.append(payload)

    async def succeeded(*_args: object, **_kwargs: object) -> ExecuteActionResult:
        return ExecuteActionResult(detail="completed effect", outputs={}, attempt=1)

    async def observe_cancel() -> None:
        await activity.wait_for_cancelled()
        canceled.set()

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        observer = asyncio.create_task(observe_cancel())
        try:
            return await template_activities.TemplateActivities(
                WorkerConfig(health_listen="127.0.0.1:0")
            ).execute_action(request)
        finally:
            observer.cancel()
            with suppress(asyncio.CancelledError):
                await observer

    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "test-only")
    monkeypatch.setattr(template_activities, "open_journal_step", open_step)
    monkeypatch.setattr(template_activities, "close_journal_attempt", close)
    monkeypatch.setattr(template_activities, "run_action", succeeded)
    async with _run_scope(temporal_env, _request(graph), recorder, execute=execute) as handle:
        try:
            await asyncio.wait_for(closing.wait(), timeout=_WORKFLOW_TIMEOUT_SECONDS)
            await handle.signal("cancel")
            await asyncio.wait_for(canceled.wait(), timeout=_WORKFLOW_TIMEOUT_SECONDS)
            assert not recorder.finishes
        finally:
            release.set()
        result = await _result(handle)

    assert result.status == "canceled"
    assert recorder.executed == ["a"]
    assert recorder.compensated == ["a"]
    assert len(closed) == 1
    assert closed[0].status == "succeeded"  # type: ignore[attr-defined]


@pytest.mark.asyncio(loop_scope="session")
async def test_cancel_signal_interrupts_a_durable_wait_node(
    temporal_env: WorkflowEnvironment,
) -> None:
    graph = _graph(
        start="waiting",
        nodes=[
            {"id": "waiting", "type": "wait", "until": "P1D"},
        ],
        edges=[{"from": "waiting", "to": None}],
    )
    recorder = _Recorder()
    with temporal_env.auto_time_skipping_disabled():
        async with _run_scope(temporal_env, _request(graph), recorder) as handle:
            await _checkpoint(handle, "waiting")
            history = await handle.fetch_history()
            assert any(event.HasField("timer_started_event_attributes") for event in history.events)
            await handle.signal("cancel")
            result = await _result(handle)

    assert result.status == "canceled"
    assert recorder.executed == []
    assert recorder.compensated == []
    assert recorder.finishes[-1].status == "canceled"


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("ack_lost", [False, True], ids=["refused", "ack-lost-after-commit"])
async def test_admission_failure_attempts_terminal_bookkeeping_without_side_effects(
    temporal_env: WorkflowEnvironment,
    ack_lost: bool,
) -> None:
    """Отказ допуска оставляет строку запуска и заявку в терминальном следе.

    Допуск обязателен: ни один узел графа не исполняется. Но сохранённая строка
    запуска (``ack_lost``: отчёт закоммичен, подтверждение потеряно) и принятая
    заявка обязаны получить попытку терминальной бухгалтерии — отчёт ``failed``
    и завершение заявки, — иначе заявка осталась бы запущенной навсегда.
    """
    graph = _graph(
        start="a",
        nodes=[
            {"id": "a", "type": "action", "action": "fixture.step", "inputs": {}},
            {"id": "done", "type": "condition"},
        ],
        edges=[{"from": "a", "to": "done"}, {"from": "done", "to": None}],
    )
    recorder = _Recorder()
    recorder.fail_running_report = True
    if ack_lost:
        # Тот же отказ активности после успешной записи строки запуска: воркфлоу
        # видит только потерю подтверждения и обязан попробовать ``failed``.
        recorder.fail_running_report = True
    async with _run_scope(temporal_env, _request(graph), recorder) as handle:
        with pytest.raises(WorkflowFailureError) as failure:
            await asyncio.wait_for(handle.result(), timeout=_WORKFLOW_TIMEOUT_SECONDS)

    cause = failure.value.cause
    assert isinstance(cause, ApplicationError)
    assert cause.type == "RunAdmissionUnavailable"
    assert recorder.executed == [], "no graph node may run without admission"
    assert recorder.compensated == []
    # Каждый допуск фиксируется пробной записью ``running`` (в случае ack-lost
    # она могла сохраниться на сервере); терминальная попытка ровно одна.
    failed = [report for report in recorder.reports if report.status == "failed"]
    assert len(failed) == 1, recorder.reports
    assert failed[0].error is not None
    assert recorder.reports[-1].status == "failed"
    assert len(recorder.finishes) == 1
    assert recorder.finishes[0].status == "failed"


@pytest.mark.asyncio(loop_scope="session")
async def test_rollback_compensates_made_steps_in_reverse_order(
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

    assert recorder.executed == ["a", "b", "c"]
    assert recorder.compensated == ["b", "a"], "undo runs in reverse order of the made steps"
    assert result.status == "failed"
    assert [(t.node_id, t.status) for t in result.trace] == [
        ("a", "succeeded"),
        ("b", "succeeded"),
        ("c", "failed"),
        ("b", "compensated"),
        ("a", "compensated"),
    ]
    assert [report.status for report in recorder.reports] == ["running", "failed"]
    assert recorder.finishes[-1].status == "failed"


@pytest.mark.asyncio(loop_scope="session")
async def test_continue_records_the_error_and_walks_on(
    temporal_env: WorkflowEnvironment,
) -> None:
    graph = _graph(
        start="a",
        nodes=[
            _action("a"),
            _action("b", on_fail="continue"),
            _action("c"),
        ],
        edges=[
            {"from": "a", "to": "b"},
            {"from": "b", "to": "c"},
            {"from": "c", "to": None},
        ],
    )
    recorder = _Recorder()

    async with _run_scope(temporal_env, _request(graph), recorder, execute=_failing("b")) as handle:
        result = await _result(handle)

    assert recorder.executed == ["a", "b", "c"]
    assert recorder.compensated == []
    assert result.status == "succeeded"
    failed = _last_trace(result, "b")
    assert failed.status == "failed"
    assert failed.detail is not None
    assert "продолжено несмотря на ошибку" in failed.detail


@pytest.mark.asyncio(loop_scope="session")
async def test_fail_stops_without_compensation(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Политика по умолчанию, когда ``on_fail`` не задан вовсе."""
    graph = _graph(
        start="a",
        nodes=[_action("a"), _action("b")],
        edges=[{"from": "a", "to": "b"}, {"from": "b", "to": None}],
    )
    recorder = _Recorder()

    async with _run_scope(temporal_env, _request(graph), recorder, execute=_failing("b")) as handle:
        result = await _result(handle)

    assert recorder.executed == ["a", "b"]
    assert recorder.compensated == [], "fail must not compensate"
    assert result.status == "failed"


@pytest.mark.asyncio(loop_scope="session")
async def test_pause_resume_retries_the_failed_node(
    temporal_env: WorkflowEnvironment,
) -> None:
    graph = _graph(
        start="a",
        nodes=[_action("a"), _action("b", on_fail="pause")],
        edges=[{"from": "a", "to": "b"}, {"from": "b", "to": None}],
    )
    recorder = _Recorder()
    attempts = 0
    offsets: list[int] = []

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        nonlocal attempts
        if _node_of(request) == "b":
            offsets.append(request.attempt_offset)
            attempts += 1
            if attempts == 1:
                message = "first try fails"
                raise RuntimeError(message)
        return await _ok(request)

    async with _run_scope(
        temporal_env,
        _request(graph),
        recorder,
        execute=execute,
        decisions=_DecisionScript(actions={"b": ["resume"]}),
    ) as handle:
        result = await _result(handle)

    assert recorder.executed == ["a", "b", "b"], "resume retries the failed node"
    assert result.status == "succeeded"
    # Повтор узла виден в фактических offset'ах входа activity: 0, затем 1.
    assert offsets == [0, 1]
    # Журнал попытки ведёт activity; воркфлоу отчётов шага узла действия не шлёт.
    assert [(opened.node_id, opened.occurrence, opened.kind) for opened in recorder.opened] == [
        ("b", 1, "pause")
    ]
    assert [(item.wait_id, item.outcome) for item in recorder.completed_decisions] == [
        ("wait-b-1", "consumed")
    ]


@pytest.mark.asyncio(loop_scope="session")
async def test_pause_skip_walks_to_the_next_node(
    temporal_env: WorkflowEnvironment,
) -> None:
    graph = _graph(
        start="a",
        nodes=[
            _action("a"),
            _action("b", on_fail="pause"),
            _action("c"),
        ],
        edges=[
            {"from": "a", "to": "b"},
            {"from": "b", "to": "c"},
            {"from": "c", "to": None},
        ],
    )
    recorder = _Recorder()

    async with _run_scope(
        temporal_env,
        _request(graph),
        recorder,
        execute=_failing("b"),
        decisions=_DecisionScript(actions={"b": ["skip"]}),
    ) as handle:
        result = await _result(handle)

    assert recorder.executed == ["a", "b", "c"]
    assert _last_trace(result, "b").status == "skipped"
    assert result.status == "succeeded"


@pytest.mark.asyncio(loop_scope="session")
async def test_pause_cancel_compensates_and_marks_the_run_canceled(
    temporal_env: WorkflowEnvironment,
) -> None:
    graph = _graph(
        start="a",
        nodes=[_action("a"), _action("b", on_fail="pause")],
        edges=[{"from": "a", "to": "b"}, {"from": "b", "to": None}],
    )
    recorder = _Recorder()
    started = asyncio.Event()

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        if _node_of(request) == "a":
            return await _ok(request)
        started.set()
        message = "b failed"
        raise RuntimeError(message)

    async with _run_scope(temporal_env, _request(graph), recorder, execute=execute) as handle:
        await _checkpoint(handle, "paused")
        await handle.signal("cancel")
        result = await _result(handle)

    assert recorder.compensated == ["a"]
    assert result.status == "canceled"
    assert [report.status for report in recorder.reports] == ["running", "canceled"]
    assert recorder.finishes[-1].status == "canceled"
    assert [item.outcome for item in recorder.completed_decisions] == ["canceled"]


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("fail_canceled_report", [False, True])
async def test_cancel_signal_compensates_like_rollback(
    temporal_env: WorkflowEnvironment,
    fail_canceled_report: bool,
) -> None:
    """``cancel`` посреди нормального пути компенсирует сделанное как ``rollback``."""
    graph = _graph(
        start="a",
        nodes=[
            _action("a"),
            _action("b"),
            {"id": "waiting", "type": "wait", "until": "P1D"},
        ],
        edges=[
            {"from": "a", "to": "b"},
            {"from": "b", "to": "waiting"},
            {"from": "waiting", "to": None},
        ],
    )
    recorder = _Recorder(fail_canceled_report=fail_canceled_report)

    with temporal_env.auto_time_skipping_disabled():
        async with _run_scope(temporal_env, _request(graph), recorder) as handle:
            await _checkpoint(handle, "waiting")
            await handle.signal("cancel")
            result = await _result(handle)

    assert recorder.executed == ["a", "b"]
    assert recorder.compensated == ["b", "a"], "cancel compensates exactly like rollback"
    assert result.status == "canceled"
    canceled_attempts = 3 if fail_canceled_report else 1
    assert [report.status for report in recorder.reports] == ["running"] + [
        "canceled"
    ] * canceled_attempts
    assert len(recorder.finishes) == 1
    assert recorder.finishes[0].status == "canceled"
    assert recorder.finishes[0].error == recorder.reports[-1].error


@pytest.mark.asyncio(loop_scope="session")
async def test_cancel_reports_each_compensation_outcome_truthfully(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Cancel stops execution; every completed action gets its own honest undo result.

    One canceled run carries all three compensation outcomes at once: a successful
    undo, a failed undo, and an action with no declared undo (an irreversible
    effect). ``canceled`` must mean "execution stopped", never "everything was
    rolled back".
    """
    graph = _graph(
        start="a",
        nodes=[
            _action("a"),
            _action("b"),
            _action("c"),
            {"id": "waiting", "type": "wait", "until": "P1D"},
        ],
        edges=[
            {"from": "a", "to": "b"},
            {"from": "b", "to": "c"},
            {"from": "c", "to": "waiting"},
            {"from": "waiting", "to": None},
        ],
    )
    recorder = _Recorder()

    async def compensate(request: ExecuteActionInput) -> ExecuteActionResult:
        match _node_of(request):
            case "c":
                raise ApplicationError(
                    "Для действия не закреплена компенсация; откат не выполнен.",
                    type="CompensationUnavailable",
                    non_retryable=True,
                )
            case "b":
                message = "undo provider unavailable"
                raise ApplicationError(message, type="UndoUnavailable", non_retryable=True)
            case _:
                return await _ok_compensation(request)

    async def wait_for_checkpoint(handle: WorkflowHandle[RunTemplate, RunTemplateResult]) -> None:
        while await handle.query("current_checkpoint") != "waiting":
            pass

    with temporal_env.auto_time_skipping_disabled():
        async with _run_scope(
            temporal_env, _request(graph), recorder, compensate=compensate
        ) as handle:
            await asyncio.wait_for(wait_for_checkpoint(handle), timeout=_WORKFLOW_TIMEOUT_SECONDS)
            await handle.signal("cancel")
            result = await _result(handle)
            history = await handle.fetch_history()

    assert recorder.executed == ["a", "b", "c"]
    assert recorder.compensated == ["c", "b", "a"], "only completed actions, reverse order"
    assert result.status == "canceled"
    assert [report.status for report in recorder.reports] == ["running", "canceled"]
    assert recorder.finishes[-1].status == "canceled"
    assert recorder.reports[-1].error == recorder.finishes[-1].error
    assert "откат" not in (recorder.reports[-1].error or "").lower(), (
        "a canceled run never claims a full rollback"
    )

    compensation = [
        trace
        for trace in result.trace
        if trace.node_id in {"a", "b", "c"}
        and trace.detail is not None
        and trace.detail.startswith("компенсация ")
    ]
    assert [trace.node_id for trace in compensation] == ["c", "b", "a"]
    irreversible, failed_undo, undone = compensation
    irreversible_detail = irreversible.detail or ""
    failed_undo_detail = failed_undo.detail or ""
    assert irreversible.status == "failed"
    assert "CompensationUnavailable" in irreversible_detail
    assert "откат не выполнен" in irreversible_detail
    assert failed_undo.status == "failed"
    assert "UndoUnavailable" in failed_undo_detail
    assert undone.status == "compensated"
    assert undone.detail == "компенсация tests.a: undo ok"

    assert not any(
        event.HasField("workflow_execution_update_accepted_event_attributes")
        or event.HasField("workflow_execution_update_completed_event_attributes")
        for event in history.events
    )
    completed = [
        event.workflow_execution_completed_event_attributes
        for event in history.events
        if event.HasField("workflow_execution_completed_event_attributes")
    ]
    assert len(completed) == 1
    recorded_result = await DATA_CONVERTER.decode(completed[0].result.payloads, [RunTemplateResult])
    assert recorded_result == [result]

    before_replay = deepcopy(recorder)
    replayer = Replayer(workflows=[RunTemplate], data_converter=DATA_CONVERTER)
    replayed = await replayer.replay_workflow(history, raise_on_replay_failure=False)
    assert replayed.replay_failure is None, f"реплей истории упал: {replayed.replay_failure!r}"
    assert recorder == before_replay


@pytest.mark.asyncio(loop_scope="session")
async def test_approval_waits_for_the_api_decision(
    temporal_env: WorkflowEnvironment,
) -> None:
    graph = _graph(
        start="approve",
        nodes=[_approval("approve")],
        edges=[{"from": "approve", "to": None}],
    )
    recorder = _Recorder()

    async with _run_scope(
        temporal_env,
        _request(graph),
        recorder,
        decisions=_DecisionScript(actions={"approve": ["approve"]}),
    ) as handle:
        result = await _result(handle)

    assert result.status == "succeeded"
    assert [trace.status for trace in result.trace] == ["succeeded"]
    assert len(recorder.opened) == 1
    opening = recorder.opened[0]
    assert (opening.node_id, opening.occurrence, opening.kind) == ("approve", 1, "approval")
    assert opening.assignees == "ops"
    assert opening.timeout_seconds is None
    assert [(item.wait_id, item.outcome) for item in recorder.completed_decisions] == [
        ("wait-approve-1", "consumed")
    ]


@pytest.mark.asyncio(loop_scope="session")
async def test_approval_deadline_expiry_fails_without_advancing(
    temporal_env: WorkflowEnvironment,
) -> None:
    """The API owns the deadline; an expired wait is a truthful failed run."""
    graph = _graph(
        start="approve",
        nodes=[_approval("approve", timeout="PT1S")],
        edges=[{"from": "approve", "to": None}],
    )
    recorder = _Recorder()

    async with _run_scope(
        temporal_env,
        _request(graph),
        recorder,
        decisions=_DecisionScript(expired={"approve"}),
    ) as handle:
        result = await _result(handle)

    assert result.status == "failed"
    assert [trace.status for trace in result.trace] == ["failed"]
    assert result.trace[0].detail == "согласование не получено за PT1S"
    assert recorder.reports[-1].status == "failed"
    assert recorder.completed_decisions == []
    # The internal API stores whole seconds: the literal must cross the wire as an int.
    assert recorder.opened[0].timeout_seconds == 1
    assert type(recorder.opened[0].timeout_seconds) is float


@pytest.mark.asyncio(loop_scope="session")
async def test_approval_cancel_compensates_the_made_steps(
    temporal_env: WorkflowEnvironment,
) -> None:
    graph = _graph(
        start="a",
        nodes=[_action("a"), _approval("approve")],
        edges=[{"from": "a", "to": "approve"}, {"from": "approve", "to": None}],
    )
    recorder = _Recorder()
    started = asyncio.Event()

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        started.set()
        return await _ok(request)

    async with _run_scope(temporal_env, _request(graph), recorder, execute=execute) as handle:
        await _checkpoint(handle, "approve")
        await handle.signal("cancel")
        result = await _result(handle)

    assert recorder.executed == ["a"]
    assert recorder.compensated == ["a"]
    assert result.status == "canceled"

    assert recorder.finishes[-1].status == "canceled"
    assert [item.outcome for item in recorder.completed_decisions] == ["canceled"]


class _EchoInput(BaseModel):
    pass


class _EchoOutput(BaseModel):
    effect: str


@pytest.mark.asyncio(loop_scope="session")
async def test_run_compensation_calls_the_manifest_undo_with_its_own_key(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    calls: list[str] = []

    async def handler(ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
        calls.append(ctx.idempotency_key)
        return _EchoOutput(effect=ctx.idempotency_key)

    do = ActionSpec(
        name="tests.do", inputs=_EchoInput, outputs=_EchoOutput, handler=handler, undo="tests.undo"
    )
    undo = ActionSpec(name="tests.undo", inputs=_EchoInput, outputs=_EchoOutput, handler=handler)
    specs = {"tests.do": do, "tests.undo": undo}
    monkeypatch.setattr(template_activities, "find_action", lambda name, **_kwargs: specs[name])

    identity = step_idempotency_token(temporal_run_id="run-1", node_id="a", phase="compensation")
    result = await run_compensation(
        ExecuteActionInput(
            occurrence=1,
            node_id="a",
            action="tests.do",
            inputs={},
            pin=pin_for_spec(do),
            max_attempts=1,
        ),
        api_url=_API_URL,
        token=identity,
        internal_token=_TOKEN,
    )

    assert calls == [identity], "compensation has its own structured identity"
    assert result.detail.startswith("tests.undo:")


@pytest.mark.asyncio(loop_scope="session")
async def test_run_compensation_without_manifest_undo_does_nothing(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    async def handler(_ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
        message = "undo must not be called"
        raise AssertionError(message)

    do = ActionSpec(name="tests.do", inputs=_EchoInput, outputs=_EchoOutput, handler=handler)
    monkeypatch.setattr(template_activities, "find_action", lambda _name: do)

    request = ExecuteActionInput(
        occurrence=1,
        node_id="a",
        action="tests.do",
        inputs={},
        pin=pin_for_spec(do),
        max_attempts=1,
    )
    token = step_idempotency_token(temporal_run_id="run-1", node_id="a", phase="compensation")
    with pytest.raises(ApplicationError) as refusal:
        await run_compensation(
            request,
            api_url=_API_URL,
            token=token,
            internal_token=_TOKEN,
        )
    assert refusal.value.type == "CompensationUnavailable"

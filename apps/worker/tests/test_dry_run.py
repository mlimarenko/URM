"""Dry-run графа: то же ядро интерпретатора, но без побочных эффектов.

Проверяется наблюдаемый контракт URM-91: трасса несёт вычисленные входы
каждого узла, обработчики действий не вызываются (выход шага равен
``example_output`` манифеста), секреты не разрешаются, выражения считаются по
реальным переменным и форме, а ``example_output`` валидируется против
объявленных ``outputs``.

Путь через Temporal (``Replayer``) доказывает, что настоящий воркфлоу —
единственное ядро интерпретатора — реплеится детерминированно с узлами
retry, ``wait_condition`` и обеими ветвями условия.
"""

from __future__ import annotations

import json
from collections.abc import Callable
from datetime import UTC, datetime, timedelta
from functools import partial
from typing import Any
from unittest.mock import AsyncMock, MagicMock

import httpx
import pytest
from execution_fixtures import EMPTY_LAUNCH_FORM, manifest_from_test_specs
from pydantic import BaseModel, Field
from temporalio import activity
from temporalio.client import WorkflowHistory, WorkflowHistoryEventFilterType
from temporalio.testing import WorkflowEnvironment
from temporalio.worker import Replayer, Worker

from urm_worker import internal_api, template_activities
from urm_worker.config import WorkerConfig
from urm_worker.dry_run import DryRunOutcome, run_dry_run
from urm_worker.graph import ActionNode, Graph, InlineFormDefinition
from urm_worker.internal_api import InternalApiError
from urm_worker.plugins.actions import ActionSpec
from urm_worker.plugins.context import ActionContext, Secret, SecretRef
from urm_worker.run_contract import REPORT_RUN_ACTIVITY, DryRunResult, RunReport, RunStepsReport
from urm_worker.run_template import RunTemplate
from urm_worker.template_contract import (
    EXECUTE_ACTION_ACTIVITY,
    FINISH_TEMPLATE_RUN_ACTIVITY,
    ExecuteActionInput,
    ExecuteActionResult,
    FinishTemplateRun,
    RunTemplateInput,
    RunTemplateSnapshot,
    StepTrace,
    TemplateRunRequest,
)
from urm_worker.temporal import DATA_CONVERTER

_WORKFLOW_TIMEOUT_SECONDS = 20


def _graph(
    *,
    start: str,
    nodes: list[dict[str, Any]],
    edges: list[dict[str, Any]],
) -> Graph:
    return Graph.model_validate(
        {"schema_version": 1, "start": start, "nodes": nodes, "edges": edges}
    )


def _stub_spec(name: str) -> ActionSpec:
    """Манифест-заглушка для снимка: dry-run берёт действие своим ``find_action``."""
    if name == "tests.greet":
        return _greet_spec([])
    return ActionSpec(name=name, inputs=_OkIn, outputs=_OkOut, handler=_stub_handler)


def _stub_finder(spec: ActionSpec) -> Callable[..., ActionSpec]:
    """``find_action``-заглушка: принимает ``expected``, который шлёт dry-run.

    Боевой ``find_action`` теперь сверяет ``expected`` с замороженной
    идентичностью; заглушка обязана принять тот же keyword, иначе dry-run
    падает ``TypeError`` на тестовом пути.
    """

    def find(name: str, *, expected: object = None) -> ActionSpec:
        del name, expected
        return spec

    return find


async def _stub_handler(_ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
    return _OkOut(ok=True)


def _snapshot(graph: Graph, *, request_id: str) -> RunTemplateSnapshot:
    """Обязательный снимок заявки — тот же, что собирает дренаж."""
    return template_activities.build_snapshot(
        graph,
        template_run_request_id=request_id,
        execution_manifest=manifest_from_test_specs(graph, _stub_spec),
    )


def _request(
    graph: Graph,
    variables: dict[str, str] | None = None,
    *,
    run_id: str = "dry-1",
) -> RunTemplateInput:
    return RunTemplateInput(
        id=run_id,
        template_name="deploy",
        template_revision=1,
        snapshot=_snapshot(graph, request_id=run_id),
        variables=variables if variables is not None else {},
    )


class _GreetIn(BaseModel):
    name: str


class _GreetOut(BaseModel):
    greeting: str
    count: int


class _OkIn(BaseModel):
    pass


class _OkOut(BaseModel):
    ok: bool


def _greet_spec(calls: list[BaseModel]) -> ActionSpec:
    async def handler(_ctx: ActionContext, parsed: BaseModel) -> BaseModel:
        calls.append(parsed)
        return _GreetOut(greeting="from-handler", count=99)

    return ActionSpec(
        name="tests.greet",
        inputs=_GreetIn,
        outputs=_GreetOut,
        handler=handler,
        example_output={"greeting": "Hi jdoe", "count": 1},
    )


def _greet_graph() -> Graph:
    return _graph(
        start="greet",
        nodes=[
            {
                "id": "greet",
                "type": "action",
                "action": "tests.greet",
                "inputs": {"name": "{{ form.login }}"},
            },
        ],
        edges=[{"from": "greet", "to": None}],
    )


async def _no_secret(ref: SecretRef) -> Secret:
    message = f"секрет {ref!r} не должен разрешаться в dry-run"
    raise AssertionError(message)


@pytest.mark.asyncio
async def test_successful_preview_without_outputs_fails_closed(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    preview = AsyncMock(
        return_value=StepTrace(node_id="greet", node_type="action", status="succeeded")
    )
    monkeypatch.setattr("urm_worker.dry_run._preview_action", preview)

    outcome = await run_dry_run(_request(_greet_graph(), {"login": "jdoe"}))

    assert outcome.status == "failed"
    assert outcome.error == "successful action preview has no outputs"
    assert outcome.trace[-1].status == "failed"
    assert outcome.trace[-1].node_id == "greet"
    preview.assert_awaited_once()


@pytest.mark.asyncio
async def test_dry_run_retries_journal_delivery_before_finishing_request(  # noqa: PLR0915 — explicit retry event sequence
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    graph = _greet_graph()
    assert isinstance(graph.nodes[0], ActionNode)
    graph.nodes[0].inputs = {"name": "jdoe", "source": "directory"}
    graph.launch_form = InlineFormDefinition(kind="inline", schema=EMPTY_LAUNCH_FORM)
    calls: list[BaseModel] = []
    spec = _greet_spec(calls)
    request = TemplateRunRequest(
        id="dry-request",
        template_name="deploy",
        template_revision=1,
        body=graph.model_dump(),
        install_vars={},
        execution_manifest=manifest_from_test_specs(graph, lambda _name: spec),
        dry_run=True,
        temporal_run_id="dry-run-test",
    )
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "test-only")
    monkeypatch.setattr(
        template_activities, "run_dry_run", partial(run_dry_run, find_action=_stub_finder(spec))
    )
    pending = AsyncMock(return_value=[request])
    frozen: dict[str, Any] = {}

    async def freeze(_id: str, proposal: DryRunResult, **_kwargs: object) -> DryRunResult:
        frozen.update(proposal.model_dump(mode="json"))
        return DryRunResult.model_validate(frozen)

    monkeypatch.setattr(template_activities, "freeze_dry_run_result", freeze)
    monkeypatch.setattr(template_activities, "list_pending_template_runs", pending)
    events: list[str] = []
    saved_trace: list[RunStepsReport] = []
    reports: list[RunReport] = []
    source = AsyncMock(side_effect=[{"host": "original"}, RuntimeError("source deleted")])
    monkeypatch.setattr(template_activities, "_source_config_resolver", lambda **_kwargs: source)

    async def report(report_: RunReport, **_kwargs: object) -> None:
        assert report_.status == "succeeded"
        reports.append(report_)
        assert report_.template_run_request_id == request.id
        assert report_.temporal_workflow_id == "dry-run/dry-run-test"
        events.append("run saved")

    async def journal(trace: RunStepsReport, **_kwargs: object) -> None:
        events.append("journal attempted")
        if events.count("journal attempted") == 1:
            raise InternalApiError("journal unavailable")
        saved_trace.append(trace)
        events.append("trace saved")

    async def finish(request_id: str, **kwargs: object) -> None:
        assert request_id == request.id
        assert kwargs["status"] == "succeeded"
        assert len(saved_trace) == 1
        events.append("finished")

    monkeypatch.setattr(template_activities, "report_run", report)
    monkeypatch.setattr(template_activities, "report_run_steps", journal)
    finished = AsyncMock(side_effect=finish)
    monkeypatch.setattr(template_activities, "mark_template_run_finished", finished)
    client = MagicMock()
    config = WorkerConfig(health_listen="127.0.0.1:0")

    first = await template_activities.start_pending_template_runs(client, config)
    assert first.failed == 1
    assert first.started == 0
    finished.assert_not_awaited()
    assert saved_trace == []

    pending.return_value = [
        TemplateRunRequest.model_validate({**request.model_dump(), "dry_result": frozen})
    ]
    second = await template_activities.start_pending_template_runs(client, config)
    assert second.started == 1
    assert second.failed == 0
    finished.assert_awaited_once()
    assert events == [
        "run saved",
        "journal attempted",
        "run saved",
        "journal attempted",
        "trace saved",
        "finished",
    ]
    assert saved_trace[0].temporal_run_id == request.temporal_run_id
    assert [step.node_id for step in saved_trace[0].steps] == ["greet"]
    assert saved_trace[0].steps[0].outputs == {"greeting": "Hi jdoe", "count": 1}
    client.start_workflow.assert_not_called()
    assert calls == [], "retry must not invoke the external action handler"
    assert reports[0] == reports[1]
    assert source.await_count == 1


@pytest.mark.asyncio
@pytest.mark.parametrize("failure", ["ack", "open", "close", "finish"])
@pytest.mark.parametrize("source_failure", [False, True])
async def test_frozen_result_survives_restart_and_partial_delivery(  # noqa: PLR0915 — stateful API fault sequence
    monkeypatch: pytest.MonkeyPatch,
    failure: str,
    caplog: pytest.LogCaptureFixture,
    *,
    source_failure: bool,
) -> None:
    graph = _greet_graph()
    assert isinstance(graph.nodes[0], ActionNode)
    graph.nodes[0].inputs = {"name": "jdoe", "source": "directory"}
    graph.launch_form = InlineFormDefinition(kind="inline", schema=EMPTY_LAUNCH_FORM)
    spec = _greet_spec([])
    pending = TemplateRunRequest(
        id="request",
        template_name="deploy",
        template_revision=1,
        body=graph.model_dump(),
        install_vars={},
        dry_run=True,
        temporal_run_id="run",
        execution_manifest=manifest_from_test_specs(graph, lambda _n: spec),
    ).model_dump(mode="json")
    stored: dict[str, Any] = {}
    sent: dict[str, list[dict[str, Any]]] = {}
    failed = False
    finished = False

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal failed, finished
        path = request.url.path
        if path.endswith("/pending"):
            return httpx.Response(
                200, json={"requests": [{**pending, "dry_result": stored or None}]}
            )
        body = json.loads(request.content)
        sent.setdefault(path, []).append(body)
        if path.endswith("/dry-result"):
            stored.update(body)
            # The API, not the proposal, owns canonical timestamps.
            canonical = DryRunResult.model_validate(stored)
            canonical.run.started_at += timedelta(microseconds=42)
            canonical.steps.steps[0].started_at += timedelta(microseconds=42)
            canonical.steps.steps[0].finished_at = canonical.steps.steps[0].started_at
            stored.update(canonical.model_dump(mode="json"))
            if failure == "ack" and not failed:
                failed = True
                raise httpx.ReadError("ACK lost after commit")
            return httpx.Response(200, json=stored)
        fail_here = (
            (failure == "open" and path.endswith("/journal/open"))
            or (failure == "close" and path.endswith("/close"))
            or (failure == "finish" and path.endswith("/finished"))
        )
        if fail_here and not failed:
            failed = True
            return httpx.Response(503)
        if path.endswith("/journal/open"):
            return httpx.Response(
                200,
                json={
                    "step_id": "step",
                    "attempt_id": "attempt",
                    "next_seq": 1,
                    "next_invocation": 1,
                    "artifact_bytes": 0,
                },
            )
        if path.endswith("/finished"):
            finished = True
        return httpx.Response(204)

    transport = httpx.MockTransport(handler)
    for name in (
        "list_pending_template_runs",
        "freeze_dry_run_result",
        "report_run",
        "report_run_steps",
        "mark_template_run_finished",
    ):
        monkeypatch.setattr(
            template_activities, name, partial(getattr(internal_api, name), transport=transport)
        )
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "fixture")
    monkeypatch.setattr(
        template_activities, "run_dry_run", partial(run_dry_run, find_action=_stub_finder(spec))
    )
    source = AsyncMock(return_value={"host": "original"})
    if source_failure:
        source.side_effect = RuntimeError("raw-canary")
    monkeypatch.setattr(template_activities, "_source_config_resolver", lambda **_kw: source)
    config = WorkerConfig(health_listen="127.0.0.1:0")
    first = await template_activities.start_pending_template_runs(MagicMock(), config)
    assert first.failed == 1
    assert stored
    assert not finished
    # Accepted inputs remain intact; delivery must not rebuild or execute them again.
    monkeypatch.setattr(
        template_activities,
        "build_snapshot",
        MagicMock(side_effect=AssertionError("no snapshot reads")),
    )
    monkeypatch.setattr(
        template_activities,
        "validate_launch_variables",
        MagicMock(side_effect=AssertionError("no variable reads")),
    )
    monkeypatch.setattr(
        template_activities,
        "run_dry_run",
        AsyncMock(side_effect=AssertionError("no interpreter replay")),
    )
    second = await template_activities.start_pending_template_runs(MagicMock(), config)
    assert second.started == (0 if source_failure else 1)
    assert second.failed == (1 if source_failure else 0)
    assert finished
    source.assert_awaited_once_with("directory")
    assert len(sent["/internal/template-runs/request/dry-result"]) == 1
    assert all(report == stored["run"] for report in sent["/internal/runs"])
    assert "raw-canary" not in json.dumps(sent) + json.dumps(stored) + caplog.text
    assert stored["run"]["error"] == ("Dry run failed" if source_failure else None)
    assert stored["steps"]["steps"][0]["detail"] == (
        "Dry run step failed" if source_failure else "Dry run step completed"
    )
    for path, payloads in sent.items():
        if path.endswith(("/journal/open", "/close")):
            assert all(payload == payloads[0] for payload in payloads)


@pytest.mark.asyncio
@pytest.mark.parametrize("rejection", ["graph", "pins"])
async def test_rejected_dry_run_freezes_safe_empty_result(
    monkeypatch: pytest.MonkeyPatch, rejection: str, caplog: pytest.LogCaptureFixture
) -> None:
    request = TemplateRunRequest(
        id="rejected",
        template_name="deploy",
        template_revision=1,
        body={"raw_password": "raw-canary"}
        if rejection == "graph"
        else _greet_graph().model_dump(),
        install_vars={},
        dry_run=True,
        temporal_run_id="run",
        execution_manifest=manifest_from_test_specs(_greet_graph(), _stub_spec).model_copy(
            update={"actions": []} if rejection == "pins" else {}
        ),
    )
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "fixture")
    monkeypatch.setattr(
        template_activities, "list_pending_template_runs", AsyncMock(return_value=[request])
    )
    staged: list[DryRunResult] = []

    async def freeze(_id: str, proposal: DryRunResult, **_kw: object) -> DryRunResult:
        staged.append(proposal)
        return proposal.model_copy(deep=True)

    monkeypatch.setattr(template_activities, "freeze_dry_run_result", freeze)
    report, steps, finish = AsyncMock(), AsyncMock(), AsyncMock()
    monkeypatch.setattr(template_activities, "report_run", report)
    monkeypatch.setattr(template_activities, "report_run_steps", steps)
    monkeypatch.setattr(template_activities, "mark_template_run_finished", finish)
    result = await template_activities.start_pending_template_runs(
        MagicMock(), WorkerConfig(health_listen="127.0.0.1:0")
    )
    assert result.failed == 1
    assert staged[0].run.error == "Dry run failed"
    assert staged[0].steps.steps == []
    assert "raw-canary" not in staged[0].model_dump_json() + caplog.text
    report.assert_awaited_once_with(
        staged[0].run, api_url="http://api:8080/", internal_token="fixture"
    )
    steps.assert_awaited_once()
    finish.assert_awaited_once()


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "response", [httpx.Response(503), httpx.Response(200, json={"invalid": True})]
)
async def test_freeze_failure_never_reports_or_finishes(
    monkeypatch: pytest.MonkeyPatch, response: httpx.Response
) -> None:
    request = TemplateRunRequest(
        id="not/staged",
        template_name="deploy",
        template_revision=1,
        body={},
        install_vars={},
        execution_manifest=manifest_from_test_specs(_greet_graph(), _stub_spec),
        dry_run=True,
        temporal_run_id="run",
    )
    paths: list[str] = []

    def handler(http_request: httpx.Request) -> httpx.Response:
        paths.append(http_request.url.raw_path.decode())
        return response

    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "fixture")
    monkeypatch.setattr(
        template_activities, "list_pending_template_runs", AsyncMock(return_value=[request])
    )
    monkeypatch.setattr(
        template_activities,
        "freeze_dry_run_result",
        partial(internal_api.freeze_dry_run_result, transport=httpx.MockTransport(handler)),
    )
    report, steps, finish = AsyncMock(), AsyncMock(), AsyncMock()
    monkeypatch.setattr(template_activities, "report_run", report)
    monkeypatch.setattr(template_activities, "report_run_steps", steps)
    monkeypatch.setattr(template_activities, "mark_template_run_finished", finish)
    result = await template_activities.start_pending_template_runs(
        MagicMock(), WorkerConfig(health_listen="127.0.0.1:0")
    )
    assert result.failed == 1
    assert paths == ["/internal/template-runs/not%2Fstaged/dry-result"]
    report.assert_not_awaited()
    steps.assert_not_awaited()
    finish.assert_not_awaited()


def test_frozen_step_payload_redacts_nested_nonaction_values() -> None:
    graph = _graph(
        start="set",
        nodes=[{"id": "set", "type": "set", "values": {"x": 1}}],
        edges=[{"from": "set", "to": None}],
    )
    outcome = DryRunOutcome(
        "failed",
        [
            StepTrace(
                node_id="set",
                node_type="set",
                status="failed",
                detail="raw-canary",
                inputs={
                    "safe": [1, {"password": "raw-canary"}],
                    "reference": "secret://raw-canary",
                },
                outputs={"safe": {"count": 2, "token": "raw-canary"}},
            )
        ],
        "raw-canary",
    )
    steps = template_activities._dry_run_steps(outcome, graph)
    assert steps[0].detail == "Dry run step failed"
    assert steps[0].inputs == {"safe": "[redacted]", "reference": "[redacted]"}
    assert steps[0].outputs == {"safe": "[redacted]"}
    assert "raw-canary" not in steps[0].model_dump_json()


@pytest.mark.asyncio
async def test_freeze_transport_preserves_safe_action_data_not_schema_secrets(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    class Input(BaseModel):
        phrase: str = Field(json_schema_extra={"writeOnly": True})
        count: int

    class Output(BaseModel):
        phrase: str = Field(json_schema_extra={"format": "password"})
        count: int

    spec = ActionSpec(
        name="tests.masked",
        inputs=Input,
        outputs=Output,
        handler=_stub_handler,
        example_output={"phrase": "raw-canary", "count": 3},
    )
    graph = _graph(
        start="masked",
        nodes=[
            {
                "id": "masked",
                "type": "action",
                "action": spec.name,
                "inputs": {"phrase": "raw-canary", "count": 2},
            },
        ],
        edges=[{"from": "masked", "to": None}],
    )
    graph.launch_form = InlineFormDefinition(kind="inline", schema=EMPTY_LAUNCH_FORM)
    request = TemplateRunRequest(
        id="masked",
        template_name="deploy",
        template_revision=1,
        body=graph.model_dump(),
        install_vars={},
        dry_run=True,
        temporal_run_id="run",
        execution_manifest=manifest_from_test_specs(graph, lambda _n: spec),
    )
    monkeypatch.setattr(
        template_activities, "run_dry_run", partial(run_dry_run, find_action=_stub_finder(spec))
    )
    proposal = await template_activities._compute_dry_run_result(
        request, WorkerConfig(health_listen="127.0.0.1:0"), "fixture"
    )
    sent: list[str] = []

    def handler(http_request: httpx.Request) -> httpx.Response:
        sent.append(http_request.content.decode())
        return httpx.Response(200, json=json.loads(http_request.content))

    frozen = await internal_api.freeze_dry_run_result(
        request.id,
        proposal,
        api_url="http://fixture.invalid",
        internal_token="fixture",
        transport=httpx.MockTransport(handler),
    )
    assert frozen.run.status == "succeeded"
    assert frozen.steps.steps[0].inputs == {"phrase": "[redacted]", "count": 2}
    assert frozen.steps.steps[0].outputs == {"phrase": "[redacted]", "count": 3}
    assert "raw-canary" not in "".join(sent) + frozen.model_dump_json() + caplog.text


@pytest.mark.asyncio
async def test_invoke_in_dry_run_returns_example_output_without_the_handler() -> None:
    """Единственная точка подстановки: ``ActionSpec.invoke(dry_run=True)``.

    Обработчик не вызывается, а возвращается провалидированный
    ``example_output`` — и для действия, и для его ``undo``, которые идут через
    тот же ``invoke``.
    """
    calls: list[BaseModel] = []
    spec = _greet_spec(calls)
    ctx = ActionContext(secret_resolver=_no_secret)

    result = await spec.invoke(ctx, {"name": "jdoe"}, dry_run=True)

    assert result == _GreetOut(greeting="Hi jdoe", count=1)
    assert calls == []


@pytest.mark.asyncio
async def test_invoke_in_dry_run_rejects_an_example_that_violates_outputs() -> None:
    """``example_output`` проверяется схемой ``outputs`` там же, где подставляется."""
    calls: list[BaseModel] = []
    spec = _greet_spec(calls)
    invalid = ActionSpec(
        name=spec.name,
        inputs=spec.inputs,
        outputs=spec.outputs,
        handler=spec.handler,
        example_output={"greeting": "Hi jdoe"},
    )
    ctx = ActionContext(secret_resolver=_no_secret)

    with pytest.raises(ValueError, match="example_output"):
        await invalid.invoke(ctx, {"name": "jdoe"}, dry_run=True)

    assert calls == []


@pytest.mark.asyncio
async def test_trace_carries_computed_inputs_and_example_output() -> None:
    """Трасса dry-run: входы узла вычислены выражением, выход — ``example_output``."""
    calls: list[BaseModel] = []
    spec = _greet_spec(calls)

    outcome = await run_dry_run(
        _request(_greet_graph(), {"login": "jdoe"}),
        find_action=_stub_finder(spec),
    )

    assert outcome.status == "succeeded"
    assert outcome.error is None
    assert [step.node_id for step in outcome.trace] == ["greet"]
    assert outcome.trace[0].inputs == {"name": "jdoe"}
    assert outcome.trace[0].outputs == {"greeting": "Hi jdoe", "count": 1}
    assert calls == [], "обработчик действия не должен вызываться в dry-run"


@pytest.mark.asyncio
async def test_trace_keeps_graph_order_not_alphabetical() -> None:
    """Трасса идёт по рёбрам графа, а не по алфавиту id.

    ``zebra`` объявлен первым и предшествует ``alpha``; API читает ``run_step``
    по ``started_at, name``, поэтому равные времена отсортировали бы ``alpha``
    первым. Раньше это проверял API-тест планировщика; планирование перешло к
    ядру интерпретатора, и свойство переехало сюда.
    """
    spec = ActionSpec(
        name="tests.ordered",
        inputs=_OkIn,
        outputs=_OkOut,
        handler=_stub_handler,
        example_output={"ok": True},
    )
    graph = _graph(
        start="zebra",
        nodes=[
            {"id": "zebra", "type": "action", "action": "tests.ordered", "inputs": {}},
            {"id": "alpha", "type": "action", "action": "tests.ordered", "inputs": {}},
        ],
        edges=[
            {"from": "zebra", "to": "alpha"},
            {"from": "alpha", "to": None},
        ],
    )

    outcome = await run_dry_run(_request(graph), find_action=_stub_finder(spec))

    assert outcome.status == "succeeded"
    assert [step.node_id for step in outcome.trace] == ["zebra", "alpha"]


@pytest.mark.asyncio
async def test_handlers_are_never_called_and_secrets_never_resolved() -> None:
    """``ctx.secret`` не вызывается и обработчик не выполняется."""
    resolved: list[object] = []
    calls: list[ActionContext] = []

    async def handler(ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
        calls.append(ctx)
        await ctx.secret(SecretRef("bind-password"))
        return _OkOut(ok=True)

    spec = ActionSpec(
        name="tests.secret",
        inputs=_OkIn,
        outputs=_OkOut,
        handler=handler,
        example_output={"ok": True},
    )
    graph = _graph(
        start="secret",
        nodes=[
            {"id": "secret", "type": "action", "action": "tests.secret", "inputs": {}},
        ],
        edges=[{"from": "secret", "to": None}],
    )

    outcome = await run_dry_run(_request(graph), find_action=_stub_finder(spec))

    assert outcome.status == "succeeded"
    assert outcome.trace[0].outputs == {"ok": True}
    assert calls == []
    assert resolved == []


@pytest.mark.asyncio
async def test_expressions_are_evaluated_against_vars_and_form() -> None:
    """Условие и входы считаются по форме запуска и опубликованным ``set`` vars."""
    calls: list[BaseModel] = []
    spec = _greet_spec(calls)
    graph = _graph(
        start="assign",
        nodes=[
            {"id": "assign", "type": "set", "values": {"x": "{{ form.login | upper }}"}},
            {"id": "gate", "type": "condition"},
            {
                "id": "yes",
                "type": "action",
                "action": "tests.greet",
                "inputs": {"name": "{{ vars.x }}"},
            },
            {"id": "no", "type": "action", "action": "tests.greet", "inputs": {"name": "nobody"}},
        ],
        edges=[
            {"from": "assign", "to": "gate"},
            {"from": "gate", "to": "yes", "when": "vars.x == 'JDOE'"},
            {"from": "gate", "to": "no"},
            {"from": "yes", "to": None},
            {"from": "no", "to": None},
        ],
    )

    outcome = await run_dry_run(_request(graph, {"login": "jdoe"}), find_action=_stub_finder(spec))

    rendered = {step.node_id: step.inputs for step in outcome.trace}
    assert rendered["yes"] == {"name": "JDOE"}
    assert "no" not in rendered
    assert outcome.trace[0].inputs == {"x": "[redacted]"}


@pytest.mark.asyncio
async def test_example_output_is_validated_against_the_outputs_schema() -> None:
    """``example_output`` без обязательного поля — отказ, а не трасса с ложью."""
    calls: list[BaseModel] = []

    async def handler(_ctx: ActionContext, parsed: BaseModel) -> BaseModel:
        calls.append(parsed)
        return _GreetOut(greeting="from-handler", count=99)

    spec = ActionSpec(
        name="tests.greet",
        inputs=_GreetIn,
        outputs=_GreetOut,
        handler=handler,
        example_output={"greeting": "Hi jdoe"},  # count отсутствует
    )

    outcome = await run_dry_run(
        _request(_greet_graph(), {"login": "jdoe"}),
        find_action=_stub_finder(spec),
    )

    assert outcome.status == "failed"
    assert outcome.error is not None
    assert "tests.greet" in outcome.error
    assert "example_output" in outcome.error
    assert outcome.trace[-1].status == "failed"
    assert calls == []


@pytest.mark.asyncio
async def test_an_action_without_example_output_fails_the_dry_run() -> None:
    """Действие без объявленного примера выхода не выдаёт трассу-обманку."""
    calls: list[BaseModel] = []
    spec = _greet_spec(calls)
    spec_no_example = ActionSpec(
        name=spec.name,
        inputs=spec.inputs,
        outputs=spec.outputs,
        handler=spec.handler,
        example_output=None,
    )

    outcome = await run_dry_run(
        _request(_greet_graph(), {"login": "jdoe"}),
        find_action=_stub_finder(spec_no_example),
    )

    assert outcome.status == "failed"
    assert outcome.error is not None
    assert "example_output" in outcome.error
    assert calls == []


#: Граф реплея: retry у действия, ``wait_condition`` у согласования и обе ветви
#: условия — весь набор узлов, который обязано пережить ядро интерпретатора.
_REPLAY_GRAPH: dict[str, Any] = {
    "schema_version": 1,
    "start": "once",
    "nodes": [
        {
            "id": "once",
            "type": "action",
            "action": "tests.once",
            "inputs": {},
            "retry": {"attempts": 2},
        },
        {"id": "gate", "type": "condition"},
        {
            "id": "approve",
            "type": "approval",
            "assignees": "{{ form.approver }}",
            "timeout": "PT1H",
        },
        {"id": "skip_branch", "type": "action", "action": "tests.skip", "inputs": {}},
    ],
    "edges": [
        {"from": "once", "to": "gate"},
        {"from": "gate", "to": "approve", "when": "form.flag"},
        {"from": "gate", "to": "skip_branch"},
        {"from": "approve", "to": None},
        {"from": "skip_branch", "to": None},
    ],
}


async def _record_history(
    temporal_env: WorkflowEnvironment,
) -> WorkflowHistory:
    """Записать настоящую историю ``RunTemplate`` с фиктивными activities."""
    task_queue = "urm-dry-run-replay"

    @activity.defn(name=EXECUTE_ACTION_ACTIVITY)
    async def execute_action(_request: ExecuteActionInput) -> ExecuteActionResult:
        return ExecuteActionResult(detail="ok", outputs={})

    @activity.defn(name=REPORT_RUN_ACTIVITY)
    async def report_run(_report: RunReport) -> None:
        return None

    @activity.defn(name=FINISH_TEMPLATE_RUN_ACTIVITY)
    async def finish_run(_finish: FinishTemplateRun) -> None:
        return None

    graph = Graph.model_validate(_REPLAY_GRAPH)
    request = RunTemplateInput(
        id="replay-1",
        template_name="deploy",
        template_revision=1,
        snapshot=_snapshot(graph, request_id="replay-1"),
        variables={"flag": True, "approver": "jdoe"},
    )
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[RunTemplate],
        activities=[execute_action, report_run, finish_run],
    ):
        handle = await temporal_env.client.start_workflow(
            RunTemplate.run,
            request,
            id="template-run-replay-1",
            task_queue=task_queue,
        )
        await handle.result()
        return await handle.fetch_history(
            event_filter_type=WorkflowHistoryEventFilterType.ALL_EVENT
        )


@pytest.mark.asyncio(loop_scope="session")
async def test_recorded_run_replays_through_the_interpreter_core(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Ядро интерпретатора детерминировано: записанная история реплеится без
    недетерминизма — с retry действия и ``wait_condition`` согласования.

    Тот же ``RunTemplate`` — единственный путь исполнения графа; dry-run лишь
    подставляет выход действия, поэтому доказательство детерминизма ядра нужно
    и для него.
    """
    history = await _record_history(temporal_env)

    replayer = Replayer(workflows=[RunTemplate], data_converter=DATA_CONVERTER)
    result = await replayer.replay_workflow(history, raise_on_replay_failure=False)

    assert result.replay_failure is None, f"реплей ядра упал: {result.replay_failure!r}"


def test_dry_run_outcome_timestamps_are_utc() -> None:
    """Итог dry-run не выдумывает локальное время: пара меток — UTC."""
    outcome = DryRunOutcome(
        status="succeeded",
        trace=[],
        started_at=datetime(2026, 1, 1, tzinfo=UTC),
        finished_at=datetime(2026, 1, 1, 0, 0, 1, tzinfo=UTC),
    )

    assert outcome.started_at.tzinfo is UTC
    assert outcome.finished_at is not None
    assert outcome.finished_at >= outcome.started_at


class _FieldOut(BaseModel):
    """Output fields deliberately named like ``dict`` members."""

    items: list[str]
    get: str


class _FieldIn(BaseModel):
    items: list[str]
    get: str
    answer: str
    foo: str


def _field_spec(name: str) -> ActionSpec:
    if name == "tests.produce":
        return ActionSpec(
            name=name,
            inputs=_OkIn,
            outputs=_FieldOut,
            handler=_stub_handler,
            example_output={"items": ["a", "b"], "get": "G"},
        )
    return ActionSpec(
        name=name,
        inputs=_FieldIn,
        outputs=_OkOut,
        handler=_stub_handler,
        example_output={"ok": True},
    )


def _field_finder(name: str, *, expected: object = None) -> ActionSpec:
    del expected
    return _field_spec(name)


@pytest.mark.asyncio
async def test_namespace_fields_win_over_mapping_methods() -> None:
    """Declared fields resolve by name; ``items``/``get`` never mean dict methods.

    The form and step-output namespaces are plain dictionaries, so a field named
    ``items`` must read the declared list and ``get`` the declared value, not
    ``dict.items``/``dict.get``; a legal underscore-prefixed field ``_answer``
    still resolves through the item protocol.
    """
    graph = _graph(
        start="produce",
        nodes=[
            {"id": "produce", "type": "action", "action": "tests.produce", "inputs": {}},
            {
                "id": "echo",
                "type": "action",
                "action": "tests.echo",
                "inputs": {
                    "items": "{{ steps.produce.output.items }}",
                    "get": "{{ form.get }}",
                    "answer": "{{ form._answer }}",
                    "foo": "{{ vars.foo }}",
                },
            },
        ],
        edges=[{"from": "produce", "to": "echo"}, {"from": "echo", "to": None}],
    )
    request = RunTemplateInput(
        id="field-lookup",
        template_name="deploy",
        template_revision=1,
        snapshot=template_activities.build_snapshot(
            graph,
            template_run_request_id="field-lookup",
            execution_manifest=manifest_from_test_specs(graph, _field_spec),
            install_vars={"foo": "S"},
        ),
        variables={"get": "G", "_answer": "A", "foo": "F"},
    )

    outcome = await run_dry_run(request, find_action=_field_finder)

    assert outcome.status == "succeeded", outcome.error
    assert outcome.trace[1].inputs == {
        "items": ["a", "b"],
        "get": "G",
        "answer": "A",
        "foo": "S",
    }

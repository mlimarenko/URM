"""Canonical snapshot execution and current-history replay on the Temporal test server."""

from __future__ import annotations

import asyncio
import uuid
from collections.abc import Callable
from dataclasses import dataclass, field
from typing import Any

import pytest
from execution_fixtures import manifest_from_test_specs
from pydantic import BaseModel, ValidationError
from temporalio import activity
from temporalio.client import WorkflowHistory
from temporalio.testing import WorkflowEnvironment
from temporalio.worker import Replayer, Worker

from urm_worker import expressions, template_activities, template_contract
from urm_worker.graph import (
    Graph,
)
from urm_worker.plugins import ActionContext, ActionSpec
from urm_worker.run_contract import REPORT_RUN_ACTIVITY, RunReport
from urm_worker.run_template import RunTemplate
from urm_worker.template_contract import (
    EXECUTE_ACTION_ACTIVITY,
    FINISH_TEMPLATE_RUN_ACTIVITY,
    ExecuteActionInput,
    ExecuteActionResult,
    FinishTemplateRun,
    PinnedExecutionManifest,
    RunTemplateInput,
)
from urm_worker.temporal import DATA_CONVERTER

_WORKFLOW_TIMEOUT_SECONDS = 20
_REQUEST_ID = "11111111-1111-4111-8111-111111111111"


def _graph(*, inputs: dict[str, Any] | None = None) -> Graph:
    return Graph.model_validate(
        {
            "schema_version": 1,
            "start": "first",
            "nodes": [
                {
                    "id": "first",
                    "type": "action",
                    "action": "tests.first",
                    "inputs": inputs if inputs is not None else {},
                },
            ],
            "edges": [{"from": "first", "to": None}],
        }
    )


class _StubInput(BaseModel):
    pass


class _StubOutput(BaseModel):
    value: str = ""


async def _stub_handler(_ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
    return _StubOutput()


def _resolver(*, undo: str | None = None) -> Callable[[str], ActionSpec]:
    """Резолвер действия-заглушки: имя и ``undo`` задаёт тест."""

    def resolve(name: str) -> ActionSpec:
        return ActionSpec(
            name=name, inputs=_StubInput, outputs=_StubOutput, handler=_stub_handler, undo=undo
        )

    return resolve


def _input(
    graph: Graph,
    *,
    run_id: str = "run-1",
    variables: dict[str, str] | None = None,
    install_vars: dict[str, Any] | None = None,
) -> RunTemplateInput:
    snapshot = template_activities.build_snapshot(
        graph,
        template_run_request_id=run_id,
        install_vars=install_vars,
        execution_manifest=manifest_from_test_specs(graph, _resolver()),
    )
    return RunTemplateInput(
        id=run_id,
        template_name="deploy",
        template_revision=1,
        snapshot=snapshot,
        variables=variables if variables is not None else {},
    )


@dataclass
class _Recorder:
    executed: list[str] = field(default_factory=list)
    action_inputs: list[dict[str, Any]] = field(default_factory=list)
    reports: list[RunReport] = field(default_factory=list)
    finishes: list[FinishTemplateRun] = field(default_factory=list)


def _stub_activities(recorder: _Recorder) -> list[Callable[..., Any]]:
    @activity.defn(name=EXECUTE_ACTION_ACTIVITY)
    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        recorder.executed.append(request.node_id or "")
        recorder.action_inputs.append(dict(request.inputs))
        return ExecuteActionResult(detail=f"{request.action}: ok", outputs={})

    @activity.defn(name=REPORT_RUN_ACTIVITY)
    async def report_run(report: RunReport) -> None:
        recorder.reports.append(report)

    @activity.defn(name=FINISH_TEMPLATE_RUN_ACTIVITY)
    async def finish(finish: FinishTemplateRun) -> None:
        recorder.finishes.append(finish)

    return [execute, report_run, finish]


async def _record_history(
    temporal_env: WorkflowEnvironment,
    request: RunTemplateInput,
    recorder: _Recorder,
) -> WorkflowHistory:
    """Исполнить прогон и вернуть его историю для реплея."""
    task_queue = f"urm-run-template-replay-{uuid.uuid4()}"
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[RunTemplate],
        activities=_stub_activities(recorder),
    ):
        handle = await temporal_env.client.start_workflow(
            RunTemplate.run,
            request,
            id=f"template-run-{uuid.uuid4()}",
            task_queue=task_queue,
        )
        await asyncio.wait_for(handle.result(), timeout=_WORKFLOW_TIMEOUT_SECONDS)
    return await handle.fetch_history()


def test_a_run_without_a_snapshot_is_rejected() -> None:
    """Снимок — обязательный вход: прогон с голым ``graph`` не собирается.

    До выката снимка поле ``snapshot`` не существовало, а ``graph`` было
    обязательным; тест падал на ``pytest.raises``, потому что вход собирался.
    """
    payload = {
        "id": "run-1",
        "template_name": "deploy",
        "template_revision": 1,
        "graph": _graph().model_dump(),
        "variables": {},
    }
    with pytest.raises(ValidationError):
        RunTemplateInput.model_validate(payload)


def test_a_snapshot_from_another_request_is_rejected() -> None:
    payload = _input(_graph()).model_dump(mode="json")
    payload["snapshot"]["template_run_request_id"] = "another-request"

    with pytest.raises(ValidationError, match="another request"):
        RunTemplateInput.model_validate(payload)


@pytest.mark.parametrize("field", ["template_run_request_id", "execution_manifest"])
def test_incomplete_snapshot_is_rejected(field: str) -> None:
    payload = _input(_graph()).model_dump(mode="json")
    del payload["snapshot"][field]

    with pytest.raises(ValidationError):
        RunTemplateInput.model_validate(payload)


@pytest.mark.parametrize(
    "field", ["launch_form", "late_forms", "launch_form_origin", "late_form_origins"]
)
def test_manifest_requires_explicit_form_pins(field: str) -> None:
    payload = _input(_graph()).model_dump(mode="json")
    del payload["snapshot"]["execution_manifest"][field]

    with pytest.raises(ValidationError):
        RunTemplateInput.model_validate(payload)


def test_unavailable_manifest_is_rejected() -> None:
    payload = _input(_graph()).model_dump(mode="json")
    payload["snapshot"]["execution_manifest"] = {"state": "unavailable"}

    with pytest.raises(ValidationError):
        RunTemplateInput.model_validate(payload)


def test_snapshot_carries_request_identity_and_frozen_execution() -> None:
    """The snapshot freezes request provenance, graph, executable pins, engine and vars."""
    snapshot = template_activities.build_snapshot(
        _graph(),
        template_run_request_id=_REQUEST_ID,
        install_vars={"directory": {"source": "corp"}},
        execution_manifest=manifest_from_test_specs(_graph(), _resolver(undo="tests.first.undo")),
    )

    assert snapshot.template_run_request_id == _REQUEST_ID
    assert snapshot.graph == _graph()
    assert isinstance(snapshot.execution_manifest, PinnedExecutionManifest)
    assert [pin.name for pin in snapshot.execution_manifest.actions] == ["tests.first"]
    undo = snapshot.execution_manifest.actions[0].undo
    assert undo is not None
    assert undo.name == "tests.first.undo"
    assert snapshot.execution_manifest.actions[0].inputs_schema == _StubInput.model_json_schema()
    assert snapshot.execution_manifest.actions[0].outputs_schema == _StubOutput.model_json_schema()
    assert snapshot.expression_engine.version == "sandboxed-jinja2-typed-filters-v1"
    assert snapshot.expression_engine.filters == list(expressions.PRODUCT_FILTERS)
    assert snapshot.install_vars == {"directory": {"source": "corp"}}
    assert snapshot.execution_manifest.launch_form == {
        "type": "object",
        "title": "Launch",
        "properties": {},
        "required": [],
        "additionalProperties": False,
    }
    assert snapshot.execution_manifest.late_forms == {}
    assert RunTemplateInput.model_validate_json(_input(_graph()).model_dump_json()) == _input(
        _graph()
    )


def test_a_manifest_change_changes_the_frozen_execution() -> None:
    """A changed action schema changes the pinned execution snapshot."""

    class _ChangedOutput(BaseModel):
        value: str = ""
        extra: int = 0

    def resolve(name: str) -> ActionSpec:
        return ActionSpec(
            name=name, inputs=_StubInput, outputs=_ChangedOutput, handler=_stub_handler
        )

    before = template_activities.build_snapshot(
        _graph(),
        template_run_request_id=_REQUEST_ID,
        execution_manifest=manifest_from_test_specs(_graph(), _resolver()),
    )
    after = template_activities.build_snapshot(
        _graph(),
        template_run_request_id=_REQUEST_ID,
        execution_manifest=manifest_from_test_specs(_graph(), resolve),
    )

    assert isinstance(before.execution_manifest, PinnedExecutionManifest)
    assert isinstance(after.execution_manifest, PinnedExecutionManifest)
    assert (
        before.execution_manifest.actions[0].outputs_schema
        != after.execution_manifest.actions[0].outputs_schema
    )


def test_an_oversized_snapshot_is_refused_before_start(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Размер снимка проверяется до старта: свыше лимита payload — отказ.

    Предел подменён малым числом: строить двухмегабайтный граф незачем, а
    проверка та же. Дефолт заморожен отдельным утверждением.
    """
    assert template_contract.TEMPORAL_PAYLOAD_LIMIT_BYTES == 2 * 1024 * 1024
    monkeypatch.setattr("urm_worker.template_activities.TEMPORAL_PAYLOAD_LIMIT_BYTES", 100)

    graph = _graph()
    resolver = _resolver()
    execution_manifest = manifest_from_test_specs(graph, resolver)
    with pytest.raises(template_activities.SnapshotTooLargeError):
        template_activities.build_snapshot(
            graph,
            template_run_request_id=_REQUEST_ID,
            execution_manifest=execution_manifest,
        )


@pytest.mark.asyncio(loop_scope="session")
async def test_a_recorded_run_history_replays_without_nondeterminism(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Записанная история проигрывается тем же классом без ошибки недетерминизма."""
    recorder = _Recorder()
    request = _input(_graph(), run_id="22222222-2222-4222-8222-222222222222")
    history = await _record_history(temporal_env, request, recorder)
    assert recorder.executed == ["first"]
    assert [report.status for report in recorder.reports] == ["running", "succeeded"]
    assert all(report.template_run_request_id == request.id for report in recorder.reports)
    assert all(report.template_revision == request.template_revision for report in recorder.reports)
    scheduled = [
        event.activity_task_scheduled_event_attributes.activity_type.name
        for event in history.events
        if event.HasField("activity_task_scheduled_event_attributes")
    ]
    assert scheduled.index(REPORT_RUN_ACTIVITY) < scheduled.index(EXECUTE_ACTION_ACTIVITY)

    replayer = Replayer(workflows=[RunTemplate], data_converter=DATA_CONVERTER)
    result = await replayer.replay_workflow(history, raise_on_replay_failure=False)

    assert result.replay_failure is None, f"реплей истории упал: {result.replay_failure!r}"


@pytest.mark.asyncio(loop_scope="session")
async def test_the_new_path_reads_vars_from_the_snapshot(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Installation variables always come from the pinned snapshot, not the form."""
    graph = _graph(inputs={"value": "{{ vars.x }}"})
    request = _input(
        graph,
        variables={"x": "from-form"},
        install_vars={"x": "from-snapshot"},
    )
    recorder = _Recorder()

    await _record_history(temporal_env, request, recorder)

    assert recorder.action_inputs == [{"value": "from-snapshot"}]


@pytest.mark.asyncio(loop_scope="session")
async def test_install_snapshot_survives_replay_and_form_cannot_overwrite_it(
    temporal_env: WorkflowEnvironment,
) -> None:
    """The accepted install level is frozen; the launch form is a separate level."""
    graph = _graph(inputs={"from_vars": "{{ vars.x }}", "from_form": "{{ form.x }}"})
    request = _input(graph, variables={"x": "from-form"}, install_vars={"x": "from-snapshot"})
    recorder = _Recorder()

    history = await _record_history(temporal_env, request, recorder)

    assert recorder.action_inputs == [{"from_vars": "from-snapshot", "from_form": "from-form"}]
    replayer = Replayer(workflows=[RunTemplate], data_converter=DATA_CONVERTER)
    replayed = await replayer.replay_workflow(history, raise_on_replay_failure=False)
    assert replayed.replay_failure is None, f"реплей истории упал: {replayed.replay_failure!r}"

"""Real frozen child execution inside the existing ``RunTemplate`` workflow.

A subflow node materialises one child request through the internal API, starts
the same workflow type with the deterministic id ``template-run-{child.id}`` and
returns typed outputs. These are product tests on the native Temporal test
server: the child is a genuine workflow with its own API request/run, not a
second interpreter. Materialisation, journal reporting and mark-started are the
only faked activities.
"""

from __future__ import annotations

import asyncio
from dataclasses import replace
from types import SimpleNamespace
from typing import Any, NoReturn

import pytest
import test_run_template_failures as failures
from execution_fixtures import manifest_from_test_specs, subflow_pin
from pydantic import BaseModel
from temporalio.exceptions import ApplicationError
from temporalio.testing import WorkflowEnvironment
from temporalio.worker import Replayer

from urm_worker import run_template
from urm_worker.dry_run import run_dry_run
from urm_worker.graph import Graph
from urm_worker.plugins import ActionContext, ActionSpec
from urm_worker.run_template import RunTemplate
from urm_worker.template_activities import build_snapshot
from urm_worker.template_contract import (
    ExecuteActionInput,
    ExecuteActionResult,
    MaterializeSubflow,
    PinnedExecutionManifest,
    RunTemplateInput,
    RunTemplateResult,
    SubflowPin,
)
from urm_worker.temporal import DATA_CONVERTER

_WORKFLOW_TIMEOUT_SECONDS = 20
_CHILD_ID = "child-request-1"
_EXPECTED_MATERIALIZE_ATTEMPTS = 2
_EXPECTED_RUN_REPORTS = 2


class _Empty(BaseModel):
    pass


class _ValueInput(BaseModel):
    value: str


class _ValueOutput(BaseModel):
    value: str


async def _handler(_ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
    return _ValueOutput(value="ok")


def _resolver(name: str, **_kwargs: object) -> ActionSpec:
    inputs = _ValueInput if name == "tests.after" else _Empty
    return ActionSpec(
        name=name,
        inputs=inputs,
        outputs=_ValueOutput,
        handler=_handler,
        example_output={"value": "dry"},
    )


def _graph(body: dict[str, Any]) -> Graph:
    return Graph.model_validate(body)


def _action(node_id: str, *, inputs: dict[str, Any] | None = None) -> dict[str, Any]:
    return {"id": node_id, "type": "action", "action": f"tests.{node_id}", "inputs": inputs or {}}


def _string_outputs() -> dict[str, Any]:
    return {
        "type": "object",
        "title": "Outputs",
        "properties": {"value": {"type": "string", "title": "Value"}},
        "required": ["value"],
        "additionalProperties": False,
    }


def _child_manifest(child: Graph) -> PinnedExecutionManifest:
    return manifest_from_test_specs(child, _resolver)


def _parent_with_after() -> Graph:
    return _graph(
        {
            "schema_version": 1,
            "start": "child",
            "nodes": [
                {"id": "child", "type": "subflow", "template": "child", "inputs": {}},
                _action("after", inputs={"value": "{{ steps.child.output.value }}"}),
            ],
            "edges": [{"from": "child", "to": "after"}, {"from": "after", "to": None}],
        }
    )


def _child_with_outputs() -> Graph:
    return _graph(
        {
            "schema_version": 1,
            "start": "effect",
            "nodes": [_action("effect")],
            "edges": [{"from": "effect", "to": None}],
            "outputs": {"value": "{{ steps.effect.output.value }}"},
            "outputs_schema": _string_outputs(),
        }
    )


def _request(
    graph: Graph,
    pin: SubflowPin,
    *,
    run_id: str = "run-1",
    install_vars: dict[str, Any] | None = None,
) -> RunTemplateInput:
    manifest = manifest_from_test_specs(graph, _resolver).model_copy(
        update={"subflows": {"child": pin}}
    )
    snapshot = build_snapshot(
        graph,
        template_run_request_id=run_id,
        execution_manifest=manifest,
        install_vars=install_vars,
    )
    return RunTemplateInput(
        id=run_id,
        template_name="parent",
        template_revision=1,
        snapshot=snapshot,
        variables={},
    )


def _child_snapshot(
    pin: SubflowPin,
    opening: MaterializeSubflow,
    *,
    child_id: str = _CHILD_ID,
    install_vars: dict[str, Any] | None = None,
) -> dict[str, Any]:
    return {
        "id": child_id,
        "template_name": pin.template_name,
        "template_revision": pin.template_revision,
        "body": pin.body.model_dump(mode="json", by_alias=True),
        "variables": dict(opening.variables),
        "install_vars": dict(install_vars or {}),
        "schedule_id": None,
        "dry_run": False,
        "temporal_run_id": None,
        "execution_manifest": pin.execution_manifest.model_dump(mode="json", by_alias=True),
        "dry_result": None,
    }


def _pin(child: Graph) -> SubflowPin:
    return subflow_pin(child, _child_manifest(child), template_name="child")


def _statuses(recorder: failures._Recorder) -> list[str]:
    return [report.status for report in recorder.reports]


async def _never_materialize(_opening: MaterializeSubflow) -> dict[str, Any]:
    raise AssertionError("materialisation must not run")


@pytest.mark.asyncio(loop_scope="session")
async def test_frozen_child_runs_effect_once_and_returns_typed_outputs(
    temporal_env: WorkflowEnvironment,
) -> None:
    pin = _pin(_child_with_outputs())
    request = _request(_parent_with_after(), pin)
    recorder = failures._Recorder()
    attempts = 0
    after_inputs: list[dict[str, Any]] = []

    async def execute(request_: ExecuteActionInput) -> ExecuteActionResult:
        if request_.node_id == "effect":
            return ExecuteActionResult(detail="effect", outputs={"value": "ok"})
        after_inputs.append(dict(request_.inputs))
        return ExecuteActionResult(detail="after", outputs={})

    async def materialize(opening: MaterializeSubflow) -> dict[str, Any]:
        nonlocal attempts
        attempts += 1
        if attempts == 1:
            # The API already committed the child before the response was lost.
            raise ApplicationError("materialize delivery failed")
        return _child_snapshot(pin, opening)

    async with failures._run_scope(
        temporal_env, request, recorder, execute=execute, materialize=materialize
    ) as handle:
        result = await failures._result(handle)
        history = await handle.fetch_history()

    assert result.status == "succeeded"
    assert recorder.executed == ["effect", "after"], "the child effect must run exactly once"
    assert attempts == _EXPECTED_MATERIALIZE_ATTEMPTS, "the materialisation activity was retried"
    assert {(item.node_id, item.occurrence) for item in recorder.materialized} == {("child", 1)}
    assert after_inputs == [{"value": "ok"}], "typed child outputs flow into parent steps"
    assert [(item.run_id, bool(item.temporal_run_id)) for item in recorder.started] == [
        (_CHILD_ID, True)
    ]
    succeeded_step = recorder.subflow_steps[-1]
    assert succeeded_step.node_id == "child"
    assert succeeded_step.status == "succeeded"
    assert succeeded_step.outputs == {"value": "ok"}
    assert succeeded_step.detail is not None
    assert _CHILD_ID in succeeded_step.detail
    child_finish = next(item for item in recorder.finishes if item.run_id == _CHILD_ID)
    assert child_finish.status == "succeeded"
    assert recorder.finishes[-1].run_id == request.id
    assert recorder.finishes[-1].status == "succeeded"
    assert _statuses(recorder).count("succeeded") == _EXPECTED_RUN_REPORTS, (
        "child and parent each report their run"
    )

    replayer = Replayer(workflows=[RunTemplate], data_converter=DATA_CONVERTER)
    replayed = await replayer.replay_workflow(history, raise_on_replay_failure=False)
    assert replayed.replay_failure is None, f"реплей истории упал: {replayed.replay_failure!r}"


@pytest.mark.asyncio(loop_scope="session")
async def test_child_input_type_mismatch_is_refused_before_materialisation(
    temporal_env: WorkflowEnvironment,
) -> None:
    child_form = {
        "type": "object",
        "title": "Child launch",
        "properties": {"count": {"type": "integer", "title": "Count"}},
        "required": ["count"],
        "additionalProperties": False,
    }
    child = _graph(
        {
            "schema_version": 1,
            "start": "effect",
            "nodes": [_action("effect")],
            "edges": [{"from": "effect", "to": None}],
            "launch_form": {"kind": "inline", "schema": child_form},
        }
    )
    pin = subflow_pin(child, _child_manifest(child), template_name="child")
    parent = _graph(
        {
            "schema_version": 1,
            "start": "child",
            "nodes": [
                {
                    "id": "child",
                    "type": "subflow",
                    "template": "child",
                    "inputs": {"count": "not-an-integer"},
                }
            ],
            "edges": [{"from": "child", "to": None}],
        }
    )
    request = _request(parent, pin)
    recorder = failures._Recorder()

    async with failures._run_scope(
        temporal_env, request, recorder, materialize=_never_materialize
    ) as handle:
        result = await failures._result(handle)

    assert result.status == "failed"
    assert recorder.materialized == [], "typed refusal happens before the API call"
    assert recorder.executed == [], "no child effect may run"
    assert recorder.reports[-1].status == "failed"


@pytest.mark.asyncio(loop_scope="session")
async def test_child_output_type_mismatch_fails_the_child_and_parent(
    temporal_env: WorkflowEnvironment,
) -> None:
    pin = _pin(_child_with_outputs())
    request = _request(_parent_with_after(), pin)
    recorder = failures._Recorder()

    async def execute(request_: ExecuteActionInput) -> ExecuteActionResult:
        if request_.node_id == "effect":
            return ExecuteActionResult(detail="wrong type", outputs={"value": 7})
        return ExecuteActionResult(detail="after", outputs={})

    async def materialize(opening: MaterializeSubflow) -> dict[str, Any]:
        return _child_snapshot(pin, opening)

    async with failures._run_scope(
        temporal_env, request, recorder, execute=execute, materialize=materialize
    ) as handle:
        result = await failures._result(handle)

    assert result.status == "failed"
    assert recorder.executed == ["effect"]
    child_finish = next(item for item in recorder.finishes if item.run_id == _CHILD_ID)
    assert child_finish.status == "failed"
    assert recorder.finishes[-1].run_id == request.id
    assert recorder.finishes[-1].status == "failed"
    failed_step = recorder.subflow_steps[-1]
    assert failed_step.status == "failed"
    assert failed_step.outputs is None
    assert failed_step.detail is not None
    assert "failed" in failed_step.detail


@pytest.mark.asyncio(loop_scope="session")
async def test_child_failure_stops_the_parent_without_claiming_rollback(
    temporal_env: WorkflowEnvironment,
) -> None:
    parent = _graph(
        {
            "schema_version": 1,
            "start": "prepare",
            "nodes": [_action("prepare"), {"id": "child", "type": "subflow", "template": "child"}],
            "edges": [{"from": "prepare", "to": "child"}, {"from": "child", "to": None}],
        }
    )
    pin = _pin(_child_with_outputs())
    request = _request(parent, pin)
    recorder = failures._Recorder()

    async def execute(request_: ExecuteActionInput) -> ExecuteActionResult:
        if request_.node_id == "effect":
            raise ApplicationError("child effect failed", non_retryable=True)
        return ExecuteActionResult(detail="prepare", outputs={})

    async def materialize(opening: MaterializeSubflow) -> dict[str, Any]:
        return _child_snapshot(pin, opening)

    async with failures._run_scope(
        temporal_env, request, recorder, execute=execute, materialize=materialize
    ) as handle:
        result = await failures._result(handle)

    assert result.status == "failed"
    assert recorder.compensated == [], "child failure is not a parent rollback claim"
    assert recorder.executed == ["prepare", "effect"]
    child_finish = next(item for item in recorder.finishes if item.run_id == _CHILD_ID)
    assert child_finish.status == "failed"
    assert recorder.finishes[-1].status == "failed"
    failed_step = recorder.subflow_steps[-1]
    assert failed_step.status == "failed"
    assert failed_step.detail is not None
    assert "failed" in failed_step.detail


@pytest.mark.asyncio(loop_scope="session")
async def test_completed_failed_child_preserves_concurrent_parent_cancel(
    temporal_env: WorkflowEnvironment, monkeypatch: pytest.MonkeyPatch
) -> None:
    parent = _graph(
        {
            "schema_version": 1,
            "start": "prepare",
            "nodes": [_action("prepare"), {"id": "child", "type": "subflow", "template": "child"}],
            "edges": [{"from": "prepare", "to": "child"}, {"from": "child", "to": None}],
        }
    )
    pin = _pin(_child_with_outputs())
    recorder = failures._Recorder()
    child_ready = asyncio.Event()

    def resolver(name: str) -> ActionSpec:
        spec = _resolver(name)
        return replace(spec, undo="tests.undo") if name == "tests.prepare" else spec

    manifest = manifest_from_test_specs(parent, resolver).model_copy(
        update={"subflows": {"child": pin}}
    )
    request = _request(parent, pin)
    request = request.model_copy(
        update={
            "snapshot": build_snapshot(
                parent, template_run_request_id=request.id, execution_manifest=manifest
            )
        }
    )
    assert next(item for item in manifest.actions if item.name == "tests.prepare").undo is not None

    async def wait_with_cancel_barrier(
        futures: set[Any], *, return_when: str
    ) -> tuple[set[Any], set[Any]]:
        done, pending = await asyncio.wait(futures, return_when=return_when)
        assert len(done) == 1
        assert len(pending) == 1
        child_ready.set()
        await next(iter(pending))
        return done, pending

    # Hold the parent's wait after the native child finishes, until the cancel
    # condition is satisfied; retain the original done set to select that branch.
    monkeypatch.setattr(
        run_template,
        "asyncio",
        SimpleNamespace(
            ensure_future=asyncio.ensure_future,
            wait=wait_with_cancel_barrier,
            FIRST_COMPLETED=asyncio.FIRST_COMPLETED,
            CancelledError=asyncio.CancelledError,
        ),
    )

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        if request.node_id == "effect":
            raise ApplicationError("child effect failed", non_retryable=True)
        return ExecuteActionResult(detail="prepare", outputs={})

    async def materialize(opening: MaterializeSubflow) -> dict[str, Any]:
        return _child_snapshot(pin, opening)

    async with failures._run_scope(
        temporal_env, request, recorder, execute=execute, materialize=materialize
    ) as handle:
        await asyncio.wait_for(child_ready.wait(), timeout=_WORKFLOW_TIMEOUT_SECONDS)
        child = temporal_env.client.get_workflow_handle(f"template-run-{_CHILD_ID}")
        child_result = RunTemplateResult.model_validate(await child.result())
        assert child_result.status == "failed"
        await handle.signal("cancel")
        await handle.signal("cancel")
        result = await failures._result(handle)

    assert result.status == "canceled"
    assert recorder.executed == ["prepare", "effect"]
    assert recorder.compensated == ["prepare"]
    assert recorder.finishes[-1].status == "canceled"


@pytest.mark.asyncio(loop_scope="session")
async def test_parent_cancel_signals_the_child_and_waits_for_its_compensation(
    temporal_env: WorkflowEnvironment,
) -> None:
    child = _graph(
        {
            "schema_version": 1,
            "start": "effect",
            "nodes": [
                _action("effect"),
                {"id": "hold", "type": "wait", "until": "P1D"},
            ],
            "edges": [{"from": "effect", "to": "hold"}, {"from": "hold", "to": None}],
        }
    )
    pin = _pin(child)
    parent = _graph(
        {
            "schema_version": 1,
            "start": "prepare",
            "nodes": [_action("prepare"), {"id": "child", "type": "subflow", "template": "child"}],
            "edges": [{"from": "prepare", "to": "child"}, {"from": "child", "to": None}],
        }
    )
    request = _request(parent, pin)
    recorder = failures._Recorder()
    effect_started = asyncio.Event()

    async def execute(request_: ExecuteActionInput) -> ExecuteActionResult:
        if request_.node_id == "effect":
            effect_started.set()
        return ExecuteActionResult(detail="ok", outputs={"value": "ok"})

    async def materialize(opening: MaterializeSubflow) -> dict[str, Any]:
        return _child_snapshot(pin, opening)

    with temporal_env.auto_time_skipping_disabled():
        async with failures._run_scope(
            temporal_env, request, recorder, execute=execute, materialize=materialize
        ) as handle:
            await asyncio.wait_for(effect_started.wait(), timeout=_WORKFLOW_TIMEOUT_SECONDS)
            await handle.signal("cancel")
            result = await failures._result(handle)

    assert result.status == "canceled"
    assert recorder.compensated == ["effect", "prepare"], (
        "child cleanup must finish before parent compensation"
    )
    finished = [item.run_id for item in recorder.finishes]
    assert finished.index(_CHILD_ID) < finished.index(request.id)
    child_finish = next(item for item in recorder.finishes if item.run_id == _CHILD_ID)
    assert child_finish.status == "canceled"
    assert recorder.finishes[-1].status == "canceled"
    assert recorder.subflow_steps[-1].status == "failed"


@pytest.mark.asyncio(loop_scope="session")
async def test_cancel_during_materialisation_does_not_start_a_child(
    temporal_env: WorkflowEnvironment,
) -> None:
    pin = _pin(_child_with_outputs())
    parent = _graph(
        {
            "schema_version": 1,
            "start": "prepare",
            "nodes": [_action("prepare"), {"id": "child", "type": "subflow", "template": "child"}],
            "edges": [{"from": "prepare", "to": "child"}, {"from": "child", "to": None}],
        }
    )
    request = _request(parent, pin)
    recorder = failures._Recorder()
    materializing = asyncio.Event()
    release = asyncio.Event()

    async def materialize(opening: MaterializeSubflow) -> dict[str, Any]:
        materializing.set()
        await release.wait()
        return _child_snapshot(pin, opening)

    async with failures._run_scope(
        temporal_env, request, recorder, materialize=materialize
    ) as handle:
        await asyncio.wait_for(materializing.wait(), timeout=_WORKFLOW_TIMEOUT_SECONDS)
        await handle.signal("cancel")
        release.set()
        result = await failures._result(handle)

    assert result.status == "canceled"
    assert recorder.executed == ["prepare"], "no child effect may start after the cancel"
    assert recorder.started == [], "the child workflow must never start"
    assert recorder.compensated == ["prepare"]
    child_finish = next(item for item in recorder.finishes if item.run_id == _CHILD_ID)
    assert child_finish.status == "canceled"
    assert child_finish.error is not None
    assert "до старта" in child_finish.error
    assert recorder.finishes[-1].run_id == request.id
    assert recorder.finishes[-1].status == "canceled"


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("cancel", [True, False])
async def test_materialisation_failure_respects_parent_cancel(
    temporal_env: WorkflowEnvironment, cancel: bool
) -> None:
    pin = _pin(_child_with_outputs())
    parent = _graph(
        {
            "schema_version": 1,
            "start": "prepare",
            "nodes": [_action("prepare"), {"id": "child", "type": "subflow", "template": "child"}],
            "edges": [{"from": "prepare", "to": "child"}, {"from": "child", "to": None}],
        }
    )
    recorder = failures._Recorder()
    entered = asyncio.Event()
    release = asyncio.Event()

    async def materialize(_opening: MaterializeSubflow) -> dict[str, Any]:
        entered.set()
        await release.wait()
        raise ApplicationError("materialisation rejected")

    async with failures._run_scope(
        temporal_env, _request(parent, pin), recorder, materialize=materialize
    ) as handle:
        await asyncio.wait_for(entered.wait(), timeout=_WORKFLOW_TIMEOUT_SECONDS)
        if cancel:
            await handle.signal("cancel")
            await handle.signal("cancel")
        release.set()
        result = await failures._result(handle)

    assert result.status == ("canceled" if cancel else "failed")
    assert recorder.compensated == (["prepare"] if cancel else [])
    assert recorder.finishes[-1].status == result.status


@pytest.mark.asyncio(loop_scope="session")
async def test_child_failure_during_cancel_cleanup_preserves_parent_cancel(
    temporal_env: WorkflowEnvironment,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    child = _graph(
        {
            "schema_version": 1,
            "start": "effect",
            "nodes": [_action("effect"), {"id": "hold", "type": "wait", "until": "P1D"}],
            "edges": [{"from": "effect", "to": "hold"}, {"from": "hold", "to": None}],
        }
    )
    pin = _pin(child)
    parent = _graph(
        {
            "schema_version": 1,
            "start": "prepare",
            "nodes": [_action("prepare"), {"id": "child", "type": "subflow", "template": "child"}],
            "edges": [{"from": "prepare", "to": "child"}, {"from": "child", "to": None}],
        }
    )
    recorder = failures._Recorder()
    effect_started = asyncio.Event()
    original_cancel = failures._ObservedRunTemplate._cancel_walk
    original_terminate = run_template._terminate

    async def fail_child_cleanup(
        self: RunTemplate, walk: run_template._Walk, detail: str = "cancel"
    ) -> NoReturn:
        if walk.request.id == _CHILD_ID:
            raise ApplicationError("child cleanup failed")
        await original_cancel(self, walk, detail)

    monkeypatch.setattr(failures._ObservedRunTemplate, "_cancel_walk", fail_child_cleanup)

    async def fail_child_termination(
        request: RunTemplateInput,
        **kwargs: Any,  # noqa: ANN401 — test double for workflow internals
    ) -> RunTemplateResult:
        if request.id == _CHILD_ID:
            raise ApplicationError("child workflow failed")
        return await original_terminate(request, **kwargs)

    monkeypatch.setattr(run_template, "_terminate", fail_child_termination)

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        if request.node_id == "effect":
            effect_started.set()
        return ExecuteActionResult(detail="ok", outputs={"value": "ok"})

    async def materialize(opening: MaterializeSubflow) -> dict[str, Any]:
        return _child_snapshot(pin, opening)

    with temporal_env.auto_time_skipping_disabled():
        async with failures._run_scope(
            temporal_env,
            _request(parent, pin),
            recorder,
            execute=execute,
            materialize=materialize,
        ) as handle:
            await asyncio.wait_for(effect_started.wait(), timeout=_WORKFLOW_TIMEOUT_SECONDS)
            await handle.signal("cancel")
            await handle.signal("cancel")
            result = await failures._result(handle)

    assert result.status == "canceled"
    assert recorder.compensated == ["prepare"]
    assert recorder.finishes[-1].status == "canceled"


@pytest.mark.asyncio(loop_scope="session")
async def test_dry_run_executes_the_frozen_child_recursively_without_materialisation() -> None:
    pin = _pin(_child_with_outputs())
    request = _request(_parent_with_after(), pin)

    outcome = await run_dry_run(request, find_action=_resolver)

    assert outcome.status == "succeeded"
    subflow_trace = next(trace for trace in outcome.trace if trace.node_id == "child")
    assert subflow_trace.status == "succeeded"
    assert subflow_trace.outputs == {"value": "dry"}
    after_trace = next(trace for trace in outcome.trace if trace.node_id == "after")
    assert after_trace.inputs == {"value": "dry"}
    assert outcome.outputs == {}


@pytest.mark.asyncio(loop_scope="session")
async def test_dry_run_stops_when_the_child_stops_at_an_interactive_node() -> None:
    child_form = {
        "type": "object",
        "title": "Child answers",
        "properties": {"answer": {"type": "string", "title": "Answer"}},
        "required": ["answer"],
        "additionalProperties": False,
    }
    child = _graph(
        {
            "schema_version": 1,
            "start": "ask",
            "nodes": [
                {"id": "ask", "type": "form", "form": {"kind": "inline", "schema": child_form}},
                _action("effect"),
            ],
            "edges": [{"from": "ask", "to": "effect"}, {"from": "effect", "to": None}],
        }
    )
    pin = _pin(child)
    parent = _graph(
        {
            "schema_version": 1,
            "start": "child",
            "nodes": [
                {"id": "child", "type": "subflow", "template": "child", "inputs": {}},
                _action("after"),
            ],
            "edges": [{"from": "child", "to": "after"}, {"from": "after", "to": None}],
        }
    )
    request = _request(parent, pin)

    outcome = await run_dry_run(request, find_action=_resolver)

    assert outcome.status == "succeeded"
    assert outcome.stopped_at == "child"
    subflow_trace = next(trace for trace in outcome.trace if trace.node_id == "child")
    assert subflow_trace.status == "planned"
    assert all(trace.node_id != "after" for trace in outcome.trace)
    assert outcome.outputs == {}


@pytest.mark.asyncio(loop_scope="session")
async def test_child_uses_exactly_the_accepted_install_snapshot(
    temporal_env: WorkflowEnvironment,
) -> None:
    """The child sees the inherited frozen install level, not form variables."""
    child = _graph(
        {
            "schema_version": 1,
            "start": "effect",
            "nodes": [_action("effect", inputs={"source": "{{ vars.directory.source }}"})],
            "edges": [{"from": "effect", "to": None}],
        }
    )
    pin = _pin(child)
    parent = _graph(
        {
            "schema_version": 1,
            "start": "child",
            "nodes": [{"id": "child", "type": "subflow", "template": "child"}],
            "edges": [{"from": "child", "to": None}],
        }
    )
    install_vars = {"directory": {"source": "corp"}}
    request = _request(parent, pin, install_vars=install_vars)
    recorder = failures._Recorder()
    effect_inputs: list[dict[str, Any]] = []

    async def execute(request_: ExecuteActionInput) -> ExecuteActionResult:
        if request_.node_id == "effect":
            effect_inputs.append(dict(request_.inputs))
        return ExecuteActionResult(detail="ok", outputs={})

    async def materialize(opening: MaterializeSubflow) -> dict[str, Any]:
        return _child_snapshot(pin, opening, install_vars=install_vars)

    async with failures._run_scope(
        temporal_env, request, recorder, execute=execute, materialize=materialize
    ) as handle:
        result = await failures._result(handle)

    assert result.status == "succeeded"
    assert effect_inputs == [{"source": "corp"}]
    assert recorder.executed == ["effect"]

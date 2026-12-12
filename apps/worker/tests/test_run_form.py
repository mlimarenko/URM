"""Durable form interpreter, Temporal history/replay and mutation-free preview."""

from __future__ import annotations

import asyncio
import uuid
from collections.abc import Callable
from datetime import timedelta
from typing import Any
from unittest.mock import AsyncMock, MagicMock

import pytest
from execution_fixtures import EMPTY_LAUNCH_FORM
from pydantic import AnyHttpUrl
from temporalio import activity, workflow
from temporalio.exceptions import ApplicationError
from temporalio.testing import WorkflowEnvironment
from temporalio.worker import Replayer, Worker

from urm_worker import run_cancel
from urm_worker.config import WorkerConfig
from urm_worker.dry_run import run_dry_run
from urm_worker.expressions import EXPRESSION_ENGINE_VERSION, PRODUCT_FILTERS
from urm_worker.graph import Graph
from urm_worker.internal_api import InternalApiError
from urm_worker.run_contract import (
    CHECK_RUN_CANCEL_REQUEST_ACTIVITY,
    REPORT_RUN_ACTIVITY,
    CancelRequestedRun,
    RunReport,
)
from urm_worker.run_template import RunTemplate
from urm_worker.template_activities import _dry_run_steps
from urm_worker.template_contract import (
    COMPENSATE_ACTION_ACTIVITY,
    COMPLETE_RUN_FORM_ACTIVITY,
    EXECUTE_ACTION_ACTIVITY,
    FINISH_TEMPLATE_RUN_ACTIVITY,
    GET_RUN_FORM_ACTIVITY,
    OPEN_RUN_FORM_ACTIVITY,
    ActionPin,
    CatalogFormOrigin,
    CompleteRunForm,
    ExecuteActionInput,
    ExecuteActionResult,
    ExpressionEngineVersion,
    FinishTemplateRun,
    InlineFormOrigin,
    OpenRunForm,
    PinnedExecutionManifest,
    RunTemplateInput,
    RunTemplateResult,
    RunTemplateSnapshot,
)
from urm_worker.temporal import DATA_CONVERTER

_AUTHORITY_ATTEMPTS = 3


@pytest.mark.asyncio
@pytest.mark.parametrize("hint", [2, 3])
async def test_unchanged_completion_waits_for_new_authority_instead_of_rechecking(
    monkeypatch: pytest.MonkeyPatch,
    hint: int,
) -> None:
    class WaitingForAuthorityError(Exception):
        pass

    revision = 2
    state: dict[str, Any] = {
        "wait_id": "wait",
        "revision": revision,
        "status": "submitted",
        "outcome": None,
    }
    interpreter = RunTemplate()
    interpreter._pending_form = "wait"
    interpreter._form_hints = {"wait": hint}
    complete = AsyncMock(
        side_effect=[dict(state), AssertionError("same candidate was checked twice")]
    )
    monkeypatch.setattr(interpreter, "_complete_form", complete)
    monkeypatch.setattr(interpreter, "_form_terminal_result", AsyncMock(return_value=None))
    fetch = AsyncMock(return_value=dict(state))
    monkeypatch.setattr(interpreter, "_fetch_form", fetch)

    async def wait(predicate: Callable[[], bool]) -> None:
        if predicate():
            return
        raise WaitingForAuthorityError

    monkeypatch.setattr(workflow, "wait_condition", wait)
    node = MagicMock()
    walk = MagicMock()
    with pytest.raises(WaitingForAuthorityError):
        await interpreter._run_pending_form(node, walk, state)
    complete.assert_awaited_once()
    assert fetch.await_count == int(hint > revision)


def _request(*, before: bool = False) -> RunTemplateInput:
    request_id = str(uuid.uuid4())
    schema = {
        "type": "object",
        "title": "Details",
        "additionalProperties": False,
        "properties": {
            "count": {"type": "integer", "title": "Count"},
            "password": {"type": "string", "title": "Password", "format": "password"},
        },
        "required": ["count", "password"],
    }
    nodes: list[dict[str, Any]] = [
        {
            "id": "ask",
            "type": "form",
            "name": "Collect details",
            "form": {"kind": "inline", "schema": schema},
        },
        {
            "id": "use",
            "type": "action",
            "action": "tests.consume",
            "inputs": {
                "count": "{{ steps.ask.output.count }}",
                "password": "{{ steps.ask.output.password }}",
            },
        },
    ]
    edges = [{"from": "ask", "to": "use"}, {"from": "use", "to": None}]
    if before:
        nodes.insert(0, {"id": "before", "type": "action", "action": "tests.consume"})
        edges.insert(0, {"from": "before", "to": "ask"})
    return RunTemplateInput(
        id=request_id,
        template_name="form-test",
        template_revision=1,
        snapshot=RunTemplateSnapshot(
            template_run_request_id=request_id,
            graph=Graph.model_validate(
                {
                    "schema_version": 1,
                    "start": "before" if before else "ask",
                    "nodes": nodes,
                    "edges": edges,
                }
            ),
            execution_manifest=PinnedExecutionManifest(
                actions=[
                    ActionPin(
                        name="tests.consume",
                        package="tests",
                        content_digest="sha256:" + "0" * 64,
                        inputs_schema={},
                        outputs_schema={},
                        form_check=False,
                        undo=None,
                    )
                ],
                late_forms={"ask": schema},
                launch_form_origin=InlineFormOrigin(kind="inline"),
                late_form_origins={"ask": InlineFormOrigin(kind="inline")},
                launch_form=EMPTY_LAUNCH_FORM,
            ),
            expression_engine=ExpressionEngineVersion(
                version=EXPRESSION_ENGINE_VERSION, filters=list(PRODUCT_FILTERS)
            ),
        ),
    )


def _sequential_request() -> RunTemplateInput:
    request = _request()
    graph = request.snapshot.graph.model_dump(by_alias=True)
    first = graph["nodes"][0]
    second_schema = {
        "type": "object",
        "title": "Second answer",
        "additionalProperties": False,
        "properties": {
            "enabled": {"type": "boolean", "title": "Enabled"},
            "groups": {
                "type": "array",
                "title": "Groups",
                "items": {"type": "string"},
                "uniqueItems": True,
            },
        },
        "required": ["enabled", "groups"],
    }
    graph["nodes"] = [
        first,
        {
            "id": "ask_b",
            "type": "form",
            "form": {"kind": "catalog", "name": "second-form"},
        },
        {
            "id": "use",
            "type": "set",
            "values": {
                "count": "{{ steps.ask.output.count }}",
                "credential": "{{ steps.ask.output.password }}",
                "enabled": "{{ steps.ask_b.output.enabled }}",
                "groups": "{{ steps.ask_b.output.groups }}",
            },
        },
    ]
    graph["edges"] = [
        {"from": "ask", "to": "ask_b"},
        {"from": "ask_b", "to": "use"},
        {"from": "use", "to": None},
    ]
    request.snapshot.graph = Graph.model_validate(graph)
    manifest = request.snapshot.execution_manifest
    assert isinstance(manifest, PinnedExecutionManifest)
    manifest.actions = []
    manifest.late_forms["ask_b"] = second_schema
    manifest.late_form_origins["ask_b"] = CatalogFormOrigin(
        kind="catalog", name="second-form", revision=1
    )
    return request


def test_sequential_form_fixture_preserves_explicit_catalog_origin() -> None:
    request = _sequential_request()
    decoded = RunTemplateInput.model_validate_json(request.model_dump_json())
    assert decoded.snapshot.execution_manifest.late_form_origins == {
        "ask": InlineFormOrigin(kind="inline"),
        "ask_b": CatalogFormOrigin(kind="catalog", name="second-form", revision=1),
    }


class _API:
    """Mock API authority; workflow sees only typed answers and minted refs."""

    def __init__(self) -> None:
        self.wait_id = str(uuid.uuid4())
        self.vault: dict[str, str] = {}
        self.state: dict[str, Any] = {
            "wait_id": self.wait_id,
            "status": "waiting",
            "revision": 1,
            "outcome": None,
            "values": None,
        }
        self.opened = asyncio.Event()
        self.fetched = asyncio.Event()
        self.successor_fetched = asyncio.Event()
        self.opens: list[OpenRunForm] = []
        self.gets = 0
        self.completes: list[CompleteRunForm] = []
        self.actions: list[ExecuteActionInput] = []
        self.compensations: list[ExecuteActionInput] = []
        self.reports: list[RunReport] = []
        self.finishes: list[FinishTemplateRun] = []
        self.cancel_pending = False
        self.fail_get = False
        self.cancel_on_complete = False
        self.fail_completion_delivery = False
        self.cancel_on_fetch = False
        self.reject_remaining = 0

    @activity.defn(name=OPEN_RUN_FORM_ACTIVITY)
    async def open(self, request: OpenRunForm) -> dict[str, Any]:
        self.opens.append(request)
        self.opened.set()
        return dict(self.state)

    @activity.defn(name=GET_RUN_FORM_ACTIVITY)
    async def get(self, wait_id: str) -> dict[str, Any]:
        assert wait_id == self.wait_id
        self.gets += 1
        if self.cancel_on_fetch:
            self.cancel_on_fetch = False
            self.fail_get = True
            await (
                activity.client()
                .get_workflow_handle(self.reports[0].temporal_workflow_id)
                .signal("cancel")
            )
            raise ApplicationError("form fetch delivery fenced", non_retryable=True)
        if self.fail_get:
            raise RuntimeError("form delivery unavailable")
        self.fetched.set()
        if self.completes and self.state["status"] == "waiting":
            self.successor_fetched.set()
        return dict(self.state)

    @activity.defn(name=COMPLETE_RUN_FORM_ACTIVITY)
    async def complete(self, request: CompleteRunForm) -> dict[str, Any]:
        self.completes.append(request)
        if self.reject_remaining:
            self.reject_remaining -= 1
            successor = str(uuid.uuid4())
            rejected = {
                **self.state,
                "status": "cleared",
                "outcome": "rejected",
                "revision": self.state["revision"] + 1,
                "successor_id": successor,
            }
            self.wait_id = successor
            self.state = {
                "wait_id": successor,
                "status": "waiting",
                "revision": 1,
                "outcome": None,
                "values": None,
            }
            return rejected
        if self.fail_completion_delivery:
            self.state.update(status="cleared", outcome="completed", revision=3)
            await (
                activity.client()
                .get_workflow_handle(self.reports[0].temporal_workflow_id)
                .signal("cancel")
            )
            self.fail_get = True
            raise ApplicationError("completed form delivery fenced", non_retryable=True)
        assert self.state["status"] == "submitted"
        self.state.update(
            status="cleared", outcome="completed", revision=self.state["revision"] + 1
        )
        if self.cancel_on_complete:
            await (
                activity.client()
                .get_workflow_handle(self.reports[0].temporal_workflow_id)
                .signal("cancel")
            )
        return dict(self.state)

    @activity.defn(name=EXECUTE_ACTION_ACTIVITY)
    async def action(self, request: ExecuteActionInput) -> ExecuteActionResult:
        self.actions.append(request)
        return ExecuteActionResult(detail="used references", outputs={})

    @activity.defn(name=REPORT_RUN_ACTIVITY)
    async def report(self, request: RunReport) -> None:
        self.reports.append(request)

    @activity.defn(name=COMPENSATE_ACTION_ACTIVITY)
    async def compensate(self, request: ExecuteActionInput) -> ExecuteActionResult:
        self.compensations.append(request)
        return ExecuteActionResult(detail="undone", outputs={})

    @activity.defn(name=FINISH_TEMPLATE_RUN_ACTIVITY)
    async def finish(self, request: FinishTemplateRun) -> None:
        self.finishes.append(request)

    @activity.defn(name=CHECK_RUN_CANCEL_REQUEST_ACTIVITY)
    async def check_cancel(self, temporal_run_id: str) -> bool:
        if not self.cancel_pending:
            return False
        return await run_cancel.CancelActivities(
            WorkerConfig(api_url=AnyHttpUrl("http://api:8080"))
        ).check_run_cancel_request(temporal_run_id)

    def activities(self) -> list[Any]:
        return [
            self.open,
            self.get,
            self.complete,
            self.action,
            self.compensate,
            self.report,
            self.finish,
            self.check_cancel,
        ]


@pytest.mark.asyncio(loop_scope="session")
async def test_two_rejections_follow_distinct_waits_in_one_run_and_replay(
    temporal_env: WorkflowEnvironment,
) -> None:
    api = _API()
    api.reject_remaining = 2
    queue = str(uuid.uuid4())
    waits = [api.wait_id]
    reference = "secret://" + str(uuid.uuid4())
    api.vault[reference] = "synthetic-value"
    async with Worker(
        temporal_env.client,
        task_queue=queue,
        workflows=[RunTemplate],
        activities=api.activities(),
        max_cached_workflows=0,
    ):
        handle = await temporal_env.client.start_workflow(
            RunTemplate.run, _request(), id=str(uuid.uuid4()), task_queue=queue
        )
        await asyncio.wait_for(api.opened.wait(), timeout=10)
        for _ in range(2):
            api.successor_fetched.clear()
            api.state.update(
                status="submitted", revision=2, values={"count": 7, "password": reference}
            )
            await handle.signal("form_changed", {"wait_id": api.wait_id, "revision": 2})
            await asyncio.wait_for(api.successor_fetched.wait(), timeout=10)
            waits.append(api.wait_id)
            await handle.signal("form_changed", {"wait_id": waits[0], "revision": 99})
        api.state.update(status="submitted", revision=2, values={"count": 7, "password": reference})
        await handle.signal("form_changed", {"wait_id": api.wait_id, "revision": 2})
        result = await asyncio.wait_for(handle.result(), timeout=20)
    assert result.status == "succeeded"
    assert len(set(waits)) == len(waits)
    assert len(api.opens) == len(api.actions) == 1
    assert [request.wait_id for request in api.completes] == waits
    await Replayer(workflows=[RunTemplate], data_converter=DATA_CONVERTER).replay_workflow(
        await handle.fetch_history()
    )


@pytest.mark.asyncio(loop_scope="session")
async def test_submitted_duplicate_hints_and_restart_replay(
    temporal_env: WorkflowEnvironment,
    caplog: pytest.LogCaptureFixture,
) -> None:
    api = _API()
    task_queue = str(uuid.uuid4())
    request = _request()
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[RunTemplate],
        activities=api.activities(),
        sticky_queue_schedule_to_start_timeout=timedelta(seconds=1),
        max_cached_workflows=0,
    ):
        handle = await temporal_env.client.start_workflow(
            RunTemplate.run,
            request,
            id=str(uuid.uuid4()),
            task_queue=task_queue,
        )
        await asyncio.wait_for(api.opened.wait(), timeout=10)
        # A changed hint with unchanged authority does not imply completion.
        api.state["revision"] = 2
        await handle.signal("form_changed", {"wait_id": api.wait_id, "revision": 2})
        await asyncio.wait_for(api.fetched.wait(), timeout=10)
    # A fresh worker replays the pending form; there is no second open/notify.
    api.fetched.clear()
    ref = "secret://" + str(uuid.uuid4())
    canary = uuid.uuid4().hex
    api.vault[ref] = canary
    api.state.update(status="submitted", revision=3, values={"count": 7, "password": ref})
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[RunTemplate],
        activities=api.activities(),
        sticky_queue_schedule_to_start_timeout=timedelta(seconds=1),
        max_cached_workflows=0,
    ):
        for _ in range(3):
            await handle.signal("form_changed", {"wait_id": api.wait_id, "revision": 3})
        try:
            result = await asyncio.wait_for(handle.result(), timeout=20)
        except TimeoutError:
            history = await handle.fetch_history()
            commands = [
                event.activity_task_scheduled_event_attributes.activity_type.name
                for event in history.events
                if event.HasField("activity_task_scheduled_event_attributes")
            ]
            raise AssertionError(
                f"form stalled; opens={len(api.opens)}, gets={api.gets}, "
                f"completes={len(api.completes)}, commands={commands}"
            ) from None
    assert isinstance(result, RunTemplateResult)
    assert result.status == "succeeded"
    assert len(api.opens) == len(api.completes) == len(api.actions) == 1
    assert api.actions[0].inputs == {"count": 7, "password": ref}
    assert result.trace[0].outputs == {"count": 7, "password": ref}
    history = await handle.fetch_history()
    assert all(canary.encode() not in event.SerializeToString() for event in history.events)
    assert canary not in caplog.text
    await Replayer(workflows=[RunTemplate], data_converter=DATA_CONVERTER).replay_workflow(history)


@pytest.mark.parametrize("outcome", ["timeout", "authorization_denied", "run_terminal"])
@pytest.mark.asyncio(loop_scope="session")
async def test_api_terminal_outcome_does_not_rewrite_run(
    temporal_env: WorkflowEnvironment,
    outcome: str,
) -> None:
    api = _API()
    task_queue = str(uuid.uuid4())
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[RunTemplate],
        activities=api.activities(),
    ):
        handle = await temporal_env.client.start_workflow(
            RunTemplate.run,
            _request(),
            id=str(uuid.uuid4()),
            task_queue=task_queue,
        )
        await asyncio.wait_for(api.opened.wait(), timeout=10)
        api.state.update(status="cleared", revision=2, outcome=outcome)
        await handle.signal("form_changed", {"wait_id": api.wait_id, "revision": 2})
        result = await asyncio.wait_for(handle.result(), timeout=20)
    assert result.status == "failed"
    assert result.trace[0].detail == outcome
    assert not api.actions
    assert not api.completes
    assert not api.finishes
    assert [report.status for report in api.reports] == ["running"]


@pytest.mark.parametrize(
    "mode",
    [
        "signal",
        "hint_first",
        "refresh_failed",
        "completed",
        "completion_lost",
        "fetch_lost",
        "authority_failed",
    ],
)
@pytest.mark.asyncio(loop_scope="session")
async def test_cancel_fences_waiting_form(
    temporal_env: WorkflowEnvironment, mode: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    api = _API()
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "test-only")
    authority_calls = 0

    async def pending(**_kwargs: object) -> list[CancelRequestedRun]:
        nonlocal authority_calls
        authority_calls += 1
        if mode == "authority_failed" and authority_calls <= _AUTHORITY_ATTEMPTS:
            raise InternalApiError("cancellation authority unavailable")
        if not api.cancel_pending:
            return []
        report = api.reports[0]
        return [
            CancelRequestedRun(
                id=report.temporal_run_id,
                temporal_workflow_id=report.temporal_workflow_id,
                temporal_run_id=report.temporal_run_id,
            )
        ]

    external_terminals: list[str] = []

    async def no_external_terminal(run_id: str, **_kwargs: object) -> None:
        external_terminals.append(run_id)

    monkeypatch.setattr(run_cancel, "list_cancel_requested_runs", pending)
    monkeypatch.setattr(run_cancel, "report_run_canceled", no_external_terminal)
    task_queue = str(uuid.uuid4())
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[RunTemplate],
        activities=api.activities(),
    ):
        handle = await temporal_env.client.start_workflow(
            RunTemplate.run,
            _request(before=True),
            id=str(uuid.uuid4()),
            task_queue=task_queue,
        )
        await asyncio.wait_for(api.opened.wait(), timeout=10)
        # API cancellation intent is persisted before the cancel signal.
        if mode in {"completed", "completion_lost"}:
            api.cancel_on_complete = True
            api.fail_completion_delivery = mode == "completion_lost"
            api.state.update(status="submitted", revision=2, values={"count": 7})
            await handle.signal("form_changed", {"wait_id": api.wait_id, "revision": 2})
        elif mode in {"hint_first", "fetch_lost", "authority_failed"}:
            api.state.update(status="cleared", revision=2, outcome="run_terminal")
            api.cancel_pending = True
            api.cancel_on_fetch = mode == "fetch_lost"
            await handle.signal("form_changed", {"wait_id": api.wait_id, "revision": 2})
        else:
            api.state.update(status="cleared", revision=2, outcome="run_terminal")
            api.fail_get = mode == "refresh_failed"
            await handle.signal("cancel")
        result = await asyncio.wait_for(handle.result(), timeout=20)
    assert result.status == "canceled"
    assert api.gets >= 1
    assert len(api.completes) == (1 if mode in {"completed", "completion_lost"} else 0)
    assert [item.node_id for item in api.actions] == ["before"]
    assert [item.node_id for item in api.compensations] == ["before"]
    assert [finish.status for finish in api.finishes] == ["canceled"]
    assert not external_terminals


@pytest.mark.asyncio
async def test_dry_run_form_is_named_planned_without_mutation() -> None:
    request = _request()
    outcome = await run_dry_run(request)
    assert outcome.status == "succeeded"
    assert len(outcome.trace) == 1
    assert outcome.trace[0].status == "planned"
    assert outcome.trace[0].name == "Collect details"
    assert outcome.trace[0].inputs == {}
    assert outcome.trace[0].outputs is None
    journal = _dry_run_steps(outcome, request.snapshot.graph)
    assert journal[0].name == "Collect details"
    assert journal[0].detail == "Dry run step planned"


@pytest.mark.asyncio
async def test_dry_run_renders_public_proposal_without_loading_checks(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    request = _request()
    graph = request.snapshot.graph.model_dump(by_alias=True)
    graph["nodes"][0]["prefill"] = {"count": "{{ vars.proposed }}"}
    graph["nodes"][0]["checks"] = [
        {
            "id": "availability",
            "action": "tests.available",
            "inputs": {"count": "{{ answer.count }}"},
        }
    ]
    request = request.model_copy(
        update={
            "snapshot": request.snapshot.model_copy(
                update={"graph": Graph.model_validate(graph), "install_vars": {"proposed": 7}}
            ),
        }
    )
    finder = MagicMock(side_effect=AssertionError("dry run must not load an external form check"))
    monkeypatch.setattr("urm_worker.template_activities.find_action", finder)
    outcome = await run_dry_run(request, find_action=finder)
    assert outcome.status == "succeeded"
    assert outcome.trace[0].inputs == {"count": 7}
    assert outcome.trace[0].outputs is None
    finder.assert_not_called()


def _terminal_form_request(terminal: str) -> RunTemplateInput:
    """A form node that is itself the last node: no edge or an explicit ``to: null``."""
    schema: dict[str, Any] = {
        "type": "object",
        "title": "Details",
        "additionalProperties": False,
        "properties": {"count": {"type": "integer", "title": "Count"}},
        "required": [],
    }
    edges = [] if terminal == "no_outgoing" else [{"from": "ask", "to": None}]
    request_id = str(uuid.uuid4())
    return RunTemplateInput(
        id=request_id,
        template_name="terminal-form-test",
        template_revision=1,
        snapshot=RunTemplateSnapshot(
            template_run_request_id=request_id,
            graph=Graph.model_validate(
                {
                    "schema_version": 1,
                    "start": "ask",
                    "nodes": [
                        {
                            "id": "ask",
                            "type": "form",
                            "name": "Collect details",
                            "form": {"kind": "inline", "schema": schema},
                        }
                    ],
                    "edges": edges,
                }
            ),
            execution_manifest=PinnedExecutionManifest(
                actions=[],
                launch_form=schema,
                late_forms={"ask": schema},
                launch_form_origin=InlineFormOrigin(kind="inline"),
                late_form_origins={"ask": InlineFormOrigin(kind="inline")},
            ),
            expression_engine=ExpressionEngineVersion(
                version=EXPRESSION_ENGINE_VERSION, filters=list(PRODUCT_FILTERS)
            ),
        ),
    )


@pytest.mark.parametrize("terminal", ["no_outgoing", "default_null"])
@pytest.mark.asyncio(loop_scope="session")
async def test_terminal_form_completion_ends_the_run(
    temporal_env: WorkflowEnvironment, terminal: str
) -> None:
    """A completed terminal form ends the run instead of waiting forever.

    The form has no next node (zero outgoing edges, or a default edge to
    ``null``); its completion must return ``Advance(None)``, not be mistaken for
    a still-pending form.
    """
    api = _API()
    task_queue = str(uuid.uuid4())
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[RunTemplate],
        activities=api.activities(),
    ):
        handle = await temporal_env.client.start_workflow(
            RunTemplate.run,
            _terminal_form_request(terminal),
            id=str(uuid.uuid4()),
            task_queue=task_queue,
        )
        await asyncio.wait_for(api.opened.wait(), timeout=10)
        api.state.update(status="submitted", revision=2, values={"count": 7})
        await handle.signal("form_changed", {"wait_id": api.wait_id, "revision": 2})
        result = await asyncio.wait_for(handle.result(), timeout=20)
    assert result.status == "succeeded"
    assert len(api.completes) == 1
    assert not api.actions
    assert result.trace[-1].node_id == "ask"
    assert result.trace[-1].status == "succeeded"
    history = await handle.fetch_history()
    await Replayer(workflows=[RunTemplate], data_converter=DATA_CONVERTER).replay_workflow(history)

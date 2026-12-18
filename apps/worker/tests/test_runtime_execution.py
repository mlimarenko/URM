"""Tests for runtime improvements: signals, parallel/join, dispatch loop, pools, and sync."""

from __future__ import annotations

import asyncio
import uuid
from collections.abc import Callable
from typing import Any, cast

import pytest
from execution_fixtures import manifest_from_test_specs
from pydantic import AnyHttpUrl, BaseModel
from temporalio import activity
from temporalio.client import Client
from temporalio.testing import WorkflowEnvironment
from temporalio.worker import Worker

from urm_worker.config import WorkerConfig
from urm_worker.dispatcher import DispatchLoop, dispatch_due_decisions
from urm_worker.dry_run import run_dry_run
from urm_worker.expressions import EXPRESSION_ENGINE_VERSION, PRODUCT_FILTERS
from urm_worker.graph import Graph
from urm_worker.internal_api import DueDecisionWait
from urm_worker.plugins import ActionContext, ActionSpec
from urm_worker.run_contract import REPORT_RUN_ACTIVITY, REPORT_RUN_STEPS_ACTIVITY
from urm_worker.run_template import RunTemplate
from urm_worker.sync import SyncActivities
from urm_worker.sync_contract import MailboxBatch, MailboxRecord, SourceRecord, SyncResult
from urm_worker.template_activities import run_compensation
from urm_worker.template_contract import (
    COMPLETE_RUN_DECISION_ACTIVITY,
    EXECUTE_ACTION_ACTIVITY,
    FINISH_TEMPLATE_RUN_ACTIVITY,
    GET_RUN_DECISION_ACTIVITY,
    OPEN_RUN_DECISION_ACTIVITY,
    ActionExecutable,
    CompleteRunDecision,
    ExecuteActionInput,
    ExecuteActionResult,
    ExpressionEngineVersion,
    FinishTemplateRun,
    OpenRunDecision,
    RunTemplateInput,
    RunTemplateSnapshot,
)
from urm_worker.temporal import build_worker_pools
from urm_worker.worker_capacity import ACTION_POOL_ACTIVITIES, WorkerPools, action_task_queue


class _Empty(BaseModel):
    pass


class _BranchIn(BaseModel):
    tag: str


class _BranchOut(BaseModel):
    tag: str


class _FlagOut(BaseModel):
    done: bool


def _dummy_spec(name: str) -> ActionSpec:
    async def handler(_ctx: ActionContext, inputs: BaseModel) -> _BranchOut:
        branch_in = cast("_BranchIn", inputs)
        return _BranchOut(tag=f"out-{branch_in.tag}")

    return ActionSpec(
        name=name,
        inputs=_BranchIn,
        outputs=_BranchOut,
        handler=handler,
        undo=f"{name}.undo",
    )


def _parallel_join_graph() -> Graph:
    return Graph.model_validate(
        {
            "schema_version": 1,
            "start": "fork",
            "nodes": [
                {"id": "fork", "type": "parallel"},
                {
                    "id": "branch_a",
                    "type": "action",
                    "action": "test.branch",
                    "inputs": {"tag": "a"},
                },
                {
                    "id": "branch_b",
                    "type": "action",
                    "action": "test.branch",
                    "inputs": {"tag": "b"},
                },
                {"id": "sync", "type": "join", "wait_for": "all"},
                {
                    "id": "merge",
                    "type": "set",
                    "values": {
                        "joined": "{{ steps.branch_a.output.tag }}+{{ steps.branch_b.output.tag }}"
                    },
                },
            ],
            "edges": [
                {"from": "fork", "to": "branch_a"},
                {"from": "fork", "to": "branch_b"},
                {"from": "branch_a", "to": "sync"},
                {"from": "branch_b", "to": "sync"},
                {"from": "sync", "to": "merge"},
                {"from": "merge", "to": None},
            ],
            "outputs": {"joined": "{{ vars.joined }}"},
            "outputs_schema": {
                "type": "object",
                "title": "Out",
                "properties": {"joined": {"type": "string", "title": "Joined"}},
                "required": ["joined"],
                "additionalProperties": False,
            },
        }
    )


def _snapshot(
    graph: Graph,
    resolve_spec: Callable[[str], ActionSpec],
    *,
    request_id: str = "req-wakeup",
) -> RunTemplateSnapshot:
    return RunTemplateSnapshot(
        template_run_request_id=request_id,
        graph=graph,
        execution_manifest=manifest_from_test_specs(graph, resolve_spec),
        expression_engine=ExpressionEngineVersion(
            version=EXPRESSION_ENGINE_VERSION,
            filters=list(PRODUCT_FILTERS),
        ),
    )


def test_graph_parallel_validation_rejects_bad_topology() -> None:
    single_branch = {
        "schema_version": 1,
        "start": "fork",
        "nodes": [
            {"id": "fork", "type": "parallel"},
            {"id": "a", "type": "set", "values": {"x": "1"}},
        ],
        "edges": [{"from": "fork", "to": "a"}, {"from": "a", "to": None}],
    }
    with pytest.raises(ValueError, match="минимум 2 ветки"):
        Graph.model_validate(single_branch)

    conditional = {
        "schema_version": 1,
        "start": "fork",
        "nodes": [
            {"id": "fork", "type": "parallel"},
            {"id": "a", "type": "set", "values": {"x": "1"}},
            {"id": "b", "type": "set", "values": {"y": "2"}},
        ],
        "edges": [
            {"from": "fork", "to": "a", "when": "true"},
            {"from": "fork", "to": "b"},
            {"from": "a", "to": None},
            {"from": "b", "to": None},
        ],
    }
    with pytest.raises(ValueError, match="безусловными"):
        Graph.model_validate(conditional)


@pytest.mark.asyncio
async def test_parallel_join_dry_run_merges_branch_outputs() -> None:
    graph = _parallel_join_graph()

    def resolver(name: str) -> ActionSpec:
        if name.endswith(".undo"):
            return ActionSpec(
                name=name,
                inputs=_BranchIn,
                outputs=_FlagOut,
                handler=_dummy_spec("test.branch").handler,
            )
        return ActionSpec(
            name=name,
            inputs=_BranchIn,
            outputs=_BranchOut,
            handler=_dummy_spec(name).handler,
            example_output={"tag": "preview"},
            undo=f"{name}.undo",
        )

    request = RunTemplateInput(
        id="dry-parallel",
        template_name="parallel",
        template_revision=1,
        snapshot=_snapshot(graph, resolver, request_id="dry-parallel"),
    )

    def fake_find_action(name: str, *, expected: ActionExecutable | None = None) -> ActionSpec:
        del expected
        return resolver(name)

    outcome = await run_dry_run(request, find_action=fake_find_action)
    assert outcome.status == "succeeded"
    assert outcome.outputs == {"joined": "preview+preview"}
    assert [step.node_type for step in outcome.trace] == [
        "parallel",
        "action",
        "action",
        "join",
        "set",
    ]


@pytest.mark.asyncio(loop_scope="session")
async def test_parallel_join_executes_branches_and_compensates_with_prior_outputs(
    temporal_timer_env: WorkflowEnvironment,
) -> None:
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "fork",
            "nodes": [
                {"id": "fork", "type": "parallel"},
                {
                    "id": "branch_a",
                    "type": "action",
                    "action": "test.branch",
                    "inputs": {"tag": "alpha"},
                },
                {
                    "id": "branch_b",
                    "type": "action",
                    "action": "test.branch",
                    "inputs": {"tag": "beta"},
                },
                {"id": "sync", "type": "join", "wait_for": "all"},
                {
                    "id": "after_join",
                    "type": "action",
                    "action": "test.fail_rollback",
                    "inputs": {"tag": "boom"},
                    "on_fail": "rollback",
                },
            ],
            "edges": [
                {"from": "fork", "to": "branch_a"},
                {"from": "fork", "to": "branch_b"},
                {"from": "branch_a", "to": "sync"},
                {"from": "branch_b", "to": "sync"},
                {"from": "sync", "to": "after_join"},
                {"from": "after_join", "to": None},
            ],
        }
    )

    def resolver(name: str) -> ActionSpec:
        return _dummy_spec(name.removesuffix(".undo"))

    compensated: list[tuple[str, dict[str, Any] | None]] = []

    @activity.defn(name=REPORT_RUN_ACTIVITY)
    async def report_run(_report: object) -> None:
        return None

    @activity.defn(name=FINISH_TEMPLATE_RUN_ACTIVITY)
    async def finish_run(_finish: FinishTemplateRun) -> None:
        return None

    @activity.defn(name=EXECUTE_ACTION_ACTIVITY)
    async def execute_action(req: ExecuteActionInput) -> ExecuteActionResult:
        if req.action == "test.fail_rollback":
            raise RuntimeError("boom after join")
        return ExecuteActionResult(
            detail=f"ran {req.node_id}",
            outputs={"tag": f"out-{req.inputs['tag']}"},
            attempt=1,
        )

    @activity.defn(name=EXECUTE_ACTION_ACTIVITY.replace("execute-action", "compensate-action"))
    async def compensate_action(req: ExecuteActionInput) -> ExecuteActionResult:
        compensated.append((req.node_id, req.prior_outputs))
        return ExecuteActionResult(detail="undone", outputs={"done": True}, attempt=1)

    task_queue = f"urm-wakeup-parallel-{uuid.uuid4()}"
    request = RunTemplateInput(
        id="par-1",
        template_name="parallel",
        template_revision=1,
        snapshot=_snapshot(graph, resolver, request_id="par-1"),
    )

    async with Worker(
        temporal_timer_env.client,
        task_queue=task_queue,
        workflows=[RunTemplate],
        activities=[report_run, finish_run, execute_action, compensate_action],
    ):
        result = await asyncio.wait_for(
            temporal_timer_env.client.execute_workflow(
                RunTemplate.run,
                request,
                id=f"par-{uuid.uuid4()}",
                task_queue=task_queue,
            ),
            timeout=20,
        )

    assert result.status == "failed"
    assert compensated == [
        ("branch_b", {"tag": "out-beta"}),
        ("branch_a", {"tag": "out-alpha"}),
    ]


@pytest.mark.asyncio
async def test_run_compensation_exposes_prior_outputs_on_action_context(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    captured: list[dict[str, Any] | None] = []

    async def undo_handler(ctx: ActionContext, inputs: BaseModel) -> _FlagOut:
        del inputs
        captured.append(ctx.prior_outputs)
        return _FlagOut(done=True)

    undo_spec = ActionSpec(
        name="test.branch.undo",
        inputs=_BranchIn,
        outputs=_FlagOut,
        handler=undo_handler,
    )

    async def fake_pinned_undo(_expected: object) -> ActionSpec:
        return undo_spec

    monkeypatch.setattr("urm_worker.template_activities._pinned_undo_async", fake_pinned_undo)
    pin = manifest_from_test_specs(
        Graph.model_validate(
            {
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    {
                        "id": "a",
                        "type": "action",
                        "action": "test.branch",
                        "inputs": {"tag": "x"},
                    }
                ],
                "edges": [{"from": "a", "to": None}],
            }
        ),
        lambda name: ActionSpec(
            name=name,
            inputs=_BranchIn,
            outputs=_BranchOut,
            handler=_dummy_spec("test.branch").handler,
            undo="test.branch.undo",
        ),
    ).actions[0]

    out = await run_compensation(
        ExecuteActionInput(
            action="test.branch",
            inputs={"tag": "x"},
            max_attempts=1,
            pin=pin,
            node_id="a",
            occurrence=1,
            phase="compensation",
            prior_outputs={"tag": "out-x", "created_id": "123"},
        ),
        api_url="http://127.0.0.1:9",
        internal_token="tok",
        token="step-tok",
    )
    assert out.outputs == {"done": True}
    assert captured == [{"tag": "out-x", "created_id": "123"}]


@pytest.mark.asyncio(loop_scope="session")
async def test_decision_changed_signal_wakes_approval_without_polling_delay(
    temporal_timer_env: WorkflowEnvironment,
) -> None:
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "approve",
            "nodes": [{"id": "approve", "type": "approval", "assignees": "admin"}],
            "edges": [{"from": "approve", "to": None}],
        }
    )
    wait_id = str(uuid.uuid4())
    decided = asyncio.Event()
    decision_state: dict[str, Any] = {
        "wait_id": wait_id,
        "node_id": "approve",
        "occurrence": 1,
        "kind": "approval",
        "status": "waiting",
        "revision": 1,
        "action": None,
    }
    wait_entered = asyncio.Event()

    @activity.defn(name=REPORT_RUN_ACTIVITY)
    async def report_run(_report: object) -> None:
        return None

    @activity.defn(name=FINISH_TEMPLATE_RUN_ACTIVITY)
    async def finish_run(_finish: FinishTemplateRun) -> None:
        return None

    @activity.defn(name=OPEN_RUN_DECISION_ACTIVITY)
    async def open_decision(_req: OpenRunDecision) -> dict[str, Any]:
        wait_entered.set()
        return dict(decision_state)

    @activity.defn(name=GET_RUN_DECISION_ACTIVITY)
    async def get_decision(_wait_id: str) -> dict[str, Any]:
        return dict(decision_state)

    @activity.defn(name=COMPLETE_RUN_DECISION_ACTIVITY)
    async def complete_decision(req: CompleteRunDecision) -> dict[str, Any]:
        del req
        decision_state["status"] = "completed"
        decision_state["revision"] = 3
        decided.set()
        return dict(decision_state)

    task_queue = f"urm-wakeup-signal-{uuid.uuid4()}"
    request = RunTemplateInput(
        id="sig-1",
        template_name="approval",
        template_revision=1,
        snapshot=_snapshot(graph, _dummy_spec, request_id="sig-1"),
    )
    with temporal_timer_env.auto_time_skipping_disabled():
        async with Worker(
            temporal_timer_env.client,
            task_queue=task_queue,
            workflows=[RunTemplate],
            activities=[report_run, finish_run, open_decision, get_decision, complete_decision],
        ):
            handle = await temporal_timer_env.client.start_workflow(
                RunTemplate.run,
                request,
                id=f"sig-{uuid.uuid4()}",
                task_queue=task_queue,
            )
            await asyncio.wait_for(wait_entered.wait(), timeout=10)
            decision_state["status"] = "decided"
            decision_state["revision"] = 2
            decision_state["action"] = "approve"
            await handle.signal("decision_changed", {"wait_id": wait_id, "revision": 2})
            result = await asyncio.wait_for(handle.result(), timeout=10)

    assert decided.is_set()
    assert result.status == "succeeded"


@pytest.mark.asyncio(loop_scope="session")
async def test_build_worker_pools_splits_heavy_action_queue(
    temporal_timer_env: WorkflowEnvironment,
) -> None:
    config = WorkerConfig(task_queue="urm-test", health_listen="127.0.0.1:0")
    pools = build_worker_pools(temporal_timer_env.client, config)
    expected_worker_pools = 2
    assert isinstance(pools, WorkerPools)
    assert len(pools.workers) == expected_worker_pools
    assert pools.workers[0].task_queue == "urm-test"
    assert pools.workers[1].task_queue == action_task_queue("urm-test")
    assert EXECUTE_ACTION_ACTIVITY in ACTION_POOL_ACTIVITIES
    assert REPORT_RUN_ACTIVITY not in ACTION_POOL_ACTIVITIES
    assert REPORT_RUN_STEPS_ACTIVITY not in ACTION_POOL_ACTIVITIES


@pytest.mark.asyncio
async def test_dispatch_loop_dispatches_dirty_topics_and_decisions(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    signaled: list[tuple[str, object]] = []
    synced: list[str] = []

    class FakeHandle:
        def __init__(self, wf_id: str) -> None:
            self.wf_id = wf_id

        async def signal(self, name: str, arg: object) -> None:
            signaled.append((name, arg))

    class FakeClient:
        def get_workflow_handle(self, wf_id: str, run_id: str | None = None) -> FakeHandle:
            del run_id
            return FakeHandle(wf_id)

    async def fake_due(**_kwargs: object) -> list[DueDecisionWait]:
        return [
            DueDecisionWait(
                wait_id="wait-1",
                revision=2,
                status="decided",
                temporal_workflow_id="wf-1",
                temporal_run_id="run-1",
            )
        ]

    async def fake_syncs(_client: object, _config: object) -> object:
        synced.append("called")
        return None

    async def failing_cancels(_client: object, _config: object) -> object:
        raise RuntimeError("transient cancel failure")

    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "tok")
    monkeypatch.setattr("urm_worker.dispatcher.list_due_decisions", fake_due)
    monkeypatch.setattr("urm_worker.dispatcher.trigger_pending_syncs", fake_syncs)
    monkeypatch.setattr("urm_worker.dispatcher.drain_cancel_requests", failing_cancels)

    cfg = WorkerConfig(
        api_url=AnyHttpUrl("http://127.0.0.1:9"),
        health_listen="127.0.0.1:0",
    )
    client = cast("Client", FakeClient())
    count = await dispatch_due_decisions(client, cfg)
    assert count == 1
    assert signaled == [("decision_changed", {"wait_id": "wait-1", "revision": 2})]

    loop = DispatchLoop(client, cfg)
    loop._dirty.clear()
    loop.mark_dirty("cancels")
    loop.mark_dirty("sync_requests")
    await loop.drain_once(sweep=False)
    assert synced == ["called"]


@pytest.mark.asyncio
async def test_sync_source_direct_reads_and_pushes_in_one_activity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    pushed_batches: list[dict[str, Any]] = []
    source = SourceRecord(
        id=str(uuid.uuid4()),
        name="mail-main",
        kind="mail.stalwart",
        config={"url": "https://mail.example"},
    )
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "tok")
    activities = SyncActivities(config=WorkerConfig(health_listen="127.0.0.1:0"))

    async def fake_load(_self: object, source_id: str) -> SourceRecord:
        assert source_id == source.id
        return source

    async def fake_read(_self: object, req: object) -> MailboxBatch:
        del req
        return MailboxBatch(
            source_id=source.id,
            mailboxes=[MailboxRecord(external_id="m1", address="a@example.com", enabled=True)],
        )

    async def fake_push(_self: object, batch: MailboxBatch) -> SyncResult:
        pushed_batches.append(batch.model_dump())
        return SyncResult(mailboxes=len(batch.mailboxes))

    monkeypatch.setattr(SyncActivities, "load_source", fake_load)
    monkeypatch.setattr(SyncActivities, "read_mailboxes", fake_read)
    monkeypatch.setattr(SyncActivities, "push_mailboxes", fake_push)

    result = await activities.sync_source_direct(source.id)
    assert result == SyncResult(mailboxes=1)
    assert len(pushed_batches) == 1
    assert len(pushed_batches[0]["mailboxes"]) == 1

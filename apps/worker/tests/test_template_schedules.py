"""Расписания шаблона: сверка с определениями API, activities и запуск по тику.

Сверка проверяется над фиктивным клиентом Temporal: time-skipping test server
не реализует ``CreateSchedule``/``ListSchedules``, поэтому решение сверки —
завести, обновить интервал, поставить на паузу, снять с паузы, удалить —
проверяется без транспорта (как в ``test_sync.py``). Запуск по расписанию
проверяется на time-skipping test server: воркфлоу ``ScheduledTemplateRun``
ставит заявку через ``POST /internal/template-schedules/{id}/request`` с
детерминированным ``fire_key``, а разбор заявок поднимает обычный прогон
шаблона.
"""

from __future__ import annotations

import asyncio
import json
import uuid
from collections.abc import AsyncIterator, Callable
from dataclasses import dataclass
from datetime import timedelta
from typing import Any, cast

import httpx
import pytest
from execution_fixtures import manifest_from_registered
from temporalio import activity
from temporalio.api.enums.v1 import ScheduleOverlapPolicy as ScheduleOverlapPolicyProto
from temporalio.api.schedule.v1 import Schedule as ScheduleProto
from temporalio.api.workflowservice.v1 import (
    DescribeScheduleRequest,
    DescribeScheduleResponse,
    UpdateScheduleRequest,
    UpdateScheduleResponse,
)
from temporalio.client import (
    Client,
    Schedule,
    ScheduleActionStartWorkflow,
    ScheduleAlreadyRunningError,
    ScheduleIntervalSpec,
    ScheduleOverlapPolicy,
    ScheduleSpec,
    ScheduleState,
)
from temporalio.service import RPCError, RPCStatusCode
from temporalio.testing import WorkflowEnvironment
from temporalio.worker import Worker

from urm_worker import internal_api
from urm_worker import template_activities as template_activities_module
from urm_worker import template_schedules as template_schedules_module
from urm_worker.config import WorkerConfig
from urm_worker.graph import Graph
from urm_worker.internal_api import (
    ScheduledRunRefusedError,
    TemplateScheduleError,
    request_scheduled_run,
)
from urm_worker.run_contract import REPORT_RUN_ACTIVITY, RunReport
from urm_worker.run_template import RunTemplate
from urm_worker.template_activities import (
    build_snapshot,
    reconcile_template_run_drain_schedule,
    start_pending_template_runs,
)
from urm_worker.template_contract import (
    DEFAULT_TEMPLATE_RUN_DRAIN_INTERVAL,
    DRAIN_TEMPLATE_RUNS_SCHEDULE_ID,
    DRAIN_TEMPLATE_RUNS_WORKFLOW,
    EXECUTE_ACTION_ACTIVITY,
    FINISH_TEMPLATE_RUN_ACTIVITY,
    ExecuteActionInput,
    ExecuteActionResult,
    FinishTemplateRun,
    RunTemplateInput,
    RunTemplateResult,
    TemplateRunRequest,
    action_pin,
)
from urm_worker.template_schedule_contract import (
    APPLY_TEMPLATE_SCHEDULE_RECONCILE_ACTIVITY,
    DEFAULT_TEMPLATE_SCHEDULE_RECONCILE_INTERVAL,
    RECONCILE_TEMPLATE_SCHEDULES_WORKFLOW,
    REQUEST_SCHEDULED_TEMPLATE_RUN_ACTIVITY,
    TEMPLATE_SCHEDULE_ID_PREFIX,
    TEMPLATE_SCHEDULE_RECONCILE_SCHEDULE_ID,
    TEMPLATE_SCHEDULE_WORKFLOW,
    TemplateScheduleReconcileResult,
    TemplateScheduleRecord,
)
from urm_worker.template_schedules import (
    TemplateScheduleActivities,
    reconcile_template_schedule_reconcile_schedule,
    reconcile_template_schedules,
    template_schedule_id,
)
from urm_worker.temporal import activities
from urm_worker.workflows import (
    WORKFLOWS,
    ReconcileTemplateSchedules,
    ScheduledTemplateRun,
)

_RECORD_A = "11111111-1111-4111-8111-111111111111"
_RECORD_B = "22222222-2222-4222-8222-222222222222"
_ORPHAN = "33333333-3333-4333-8333-333333333333"
_WORKFLOW_TIMEOUT_SECONDS = 20
_OLD_DRAIN_SECONDS = 5
_CAS_WRITES_LIMIT = 3
_CONCURRENT_RECONCILE_WRITES = 2
_OPERATOR_CATCHUP_SECONDS = 31


def _config(monkeypatch: pytest.MonkeyPatch, *, task_queue: str = "urm") -> WorkerConfig:
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "token")
    return WorkerConfig(health_listen="127.0.0.1:0", task_queue=task_queue)


def _record(
    schedule_id: str,
    *,
    every_seconds: int = 300,
    enabled: bool = True,
    template_name: str = "deploy",
) -> TemplateScheduleRecord:
    return TemplateScheduleRecord(
        id=schedule_id,
        template_name=template_name,
        every_seconds=every_seconds,
        enabled=enabled,
    )


def _schedule(seconds: int, *, paused: bool = False) -> Schedule:
    return Schedule(
        action=ScheduleActionStartWorkflow(
            TEMPLATE_SCHEDULE_WORKFLOW, "ignored", id="ignored-run", task_queue="urm"
        ),
        spec=ScheduleSpec(intervals=[ScheduleIntervalSpec(every=timedelta(seconds=seconds))]),
        state=ScheduleState(paused=paused),
    )


@dataclass
class _FakeListState:
    paused: bool


@dataclass
class _FakeListSchedule:
    spec: ScheduleSpec
    state: _FakeListState


@dataclass
class _FakeListDescription:
    id: str
    schedule: _FakeListSchedule | None


@dataclass
class _FakeDescription:
    schedule: Schedule


@dataclass
class _FakeUpdateInput:
    description: _FakeDescription


class _FakeHandle:
    def __init__(self, client: _FakeClient, handle_id: str) -> None:
        self._client = client
        self._id = handle_id

    async def delete(self) -> None:
        del self._client.schedules[self._id]
        self._client.deleted.append(self._id)

    async def describe(self) -> _FakeDescription:
        return _FakeDescription(self._client.schedules[self._id])

    async def update(self, updater: Callable[[Any], Any]) -> None:
        update = updater(_FakeUpdateInput(_FakeDescription(self._client.schedules[self._id])))
        if update is not None:
            self._client.schedules[self._id] = update.schedule
            self._client.updated.append(self._id)

    async def pause(self) -> None:
        self._client.schedules[self._id].state.paused = True
        self._client.paused.append(self._id)

    async def unpause(self) -> None:
        self._client.schedules[self._id].state.paused = False
        self._client.unpaused.append(self._id)


class _FakeClient:
    """Клиент Temporal ровно в объёме сверки расписаний шаблона.

    Настоящий сервер здесь не годится: time-skipping test server не реализует
    ``CreateSchedule``/``ListSchedules``, а живые расписания проверяются на
    стенде. Проверяется решение сверки, а не транспорт. ``hide_list_schedule``
    прячет тело расписания из списка, оставляя только id, — так проверяется
    запасной путь через ``handle.describe()``.
    """

    def __init__(
        self,
        schedules: dict[str, Schedule] | None = None,
        *,
        hide_list_schedule: bool = False,
    ) -> None:
        self.schedules = dict(schedules or {})
        self.hide_list_schedule = hide_list_schedule
        self.created: list[str] = []
        self.deleted: list[str] = []
        self.updated: list[str] = []
        self.paused: list[str] = []
        self.unpaused: list[str] = []
        self.create_failures: dict[str, Exception] = {}

    async def list_schedules(self) -> AsyncIterator[_FakeListDescription]:
        async def iterate() -> AsyncIterator[_FakeListDescription]:
            for schedule_id, schedule in self.schedules.items():
                current = (
                    None
                    if self.hide_list_schedule
                    else _FakeListSchedule(
                        spec=schedule.spec,
                        state=_FakeListState(paused=schedule.state.paused),
                    )
                )
                yield _FakeListDescription(id=schedule_id, schedule=current)

        return iterate()

    def get_schedule_handle(self, handle_id: str) -> _FakeHandle:
        return _FakeHandle(self, handle_id)

    async def create_schedule(self, handle_id: str, schedule: Schedule, **_kwargs: object) -> None:
        failure = self.create_failures.get(handle_id)
        if failure is not None:
            raise failure
        self.schedules[handle_id] = schedule
        self.created.append(handle_id)


class _DrainRpcClient(_FakeClient):
    """Model 1.29.3: stale CAS updates succeed at RPC level but are not applied."""

    namespace = "admission-tests"
    identity = "admission-worker"

    def __init__(self, seconds: int = 5, *, conflicts: int = 0) -> None:
        super().__init__()
        self.create_failures[DRAIN_TEMPLATE_RUNS_SCHEDULE_ID] = ScheduleAlreadyRunningError()
        self.workflow_service = self
        self.current = ScheduleProto()
        self.current.spec.interval.add().interval.seconds = seconds
        action = self.current.action.start_workflow
        action.workflow_id = f"{DRAIN_TEMPLATE_RUNS_SCHEDULE_ID}-run"
        action.workflow_type.name = DRAIN_TEMPLATE_RUNS_WORKFLOW
        action.task_queue.name = "urm"
        self.current.state.notes = "operator maintenance"
        self.current.policies.catchup_window.seconds = 17
        self.current.policies.pause_on_failure = True
        self.generation = 1
        self.conflicts = conflicts
        self.describes = 0
        self.writes: list[UpdateScheduleRequest] = []
        self.failure: RPCError | None = None
        self.missing_token = False
        self.defer_updates = False
        self.replica_applies = False

    async def describe_schedule(
        self,
        request: DescribeScheduleRequest,
        *,
        retry: bool,
    ) -> DescribeScheduleResponse:
        assert not retry
        assert request.namespace == self.namespace
        assert request.schedule_id == DRAIN_TEMPLATE_RUNS_SCHEDULE_ID
        self.describes += 1
        return DescribeScheduleResponse(
            schedule=self.current,
            conflict_token=b"" if self.missing_token else self.generation.to_bytes(8, "big"),
        )

    async def update_schedule(
        self,
        request: UpdateScheduleRequest,
        *,
        retry: bool,
    ) -> UpdateScheduleResponse:
        assert not retry
        assert request.namespace == self.namespace
        assert request.identity == self.identity
        assert request.schedule_id == DRAIN_TEMPLATE_RUNS_SCHEDULE_ID
        assert request.request_id
        assert request.conflict_token
        self.writes.append(request)
        if self.failure is not None:
            raise self.failure
        if self.conflicts:
            self.conflicts -= 1
            self.generation += 1
            self.current.state.paused = True
            self.current.state.notes = "paused concurrently"
            self.current.policies.catchup_window.seconds = _OPERATOR_CATCHUP_SECONDS
            self.current.policies.overlap_policy = (
                ScheduleOverlapPolicyProto.SCHEDULE_OVERLAP_POLICY_BUFFER_ONE
            )
            self.current.policies.pause_on_failure = False
            if self.replica_applies:
                self.current.spec.interval[0].interval.seconds = 1
        if not self.defer_updates and request.conflict_token == self.generation.to_bytes(8, "big"):
            self.current.CopyFrom(request.schedule)
            self.generation += 1
        return UpdateScheduleResponse()


@pytest.mark.asyncio(loop_scope="session")
async def test_drain_cas_rpc_preserves_concurrent_operator_pause(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    client = _DrainRpcClient(conflicts=1)
    assert await reconcile_template_run_drain_schedule(cast("Client", client), _config(monkeypatch))
    assert len(client.writes) == _CONCURRENT_RECONCILE_WRITES
    assert client.describes == _CONCURRENT_RECONCILE_WRITES + 1
    assert client.writes[0].conflict_token != client.writes[1].conflict_token
    assert client.current.state.paused
    assert client.current.state.notes == "paused concurrently"
    assert client.current.policies.catchup_window.seconds == _OPERATOR_CATCHUP_SECONDS
    assert not client.current.policies.pause_on_failure
    assert client.current.policies.overlap_policy == ScheduleOverlapPolicy.BUFFER_ONE.value
    assert client.current.spec.interval[0].interval.seconds == 1


@pytest.mark.asyncio(loop_scope="session")
async def test_drain_default_is_interactive_one_second(monkeypatch: pytest.MonkeyPatch) -> None:
    client = _FakeClient()
    assert await reconcile_template_run_drain_schedule(cast("Client", client), _config(monkeypatch))
    assert timedelta(seconds=1) == DEFAULT_TEMPLATE_RUN_DRAIN_INTERVAL
    created = client.schedules[DRAIN_TEMPLATE_RUNS_SCHEDULE_ID]
    assert created.spec.intervals == [ScheduleIntervalSpec(every=timedelta(seconds=1))]
    assert created.policy.overlap == ScheduleOverlapPolicy.SKIP


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("paused", [False, True])
async def test_drain_reconciles_existing_five_second_schedule_preserving_operator_state(
    monkeypatch: pytest.MonkeyPatch,
    paused: bool,
) -> None:
    client = _DrainRpcClient()
    client.current.state.paused = paused
    old = ScheduleProto()
    old.CopyFrom(client.current)
    assert await reconcile_template_run_drain_schedule(cast("Client", client), _config(monkeypatch))
    updated = client.current
    assert updated.spec.interval[0].interval.seconds == 1
    assert updated.state == old.state
    assert updated.policies == old.policies
    assert updated.action == old.action
    assert old.spec.interval[0].interval.seconds == _OLD_DRAIN_SECONDS
    assert len(client.writes) == 1
    assert client.created == []
    assert client.paused == client.unpaused == []


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("field", ["task_queue", "workflow", "id"])
async def test_drain_reconciles_existing_action_and_then_stops_updating(
    monkeypatch: pytest.MonkeyPatch,
    field: str,
) -> None:
    client = _DrainRpcClient(1)
    client.current.state.paused = True
    action = client.current.action.start_workflow
    if field == "workflow":
        action.workflow_type.name = "outdated"
    elif field == "id":
        action.workflow_id = "outdated"
    else:
        action.task_queue.name = "outdated"
    old = ScheduleProto()
    old.CopyFrom(client.current)
    config = _config(monkeypatch, task_queue="interactive")
    assert await reconcile_template_run_drain_schedule(cast("Client", client), config)
    current = client.current
    assert current.action.start_workflow.task_queue.name == "interactive"
    assert current.action.start_workflow.workflow_type.name == DRAIN_TEMPLATE_RUNS_WORKFLOW
    assert current.action.start_workflow.workflow_id == f"{DRAIN_TEMPLATE_RUNS_SCHEDULE_ID}-run"
    assert current.state == old.state
    assert current.policies == old.policies
    assert not await reconcile_template_run_drain_schedule(cast("Client", client), config)
    assert len(client.writes) == 1


@pytest.mark.asyncio(loop_scope="session")
async def test_drain_existing_canonical_schedule_is_unchanged(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    client = _DrainRpcClient(1)
    client.current.state.paused = True
    # Actual protobuf serialization preserves server-normalized zero defaults.
    client.current.spec.interval[0].phase.SetInParent()
    client.current.spec.jitter.SetInParent()
    client.current.spec.timezone_name = "UTC"
    client.current.ParseFromString(client.current.SerializeToString())
    old = ScheduleProto()
    old.CopyFrom(client.current)
    assert not await reconcile_template_run_drain_schedule(
        cast("Client", client), _config(monkeypatch)
    )
    assert client.current == old
    assert client.writes == client.created == client.paused == client.unpaused == []


@pytest.mark.asyncio(loop_scope="session")
async def test_drain_cas_conflicts_exhaust_without_overwriting_operator_state(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    client = _DrainRpcClient(conflicts=3)
    rpc_client = cast("Client", client)
    config = _config(monkeypatch)
    with pytest.raises(RuntimeError, match="not confirmed after three updates"):
        await reconcile_template_run_drain_schedule(rpc_client, config)
    assert len(client.writes) == _CAS_WRITES_LIMIT
    assert client.describes == _CAS_WRITES_LIMIT + 1
    assert len({request.request_id for request in client.writes}) == _CAS_WRITES_LIMIT
    assert client.current.state.paused
    assert client.current.state.notes == "paused concurrently"
    assert client.current.policies.catchup_window.seconds == _OPERATOR_CATCHUP_SECONDS
    assert client.current.spec.interval[0].interval.seconds == _OLD_DRAIN_SECONDS


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize(
    "status", [RPCStatusCode.INTERNAL, RPCStatusCode.ABORTED, RPCStatusCode.FAILED_PRECONDITION]
)
async def test_drain_ordinary_rpc_failures_propagate_without_retry(
    monkeypatch: pytest.MonkeyPatch,
    status: RPCStatusCode,
) -> None:
    client = _DrainRpcClient()
    client.failure = RPCError("schedule RPC failed", status, b"")
    rpc_client = cast("Client", client)
    config = _config(monkeypatch)
    with pytest.raises(RPCError) as raised:
        await reconcile_template_run_drain_schedule(rpc_client, config)
    assert raised.value is client.failure
    assert len(client.writes) == client.describes == 1


@pytest.mark.asyncio(loop_scope="session")
async def test_drain_cas_missing_conflict_token_refuses_unconditional_write(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    client = _DrainRpcClient()
    client.missing_token = True
    rpc_client = cast("Client", client)
    config = _config(monkeypatch)
    with pytest.raises(RuntimeError, match="lacks a usable conflict token"):
        await reconcile_template_run_drain_schedule(rpc_client, config)
    assert client.writes == []
    assert client.describes == 1


@pytest.mark.asyncio(loop_scope="session")
async def test_drain_cas_rpc_success_without_observed_application_fails_closed(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    client = _DrainRpcClient()
    client.defer_updates = True
    rpc_client = cast("Client", client)
    config = _config(monkeypatch)
    with pytest.raises(RuntimeError, match="not confirmed after three updates"):
        await reconcile_template_run_drain_schedule(rpc_client, config)
    assert len(client.writes) == _CAS_WRITES_LIMIT
    assert client.describes == _CAS_WRITES_LIMIT + 1
    assert client.current.spec.interval[0].interval.seconds == _OLD_DRAIN_SECONDS


@pytest.mark.asyncio(loop_scope="session")
async def test_drain_cas_concurrent_replica_application_needs_no_second_write(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    client = _DrainRpcClient(conflicts=1)
    client.replica_applies = True
    assert await reconcile_template_run_drain_schedule(cast("Client", client), _config(monkeypatch))
    assert len(client.writes) == 1
    assert client.describes == _CONCURRENT_RECONCILE_WRITES
    assert client.current.state.paused
    assert client.current.spec.interval[0].interval.seconds == 1


@pytest.mark.asyncio(loop_scope="session")
async def test_drain_cas_repairs_missing_action_preserving_state_and_policies(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    client = _DrainRpcClient(1)
    client.current.action.Clear()
    client.current.state.paused = True
    original = ScheduleProto()
    original.CopyFrom(client.current)
    assert await reconcile_template_run_drain_schedule(cast("Client", client), _config(monkeypatch))
    assert client.current.action.start_workflow.workflow_type.name == DRAIN_TEMPLATE_RUNS_WORKFLOW
    assert client.current.state == original.state
    assert client.current.policies == original.policies


@pytest.mark.asyncio(loop_scope="session")
async def test_drain_cas_removes_extra_calendar_firing_rules_without_changing_operator_state(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    client = _DrainRpcClient(1)
    client.current.spec.structured_calendar.add().second.add(start=0, end=59, step=1)
    client.current.state.paused = True
    original = ScheduleProto()
    original.CopyFrom(client.current)
    assert await reconcile_template_run_drain_schedule(cast("Client", client), _config(monkeypatch))
    assert not client.current.spec.structured_calendar
    assert client.current.spec.interval[0].interval.seconds == 1
    assert client.current.state == original.state
    assert client.current.policies == original.policies
    assert not await reconcile_template_run_drain_schedule(
        cast("Client", client), _config(monkeypatch)
    )
    assert len(client.writes) == 1


@pytest.mark.asyncio(loop_scope="session")
async def test_drain_schedule_without_token_is_not_touched(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("URM_INTERNAL_WORKER_TOKEN", raising=False)
    client = _DrainRpcClient()
    assert not await reconcile_template_run_drain_schedule(
        cast("Client", client),
        WorkerConfig(health_listen="127.0.0.1:0"),
    )
    assert client.updated == client.created == []
    assert client.writes == []
    assert client.describes == 0


@pytest.mark.asyncio(loop_scope="session")
async def test_reconcile_creates_a_missing_schedule_with_interval_and_pause(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    config = _config(monkeypatch)

    async def listed(**_kwargs: object) -> list[TemplateScheduleRecord]:
        return [
            _record(_RECORD_A, every_seconds=300, enabled=True),
            _record(_RECORD_B, every_seconds=600, enabled=False),
        ]

    monkeypatch.setattr(template_schedules_module, "list_template_schedules", listed)
    client = _FakeClient()

    result = await reconcile_template_schedules(cast("Client", client), config)

    assert result == TemplateScheduleReconcileResult(created=2)
    assert set(client.created) == {
        template_schedule_id(_RECORD_A),
        template_schedule_id(_RECORD_B),
    }
    enabled = client.schedules[template_schedule_id(_RECORD_A)]
    assert isinstance(enabled.action, ScheduleActionStartWorkflow)
    assert enabled.action.workflow == TEMPLATE_SCHEDULE_WORKFLOW
    assert enabled.spec.intervals[0].every == timedelta(seconds=300)
    assert enabled.state.paused is False
    disabled = client.schedules[template_schedule_id(_RECORD_B)]
    assert disabled.spec.intervals[0].every == timedelta(seconds=600)
    assert disabled.state.paused is True


@pytest.mark.asyncio(loop_scope="session")
async def test_reconcile_updates_the_interval_only_when_it_differs(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    config = _config(monkeypatch)
    schedule_id = template_schedule_id(_RECORD_A)

    async def listed(**_kwargs: object) -> list[TemplateScheduleRecord]:
        return [_record(_RECORD_A, every_seconds=300)]

    monkeypatch.setattr(template_schedules_module, "list_template_schedules", listed)
    # Тело расписания спрятано из списка: интервал читается через describe().
    client = _FakeClient({schedule_id: _schedule(60)}, hide_list_schedule=True)

    first = await reconcile_template_schedules(cast("Client", client), config)

    assert first == TemplateScheduleReconcileResult(updated=1)
    assert client.updated == [schedule_id]
    assert client.schedules[schedule_id].spec.intervals[0].every == timedelta(seconds=300)

    second = await reconcile_template_schedules(cast("Client", client), config)

    assert second == TemplateScheduleReconcileResult()
    assert client.updated == [schedule_id]


@pytest.mark.asyncio(loop_scope="session")
async def test_reconcile_pauses_a_disabled_schedule_and_unpauses_a_re_enabled_one(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    config = _config(monkeypatch)
    disabled_id = template_schedule_id(_RECORD_A)
    enabled_id = template_schedule_id(_RECORD_B)

    async def listed(**_kwargs: object) -> list[TemplateScheduleRecord]:
        return [
            _record(_RECORD_A, every_seconds=300, enabled=False),
            _record(_RECORD_B, every_seconds=300, enabled=True),
        ]

    monkeypatch.setattr(template_schedules_module, "list_template_schedules", listed)
    client = _FakeClient(
        {
            disabled_id: _schedule(300, paused=False),
            enabled_id: _schedule(300, paused=True),
        }
    )

    result = await reconcile_template_schedules(cast("Client", client), config)

    assert result == TemplateScheduleReconcileResult(paused=1, unpaused=1)
    assert client.schedules[disabled_id].state.paused is True
    assert client.schedules[enabled_id].state.paused is False


@pytest.mark.asyncio(loop_scope="session")
async def test_reconcile_deletes_an_orphan_schedule(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    config = _config(monkeypatch)
    wanted_id = template_schedule_id(_RECORD_A)
    orphan_id = template_schedule_id(_ORPHAN)

    async def listed(**_kwargs: object) -> list[TemplateScheduleRecord]:
        return [_record(_RECORD_A)]

    monkeypatch.setattr(template_schedules_module, "list_template_schedules", listed)
    client = _FakeClient({wanted_id: _schedule(300), orphan_id: _schedule(300)})

    result = await reconcile_template_schedules(cast("Client", client), config)

    assert result == TemplateScheduleReconcileResult(deleted=1)
    assert client.deleted == [orphan_id]
    assert orphan_id not in client.schedules


@pytest.mark.asyncio(loop_scope="session")
async def test_reconcile_treats_an_already_running_schedule_as_success(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    config = _config(monkeypatch)
    wanted_id = template_schedule_id(_RECORD_A)

    async def listed(**_kwargs: object) -> list[TemplateScheduleRecord]:
        return [_record(_RECORD_A)]

    monkeypatch.setattr(template_schedules_module, "list_template_schedules", listed)
    client = _FakeClient()
    client.create_failures[wanted_id] = ScheduleAlreadyRunningError()

    result = await reconcile_template_schedules(cast("Client", client), config)

    assert result == TemplateScheduleReconcileResult()
    assert client.created == []


@pytest.mark.asyncio(loop_scope="session")
async def test_one_failing_schedule_does_not_stop_the_others(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    config = _config(monkeypatch)

    async def listed(**_kwargs: object) -> list[TemplateScheduleRecord]:
        return [_record(_RECORD_A), _record(_RECORD_B)]

    monkeypatch.setattr(template_schedules_module, "list_template_schedules", listed)
    client = _FakeClient()
    client.create_failures[template_schedule_id(_RECORD_A)] = RuntimeError("temporal refused")

    result = await reconcile_template_schedules(cast("Client", client), config)

    assert result == TemplateScheduleReconcileResult(created=1, failed=1)
    assert client.created == [template_schedule_id(_RECORD_B)]


@pytest.mark.asyncio(loop_scope="session")
async def test_reconcile_without_an_internal_token_touches_no_schedule(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    async def must_not_be_called(**_kwargs: object) -> list[TemplateScheduleRecord]:
        message = "no token means no API call"
        raise AssertionError(message)

    monkeypatch.setattr(template_schedules_module, "list_template_schedules", must_not_be_called)
    client = _FakeClient()

    result = await reconcile_template_schedules(
        cast("Client", client), WorkerConfig(health_listen="127.0.0.1:0")
    )

    assert result == TemplateScheduleReconcileResult()
    assert client.created == []
    assert client.deleted == []


@pytest.mark.asyncio(loop_scope="session")
async def test_reconcile_schedule_is_created_on_the_fixed_id(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    config = _config(monkeypatch)
    client = _FakeClient()

    created = await reconcile_template_schedule_reconcile_schedule(cast("Client", client), config)

    assert created is True
    schedule = client.schedules[TEMPLATE_SCHEDULE_RECONCILE_SCHEDULE_ID]
    assert isinstance(schedule.action, ScheduleActionStartWorkflow)
    assert schedule.action.workflow == RECONCILE_TEMPLATE_SCHEDULES_WORKFLOW
    assert schedule.spec.intervals[0].every == DEFAULT_TEMPLATE_SCHEDULE_RECONCILE_INTERVAL
    assert not TEMPLATE_SCHEDULE_RECONCILE_SCHEDULE_ID.startswith(TEMPLATE_SCHEDULE_ID_PREFIX)


@pytest.mark.asyncio(loop_scope="session")
async def test_reconcile_schedule_treats_an_already_running_tick_as_success(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    config = _config(monkeypatch)
    client = _FakeClient()

    async def already_running(*_args: object, **_kwargs: object) -> None:
        raise ScheduleAlreadyRunningError

    monkeypatch.setattr(client, "create_schedule", already_running)

    assert (
        await reconcile_template_schedule_reconcile_schedule(cast("Client", client), config)
        is False
    )


@pytest.mark.asyncio
async def test_list_template_schedules_reads_the_api_payload() -> None:
    seen: dict[str, str | None] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["path"] = request.url.path
        seen["auth"] = request.headers.get("authorization")
        return httpx.Response(
            200,
            json=[
                {
                    "id": _RECORD_A,
                    "template_name": "deploy",
                    "every_seconds": 300,
                    "enabled": True,
                }
            ],
        )

    records = await internal_api.list_template_schedules(
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    assert seen["path"] == "/internal/template-schedules"
    assert seen["auth"] == "Bearer tok"
    assert records == [_record(_RECORD_A)]


@pytest.mark.asyncio
async def test_request_scheduled_run_posts_the_fire_key() -> None:
    seen: dict[str, object] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["path"] = request.url.path
        seen["body"] = json.loads(request.content)
        return httpx.Response(
            200,
            json={
                "id": _RECORD_A,
                "template_name": "deploy",
                "template_revision": 1,
                "schedule_id": _RECORD_A,
            },
        )

    await request_scheduled_run(
        _RECORD_A,
        fire_key="run-1",
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    assert seen["path"] == f"/internal/template-schedules/{_RECORD_A}/request"
    assert seen["body"] == {"fire_key": "run-1"}


@pytest.mark.asyncio
@pytest.mark.parametrize("status", [404, 409])
async def test_request_scheduled_run_maps_refusals_to_a_terminal_error(status: int) -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(status, text="refused")

    transport = httpx.MockTransport(handler)
    with pytest.raises(ScheduledRunRefusedError):
        await request_scheduled_run(
            _RECORD_A,
            fire_key="run-1",
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )


@pytest.mark.asyncio
async def test_request_scheduled_run_maps_other_failures_to_a_retryable_error() -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(500, text="boom")

    transport = httpx.MockTransport(handler)
    with pytest.raises(TemplateScheduleError):
        await request_scheduled_run(
            _RECORD_A,
            fire_key="run-1",
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )


def test_template_schedule_activities_and_workflows_are_wired() -> None:
    registered = {
        function.__temporal_activity_definition.name  # type: ignore[attr-defined]
        for function in activities(WorkerConfig(health_listen="127.0.0.1:0"))
    }

    assert registered >= {
        REQUEST_SCHEDULED_TEMPLATE_RUN_ACTIVITY,
        APPLY_TEMPLATE_SCHEDULE_RECONCILE_ACTIVITY,
    }
    assert {workflow.__name__ for workflow in WORKFLOWS} >= {
        "ScheduledTemplateRun",
        "ReconcileTemplateSchedules",
    }


def _published_scheduled_request(request_id: str) -> TemplateRunRequest:
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "launch_form": {
                "kind": "inline",
                "schema": {
                    "type": "object",
                    "title": "Launch",
                    "properties": {"login": {"type": "string", "title": "Login"}},
                    "required": ["login"],
                    "additionalProperties": False,
                },
            },
            "start": "first",
            "nodes": [
                {
                    "id": "first",
                    "type": "action",
                    "action": "e2e.wait_for_flag",
                    "inputs": {"flag": "{{ form.login }}"},
                },
                {
                    "id": "second",
                    "type": "action",
                    "action": "e2e.wait_for_flag",
                    "inputs": {"flag": "{{ form.login }}"},
                },
            ],
            "edges": [
                {"from": "first", "to": "second"},
                {"from": "second", "to": None},
            ],
        }
    )
    return TemplateRunRequest(
        id=request_id,
        template_name="deploy",
        template_revision=2,
        body=graph.model_dump(),
        variables={"login": "jdoe"},
        install_vars={},
        schedule_id=_RECORD_A,
        execution_manifest=manifest_from_registered(graph),
    )


def test_scheduled_request_carries_immutable_execution_provenance() -> None:
    pending = _published_scheduled_request(_RECORD_B)
    request = RunTemplateInput(
        id=pending.id,
        template_name=pending.template_name,
        template_revision=pending.template_revision,
        snapshot=build_snapshot(
            Graph.model_validate(pending.body),
            template_run_request_id=pending.id,
            execution_manifest=pending.execution_manifest,
        ),
        variables=pending.variables,
        schedule_id=pending.schedule_id,
    )

    assert request.snapshot.template_run_request_id == _RECORD_B
    assert request.template_revision == pending.template_revision
    assert request.schedule_id == _RECORD_A
    assert request.snapshot.execution_manifest.launch_form["required"] == ["login"]
    assert request.snapshot.execution_manifest.late_forms == {}


@pytest.mark.asyncio(loop_scope="session")
async def test_scheduled_run_enqueues_with_a_stable_fire_key_and_drains_into_a_run(
    temporal_env: WorkflowEnvironment,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    task_queue = f"urm-template-schedule-{uuid.uuid4()}"
    config = _config(monkeypatch, task_queue=task_queue)
    request_id = "44444444-4444-4444-8444-444444444444"
    workflow_id = f"scheduled-{uuid.uuid4()}"
    fire_keys: list[str] = []
    executed: list[str] = []
    reports: list[RunReport] = []
    finishes: list[FinishTemplateRun] = []
    pending = _published_scheduled_request(request_id)

    def handler(request: httpx.Request) -> httpx.Response:
        path = request.url.path
        if request.method == "POST" and path.endswith("/request"):
            fire_keys.append(json.loads(request.content)["fire_key"])
            if len(fire_keys) == 1:
                return httpx.Response(500, text="transient")
            return httpx.Response(
                200,
                json={
                    "id": request_id,
                    "template_name": "deploy",
                    "template_revision": 2,
                    "schedule_id": _RECORD_A,
                },
            )
        if request.method == "GET" and path == "/internal/template-runs/pending":
            return httpx.Response(200, json={"requests": [pending.model_dump(mode="json")]})
        if request.method == "POST" and path.endswith("/started"):
            return httpx.Response(200, json={})
        message = f"unexpected request: {request.method} {path}"
        raise AssertionError(message)

    transport = httpx.MockTransport(handler)

    async def request_with_transport(
        schedule_id: str, *, fire_key: str, api_url: str, internal_token: str
    ) -> None:
        await internal_api.request_scheduled_run(
            schedule_id,
            fire_key=fire_key,
            api_url=api_url,
            internal_token=internal_token,
            transport=transport,
        )

    async def pending_with_transport(
        *, api_url: str, internal_token: str
    ) -> list[TemplateRunRequest]:
        return await internal_api.list_pending_template_runs(
            api_url=api_url, internal_token=internal_token, transport=transport
        )

    async def started_with_transport(
        run_id: str, *, temporal_run_id: str, api_url: str, internal_token: str
    ) -> None:
        await internal_api.mark_template_run_started(
            run_id,
            temporal_run_id=temporal_run_id,
            api_url=api_url,
            internal_token=internal_token,
            transport=transport,
        )

    monkeypatch.setattr(template_schedules_module, "request_scheduled_run", request_with_transport)
    monkeypatch.setattr(
        template_activities_module, "list_pending_template_runs", pending_with_transport
    )
    monkeypatch.setattr(
        template_activities_module, "mark_template_run_started", started_with_transport
    )

    @activity.defn(name=EXECUTE_ACTION_ACTIVITY)
    async def execute(request_: ExecuteActionInput) -> ExecuteActionResult:
        assert request_.pin == action_pin(pending.execution_manifest, request_.action)
        executed.append(request_.node_id or "")
        return ExecuteActionResult(detail=f"{request_.action}: changed: 1", outputs={})

    @activity.defn(name=REPORT_RUN_ACTIVITY)
    async def report(report_: RunReport) -> None:
        reports.append(report_)

    @activity.defn(name=FINISH_TEMPLATE_RUN_ACTIVITY)
    async def finish(finish_: FinishTemplateRun) -> None:
        finishes.append(finish_)

    schedule_activities = TemplateScheduleActivities(config=config)
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[ScheduledTemplateRun, ReconcileTemplateSchedules, RunTemplate],
        activities=[
            schedule_activities.request_scheduled_template_run,
            execute,
            report,
            finish,
        ],
    ):
        handle = await temporal_env.client.start_workflow(
            ScheduledTemplateRun.run,
            _RECORD_A,
            id=workflow_id,
            task_queue=task_queue,
        )
        # Ограничение — чтобы сломанный воркфлоу был красным тестом, а не
        # вечным ожиданием (тот же приём, что в ``test_temporal.py``).
        await asyncio.wait_for(handle.result(), timeout=_WORKFLOW_TIMEOUT_SECONDS)
        # fire_key стабилен между повторами activity внутри одного исполнения и
        # равен run id воркфлоу — повторный POST не поставит вторую заявку.
        assert fire_keys == [handle.result_run_id, handle.result_run_id]

        drain = await start_pending_template_runs(temporal_env.client, config)

        assert drain.started == 1
        run_result = await asyncio.wait_for(
            temporal_env.client.get_workflow_handle(
                f"template-run-{request_id}", result_type=RunTemplateResult
            ).result(),
            timeout=_WORKFLOW_TIMEOUT_SECONDS,
        )

    assert run_result.status == "succeeded"
    assert executed == ["first", "second"]
    assert reports[-1].schedule_id == _RECORD_A
    assert finishes == [FinishTemplateRun(run_id=request_id, status="succeeded")]

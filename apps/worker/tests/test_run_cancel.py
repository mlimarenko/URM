"""Отмена запусков: чистая логика ``process_cancel_requests`` (какие
идентификаторы уходят в Temporal, что сбой одного не останавливает пачку, что
исход фиксируется только после подтверждения), транспорт ``/internal/*`` через
``httpx.MockTransport`` и сквозной разбор activity против time-skipping test
server.

Сквозной тест идёт через ``SyncRequests`` — то самое короткое расписание
``urm-sync-requests``, которое заводится без источника ``notify.smtp``: этим и
зафиксировано, что отмена не зависит от почтового транспорта. Живой API не
поднимается: список и отчёт подменяются, а отмену подтверждает настоящий
Temporal, — «отменилось ли именно это исполнение» подделкой не проверить.
"""

from __future__ import annotations

import uuid
from datetime import timedelta
from typing import cast
from unittest.mock import AsyncMock, Mock

import httpx
import pytest
from temporalio import activity
from temporalio.api.enums.v1 import WorkflowExecutionStatus
from temporalio.client import Client
from temporalio.testing import WorkflowEnvironment
from temporalio.worker import Replayer, Worker

from urm_worker import run_cancel as run_cancel_module
from urm_worker.config import WorkerConfig
from urm_worker.internal_api import list_cancel_requested_runs, report_run_canceled
from urm_worker.run_cancel import CancelActivities, drain_cancel_requests
from urm_worker.run_contract import (
    APPLY_CANCEL_REQUESTS_ACTIVITY,
    CancelOutcome,
    CancelRequestedRun,
    process_cancel_requests,
)
from urm_worker.sync_contract import (
    APPLY_SYNC_REQUESTS_ACTIVITY,
    SyncRequestResult,
)
from urm_worker.template_contract import RUN_TEMPLATE_WORKFLOW
from urm_worker.temporal import DATA_CONVERTER
from urm_worker.workflows import AccessExpiryTimer, SyncRequests

_TOKEN = "token"

RUN_A = CancelRequestedRun(
    id="11111111-1111-4111-8111-111111111111",
    temporal_workflow_id="wf-a",
    temporal_run_id="run-a",
)
RUN_B = CancelRequestedRun(
    id="22222222-2222-4222-8222-222222222222",
    temporal_workflow_id="wf-b",
    temporal_run_id="run-b",
)


async def _list_a_and_b() -> list[CancelRequestedRun]:
    return [RUN_A, RUN_B]


async def _list_nothing() -> list[CancelRequestedRun]:
    return []


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("workflow_type", [RUN_TEMPLATE_WORKFLOW, "urm.sync-source"])
async def test_drain_dispatches_by_described_type_and_defers_template_terminal_report(
    monkeypatch: pytest.MonkeyPatch, workflow_type: str
) -> None:
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", _TOKEN)
    listed = AsyncMock(return_value=[RUN_A])
    report = AsyncMock()
    handle = Mock()
    handle.describe = AsyncMock(return_value=Mock(workflow_type=workflow_type))
    handle.signal = AsyncMock()
    handle.cancel = AsyncMock()
    handle.result = AsyncMock()
    client = Mock()
    client.get_workflow_handle.return_value = handle
    monkeypatch.setattr(run_cancel_module, "list_cancel_requested_runs", listed)
    monkeypatch.setattr(run_cancel_module, "report_run_canceled", report)

    outcome = await drain_cancel_requests(
        cast("Client", client), WorkerConfig(health_listen="127.0.0.1:0")
    )

    client.get_workflow_handle.assert_called_once_with("wf-a", run_id="run-a")
    handle.describe.assert_awaited_once_with()
    handle.result.assert_not_awaited()
    if workflow_type == RUN_TEMPLATE_WORKFLOW:
        handle.signal.assert_awaited_once_with("cancel")
        handle.cancel.assert_not_awaited()
        report.assert_not_awaited()
        assert outcome == CancelOutcome()
    else:
        handle.cancel.assert_awaited_once_with()
        handle.signal.assert_not_awaited()
        report.assert_awaited_once_with(RUN_A.id, api_url="http://api:8080/", internal_token=_TOKEN)
        assert outcome == CancelOutcome(canceled=1)


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("failed_call", ["describe", "signal"])
async def test_drain_does_not_report_when_template_dispatch_fails(
    monkeypatch: pytest.MonkeyPatch, failed_call: str
) -> None:
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", _TOKEN)
    handle = Mock()
    handle.describe = AsyncMock(return_value=Mock(workflow_type=RUN_TEMPLATE_WORKFLOW))
    handle.signal = AsyncMock()
    handle.cancel = AsyncMock()
    getattr(handle, failed_call).side_effect = RuntimeError("Temporal did not confirm")
    client = Mock()
    client.get_workflow_handle.return_value = handle
    report = AsyncMock()
    monkeypatch.setattr(
        run_cancel_module, "list_cancel_requested_runs", AsyncMock(return_value=[RUN_A])
    )
    monkeypatch.setattr(run_cancel_module, "report_run_canceled", report)

    outcome = await drain_cancel_requests(
        cast("Client", client), WorkerConfig(health_listen="127.0.0.1:0")
    )

    assert outcome == CancelOutcome(failed=1)
    report.assert_not_awaited()
    handle.cancel.assert_not_awaited()


@pytest.mark.asyncio(loop_scope="session")
async def test_deferred_terminal_report_does_not_stop_the_batch() -> None:
    reported: list[str] = []

    async def cancel(workflow_id: str, _run_id: str) -> bool:
        return workflow_id != RUN_A.temporal_workflow_id

    async def report(run_id: str) -> None:
        reported.append(run_id)

    outcome = await process_cancel_requests(_list_a_and_b, cancel, report)

    assert reported == [RUN_B.id]
    assert outcome == CancelOutcome(canceled=1)


@pytest.mark.asyncio(loop_scope="session")
async def test_cancel_uses_the_workflow_and_run_ids_and_reports_the_outcome() -> None:
    canceled: list[tuple[str, str]] = []
    reported: list[str] = []

    async def cancel(workflow_id: str, run_id: str) -> bool:
        canceled.append((workflow_id, run_id))
        return True

    async def report(run_id: str) -> None:
        reported.append(run_id)

    outcome = await process_cancel_requests(_list_a_and_b, cancel, report)

    assert canceled == [("wf-a", "run-a"), ("wf-b", "run-b")]
    assert reported == [RUN_A.id, RUN_B.id], "the outcome is reported per internal run id"
    assert outcome == CancelOutcome(canceled=2)


@pytest.mark.asyncio(loop_scope="session")
async def test_a_cancel_failure_does_not_stop_the_batch_and_is_not_reported_canceled() -> None:
    canceled: list[tuple[str, str]] = []
    reported: list[str] = []
    errors: list[tuple[str, BaseException]] = []

    async def cancel(workflow_id: str, run_id: str) -> bool:
        if workflow_id == RUN_A.temporal_workflow_id:
            message = "Temporal did not confirm"
            raise RuntimeError(message)
        canceled.append((workflow_id, run_id))
        return True

    async def report(run_id: str) -> None:
        reported.append(run_id)

    outcome = await process_cancel_requests(
        _list_a_and_b, cancel, report, on_error=lambda run, error: errors.append((run.id, error))
    )

    assert canceled == [("wf-b", "run-b")], "the second run must still be cancelled"
    assert reported == [RUN_B.id], "a run Temporal did not confirm must never be reported canceled"
    assert [run_id for run_id, _ in errors] == [RUN_A.id], "the failure must be surfaced"
    assert outcome == CancelOutcome(canceled=1, failed=1)


@pytest.mark.asyncio(loop_scope="session")
async def test_an_unreported_outcome_is_not_counted_as_canceled() -> None:
    """Отчёт об исходе — тоже сеть: если он не прошёл, запуск остаётся с
    запросом и повторится на следующем тике, а не считается отменённым."""
    reported: list[str] = []

    async def cancel(_workflow_id: str, _run_id: str) -> bool:
        return True

    async def report(run_id: str) -> None:
        reported.append(run_id)
        if run_id == RUN_A.id:
            message = "api is down"
            raise RuntimeError(message)

    outcome = await process_cancel_requests(_list_a_and_b, cancel, report)

    assert reported == [RUN_A.id, RUN_B.id]
    assert outcome == CancelOutcome(canceled=1, failed=1)


@pytest.mark.asyncio(loop_scope="session")
async def test_no_requested_cancellations_touch_nothing() -> None:
    async def cancel(_workflow_id: str, _run_id: str) -> bool:
        message = "cancel must not be called"
        raise AssertionError(message)

    async def report(_run_id: str) -> None:
        message = "report must not be called"
        raise AssertionError(message)

    outcome = await process_cancel_requests(_list_nothing, cancel, report)

    assert outcome == CancelOutcome()


@pytest.mark.asyncio(loop_scope="session")
async def test_list_cancel_requested_runs_reads_the_api_payload() -> None:
    async def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.path == "/internal/runs/cancel-requested"
        return httpx.Response(
            200,
            json=[
                {
                    "id": RUN_A.id,
                    "temporal_workflow_id": RUN_A.temporal_workflow_id,
                    "temporal_run_id": RUN_A.temporal_run_id,
                }
            ],
        )

    runs = await list_cancel_requested_runs(
        api_url="http://api:8080",
        internal_token=_TOKEN,
        transport=httpx.MockTransport(handler),
    )

    assert runs == [RUN_A]


@pytest.mark.asyncio(loop_scope="session")
async def test_report_run_canceled_calls_the_outcome_endpoint() -> None:
    paths: list[str] = []

    async def handler(request: httpx.Request) -> httpx.Response:
        paths.append(request.url.path)
        return httpx.Response(200, json={"id": RUN_A.id, "status": "canceled"})

    await report_run_canceled(
        RUN_A.id,
        api_url="http://api:8080",
        internal_token=_TOKEN,
        transport=httpx.MockTransport(handler),
    )

    assert paths == [f"/internal/runs/{RUN_A.id}/canceled"]


@pytest.mark.asyncio(loop_scope="session")
async def test_the_sync_requests_tick_cancels_the_target_and_reports_it(
    temporal_env: WorkflowEnvironment,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Короткий тик заявок применяет отмену без источника ``notify.smtp``:
    ``SyncRequests`` не спрашивает про почту вовсе, а расписание заявок
    заводится всегда. Отменяется именно то исполнение, чьи идентификаторы
    названы, исход уходит эндпоинтом."""
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", _TOKEN)
    task_queue = f"urm-run-cancel-{uuid.uuid4()}"
    reported: list[str] = []
    listed: list[tuple[str, str]] = []

    target_handle = await temporal_env.client.start_workflow(
        AccessExpiryTimer.run,
        timedelta(days=1),
        id=f"cancel-target-{uuid.uuid4()}",
        task_queue=task_queue,
    )
    target_run_id = target_handle.result_run_id
    assert target_run_id is not None, "start_workflow always returns the started run id"

    async def fake_list(**_kwargs: object) -> list[CancelRequestedRun]:
        listed.append((target_handle.id, target_run_id))
        return [
            CancelRequestedRun(
                id="internal-target",
                temporal_workflow_id=target_handle.id,
                temporal_run_id=target_run_id,
            )
        ]

    async def fake_report(run_id: str, **_kwargs: object) -> None:
        reported.append(run_id)

    monkeypatch.setattr(run_cancel_module, "list_cancel_requested_runs", fake_list)
    monkeypatch.setattr(run_cancel_module, "report_run_canceled", fake_report)

    config = WorkerConfig(health_listen="127.0.0.1:0")
    cancels = CancelActivities(config=config)

    @activity.defn(name=APPLY_SYNC_REQUESTS_ACTIVITY)
    async def apply_sync_requests() -> SyncRequestResult:
        return SyncRequestResult()

    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[SyncRequests, AccessExpiryTimer],
        activities=[apply_sync_requests, cancels.apply_cancel_requests],
    ):
        await temporal_env.client.execute_workflow(
            SyncRequests.run,
            id=f"sync-requests-{uuid.uuid4()}",
            task_queue=task_queue,
        )

    assert listed == [(target_handle.id, target_run_id)]
    assert reported == ["internal-target"]

    description = await target_handle.describe()
    assert description.status is not None, "a describe always reports a status"
    assert int(description.status) == int(
        WorkflowExecutionStatus.WORKFLOW_EXECUTION_STATUS_CANCELED
    ), "the target execution must actually be canceled"


@pytest.mark.asyncio(loop_scope="session")
async def test_a_missing_token_skips_cancel_requests(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delenv("URM_INTERNAL_WORKER_TOKEN", raising=False)

    async def must_not_be_called(**_kwargs: object) -> list[CancelRequestedRun]:
        message = "no token means no API call"
        raise AssertionError(message)

    monkeypatch.setattr(run_cancel_module, "list_cancel_requested_runs", must_not_be_called)

    outcome = await drain_cancel_requests(
        cast("Client", object()), WorkerConfig(health_listen="127.0.0.1:0")
    )

    assert outcome == CancelOutcome()


@pytest.mark.asyncio(loop_scope="session")
async def test_the_current_sync_requests_history_replays(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Current ticks always drain cancellation and replay their own history."""
    task_queue = f"urm-sync-requests-marker-{uuid.uuid4()}"

    @activity.defn(name=APPLY_SYNC_REQUESTS_ACTIVITY)
    async def apply_sync_requests() -> SyncRequestResult:
        return SyncRequestResult()

    @activity.defn(name=APPLY_CANCEL_REQUESTS_ACTIVITY)
    async def apply_cancel_requests() -> CancelOutcome:
        return CancelOutcome()

    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[SyncRequests],
        activities=[apply_sync_requests, apply_cancel_requests],
    ):
        handle = await temporal_env.client.start_workflow(
            SyncRequests.run,
            id=f"sync-requests-marker-{uuid.uuid4()}",
            task_queue=task_queue,
        )
        await handle.result()
    history = await handle.fetch_history()

    replayer = Replayer(workflows=[SyncRequests], data_converter=DATA_CONVERTER)
    result = await replayer.replay_workflow(history, raise_on_replay_failure=False)
    assert result.replay_failure is None

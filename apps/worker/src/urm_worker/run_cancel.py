"""Отмена запусков из портала: activity, которой короткое расписание заявок
применяет запрошенные отмены.

Ездит на расписании ``urm-sync-requests`` (``sync.py``), а не на часовом
расписании жизненного цикла: то заводится только при наличии источника
``notify.smtp``, и в установке без почты запрос отмены не обрабатывался бы
вовсе. Расписание заявок создаётся всегда, когда есть внутренний токен, и
просыпается каждые тридцать секунд.

Отменять исполнение в Temporal умеет только клиент: он доступен внутри
activity (``activity.client()``), поэтому весь разбор — одна activity, а
воркфлоу остаётся детерминированным. Логика «кого отменять и что считать
исходом» живёт в ``run_contract.process_cancel_requests`` и проверяется
юнит-тестом без Temporal.
"""

from __future__ import annotations

import logging

from temporalio import activity
from temporalio.client import Client

from urm_worker.config import WorkerConfig
from urm_worker.internal_api import list_cancel_requested_runs, report_run_canceled
from urm_worker.run_contract import (
    APPLY_CANCEL_REQUESTS_ACTIVITY,
    CHECK_RUN_CANCEL_REQUEST_ACTIVITY,
    CancelOutcome,
    CancelRequestedRun,
    process_cancel_requests,
)
from urm_worker.template_contract import RUN_TEMPLATE_WORKFLOW

_LOGGER = logging.getLogger(__name__)


class CancelActivities:
    """Activity отмены, связанная с конфигурацией процесса."""

    def __init__(self, config: WorkerConfig) -> None:
        self.config = config

    @activity.defn(name=CHECK_RUN_CANCEL_REQUEST_ACTIVITY)
    async def check_run_cancel_request(self, temporal_run_id: str) -> bool:
        """Read persisted intent for this execution, not signal delivery success."""
        if self.config.internal_token is None:
            raise ValueError("internal token required to check cancellation")
        runs = await list_cancel_requested_runs(
            api_url=str(self.config.api_url),
            internal_token=self.config.internal_token,
        )
        return any(run.temporal_run_id == temporal_run_id for run in runs)

    @activity.defn(name=APPLY_CANCEL_REQUESTS_ACTIVITY)
    async def apply_cancel_requests(self) -> CancelOutcome:
        """Применить отмены с сохранением компенсаций шаблона."""
        return await drain_cancel_requests(activity.client(), self.config)


async def drain_cancel_requests(client: Client, config: WorkerConfig) -> CancelOutcome:
    """Разобрать запросы отмены одним проходом.

    Сбой одного запуска не отменяет остальные: ``process_cancel_requests``
    считает его в ``failed`` и продолжает. Исход фиксируется у API только
    после успешного ``cancel()`` для обычного воркфлоу. Шаблон получает
    сигнал ``cancel`` и сам фиксирует исход после компенсаций; ожидать его
    завершения здесь нельзя — он может ждать эту activity.
    """
    token = config.internal_token
    if token is None:
        _LOGGER.warning("cancel requests skipped: no internal token configured")
        return CancelOutcome()

    async def list_requested() -> list[CancelRequestedRun]:
        return await list_cancel_requested_runs(api_url=str(config.api_url), internal_token=token)

    async def cancel_workflow(workflow_id: str, run_id: str) -> bool:
        handle = client.get_workflow_handle(workflow_id, run_id=run_id)
        description = await handle.describe()
        if description.workflow_type == RUN_TEMPLATE_WORKFLOW:
            await handle.signal("cancel")
            return False
        await handle.cancel()
        return True

    async def report_canceled(run_id: str) -> None:
        await report_run_canceled(run_id, api_url=str(config.api_url), internal_token=token)

    return await process_cancel_requests(
        list_requested,
        cancel_workflow,
        report_canceled,
        on_error=lambda run, _error: _LOGGER.warning(
            "cancelling run %s failed; the batch continues", run.temporal_run_id
        ),
    )

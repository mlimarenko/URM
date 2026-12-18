"""Подключение к Temporal и воркер воркфлоу.

Один путь запуска: ``workflow_worker(config)`` — контекстный менеджер, внутри
которого воркер обслуживает ``config.task_queue`` до выхода из блока.
``build_worker`` вынесен отдельно, чтобы тесты поднимали тот же воркер над
time-skipping test server (``tests/conftest.py``) без сети.
"""

from __future__ import annotations

import logging
from collections.abc import AsyncIterator, Callable, Sequence
from contextlib import asynccontextmanager
from datetime import timedelta
from pathlib import Path

from temporalio.client import Client, TLSConfig
from temporalio.contrib.opentelemetry import TracingInterceptor
from temporalio.contrib.pydantic import pydantic_data_converter
from temporalio.converter import DataConverter
from temporalio.worker import Worker

from urm_worker.config import WorkerConfig
from urm_worker.grant_lifecycle import GrantLifecycleActivities
from urm_worker.metrics import MetricsInterceptor, temporal_runtime
from urm_worker.notification_delivery import NotificationDeliveryActivities
from urm_worker.people_lifecycle import PeopleCreateActivities
from urm_worker.person_offboarding import PersonOffboardingActivities
from urm_worker.resource_operation_runs import ResourceOperationRunActivities
from urm_worker.resource_reads import ResourceReadActivities
from urm_worker.run_cancel import CancelActivities
from urm_worker.run_reporting import RunReportingActivities
from urm_worker.sync import SyncActivities
from urm_worker.template_activities import TemplateActivities
from urm_worker.template_schedules import TemplateScheduleActivities
from urm_worker.worker_capacity import (
    ACTION_POOL_ACTIVITIES,
    ActivityCapacity,
    WorkerPools,
    action_task_queue,
)
from urm_worker.workflows import WORKFLOWS

_LOGGER = logging.getLogger(__name__)

# Единственный конвертер данных воркера: аргументы и результаты воркфлоу —
# pydantic-модели и типы вроде timedelta, которые штатный JSON-конвертер SDK
# не сериализует. Тот же объект использует тестовое окружение (tests/conftest.py).
DATA_CONVERTER: DataConverter = pydantic_data_converter

# По умолчанию SDK не даёт activities времени на завершение (0 с) и сразу
# шлёт им cancel; при SIGTERM даём дописать шаг в API, чтобы не плодить
# повторные отчёты после рестарта.
#
# Это время должен дать процессу и супервизор, иначе бюджет недостижим:
# в Kubernetes отсчёт `terminationGracePeriodSeconds` начинается с того же
# SIGTERM и заканчивается SIGKILL, а после дренажа воркеру нужно ещё погасить
# health-сервер. Манифест развёртывания держит запас над этим значением;
# поднимая его здесь, поднимите и там.
GRACEFUL_SHUTDOWN_TIMEOUT = timedelta(seconds=30)


def activities(config: WorkerConfig) -> Sequence[Callable[..., object]]:
    """Activities воркера. Связаны с конфигурацией процесса (адрес API,
    внутренний токен), чтобы эти значения не ездили в истории воркфлоу."""
    sync = SyncActivities(config=config)
    reporting = RunReportingActivities(config=config)
    grants = GrantLifecycleActivities(config=config)
    people = PeopleCreateActivities(config=config)
    cancels = CancelActivities(config=config)
    templates = TemplateActivities(config=config)
    template_schedules = TemplateScheduleActivities(config=config)
    offboarding = PersonOffboardingActivities(config=config)
    notifications = NotificationDeliveryActivities(config=config)
    resource_reads = ResourceReadActivities(config=config)
    resource_operations = ResourceOperationRunActivities(config=config)
    return (
        resource_operations.apply_operations,
        resource_operations.bind_operation,
        resource_reads.apply_resource_reads,
        notifications.deliver_notifications,
        sync.load_source,
        sync.read_directory,
        sync.push_snapshot,
        sync.read_mailboxes,
        sync.push_mailboxes,
        sync.sync_source_direct,
        sync.apply_sync_requests,
        reporting.report_run,
        reporting.report_run_steps,
        grants.prepare_notices,
        grants.apply_pending_memberships,
        grants.revoke_expired_grants,
        grants.remove_revoked_memberships,
        people.apply_pending_people_creates,
        cancels.apply_cancel_requests,
        cancels.check_run_cancel_request,
        templates.apply_template_run_requests,
        templates.execute_action,
        templates.compensate_action,
        templates.finish_template_run,
        templates.open_run_form,
        templates.get_run_form,
        templates.complete_run_form,
        templates.open_run_decision,
        templates.get_run_decision,
        templates.complete_run_decision,
        templates.materialize_subflow,
        templates.mark_child_started,
        template_schedules.request_scheduled_template_run,
        template_schedules.apply_template_schedule_reconcile,
        offboarding.list_pending,
        offboarding.mark_started,
        offboarding.check_access,
        offboarding.disable_mailboxes,
        offboarding.report_result,
        offboarding.apply_pending_offboardings,
    )


def _tls_config(config: WorkerConfig) -> TLSConfig | None:
    if (
        not config.temporal_tls
        and config.temporal_tls_ca_file is None
        and config.temporal_tls_cert_file is None
        and config.temporal_tls_key_file is None
    ):
        return None
    ca_bytes = (
        Path(config.temporal_tls_ca_file).read_bytes() if config.temporal_tls_ca_file else None
    )
    cert_bytes = (
        Path(config.temporal_tls_cert_file).read_bytes() if config.temporal_tls_cert_file else None
    )
    key_bytes = (
        Path(config.temporal_tls_key_file).read_bytes() if config.temporal_tls_key_file else None
    )
    return TLSConfig(
        server_root_ca_cert=ca_bytes,
        client_cert=cert_bytes,
        client_private_key=key_bytes,
    )


async def connect(config: WorkerConfig) -> Client:
    """Клиент Temporal с конвертером данных воркера и метриками SDK.

    ``runtime`` задаётся только при настроенном OTLP-эндпоинте метрик: без него
    клиент берёт обычный runtime SDK, ровно как до появления метрик.
    """
    tls = _tls_config(config)
    if tls is not None:
        return await Client.connect(
            config.temporal_address,
            namespace=config.temporal_namespace,
            data_converter=DATA_CONVERTER,
            interceptors=[TracingInterceptor()],
            runtime=temporal_runtime(),
            tls=tls,
        )
    return await Client.connect(
        config.temporal_address,
        namespace=config.temporal_namespace,
        data_converter=DATA_CONVERTER,
        # Воркер наследует interceptors клиента: один TracingInterceptor даёт
        # спаны старта/воркфлоу/activity и переносит контекст через заголовки.
        # Без провайдера спаны не записываются, контекст всё равно передаётся.
        interceptors=[TracingInterceptor()],
        runtime=temporal_runtime(),
    )


def build_worker(client: Client, config: WorkerConfig) -> Worker:
    """Воркер на очереди ``config.task_queue`` со всеми воркфлоу и activities."""
    return Worker(
        client,
        task_queue=config.task_queue,
        workflows=WORKFLOWS,
        activities=list(activities(config)),
        # Дописывается после интерсепторов клиента (``TracingInterceptor``
        # остаётся в цепочке) и только измеряет длительность activity.
        interceptors=[MetricsInterceptor()],
        graceful_shutdown_timeout=GRACEFUL_SHUTDOWN_TIMEOUT,
    )


def _activity_name(fn: Callable[..., object]) -> str | None:
    defn = getattr(fn, "__temporal_activity_definition", None)
    name = getattr(defn, "name", None)
    return name if isinstance(name, str) else None


def build_worker_pools(client: Client, config: WorkerConfig) -> WorkerPools:
    """Build two isolated worker queues: workflow/lightweight vs heavy action execution."""
    all_activities = list(activities(config))
    heavy_activities: list[Callable[..., object]] = []
    light_activities: list[Callable[..., object]] = []
    for fn in all_activities:
        name = _activity_name(fn)
        if name in ACTION_POOL_ACTIVITIES:
            heavy_activities.append(fn)
        else:
            light_activities.append(fn)

    workflow_worker_instance = Worker(
        client,
        task_queue=config.task_queue,
        workflows=WORKFLOWS,
        activities=light_activities,
        interceptors=[ActivityCapacity(config.task_queue), MetricsInterceptor()],
        max_concurrent_activities=config.max_concurrent_activities,
        max_concurrent_workflow_tasks=config.max_concurrent_workflow_tasks,
        graceful_shutdown_timeout=GRACEFUL_SHUTDOWN_TIMEOUT,
    )
    action_worker_instance = Worker(
        client,
        task_queue=action_task_queue(config.task_queue),
        activities=heavy_activities,
        interceptors=[MetricsInterceptor()],
        max_concurrent_activities=config.max_concurrent_actions,
        graceful_shutdown_timeout=GRACEFUL_SHUTDOWN_TIMEOUT,
    )
    return WorkerPools(workers=(workflow_worker_instance, action_worker_instance))


@asynccontextmanager
async def workflow_worker(config: WorkerConfig) -> AsyncIterator[Client]:
    """Подключиться, обслуживать очередь внутри блока, корректно остановиться.

    Отдаёт клиент, чтобы вызывающий мог тем же соединением сверить расписания
    (``sync.reconcile_schedules``), не открывая второе.

    Недоступный Temporal — не деградация, а отказ запуска: без движка воркеру
    нечего исполнять, и ошибка ``Client.connect`` уходит наверх, чтобы процесс
    завершился ненулевым кодом и был перезапущен супервизором.
    """
    client = await connect(config)
    worker = build_worker(client, config)
    _LOGGER.info(
        "temporal worker started",
        extra={
            "temporal_address": config.temporal_address,
            "temporal_namespace": config.temporal_namespace,
            "task_queue": config.task_queue,
            "workflows": [workflow.__name__ for workflow in WORKFLOWS],
        },
    )
    try:
        async with worker:
            yield client
    finally:
        _LOGGER.info("temporal worker stopped")


@asynccontextmanager
async def workflow_worker_pools(config: WorkerConfig) -> AsyncIterator[Client]:
    """Connect and serve both workflow and heavy-action task queues concurrently."""
    client = await connect(config)
    pools = build_worker_pools(client, config)
    _LOGGER.info(
        "temporal worker started",
        extra={
            "temporal_address": config.temporal_address,
            "temporal_namespace": config.temporal_namespace,
            "task_queue": config.task_queue,
            "action_task_queue": action_task_queue(config.task_queue),
            "workflows": [workflow.__name__ for workflow in WORKFLOWS],
        },
    )
    try:
        async with pools:
            yield client
    finally:
        _LOGGER.info("temporal worker stopped")

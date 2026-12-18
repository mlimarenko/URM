"""Жизненный цикл процесса воркера."""

from __future__ import annotations

import asyncio
import logging
import signal
from contextlib import suppress

from temporalio.client import Client
from temporalio.service import RPCError, RPCStatusCode

from urm_worker.config import WorkerConfig
from urm_worker.dispatcher import DispatchLoop
from urm_worker.grant_lifecycle import reconcile_grant_lifecycle_schedule
from urm_worker.health import HealthServer
from urm_worker.internal_api import (
    CatalogSyncError,
    InternalApiError,
    ManifestRegistrationError,
    close_shared_clients,
    configure_api_client,
    register_manifest,
    sync_catalog,
)
from urm_worker.notification_delivery import reconcile_notification_delivery_schedule
from urm_worker.people_contract import PEOPLE_CREATE_SCHEDULE_ID
from urm_worker.person_offboarding_contract import DRAIN_OFFBOARDING_SCHEDULE_ID
from urm_worker.plugins import configure_plugin_directory, load_manifest
from urm_worker.resource_operation_contract import RESOURCE_OPERATION_SCHEDULE_ID
from urm_worker.resource_read_contract import RESOURCE_READS_SCHEDULE_ID
from urm_worker.sync import reconcile_schedules
from urm_worker.sync_contract import SYNC_REQUESTS_SCHEDULE_ID
from urm_worker.template_contract import DRAIN_TEMPLATE_RUNS_SCHEDULE_ID
from urm_worker.template_schedule_contract import TEMPLATE_SCHEDULE_RECONCILE_SCHEDULE_ID
from urm_worker.template_schedules import reconcile_template_schedules
from urm_worker.temporal import workflow_worker_pools

_LOGGER = logging.getLogger("urm_worker")

_SHUTDOWN_SIGNALS = (signal.SIGTERM, signal.SIGINT)
_MANIFEST_RETRY_DELAYS = (1.0, 2.0, 4.0)
_OBSOLETE_POLL_SCHEDULE_IDS = (
    DRAIN_TEMPLATE_RUNS_SCHEDULE_ID,
    SYNC_REQUESTS_SCHEDULE_ID,
    PEOPLE_CREATE_SCHEDULE_ID,
    DRAIN_OFFBOARDING_SCHEDULE_ID,
    TEMPLATE_SCHEDULE_RECONCILE_SCHEDULE_ID,
    RESOURCE_READS_SCHEDULE_ID,
    RESOURCE_OPERATION_SCHEDULE_ID,
)


def _install_shutdown_handlers(stop: asyncio.Event) -> None:
    loop = asyncio.get_running_loop()
    for sig in _SHUTDOWN_SIGNALS:
        loop.add_signal_handler(sig, stop.set)


async def _register_plugin_manifest(config: WorkerConfig) -> None:
    """Регистрирует манифест плагинов в API при старте.

    Деградация, не жёсткий отказ, но только для сетевой части: отсутствие
    токена или недоступность API логируются и не мешают worker'у продолжить
    поднимать health-сервер и Temporal-воркер —
    эта функция вызывается уже после того, как оба подняты. ``load_manifest()``
    же не перехватывается здесь: битый плагин в образе — не деградируемый
    сбой внешнего сервиса, а причина не запускаться вовсе (тот же принцип,
    которым сам loader обязан падать на битой точке входа, а не молчать).
    """
    if config.internal_token is None:
        _LOGGER.warning("plugin manifest registration skipped: no internal token configured")
        return

    manifest = load_manifest()
    if not manifest.plugins:
        _LOGGER.warning(
            "discovered plugin snapshot is empty; API catalog will clear",
            extra={
                "plugins": len(manifest.plugins),
                "providers": len(manifest.providers),
                "actions": len(manifest.actions),
            },
        )
    for attempt in range(len(_MANIFEST_RETRY_DELAYS) + 1):
        try:
            summary = await register_manifest(
                manifest,
                api_url=str(config.api_url),
                internal_token=config.internal_token,
            )
            break
        except ManifestRegistrationError:
            if attempt >= len(_MANIFEST_RETRY_DELAYS):
                _LOGGER.exception("plugin manifest registration failed")
                return
            _LOGGER.warning(
                "plugin manifest registration failed; retrying",
                extra={"attempt": attempt + 1},
            )
            await asyncio.sleep(_MANIFEST_RETRY_DELAYS[attempt])

    _LOGGER.info(
        "plugin manifest registered",
        extra={"providers": summary.providers, "actions": summary.actions},
    )


async def _delete_obsolete_poll_schedules(client: Client) -> None:
    """Remove legacy 1s/30s polling schedules replaced by event-driven DispatchLoop."""
    for schedule_id in _OBSOLETE_POLL_SCHEDULE_IDS:
        try:
            await client.get_schedule_handle(schedule_id).delete()
            _LOGGER.info("removed obsolete polling schedule", extra={"schedule_id": schedule_id})
        except RPCError as error:
            if error.status != RPCStatusCode.NOT_FOUND:
                _LOGGER.warning(
                    "failed removing obsolete schedule",
                    extra={"schedule_id": schedule_id},
                )


async def _sync_catalog(config: WorkerConfig) -> None:
    """Запустить синхронизацию каталога шаблонов после регистрации манифеста.

    Деградация та же, что у регистрации манифеста: недоступный API логируется
    и не мешает worker'у поднимать health-сервер и Temporal-воркер. Публикация
    каталога — решение API (fail-closed), воркер лишь запускает её, поэтому
    сбой синхронизации не точка отказа старта. Сводка печатается по статусам,
    отвергнутые шаблоны названы по имени на уровне ``error``; тела документов
    и содержимое записей в лог не попадают.
    """
    if config.internal_token is None:
        _LOGGER.warning("template catalog sync skipped: no internal token configured")
        return

    try:
        summary = await sync_catalog(
            api_url=str(config.api_url),
            internal_token=config.internal_token,
        )
    except CatalogSyncError:
        _LOGGER.exception("template catalog sync failed")
        return

    statuses: dict[str, int] = {}
    for item in summary.items:
        statuses[item.status] = statuses.get(item.status, 0) + 1
    _LOGGER.info(
        "template catalog synced",
        extra={"templates": len(summary.items), "statuses": statuses},
    )
    for item in summary.items:
        if item.status == "rejected":
            _LOGGER.error(
                "template catalog entry rejected",
                extra={"template": item.name, "error": item.error},
            )


async def _reconcile_sync_schedules(client: Client, config: WorkerConfig) -> None:
    """Сверить расписания синхронизации источников при старте.

    Деградирует так же, как регистрация манифеста: недоступный API не мешает
    воркеру обслуживать очередь, а уже созданные расписания продолжают
    работать без этой сверки.
    """
    try:
        schedules = await reconcile_schedules(client, config)
    except (InternalApiError, RPCError):
        _LOGGER.exception("sync schedule reconciliation failed")
        return
    _LOGGER.info("sync schedules reconciled", extra={"schedules": len(schedules)})


async def _reconcile_template_schedules(client: Client, config: WorkerConfig) -> None:
    """Сверить расписания шаблонов при старте.

    Деградирует так же, как сверка синхронизации: недоступный API не мешает
    воркеру обслуживать очередь, а уже созданные расписания продолжают
    работать без этой сверки.
    """
    try:
        result = await reconcile_template_schedules(client, config)
    except (InternalApiError, RPCError):
        _LOGGER.exception("template schedule reconciliation failed")
        return
    _LOGGER.info("template schedules reconciled", extra={"result": result.model_dump()})


async def _reconcile_grant_lifecycle_schedule(client: Client, config: WorkerConfig) -> None:
    """Завести расписание жизненного цикла, если настроен транспорт.

    Деградирует так же, как сверка синхронизации: недоступный API не мешает
    воркеру обслуживать очередь. Без источника ``notify.smtp`` расписание не
    заводится вовсе — воркфлоу остаётся спящим.
    """
    try:
        scheduled = await reconcile_grant_lifecycle_schedule(client, config)
    except (InternalApiError, RPCError):
        _LOGGER.exception("grant lifecycle schedule reconciliation failed")
        return
    _LOGGER.info("grant lifecycle schedule reconciled", extra={"scheduled": scheduled})


async def _reconcile_notification_delivery_schedule(client: Client, config: WorkerConfig) -> None:
    try:
        scheduled = await reconcile_notification_delivery_schedule(client, config)
    except RPCError:
        _LOGGER.warning("notification delivery schedule reconciliation failed")
        return
    _LOGGER.info("notification delivery schedule reconciled", extra={"scheduled": scheduled})


async def main(config: WorkerConfig, stop: asyncio.Event | None = None) -> None:
    """Поднять health-сервер и Temporal-воркер, дождаться сигнала завершения, закрыться.

    Порядок: health → Temporal-воркер → регистрация манифеста → синхронизация
    каталога шаблонов → ожидание сигнала. Выход из блока ``workflow_worker`` —
    graceful shutdown воркера (дорабатывает взятые задачи), потом гасится
    health-сервер.
    """
    configure_api_client(
        timeout_seconds=config.api_timeout_seconds,
        ca_file=config.api_ca_file,
    )
    configure_plugin_directory(config.plugin_dir)
    host, port = config.health_endpoint
    health = HealthServer(host, port)
    health.start()
    shutdown = asyncio.Event() if stop is None else stop
    if stop is None:
        _install_shutdown_handlers(shutdown)
    _LOGGER.info("worker started", extra={"health_port": health.port, **config.describe()})
    try:
        async with workflow_worker_pools(config) as client:
            await _register_plugin_manifest(config)
            await _sync_catalog(config)
            await _delete_obsolete_poll_schedules(client)
            await _reconcile_notification_delivery_schedule(client, config)
            await _reconcile_sync_schedules(client, config)
            await _reconcile_grant_lifecycle_schedule(client, config)
            await _reconcile_template_schedules(client, config)
            dispatcher = DispatchLoop(client, config)
            dispatch_task = asyncio.create_task(dispatcher.run(shutdown), name="urm-dispatch-loop")
            health.set_ready(True)
            try:
                await shutdown.wait()
            finally:
                health.set_ready(False)
                dispatch_task.cancel()
                with suppress(asyncio.CancelledError):
                    await dispatch_task
    finally:
        await close_shared_clients()
        health.stop()
        _LOGGER.info("worker stopped")

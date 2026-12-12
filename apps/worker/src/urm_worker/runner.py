"""Жизненный цикл процесса воркера."""

from __future__ import annotations

import asyncio
import logging
import signal

from temporalio.client import Client
from temporalio.service import RPCError

from urm_worker.config import WorkerConfig
from urm_worker.grant_lifecycle import reconcile_grant_lifecycle_schedule
from urm_worker.health import HealthServer
from urm_worker.internal_api import (
    CatalogSyncError,
    InternalApiError,
    ManifestRegistrationError,
    register_manifest,
    sync_catalog,
)
from urm_worker.notification_delivery import reconcile_notification_delivery_schedule
from urm_worker.people_lifecycle import reconcile_people_create_schedule
from urm_worker.person_offboarding import reconcile_offboarding_schedule
from urm_worker.plugins import load_manifest
from urm_worker.resource_operation_runs import reconcile_resource_operation_schedule
from urm_worker.resource_reads import reconcile_resource_read_schedule
from urm_worker.sync import reconcile_schedules, reconcile_sync_request_schedule
from urm_worker.template_activities import reconcile_template_run_drain_schedule
from urm_worker.template_schedules import (
    reconcile_template_schedule_reconcile_schedule,
    reconcile_template_schedules,
)
from urm_worker.temporal import workflow_worker

_LOGGER = logging.getLogger("urm_worker")

_SHUTDOWN_SIGNALS = (signal.SIGTERM, signal.SIGINT)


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
    try:
        summary = await register_manifest(
            manifest,
            api_url=str(config.api_url),
            internal_token=config.internal_token,
        )
    except ManifestRegistrationError:
        _LOGGER.exception("plugin manifest registration failed")
        return

    _LOGGER.info(
        "plugin manifest registered",
        extra={"providers": summary.providers, "actions": summary.actions},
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


async def _reconcile_sync_request_schedule(client: Client, config: WorkerConfig) -> None:
    """Завести расписание разбора заявок «синхронизировать сейчас».

    Деградирует так же, как сверка синхронизации: недоступный Temporal не
    мешает воркеру обслуживать очередь, а API-ошибки уже пойманы внутри
    сверки расписаний.
    """
    try:
        scheduled = await reconcile_sync_request_schedule(client, config)
    except RPCError:
        _LOGGER.exception("sync request schedule reconciliation failed")
        return
    _LOGGER.info("sync request schedule reconciled", extra={"scheduled": scheduled})


async def _reconcile_template_run_drain_schedule(client: Client, config: WorkerConfig) -> None:
    """Завести расписание разбора заявок на запуск шаблона.

    Деградирует так же, как расписание заявок синхронизации: недоступный
    Temporal не мешает воркеру обслуживать очередь, а без внутреннего токена
    заводить нечего.
    """
    try:
        scheduled = await reconcile_template_run_drain_schedule(client, config)
    except RPCError:
        _LOGGER.exception("template run schedule reconciliation failed")
        return
    _LOGGER.info("template run schedule reconciled", extra={"scheduled": scheduled})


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


async def _reconcile_template_schedule_reconcile_schedule(
    client: Client, config: WorkerConfig
) -> None:
    """Завести расписание периодической сверки расписаний шаблонов.

    Деградирует так же, как расписание заявок синхронизации: недоступный
    Temporal не мешает воркеру обслуживать очередь, а без внутреннего токена
    заводить нечего.
    """
    try:
        scheduled = await reconcile_template_schedule_reconcile_schedule(client, config)
    except RPCError:
        _LOGGER.exception("template schedule reconciliation schedule failed")
        return
    _LOGGER.info(
        "template schedule reconciliation schedule reconciled", extra={"scheduled": scheduled}
    )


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


async def _reconcile_people_create_schedule(client: Client, config: WorkerConfig) -> None:
    """Завести расписание создания учёток.

    Деградирует так же, как сверка синхронизации: недоступный API не мешает
    воркеру обслуживать очередь. Без внутреннего токена расписание не заводится
    вовсе — воркфлоу остаётся спящим.
    """
    try:
        scheduled = await reconcile_people_create_schedule(client, config)
    except (InternalApiError, RPCError):
        _LOGGER.exception("people create schedule reconciliation failed")
        return
    _LOGGER.info("people create schedule reconciled", extra={"scheduled": scheduled})


async def _reconcile_offboarding_schedule(client: Client, config: WorkerConfig) -> None:
    """Завести расписание разбора заявок на отключение.

    Деградирует так же, как расписание создания учёток: недоступный API не
    мешает воркеру обслуживать очередь. Без внутреннего токена расписание не
    заводится вовсе — воркфлоу остаётся спящим.
    """
    try:
        scheduled = await reconcile_offboarding_schedule(client, config)
    except (InternalApiError, RPCError):
        _LOGGER.exception("person offboarding schedule reconciliation failed")
        return
    _LOGGER.info("person offboarding schedule reconciled", extra={"scheduled": scheduled})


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
    host, port = config.health_endpoint
    health = HealthServer(host, port)
    health.start()
    shutdown = asyncio.Event() if stop is None else stop
    if stop is None:
        _install_shutdown_handlers(shutdown)
    _LOGGER.info("worker started", extra={"health_port": health.port, **config.describe()})
    try:
        async with workflow_worker(config) as client:
            await _register_plugin_manifest(config)
            try:
                await reconcile_resource_read_schedule(client, config)
                await reconcile_resource_operation_schedule(client, config)
            except RPCError:
                _LOGGER.warning("resource schedule reconciliation failed")
            await _sync_catalog(config)
            await _reconcile_notification_delivery_schedule(client, config)
            await _reconcile_sync_schedules(client, config)
            await _reconcile_grant_lifecycle_schedule(client, config)
            await _reconcile_people_create_schedule(client, config)
            await _reconcile_offboarding_schedule(client, config)
            await _reconcile_sync_request_schedule(client, config)
            await _reconcile_template_run_drain_schedule(client, config)
            await _reconcile_template_schedules(client, config)
            await _reconcile_template_schedule_reconcile_schedule(client, config)
            await shutdown.wait()
    finally:
        health.stop()
        _LOGGER.info("worker stopped")

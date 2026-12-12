"""Расписания шаблона: сверка расписаний Temporal с определениями API,
activity запуска по тику и activity самой сверки.

Определения расписаний — источник правды (``enabled`` и ``every_seconds``);
Temporal хранит их проекцию. Сверка заводит недостающие расписания, обновляет
изменившийся интервал, ставит и снимает паузу по ``enabled`` и удаляет
расписания исчезнувших определений. Сбой одного расписания не останавливает
остальные: он попадает в счётчик ``failed`` и в лог.

Activity запуска по тику ставит в API заявку на прогон через
``POST /internal/template-schedules/{id}/request``. Длинный прогон поднимает
обычный разбор заявок (``template_activities``) — расписание лишь ставит заявку.
"""

from __future__ import annotations

import logging
from collections.abc import Callable
from dataclasses import dataclass, replace
from datetime import timedelta

from temporalio import activity
from temporalio.client import (
    Client,
    Schedule,
    ScheduleActionStartWorkflow,
    ScheduleAlreadyRunningError,
    ScheduleIntervalSpec,
    ScheduleListDescription,
    ScheduleSpec,
    ScheduleState,
    ScheduleUpdate,
    ScheduleUpdateInput,
)

from urm_worker.config import WorkerConfig
from urm_worker.internal_api import (
    ScheduledRunRefusedError,
    list_template_schedules,
    request_scheduled_run,
)
from urm_worker.template_schedule_contract import (
    APPLY_TEMPLATE_SCHEDULE_RECONCILE_ACTIVITY,
    DEFAULT_TEMPLATE_SCHEDULE_RECONCILE_INTERVAL,
    RECONCILE_TEMPLATE_SCHEDULES_WORKFLOW,
    REQUEST_SCHEDULED_TEMPLATE_RUN_ACTIVITY,
    TEMPLATE_SCHEDULE_ID_PREFIX,
    TEMPLATE_SCHEDULE_RECONCILE_SCHEDULE_ID,
    TEMPLATE_SCHEDULE_WORKFLOW,
    ScheduledTemplateRunRequest,
    TemplateScheduleReconcileResult,
    TemplateScheduleRecord,
)

_LOGGER = logging.getLogger(__name__)


def template_schedule_id(schedule_id: str) -> str:
    """Идентификатор расписания шаблона — детерминированный, чтобы сверка
    отличала «своё» расписание от чужого без внешнего реестра."""
    return f"{TEMPLATE_SCHEDULE_ID_PREFIX}{schedule_id}"


def _is_managed(schedule_id: str) -> bool:
    """Принадлежит ли расписание сверке шаблонов.

    Служебное расписание сверки пропускается явно: его идентификатор под
    префикс не попадает, но полагаться на это совпадение одним условием нельзя —
    префикс может измениться, а совпадение тогда молча стёрло бы тик.
    """
    return schedule_id.startswith(TEMPLATE_SCHEDULE_ID_PREFIX) and (
        schedule_id != TEMPLATE_SCHEDULE_RECONCILE_SCHEDULE_ID
    )


def _interval_updater(interval: timedelta) -> Callable[[ScheduleUpdateInput], ScheduleUpdate]:
    """Обновление спецификации расписания до одного интервала.

    Callback может вызываться несколько раз (конфликт-резолюция SDK), поэтому
    новое расписание строится из текущего описания каждый раз, а не из
    захваченного снаружи.
    """

    def updater(update_input: ScheduleUpdateInput) -> ScheduleUpdate:
        return ScheduleUpdate(
            schedule=replace(
                update_input.description.schedule,
                spec=ScheduleSpec(intervals=[ScheduleIntervalSpec(every=interval)]),
            )
        )

    return updater


async def _existing_schedules(client: Client) -> dict[str, ScheduleListDescription]:
    """Расписания, которыми владеет сверка, по их идентификаторам.

    Служебное расписание сверки в набор не попадает: иначе сверка сочла бы его
    чужим и удалила собственный тик.
    """
    existing: dict[str, ScheduleListDescription] = {}
    async for description in await client.list_schedules():
        if _is_managed(description.id):
            existing[description.id] = description
    return existing


async def _create_missing(
    client: Client,
    config: WorkerConfig,
    schedule_id: str,
    record: TemplateScheduleRecord,
) -> bool:
    """Завести расписание шаблона; ``True`` — завели.

    ``ScheduleAlreadyRunningError`` — гонка двух реплик: успех, а не отказ
    старта. ``trigger_immediately=False``: включённое расписание начнёт
    стрелять по своему интервалу, а не немедленным запуском при старте воркера.
    """
    interval = timedelta(seconds=record.every_seconds)
    try:
        await client.create_schedule(
            schedule_id,
            Schedule(
                action=ScheduleActionStartWorkflow(
                    TEMPLATE_SCHEDULE_WORKFLOW,
                    record.id,
                    id=f"{schedule_id}-run",
                    task_queue=config.task_queue,
                ),
                spec=ScheduleSpec(intervals=[ScheduleIntervalSpec(every=interval)]),
                state=ScheduleState(paused=not record.enabled),
            ),
            trigger_immediately=False,
        )
    except ScheduleAlreadyRunningError:
        _LOGGER.debug("the schedule of template %s already exists", record.template_name)
        return False
    _LOGGER.info("scheduled the runs of template %s", record.template_name)
    return True


async def _update_existing(
    client: Client,
    schedule_id: str,
    record: TemplateScheduleRecord,
    description: ScheduleListDescription,
) -> tuple[bool, bool, bool]:
    """Привести существующее расписание к определению.

    Возвращает ``(updated, paused, unpaused)``: что именно изменилось. Интервал
    читается из тела расписания в списке, а если сервер его не отдал (старая
    версия без advanced visibility) — через ``handle.describe()``.
    """
    handle = client.get_schedule_handle(schedule_id)
    listed = description.schedule
    if listed is None:
        described = await handle.describe()
        spec = described.schedule.spec
        paused = described.schedule.state.paused
    else:
        spec = listed.spec
        paused = listed.state.paused

    updated = False
    wanted_interval = timedelta(seconds=record.every_seconds)
    if not spec.intervals or spec.intervals[0].every != wanted_interval:
        await handle.update(_interval_updater(wanted_interval))
        updated = True
        _LOGGER.info("updated the interval of the schedule of template %s", record.template_name)

    if paused == (not record.enabled):
        return updated, False, False
    if record.enabled:
        await handle.unpause()
        _LOGGER.info("unpaused the schedule of template %s", record.template_name)
        return updated, False, True
    await handle.pause()
    _LOGGER.info("paused the schedule of template %s", record.template_name)
    return updated, True, False


async def reconcile_template_schedules(
    client: Client, config: WorkerConfig
) -> TemplateScheduleReconcileResult:
    """Привести расписания Temporal в соответствие с определениями API.

    Удаляет расписания исчезнувших определений (иначе удалённое расписание
    продолжало бы стрелять вечно), заводит недостающие и приводит существующие
    к текущему интервалу и ``enabled``. Сбой одного расписания не останавливает
    остальные — он виден в ``failed`` и в логе.

    Без внутреннего токена заводить нечего: сверка — обычная деградация, а не
    отказ старта воркера.
    """
    result = TemplateScheduleReconcileResult()
    if config.internal_token is None:
        _LOGGER.warning("template schedules skipped: no internal token configured")
        return result

    records = await list_template_schedules(
        api_url=str(config.api_url),
        internal_token=config.internal_token,
    )
    wanted = {template_schedule_id(record.id): record for record in records}
    existing = await _existing_schedules(client)

    for stale_id in set(existing) - set(wanted):
        try:
            await client.get_schedule_handle(stale_id).delete()
        except Exception:  # одно расписание не должно останавливать остальные
            result.failed += 1
            _LOGGER.warning("failed to delete the schedule of a removed template: %s", stale_id)
            continue
        result.deleted += 1
        _LOGGER.info("removed the schedule of a template that no longer exists: %s", stale_id)

    for schedule_id, record in wanted.items():
        try:
            if schedule_id in existing:
                updated, paused, unpaused = await _update_existing(
                    client, schedule_id, record, existing[schedule_id]
                )
                result.updated += int(updated)
                result.paused += int(paused)
                result.unpaused += int(unpaused)
            elif await _create_missing(client, config, schedule_id, record):
                result.created += 1
        except Exception:  # одно расписание не должно останавливать остальные
            result.failed += 1
            _LOGGER.warning(
                "failed to reconcile the schedule of template %s; the batch continues",
                record.template_name,
            )
    return result


async def reconcile_template_schedule_reconcile_schedule(
    client: Client, config: WorkerConfig
) -> bool:
    """Завести короткое расписание сверки расписаний, если его ещё нет.

    Отдельное расписание на фиксированном идентификаторе, как у заявок
    синхронизации: заведённое или выключенное оператором расписание должно
    доехать быстро. ``ScheduleAlreadyRunningError`` — гонка двух реплик, успех,
    а не отказ старта.
    """
    if config.internal_token is None:
        _LOGGER.warning("template schedule reconciliation skipped: no internal token configured")
        return False

    try:
        await client.create_schedule(
            TEMPLATE_SCHEDULE_RECONCILE_SCHEDULE_ID,
            Schedule(
                action=ScheduleActionStartWorkflow(
                    RECONCILE_TEMPLATE_SCHEDULES_WORKFLOW,
                    id=f"{TEMPLATE_SCHEDULE_RECONCILE_SCHEDULE_ID}-run",
                    task_queue=config.task_queue,
                ),
                spec=ScheduleSpec(
                    intervals=[
                        ScheduleIntervalSpec(every=DEFAULT_TEMPLATE_SCHEDULE_RECONCILE_INTERVAL)
                    ],
                ),
            ),
            trigger_immediately=True,
        )
    except ScheduleAlreadyRunningError:
        _LOGGER.debug("the template schedule reconciliation already exists")
        return False

    _LOGGER.info("scheduled the template schedule reconciliation")
    return True


@dataclass(frozen=True)
class TemplateScheduleActivities:
    """Activities расписаний шаблона, связанные с конфигурацией процесса.

    Адрес API и внутренний токен приходят из конфигурации, а не из аргументов
    воркфлоу: они не должны попадать в историю воркфлоу — тот же принцип, что
    у ``sync.SyncActivities``.
    """

    config: WorkerConfig

    def _internal_token(self) -> str:
        token = self.config.internal_token
        if token is None:
            message = "расписания шаблона требуют URM_INTERNAL_WORKER_TOKEN"
            raise RuntimeError(message)
        return token

    @activity.defn(name=REQUEST_SCHEDULED_TEMPLATE_RUN_ACTIVITY)
    async def request_scheduled_template_run(self, request: ScheduledTemplateRunRequest) -> None:
        """Поставить заявку на прогон по тику расписания.

        Отказ API (404/409) терминален: расписание исчезло или выключено —
        повтор не поможет, поэтому логируем и завершаем activity успешно.
        Прочие сбои уходят наверх, и Temporal повторяет activity.
        """
        try:
            await request_scheduled_run(
                request.schedule_id,
                fire_key=request.fire_key,
                api_url=str(self.config.api_url),
                internal_token=self._internal_token(),
            )
        except ScheduledRunRefusedError:
            _LOGGER.warning(
                "the scheduled run of schedule %s was refused; not retrying",
                request.schedule_id,
            )

    @activity.defn(name=APPLY_TEMPLATE_SCHEDULE_RECONCILE_ACTIVITY)
    async def apply_template_schedule_reconcile(self) -> TemplateScheduleReconcileResult:
        """Сверить расписания шаблона.

        Клиент Temporal берётся у воркера (``activity.client()``): список,
        правку и удаление расписаний можно делать только клиентом, а activity —
        единственное место в воркфлоу-контуре, где допустимо внешнее
        взаимодействие.
        """
        return await reconcile_template_schedules(activity.client(), self.config)

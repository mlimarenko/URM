"""Жизненный цикл создания учёток: воркфлоу ``urm.people-create``, его
activities и curated-расписание, которое заводится при наличии внутреннего
токена.

Воркфлоу просит API принять сохранённые заявки и сверить их исходы.
Единственный исполнитель внешнего эффекта — очередь операций ресурсов.
"""

from __future__ import annotations

import logging
from dataclasses import dataclass

from temporalio import activity
from temporalio.client import (
    Client,
    Schedule,
    ScheduleActionStartWorkflow,
    ScheduleAlreadyRunningError,
    ScheduleIntervalSpec,
    ScheduleSpec,
)

from urm_worker.config import WorkerConfig
from urm_worker.internal_api import (
    admit_person_create,
    list_pending_people_creates,
    report_person_create_result,
)
from urm_worker.people_contract import (
    APPLY_PENDING_PEOPLE_CREATES_ACTIVITY,
    DEFAULT_PEOPLE_CREATE_INTERVAL,
    PEOPLE_CREATE_SCHEDULE_ID,
    PEOPLE_CREATE_WORKFLOW,
)

_LOGGER = logging.getLogger(__name__)


@dataclass(frozen=True)
class PeopleCreateActivities:
    """Activities жизненного цикла создания учёток, связанные с конфигурацией.

    Конфигурация приходит сюда, а не через аргументы воркфлоу, чтобы адрес API
    и внутренний токен не попадали в историю воркфлоу, — тот же приём, что у
    ``GrantLifecycleActivities`` и ``SyncActivities``.
    """

    config: WorkerConfig

    def _internal_token(self) -> str:
        token = self.config.internal_token
        if token is None:
            message = "жизненный цикл создания людей требует URM_INTERNAL_WORKER_TOKEN"
            raise RuntimeError(message)
        return token

    @activity.defn(name=APPLY_PENDING_PEOPLE_CREATES_ACTIVITY)
    async def apply_pending_people_creates(self) -> int:
        """Return the number of requests settled to created or failed this sweep."""
        api_url = str(self.config.api_url)
        token = self._internal_token()
        pending = await list_pending_people_creates(api_url=api_url, internal_token=token)
        settled = 0
        for request in pending:
            try:
                await admit_person_create(request.request_id, api_url=api_url, internal_token=token)
            except Exception:
                _LOGGER.warning(
                    "person create admission failed; settlement will still be attempted"
                )
            try:
                state = await report_person_create_result(
                    request.request_id, api_url=api_url, internal_token=token
                )
            except Exception:
                _LOGGER.warning("person create settlement failed")
                continue
            if state in {"created", "failed"}:
                settled += 1
        return settled


async def reconcile_people_create_schedule(client: Client, config: WorkerConfig) -> bool:
    """Завести curated-расписание создания учёток.

    Расписание одно на всю установку, поэтому его идентификатор фиксирован.
    Создать учётку можно и по заявке к источнику, который ещё не настроен
    синхронизацией, поэтому наличие источников не проверяется — в отличие от
    расписания жизненного цикла доступа. Без внутреннего токена обращаться к API
    нечем, и расписание не заводится. Уже существующее расписание — не ошибка
    старта (гонка реплик): ``ScheduleAlreadyRunningError`` — успех.

    Возвращает, заведено ли расписание этим вызовом.
    """
    if config.internal_token is None:
        _LOGGER.warning("people create schedule skipped: no internal token configured")
        return False

    try:
        await client.create_schedule(
            PEOPLE_CREATE_SCHEDULE_ID,
            Schedule(
                action=ScheduleActionStartWorkflow(
                    PEOPLE_CREATE_WORKFLOW,
                    id=f"{PEOPLE_CREATE_SCHEDULE_ID}-run",
                    task_queue=config.task_queue,
                ),
                spec=ScheduleSpec(
                    intervals=[ScheduleIntervalSpec(every=DEFAULT_PEOPLE_CREATE_INTERVAL)],
                ),
            ),
            trigger_immediately=True,
        )
    except ScheduleAlreadyRunningError:
        # Гонка двух реплик воркера: вторая считает расписание недостающим до
        # того, как первая его запишет. Это не отказ старта.
        _LOGGER.debug("the people create schedule already exists")
        return False

    _LOGGER.info("scheduled the people create drain")
    return True

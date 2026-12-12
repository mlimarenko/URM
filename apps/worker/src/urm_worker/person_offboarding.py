"""Отключение человека: activities воркфлоу ``urm.person-offboarding``, разбор
заявок ``urm.drain-offboarding`` и curated-расписание разбора.

Воркфлоу сам ничего не отзывает и не ходит в сеть: activity проверяет закрытие
доступов через read-only маршрут API перед выключением почтовых ящиков
действием ``mail.set_enabled``. Доступы закрывает явный процесс организации,
а снятие членства остаётся за существующим жизненным циклом. Сбой одного ящика не
глотается — адрес, который остался включённым, едет наверх в итоге.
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
from temporalio.exceptions import ApplicationError, WorkflowAlreadyStartedError

from urm_worker.config import WorkerConfig
from urm_worker.internal_api import (
    InternalApiError,
    check_offboarding_access,
    list_pending_offboardings,
    load_offboarding_mailboxes,
    mark_offboarding_started,
    report_offboarding_result,
    secret_resolver,
)
from urm_worker.person_offboarding_contract import (
    APPLY_PENDING_OFFBOARDINGS_ACTIVITY,
    CHECK_OFFBOARDING_ACCESS_ACTIVITY,
    DEFAULT_OFFBOARDING_DRAIN_INTERVAL,
    DISABLE_OFFBOARDING_MAILBOXES_ACTIVITY,
    DRAIN_OFFBOARDING_SCHEDULE_ID,
    DRAIN_OFFBOARDING_WORKFLOW,
    LIST_PENDING_OFFBOARDINGS_ACTIVITY,
    MAIL_SET_ENABLED_ACTION,
    MAIL_STALWART_KIND,
    MARK_OFFBOARDING_STARTED_ACTIVITY,
    PERSON_OFFBOARDING_WORKFLOW,
    REPORT_OFFBOARDING_RESULT_ACTIVITY,
    DisableMailboxesResult,
    DrainOffboardingResult,
    OffboardingMailbox,
    OffboardingResult,
    PendingOffboarding,
)
from urm_worker.plugins import ActionContext, find_action

_LOGGER = logging.getLogger(__name__)


@dataclass(frozen=True)
class PersonOffboardingActivities:
    """Activities отключения человека, связанные с конфигурацией процесса.

    Адрес API и внутренний токен приходят из конфигурации, а не из аргументов
    воркфлоу: они не должны попадать в историю воркфлоу — тот же приём, что у
    ``PeopleCreateActivities`` и ``TemplateRunActivities``.
    """

    config: WorkerConfig

    def _internal_token(self) -> str:
        token = self.config.internal_token
        if token is None:
            message = "отключение человека требует URM_INTERNAL_WORKER_TOKEN"
            raise RuntimeError(message)
        return token

    @activity.defn(name=LIST_PENDING_OFFBOARDINGS_ACTIVITY)
    async def list_pending(self) -> list[PendingOffboarding]:
        """``GET /internal/offboarding/pending`` — заявки, ждущие отключения."""
        return await list_pending_offboardings(
            api_url=str(self.config.api_url),
            internal_token=self._internal_token(),
        )

    @activity.defn(name=MARK_OFFBOARDING_STARTED_ACTIVITY)
    async def mark_started(self, request_id: str, temporal_run_id: str) -> None:
        """Погасить заявку, назвав run id стартовавшего воркфлоу."""
        await mark_offboarding_started(
            request_id,
            temporal_run_id=temporal_run_id,
            api_url=str(self.config.api_url),
            internal_token=self._internal_token(),
        )

    @activity.defn(name=CHECK_OFFBOARDING_ACCESS_ACTIVITY)
    async def check_access(self, request_id: str) -> None:
        """Require process-closed access before legacy mailbox offboarding."""
        result = await check_offboarding_access(
            request_id,
            api_url=str(self.config.api_url),
            internal_token=self._internal_token(),
        )
        if not result.closed:
            raise ApplicationError(
                "access must be closed by an explicit configured process",
                type="ProcessAccessRequired",
                non_retryable=True,
            )

    @activity.defn(name=DISABLE_OFFBOARDING_MAILBOXES_ACTIVITY)
    async def disable_mailboxes(self, request_id: str) -> DisableMailboxesResult:
        """Выключить включённые ящики ``mail.stalwart`` человека.

        По каждому ящику строится свежий ``ActionContext`` и вызывается
        ``mail.set_enabled`` с ``enabled=False``. Сбой одного ящика не отменяет
        остальные: адрес, который остался включённым, собирается в остаток, а
        не глотается. Ящики, уже выключенные или другого вида, не трогаются —
        поэтому повторный проход берёт только то, что осталось включённым.
        """
        mailboxes = await load_offboarding_mailboxes(
            request_id,
            api_url=str(self.config.api_url),
            internal_token=self._internal_token(),
        )
        targets = [
            mailbox
            for mailbox in mailboxes
            if mailbox.enabled and mailbox.source_kind == MAIL_STALWART_KIND
        ]
        disabled = 0
        remaining: list[str] = []
        for mailbox in targets:
            if await self._disable_mailbox(mailbox):
                disabled += 1
            else:
                remaining.append(mailbox.address)
        result = DisableMailboxesResult(disabled=disabled, total=len(targets), remaining=remaining)
        if not targets:
            outcome = "empty"
        elif not remaining:
            outcome = "completed"
        elif disabled:
            outcome = "partial"
        else:
            outcome = "failed"
        log = _LOGGER.warning if remaining else _LOGGER.info
        log(
            "person offboarding mailbox disable finished",
            extra={
                "outcome": outcome,
                "disabled": disabled,
                "remaining": len(remaining),
                "total": len(targets),
            },
        )
        return result

    async def _disable_mailbox(self, mailbox: OffboardingMailbox) -> bool:
        """Выключить один ящик; ``False`` — он остался включённым.

        Свежий ``ActionContext`` на каждый ящик: секрет источника разрешается тем
        же путём, что и в остальных activities, и не переносится между вызовами.
        Исход пакета пишет ``disable_mailboxes``: адрес и текст ошибки остаются
        в результате для продукта, но не в диагностическом канале.
        """
        ctx = ActionContext(
            secret_resolver=secret_resolver(
                api_url=str(self.config.api_url),
                internal_token=self._internal_token(),
            )
        )
        try:
            await find_action(MAIL_SET_ENABLED_ACTION).invoke(
                ctx,
                {
                    "source": mailbox.source_config,
                    "address": mailbox.address,
                    "enabled": False,
                },
            )
        except Exception:  # один ящик не отменяет остальные
            return False
        return True

    @activity.defn(name=REPORT_OFFBOARDING_RESULT_ACTIVITY)
    async def report_result(self, result: OffboardingResult) -> None:
        """Сообщить API терминальный исход одной заявки."""
        await report_offboarding_result(
            result.request_id,
            ok=result.ok,
            error=result.error,
            api_url=str(self.config.api_url),
            internal_token=self._internal_token(),
        )

    @activity.defn(name=APPLY_PENDING_OFFBOARDINGS_ACTIVITY)
    async def apply_pending_offboardings(self) -> DrainOffboardingResult:
        """Разобрать непогашенные заявки на отключение.

        Клиент Temporal берётся у воркера (``activity.client()``): стартовать
        воркфлоу можно только клиентом, а activity — единственное место в
        воркфлоу-контуре, где допустимо внешнее взаимодействие.
        """
        return await start_pending_offboardings(activity.client(), self.config)


async def start_pending_offboardings(
    client: Client,
    config: WorkerConfig,
) -> DrainOffboardingResult:
    """Стартовать воркфлоу для каждой непогашенной заявки и погасить её.

    Сбой одной заявки не отменяет остальные: ошибка старта или фиксации
    попадает в счётчик и в лог, а цикл идёт дальше. ``WorkflowAlreadyStartedError``
    — не ошибка: воркфлоу уже стартовал (например, реплика воркера успела
    раньше), заявку он погасит своим отчётом.
    """
    if config.internal_token is None:
        _LOGGER.warning("pending offboardings skipped: no internal token configured")
        return DrainOffboardingResult()

    internal_token = config.internal_token
    requests = await list_pending_offboardings(
        api_url=str(config.api_url),
        internal_token=internal_token,
    )
    result = DrainOffboardingResult()
    for request in requests:
        await _start_offboarding(client, config, request, result, internal_token)
    return result


async def _start_offboarding(
    client: Client,
    config: WorkerConfig,
    request: PendingOffboarding,
    result: DrainOffboardingResult,
    internal_token: str,
) -> None:
    """Стартовать воркфлоу одной заявки и погасить её, записав исход в ``result``.

    Сбой одной заявки не отменяет остальные: ошибка старта или фиксации
    попадает в счётчик и в лог. ``WorkflowAlreadyStartedError`` — не ошибка:
    воркфлоу уже стартовал, заявку он погасит своим отчётом.
    """
    try:
        handle = await client.start_workflow(
            PERSON_OFFBOARDING_WORKFLOW,
            request,
            id=_offboarding_workflow_id(request),
            task_queue=config.task_queue,
        )
    except WorkflowAlreadyStartedError as error:
        result.already_started += 1
        if error.run_id is None:
            _LOGGER.debug("offboarding %s is already started", request.request_id)
            return
        # Воркфлоу уже стартовал раньше (реплика успела первой): заявку всё
        # равно надо погасить, иначе она будет вечно висеть в pending.
        if not await _mark_started(request.request_id, error.run_id, config, internal_token):
            result.failed += 1
        return
    except Exception:  # одна заявка не должна останавливать разбор остальных
        result.failed += 1
        _LOGGER.warning("failed to start offboarding %s; the batch continues", request.request_id)
        return
    temporal_run_id = handle.result_run_id
    if temporal_run_id is None:
        # У стартовавшего воркфлоу run id всегда есть; ``None`` здесь —
        # несостоявшийся старт, и заявку гасить нельзя.
        result.failed += 1
        _LOGGER.warning("offboarding %s started without a run id", request.request_id)
        return
    if not await _mark_started(request.request_id, temporal_run_id, config, internal_token):
        result.failed += 1
        return
    result.started += 1


async def _mark_started(
    request_id: str,
    temporal_run_id: str,
    config: WorkerConfig,
    internal_token: str,
) -> bool:
    """Погасить заявку в API; ``False`` — фиксация не прошла (уже залогировано)."""
    try:
        await mark_offboarding_started(
            request_id,
            temporal_run_id=temporal_run_id,
            api_url=str(config.api_url),
            internal_token=internal_token,
        )
    except InternalApiError:
        _LOGGER.warning("failed to mark offboarding %s started; the batch continues", request_id)
        return False
    return True


def _offboarding_workflow_id(request: PendingOffboarding) -> str:
    """Детерминированный id воркфлоу: повторный разбор той же заявки не
    запускает второй прогон."""
    return f"offboarding-{request.request_id}"


async def reconcile_offboarding_schedule(client: Client, config: WorkerConfig) -> bool:
    """Завести короткое расписание разбора заявок на отключение, если его нет.

    Отдельное расписание на фиксированном идентификаторе, как у заявок
    синхронизации и создания учёток. Без внутреннего токена обращаться к API
    нечем, и расписание не заводится. ``ScheduleAlreadyRunningError`` — гонка
    двух реплик, успех, а не отказ старта.

    Возвращает, заведено ли расписание этим вызовом.
    """
    if config.internal_token is None:
        _LOGGER.warning("person offboarding schedule skipped: no internal token configured")
        return False

    try:
        await client.create_schedule(
            DRAIN_OFFBOARDING_SCHEDULE_ID,
            Schedule(
                action=ScheduleActionStartWorkflow(
                    DRAIN_OFFBOARDING_WORKFLOW,
                    id=f"{DRAIN_OFFBOARDING_SCHEDULE_ID}-run",
                    task_queue=config.task_queue,
                ),
                spec=ScheduleSpec(
                    intervals=[ScheduleIntervalSpec(every=DEFAULT_OFFBOARDING_DRAIN_INTERVAL)],
                ),
            ),
            trigger_immediately=True,
        )
    except ScheduleAlreadyRunningError:
        _LOGGER.debug("the person offboarding drain schedule already exists")
        return False

    _LOGGER.info("scheduled the person offboarding drain")
    return True

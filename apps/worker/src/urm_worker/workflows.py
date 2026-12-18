"""Воркфлоу воркера: демонстрационный таймер и синхронизация
источника.

Модуль переимпортируется sandbox'ом воркфлоу, поэтому импортирует только
детерминированное: ``temporalio`` и контракты (``sync_contract``,
``run_contract``). Всё сетевое — в activities (``sync.py``,
``run_reporting.py``), на которые воркфлоу ссылается по имени.
"""

from __future__ import annotations

from collections.abc import Awaitable, Callable
from datetime import datetime, timedelta
from typing import NamedTuple

from temporalio import workflow
from temporalio.common import RetryPolicy
from temporalio.exceptions import ActivityError, ApplicationError, is_cancelled_exception

from urm_worker.delivery_contracts import (
    DELIVER_NOTIFICATIONS_ACTIVITY,
    DELIVERY_ACTIVITY_TIMEOUT,
    RUN_NOTIFICATIONS_WORKFLOW,
    DeliverySummary,
)
from urm_worker.grant_contract import (
    APPLY_PENDING_GRANTS_ACTIVITY,
    GRANT_LIFECYCLE_WORKFLOW,
    PREPARE_GRANT_NOTICES_ACTIVITY,
    REMOVE_REVOKED_MEMBERSHIPS_ACTIVITY,
    REVOKE_EXPIRED_GRANTS_ACTIVITY,
    ExpiryRevokeResult,
    GrantLifecycleResult,
    GrantNoticePreparationResult,
    MembershipRemoveResult,
    MembershipWriteResult,
)
from urm_worker.people_contract import (
    APPLY_PENDING_PEOPLE_CREATES_ACTIVITY,
    PEOPLE_CREATE_WORKFLOW,
)
from urm_worker.person_offboarding_contract import (
    APPLY_PENDING_OFFBOARDINGS_ACTIVITY,
    CHECK_ACCESS_STEP,
    CHECK_OFFBOARDING_ACCESS_ACTIVITY,
    DISABLE_MAILBOXES_STEP,
    DISABLE_OFFBOARDING_MAILBOXES_ACTIVITY,
    DRAIN_OFFBOARDING_WORKFLOW,
    PERSON_OFFBOARDING_WORKFLOW,
    REPORT_OFFBOARDING_RESULT_ACTIVITY,
    DisableMailboxesResult,
    DrainOffboardingResult,
    OffboardingResult,
    PendingOffboarding,
)
from urm_worker.resource_operation_workflows import ResourceOperationDrain, RunResourceOperation
from urm_worker.resource_read_contract import APPLY_RESOURCE_READS_ACTIVITY, RESOURCE_READS_WORKFLOW
from urm_worker.run_contract import (
    ADMISSION_UNAVAILABLE,
    APPLY_CANCEL_REQUESTS_ACTIVITY,
    REPORT_RUN_ACTIVITY,
    REPORT_RUN_STEPS_ACTIVITY,
    SYNC_SOURCE_WORKFLOW_TYPE,
    CancelOutcome,
    RunReport,
    RunStatus,
    RunStep,
    RunStepsReport,
    RunStepStatus,
    admit_run,
)
from urm_worker.run_template import RunTemplate
from urm_worker.sync_contract import (
    ACTIVITY_TIMEOUT,
    APPLY_SYNC_REQUESTS_ACTIVITY,
    DIRECTORY_LDAP,
    LOAD_SOURCE_ACTIVITY,
    MAIL_STALWART,
    PUSH_MAILBOXES_ACTIVITY,
    PUSH_SNAPSHOT_ACTIVITY,
    READ_DIRECTORY_ACTIVITY,
    READ_MAILBOXES_ACTIVITY,
    SYNC_REQUESTS_WORKFLOW,
    SYNC_SOURCE_DIRECT_ACTIVITY,
    SYNC_SOURCE_WORKFLOW,
    MailboxBatch,
    SourceReadInput,
    SourceRecord,
    SyncBatch,
    SyncRequestResult,
    SyncResult,
)
from urm_worker.template_contract import (
    APPLY_TEMPLATE_RUN_REQUESTS_ACTIVITY,
    DRAIN_TEMPLATE_RUNS_WORKFLOW,
    TemplateRunStartResult,
)
from urm_worker.template_schedule_contract import (
    APPLY_TEMPLATE_SCHEDULE_RECONCILE_ACTIVITY,
    RECONCILE_TEMPLATE_SCHEDULES_WORKFLOW,
    REQUEST_SCHEDULED_TEMPLATE_RUN_ACTIVITY,
    TEMPLATE_SCHEDULE_WORKFLOW,
    ScheduledTemplateRunRequest,
    TemplateScheduleReconcileResult,
)

_RETRY_POLICY = RetryPolicy(maximum_attempts=3)


#: Потолок текста ошибки, который едет в ``run.error``: короткая сводка для
#: человека, а не дамп стека.
_MAX_ERROR_LEN = 1000


def _error_text(error: BaseException) -> str:
    """Текст ошибки для ``run.error`` — обрезанный и никогда не пустой."""
    text = str(error)[:_MAX_ERROR_LEN]
    return text if text else type(error).__name__


async def _report_run(report: RunReport) -> None:
    """Отправить отчёт о запуске activity и пережить её неудачу.

    Отчёт — телеметрия: недоступный API отчёта не должен ни ронять прогон, ни
    отменять уже выполненную работу, поэтому ошибка логируется и глотается.
    """
    try:
        await workflow.execute_activity(
            REPORT_RUN_ACTIVITY,
            report,
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_RETRY_POLICY,
        )
    except Exception:  # отчёт не влияет на результат прогона
        workflow.logger.warning("run reporting failed; the sync continues")


async def _report_run_steps(temporal_run_id: str, steps: list[RunStep]) -> None:
    """Отправить шаги запуска activity и пережить её неудачу.

    Шаги — та же телеметрия, что и отчёт о запуске: недоступный API отчёта не
    должен ни ронять прогон, ни отменять уже выполненную работу, поэтому ошибка
    логируется и глотается.
    """
    try:
        await workflow.execute_activity(
            REPORT_RUN_STEPS_ACTIVITY,
            RunStepsReport(temporal_run_id=temporal_run_id, steps=steps),
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_RETRY_POLICY,
        )
    except Exception:  # шаги не влияют на результат прогона
        workflow.logger.warning("run step reporting failed; the sync continues")


async def _record_step(
    steps: list[RunStep],
    name: str,
    status: RunStepStatus,
    started_at: datetime,
    detail: str | None,
) -> None:
    """Дописать шаг к уже выполненным и отправить весь накопленный список.

    Отправляется весь список, а не один шаг: canonical open/close
    идемпотентен, а получателю не приходится склеивать частичные отчёты, если
    один из них потеряется. Идентификатор запуска берётся из ``workflow.info()``,
    а не параметром: он один на весь прогон и лишний аргумент здесь означал бы
    слишком длинную подпись.
    """
    steps.append(
        RunStep(
            name=name,
            node_id=name,
            status=status,
            started_at=started_at,
            finished_at=workflow.now(),
            detail=detail,
        )
    )
    await _report_run_steps(workflow.info().run_id, steps)


async def _execute_step[ResultT](
    steps: list[RunStep],
    steps_enabled: bool,
    name: str,
    call: Callable[[], Awaitable[ResultT]],
    detail: Callable[[ResultT], str | None],
) -> ResultT:
    """Выполнить activity шага и отчитаться о нём — успехом или падением.

    Обёртка вокруг трёх однотипных блоков ``SyncSource.run``: без неё отчёт о
    каждом шаге повторял бы один и тот же ``try``/``except``, и воркфлоу
    переваливал бы порог сложности. Ошибка шага пробрасывается дальше — это шаг
    прогона, а не телеметрия; ошибка отчёта о нём глотается в
    ``_report_run_steps``.
    """
    started_at = workflow.now()
    try:
        result = await call()
    except Exception as error:
        if steps_enabled:
            await _record_step(steps, name, "failed", started_at, _error_text(error))
        raise
    if steps_enabled:
        await _record_step(steps, name, "succeeded", started_at, detail(result))
    return result


@workflow.defn(name="urm.access-expiry-timer")
class AccessExpiryTimer:
    """Ждёт истечения доступа и возвращает время, прошедшее по часам воркфлоу."""

    @workflow.run
    async def run(self, expires_in: timedelta) -> timedelta:
        started = workflow.now()
        await workflow.sleep(expires_in)
        return workflow.now() - started


@workflow.defn(name=SYNC_SOURCE_WORKFLOW)
class SyncSource:
    """Один прогон синхронизации источника: прочитать конфигурацию, прочитать
    срез своего вида (каталог людей или почтовые ящики), отправить его. Вся
    работа — в activities: сам воркфлоу детерминирован и не касается ни сети,
    ни секретов. Исчезнувший источник роняет запуск, а не завершает его пустым
    срезом — иначе удаление источника выглядело бы как каталог, из которого
    пропали все люди."""

    @workflow.run
    async def run(self, source_id: str) -> SyncResult:
        started_at = workflow.now()
        info = workflow.info()
        steps: list[RunStep] = []
        # Допуск запуска обязателен: журнал шагов адресуется строкой ``run``,
        # которую создаёт этот отчёт. Терминальный отчёт ниже остаётся
        # телеметрией.
        admission = RunReport(
            temporal_workflow_id=info.workflow_id,
            temporal_run_id=info.run_id,
            workflow_type=SYNC_SOURCE_WORKFLOW_TYPE,
            source_id=source_id,
            status="running",
            started_at=started_at,
        )
        try:
            await admit_run(admission, timeout=ACTIVITY_TIMEOUT)
        except ApplicationError as error:
            if error.type != ADMISSION_UNAVAILABLE:
                raise
            # Строка запуска могла уже сохраниться до потери подтверждения:
            # попытка ``failed`` — та же best-effort телеметрия, что и в конце
            # прогона. Шаги и срез не начинаются ни при каком исходе.
            await _report_run(
                admission.model_copy(
                    update={
                        "status": "failed",
                        "error": "run admission unavailable",
                        "finished_at": workflow.now(),
                    }
                )
            )
            raise
        try:
            if workflow.patched("urm-chunked-sync-v1"):
                pushed = await _execute_step(
                    steps,
                    True,
                    SYNC_SOURCE_DIRECT_ACTIVITY,
                    lambda: workflow.execute_activity(
                        SYNC_SOURCE_DIRECT_ACTIVITY,
                        source_id,
                        result_type=SyncResult,
                        start_to_close_timeout=ACTIVITY_TIMEOUT,
                        retry_policy=_RETRY_POLICY,
                        heartbeat_timeout=timedelta(minutes=2),
                    ),
                    lambda record: (
                        f"accounts={record.accounts}, groups={record.groups}, "
                        f"memberships={record.memberships}, mailboxes={record.mailboxes}"
                    ),
                )
            else:
                source = await _execute_step(
                    steps,
                    True,
                    LOAD_SOURCE_ACTIVITY,
                    lambda: workflow.execute_activity(
                        LOAD_SOURCE_ACTIVITY,
                        source_id,
                        result_type=SourceRecord,
                        start_to_close_timeout=ACTIVITY_TIMEOUT,
                        retry_policy=_RETRY_POLICY,
                    ),
                    lambda record: record.kind,
                )
                if source.kind == MAIL_STALWART:
                    batch = await _execute_step(
                        steps,
                        False,
                        READ_MAILBOXES_ACTIVITY,
                        lambda: workflow.execute_activity(
                            READ_MAILBOXES_ACTIVITY,
                            SourceReadInput(
                                source=source,
                                node_id=READ_MAILBOXES_ACTIVITY,
                                max_attempts=_RETRY_POLICY.maximum_attempts,
                            ),
                            result_type=MailboxBatch,
                            start_to_close_timeout=ACTIVITY_TIMEOUT,
                            retry_policy=_RETRY_POLICY,
                        ),
                        lambda record: f"mailboxes={len(record.mailboxes)}",
                    )
                    pushed = await _execute_step(
                        steps,
                        True,
                        PUSH_MAILBOXES_ACTIVITY,
                        lambda: workflow.execute_activity(
                            PUSH_MAILBOXES_ACTIVITY,
                            batch,
                            result_type=SyncResult,
                            start_to_close_timeout=ACTIVITY_TIMEOUT,
                            retry_policy=_RETRY_POLICY,
                        ),
                        lambda record: f"mailboxes={record.mailboxes}",
                    )
                elif source.kind == DIRECTORY_LDAP:
                    batch = await _execute_step(
                        steps,
                        False,
                        READ_DIRECTORY_ACTIVITY,
                        lambda: workflow.execute_activity(
                            READ_DIRECTORY_ACTIVITY,
                            SourceReadInput(
                                source=source,
                                node_id=READ_DIRECTORY_ACTIVITY,
                                max_attempts=_RETRY_POLICY.maximum_attempts,
                            ),
                            result_type=SyncBatch,
                            start_to_close_timeout=ACTIVITY_TIMEOUT,
                            retry_policy=_RETRY_POLICY,
                        ),
                        lambda record: (
                            f"accounts={len(record.accounts)}, groups={len(record.groups)}, "
                            f"memberships={len(record.memberships)}"
                        ),
                    )
                    pushed = await _execute_step(
                        steps,
                        True,
                        PUSH_SNAPSHOT_ACTIVITY,
                        lambda: workflow.execute_activity(
                            PUSH_SNAPSHOT_ACTIVITY,
                            batch,
                            result_type=SyncResult,
                            start_to_close_timeout=ACTIVITY_TIMEOUT,
                            retry_policy=_RETRY_POLICY,
                        ),
                        lambda record: (
                            f"accounts={record.accounts}, groups={record.groups}, "
                            f"memberships={record.memberships}"
                        ),
                    )
                else:
                    # Расписание заводится только видам из ``SYNCABLE_KINDS``,
                    # поэтому штатный запуск сюда не приводит; явный пустой итог
                    # вместо чтения каталога, которое такому источнику не подходит.
                    pushed = SyncResult()
        except Exception as error:
            await _report_run(
                RunReport(
                    temporal_workflow_id=info.workflow_id,
                    temporal_run_id=info.run_id,
                    workflow_type=SYNC_SOURCE_WORKFLOW_TYPE,
                    source_id=source_id,
                    status="failed",
                    started_at=started_at,
                    finished_at=workflow.now(),
                    error=_error_text(error),
                )
            )
            raise
        await _report_run(
            RunReport(
                temporal_workflow_id=info.workflow_id,
                temporal_run_id=info.run_id,
                workflow_type=SYNC_SOURCE_WORKFLOW_TYPE,
                source_id=source_id,
                status="succeeded",
                started_at=started_at,
                finished_at=workflow.now(),
            )
        )
        return SyncResult.model_validate(pushed)


@workflow.defn(name=GRANT_LIFECYCLE_WORKFLOW)
class GrantLifecycle:
    """Counter-only hourly tick; drained old grant histories are archival."""

    @workflow.run
    async def run(self) -> GrantLifecycleResult:
        result = GrantLifecycleResult()
        applied = await workflow.execute_activity(
            APPLY_PENDING_GRANTS_ACTIVITY,
            result_type=MembershipWriteResult,
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_RETRY_POLICY,
        )
        result.applied = applied.written
        result.preexisting = applied.preexisting
        result.apply_failed = applied.failed
        try:
            prepared = await workflow.execute_activity(
                PREPARE_GRANT_NOTICES_ACTIVITY,
                result_type=GrantNoticePreparationResult,
                start_to_close_timeout=ACTIVITY_TIMEOUT,
                retry_policy=_RETRY_POLICY,
            )
            result.queued = prepared.queued
            result.skipped = prepared.skipped
        except ActivityError as error:
            if is_cancelled_exception(error):
                raise
            # Auxiliary mail preparation must not block mandatory expiry effects.
            result.preparation_failed = 1
            workflow.logger.warning(
                "grant notice preparation unavailable; expiry cleanup continues"
            )
        revoked = await workflow.execute_activity(
            REVOKE_EXPIRED_GRANTS_ACTIVITY,
            result_type=ExpiryRevokeResult,
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_RETRY_POLICY,
        )
        result.revoked = revoked.revoked
        removed = await workflow.execute_activity(
            REMOVE_REVOKED_MEMBERSHIPS_ACTIVITY,
            result_type=MembershipRemoveResult,
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_RETRY_POLICY,
        )
        result.removed = removed.removed
        result.remove_failed = removed.failed
        return result


@workflow.defn(name=PEOPLE_CREATE_WORKFLOW)
class PeopleCreate:
    """Один тик создания учёток: activity забирает у API заявки, заводит
    каждую действием плагина каталога и отчитывается исходом.

    Сбой одной заявки логируется и не отменяет остальную пачку: activity
    отчитывается по каждой и считает обработанные. Вся работа — в activity:
    воркфлоу детерминирован и в сеть не ходит.
    """

    @workflow.run
    async def run(self) -> int:
        processed: int = await workflow.execute_activity(
            APPLY_PENDING_PEOPLE_CREATES_ACTIVITY,
            result_type=int,
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_RETRY_POLICY,
        )
        return processed


@workflow.defn(name=SYNC_REQUESTS_WORKFLOW)
class SyncRequests:
    """Один разбор заявок «синхронизировать сейчас»: activity забирает у API
    источники с непогашенной заявкой, запускает расписание каждого и гасит
    заявку. Вся работа — в activity: воркфлоу детерминирован и в сеть не
    ходит.

    На этом же коротком тике (тридцать секунд) воркфлоу применяет и запросы
    отмены запусков: расписание заявок заводится всегда, когда есть внутренний
    токен, — в отличие от часового расписания жизненного цикла, которое
    появляется только при наличии хоть одного источника. Отмена не должна
    зависеть от источников вообще, поэтому её место здесь, а не в том
    расписании."""

    @workflow.run
    async def run(self) -> SyncRequestResult:
        result = await workflow.execute_activity(
            APPLY_SYNC_REQUESTS_ACTIVITY,
            result_type=SyncRequestResult,
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_RETRY_POLICY,
        )
        # Cancellation has separate counters and is drained on every tick.
        cancel_outcome: CancelOutcome = await workflow.execute_activity(
            APPLY_CANCEL_REQUESTS_ACTIVITY,
            result_type=CancelOutcome,
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_RETRY_POLICY,
        )
        if cancel_outcome.canceled > 0 or cancel_outcome.failed > 0:
            workflow.logger.info(
                "cancel requests applied: canceled=%d failed=%d",
                cancel_outcome.canceled,
                cancel_outcome.failed,
            )
        return SyncRequestResult.model_validate(result)


@workflow.defn(name=DRAIN_TEMPLATE_RUNS_WORKFLOW, sandboxed=False)
class DrainTemplateRuns:
    """Один разбор заявок на запуск шаблона: activity стартует по воркфлоу на
    каждую непогашенную заявку и гасит её. Вся работа — в activity: воркфлоу
    детерминирован и в сеть не ходит.

    Разбор поднимается расписанием с шагом в секунду, а песочница заново
    импортирует граф модулей воркера на каждый новый экземпляр: 0.44 с
    процессорного времени на исполнение против 0.001 с без неё (URM-285) —
    это насыщало ядро воркера и задерживало активации до срабатывания
    детектора взаимоблокировок. Тело — одна activity по имени, без состояния
    и без импортов приложения, поэтому песочнице здесь нечего проверять;
    остальные воркфлоу остаются в ней. Держите тело таким: чтение времени,
    случайность и импорты приложения ловит именно песочница."""

    @workflow.run
    async def run(self) -> TemplateRunStartResult:
        result = await workflow.execute_activity(
            APPLY_TEMPLATE_RUN_REQUESTS_ACTIVITY,
            result_type=TemplateRunStartResult,
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_RETRY_POLICY,
        )
        return TemplateRunStartResult.model_validate(result)


@workflow.defn(name=TEMPLATE_SCHEDULE_WORKFLOW)
class ScheduledTemplateRun:
    """Один запуск по тику расписания: activity ставит в API заявку на прогон
    шаблона и завершается. Длинный прогон поднимает обычный разбор заявок.

    ``fire_key`` — run id воркфлоу: он стабилен между повторами activity внутри
    одного исполнения, поэтому повтор activity не ставит вторую заявку. У
    воркфлоу нет собственной политики повторов: retry воркфлоу выдал бы новый
    run id и сломал бы эту стабильность."""

    @workflow.run
    async def run(self, schedule_id: str) -> None:
        await workflow.execute_activity(
            REQUEST_SCHEDULED_TEMPLATE_RUN_ACTIVITY,
            ScheduledTemplateRunRequest(schedule_id=schedule_id, fire_key=workflow.info().run_id),
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_RETRY_POLICY,
        )


@workflow.defn(name=RECONCILE_TEMPLATE_SCHEDULES_WORKFLOW)
class ReconcileTemplateSchedules:
    """Один тик сверки расписаний шаблона: вся работа — в activity, воркфлоу
    детерминирован и в сеть не ходит."""

    @workflow.run
    async def run(self) -> TemplateScheduleReconcileResult:
        result = await workflow.execute_activity(
            APPLY_TEMPLATE_SCHEDULE_RECONCILE_ACTIVITY,
            result_type=TemplateScheduleReconcileResult,
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_RETRY_POLICY,
        )
        return TemplateScheduleReconcileResult.model_validate(result)


class _StepFailure(NamedTuple):
    """Провалившийся шаг: имя, когда начался и что осталось сделать.

    ``detail`` называет сделанное и оставшееся, а не только текст ошибки:
    прогон завершается неудачей, и человек должен видеть, что уже отозвано и
    какие ящики остались включёнными.
    """

    name: str
    started_at: datetime
    detail: str


def _person_offboarding_report(  # noqa: PLR0913 — сигнатуру задаёт контракт отчёта
    request: PendingOffboarding,
    *,
    temporal_workflow_id: str,
    temporal_run_id: str,
    status: RunStatus,
    started_at: datetime,
    error: str | None = None,
) -> RunReport:
    """Отчёт о прогоне отключения: тип воркфлоу и источник человека.

    Прогон, запущенный воркером, всегда настоящий: ``is_dry_run`` всегда
    ``False``. ``source_id`` берётся из заявки и может быть пустым: у человека
    без источника отключение всё равно должно отчитаться.
    """
    return RunReport(
        temporal_workflow_id=temporal_workflow_id,
        temporal_run_id=temporal_run_id,
        workflow_type=PERSON_OFFBOARDING_WORKFLOW,
        source_id=request.source_id,
        status=status,
        started_at=started_at,
        finished_at=None if status == "running" else workflow.now(),
        error=error,
        is_dry_run=False,
    )


def _access_check_failure_detail(error: BaseException) -> str:
    """Closure was not proved; mailboxes must remain untouched."""
    if isinstance(error, ActivityError) and error.cause is not None:
        error = error.cause
    return (
        f"access closure not confirmed; remaining: {CHECK_ACCESS_STEP}, "
        f"{DISABLE_MAILBOXES_STEP}; {_error_text(error)}"
    )


def _closed_access_mailboxes_failure_detail(error: BaseException) -> str:
    """Process access is closed; mailbox work remains."""
    return f"access closed by process; remaining: {DISABLE_MAILBOXES_STEP}; {_error_text(error)}"


async def _report_offboarding_result(result: OffboardingResult) -> None:
    """Зафиксировать исход заявки и пережить неудачу фиксации.

    Исход прогона уже уехал в ``/internal/runs``; фиксация заявки — та же
    телеметрия, что и отчёт: её недоступность не должна ронять прогон, который
    уже выполнил работу.
    """
    try:
        await workflow.execute_activity(
            REPORT_OFFBOARDING_RESULT_ACTIVITY,
            result,
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_RETRY_POLICY,
        )
    except Exception:  # фиксация заявки не влияет на результат прогона
        workflow.logger.warning("offboarding result reporting failed")


async def _fail_offboarding(
    request: PendingOffboarding,
    steps: list[RunStep],
    started_at: datetime,
    failure: _StepFailure,
) -> OffboardingResult:
    """Завершить прогон неудачей: шаг, запуск и заявка — все три ``failed``.

    Воркфлоу не бросает исключение, а возвращает итог: прогон завершён, хоть и
    неудачно, и его исход должен быть виден порталу, а не выглядеть вечным
    ``running``.
    """
    await _record_step(steps, failure.name, "failed", failure.started_at, failure.detail)
    error = f"step '{failure.name}' failed: {failure.detail}"
    info = workflow.info()
    await _report_run(
        _person_offboarding_report(
            request,
            temporal_workflow_id=info.workflow_id,
            temporal_run_id=info.run_id,
            status="failed",
            started_at=started_at,
            error=error,
        )
    )
    result = OffboardingResult(request_id=request.request_id, ok=False, error=error)
    await _report_offboarding_result(result)
    return result


@workflow.defn(name=PERSON_OFFBOARDING_WORKFLOW)
class PersonOffboarding:
    """Один прогон отключения человека: сначала проверка закрытия доступов, потом
    выключение почтовых ящиков, первый провалившийся шаг останавливает прогон.

    На падении шага воркфлоу фиксирует шаг ``failed`` с тем, что сделано и что
    осталось, запуск ``failed`` и заявку ``failed``, а затем возвращает итог:
    прогон завершён, хоть и неудачно. Шаги выполняют activities — сам воркфлоу
    детерминирован и в сеть не ходит.
    """

    @workflow.run
    async def run(self, request: PendingOffboarding) -> OffboardingResult:
        started_at = workflow.now()
        info = workflow.info()
        await _report_run(
            _person_offboarding_report(
                request,
                temporal_workflow_id=info.workflow_id,
                temporal_run_id=info.run_id,
                status="running",
                started_at=started_at,
            )
        )

        steps: list[RunStep] = []
        check_started = workflow.now()
        try:
            await workflow.execute_activity(
                CHECK_OFFBOARDING_ACCESS_ACTIVITY,
                request.request_id,
                start_to_close_timeout=ACTIVITY_TIMEOUT,
                retry_policy=_RETRY_POLICY,
            )
        except Exception as error:  # провалившийся шаг завершает прогон и заявку
            return await _fail_offboarding(
                request,
                steps,
                started_at,
                _StepFailure(CHECK_ACCESS_STEP, check_started, _access_check_failure_detail(error)),
            )
        await _record_step(
            steps, CHECK_ACCESS_STEP, "succeeded", check_started, "access closed by process"
        )

        disable_started = workflow.now()
        try:
            disabled = await workflow.execute_activity(
                DISABLE_OFFBOARDING_MAILBOXES_ACTIVITY,
                request.request_id,
                result_type=DisableMailboxesResult,
                start_to_close_timeout=ACTIVITY_TIMEOUT,
                retry_policy=_RETRY_POLICY,
            )
        except Exception as error:
            return await _fail_offboarding(
                request,
                steps,
                started_at,
                _StepFailure(
                    DISABLE_MAILBOXES_STEP,
                    disable_started,
                    _closed_access_mailboxes_failure_detail(error),
                ),
            )
        if disabled.remaining:  # ящики остались включёнными — шаг провален
            return await _fail_offboarding(
                request,
                steps,
                started_at,
                _StepFailure(DISABLE_MAILBOXES_STEP, disable_started, disabled.detail()),
            )
        await _record_step(
            steps, DISABLE_MAILBOXES_STEP, "succeeded", disable_started, disabled.detail()
        )
        await _report_run(
            _person_offboarding_report(
                request,
                temporal_workflow_id=info.workflow_id,
                temporal_run_id=info.run_id,
                status="succeeded",
                started_at=started_at,
            )
        )
        result = OffboardingResult(request_id=request.request_id, ok=True)
        await _report_offboarding_result(result)
        return result


@workflow.defn(name=DRAIN_OFFBOARDING_WORKFLOW)
class DrainPersonOffboarding:
    """Один разбор заявок на отключение: activity стартует по воркфлоу на
    каждую непогашенную заявку и гасит её. Вся работа — в activity: воркфлоу
    детерминирован и в сеть не ходит."""

    @workflow.run
    async def run(self) -> DrainOffboardingResult:
        result = await workflow.execute_activity(
            APPLY_PENDING_OFFBOARDINGS_ACTIVITY,
            result_type=DrainOffboardingResult,
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_RETRY_POLICY,
        )
        return DrainOffboardingResult.model_validate(result)


@workflow.defn(name=RUN_NOTIFICATIONS_WORKFLOW)
class RunNotifications:
    """Stateless тик; SMTP payload и claim token не пересекают границу activity."""

    @workflow.run
    async def run(self) -> DeliverySummary:
        return DeliverySummary.model_validate(
            await workflow.execute_activity(
                DELIVER_NOTIFICATIONS_ACTIVITY,
                result_type=DeliverySummary,
                start_to_close_timeout=DELIVERY_ACTIVITY_TIMEOUT,
                retry_policy=RetryPolicy(maximum_attempts=1),
            )
        )


@workflow.defn(name=RESOURCE_READS_WORKFLOW, sandboxed=False)
class ResourceReadDrain:
    """Один разбор очереди чтений ресурсов: activity забирает пачку и выполняет.

    Вне песочницы по той же причине, что и разбор заявок на запуск шаблона:
    исполнение поднимается раз в секунду, а импорт графа модулей на каждый
    новый экземпляр стоит дороже самого шага (URM-285). Тело обязано остаться
    без состояния и без импортов приложения.
    """

    @workflow.run
    async def run(self) -> int:
        result = await workflow.execute_activity(
            APPLY_RESOURCE_READS_ACTIVITY,
            start_to_close_timeout=timedelta(seconds=40),
            retry_policy=RetryPolicy(maximum_attempts=1),
            result_type=int,
        )
        if type(result) is not int:
            raise ValueError("invalid resource read drain count")
        return result


WORKFLOWS: list[type] = [
    ResourceOperationDrain,
    RunResourceOperation,
    ResourceReadDrain,
    RunNotifications,
    AccessExpiryTimer,
    SyncSource,
    GrantLifecycle,
    PeopleCreate,
    SyncRequests,
    RunTemplate,
    DrainTemplateRuns,
    ScheduledTemplateRun,
    ReconcileTemplateSchedules,
    PersonOffboarding,
    DrainPersonOffboarding,
]

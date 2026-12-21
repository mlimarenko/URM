"""Синхронизация источников: каталог людей и почтовые ящики Stalwart,
воркфлоу ``urm.sync-source``, его activities и сверка расписаний Temporal с
источниками API.

Форма батча — ``POST /internal/sync/people`` (``docs/ru/architecture.md``):
``accounts``/``groups`` по ``external_id``, ``memberships`` ссылается на них
по тем же ``external_id``. LDAP идентичность неизменна, а DN служит локатором;
членства и руководители разрешаются по DN внутри снимка. Для ``mail.stalwart``
форма — ``POST /internal/sync/mailboxes``: ``external_id`` ящика и его адрес,
квота и занятое место необязательны.

Секреты в payload'ах воркфлоу не появляются: activity получает конфигурацию
источника, где пароль представлен ссылкой (``*_ref``), и разрешает её сама
через ``/internal/secrets``.
"""

from __future__ import annotations

import logging
from collections.abc import Awaitable, Callable, Sequence
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from time import perf_counter
from typing import Any, Literal

from temporalio import activity
from temporalio.client import (
    Client,
    Schedule,
    ScheduleActionStartWorkflow,
    ScheduleAlreadyRunningError,
    ScheduleIntervalSpec,
    ScheduleSpec,
)
from temporalio.exceptions import ApplicationError
from temporalio.service import RPCError

from urm_worker.config import WorkerConfig
from urm_worker.internal_api import (
    InternalApiError,
    JournalCloseError,
    close_journal_attempt,
    list_pending_sync_sources,
    list_sources,
    mark_sync_started,
    open_journal_step,
    report_step_logs,
    report_step_tools,
    secret_resolver,
    sync_mailboxes,
    sync_people,
)
from urm_worker.plugins import ActionContext, DirectoryProvider, find_action
from urm_worker.plugins.loader import ResourceProviderPin, load_manifest, select_resource_provider
from urm_worker.plugins.resources import ResourceError
from urm_worker.run_contract import StepLogBatch, StepLogLine, ToolResultBatch
from urm_worker.step_logs import StepLogCollector, capture_step_logs, journal_action_context
from urm_worker.sync_contract import (
    APPLY_SYNC_REQUESTS_ACTIVITY,
    DEFAULT_SYNC_INTERVAL,
    DEFAULT_SYNC_REQUESTS_INTERVAL,
    IDP_KEYCLOAK,
    LOAD_SOURCE_ACTIVITY,
    PUSH_MAILBOXES_ACTIVITY,
    PUSH_SNAPSHOT_ACTIVITY,
    READ_DIRECTORY_ACTIVITY,
    READ_MAILBOXES_ACTIVITY,
    SYNC_REQUESTS_SCHEDULE_ID,
    SYNC_REQUESTS_WORKFLOW,
    SYNC_SOURCE_DIRECT_ACTIVITY,
    SYNC_SOURCE_WORKFLOW,
    SYNCABLE_KINDS,
    MailboxBatch,
    MailboxRecord,
    SourceReadInput,
    SourceRecord,
    SyncBatch,
    SyncRequestResult,
    SyncResult,
)
from urm_worker.telemetry import span
from urm_worker.template_contract import (
    JournalAttemptClose,
    JournalStepOpen,
    step_idempotency_token,
)
from urm_worker.tool_results import ToolResultCollector

_LOGGER = logging.getLogger(__name__)

_SCHEDULE_ID_PREFIX = "urm-sync-source-"

#: Известные значения модели поддержки членства группы (зеркало плагина
#: ``GroupMembershipSupport``). Значение вне набора — ``unsupported``: API не
#: угадывает поддержку по имени группы или ``kind`` источника.
_KNOWN_GROUP_SUPPORT = frozenset({"member_dn", "posix_member_uid", "mixed", "unsupported"})

#: Действия плагина каталога, которыми читается срез.
LIST_USERS_ACTION = "directory.list_users"
LIST_GROUPS_ACTION = "directory.list_groups"

#: Действие провайдера почты, которым читается список ящиков.
LIST_MAILBOXES_ACTION = "mail.list_mailboxes"


def schedule_id(source_id: str) -> str:
    """Идентификатор расписания источника — детерминированный, чтобы сверка
    отличала «своё» расписание от чужого без внешнего реестра."""
    return f"{_SCHEDULE_ID_PREFIX}{source_id}"


def sync_interval(source: SourceRecord) -> timedelta:
    """Интервал синхронизации из ``source.sync_schedule`` (``{"every_seconds": N}``)
    или значение по умолчанию, если расписание не задано или задано неверно."""
    schedule = source.sync_schedule or {}
    seconds = schedule.get("every_seconds")
    if isinstance(seconds, int | float) and seconds > 0:
        return timedelta(seconds=float(seconds))
    return DEFAULT_SYNC_INTERVAL


#: Канонические метрики учётной записи, которые каталог отдал наблюдением.
#: Ключ атрибута API совпадает с полем ``LdapUserEntry``; ноль и ``False`` —
#: наблюдение, а не отсутствие значения, поэтому отбрасывается только ``None``.
_ACCOUNT_METRIC_ATTRIBUTES = (
    "last_login_at",
    "password_changed_at",
    "account_expires_at",
    "locked_at",
    "bad_password_count",
    "created_at",
    "changed_at",
    "password_must_change",
)


def _account_attributes(user: dict[str, Any]) -> dict[str, Any]:
    """Атрибуты учётки для API: только непустые поля, отданные каталогом —
    выдумывать ключи нельзя (``docs/ru/architecture.md``)."""
    attributes = {"login": user["login"]}
    if user.get("display_name"):
        attributes["display_name"] = user["display_name"]
    if user.get("email"):
        attributes["mail"] = user["email"]
    if user.get("manager"):
        attributes["manager"] = user["manager"]
    if user.get("gid_number"):
        attributes["gidNumber"] = user["gid_number"]
    if user.get("disabled") is not None:
        attributes["disabled"] = bool(user["disabled"])
    for name in _ACCOUNT_METRIC_ATTRIBUTES:
        value = user.get(name)
        if value is not None and value != "":
            attributes[name] = value
    return attributes


def _group_attributes(group: dict[str, Any]) -> dict[str, Any]:
    """Атрибуты группы для API: имя плюс явная модель членства/провенанса.

    Модель кладётся в существующий ``directory_group.attributes`` (JSON) — без
    миграции схемы. ``membership_support`` — типизированное значение поддержки
    управления по наблюдаемому классу группы: API решает по нему, а не по имени
    группы или ``kind`` источника. ``members`` — наблюдаемые DN-членства,
    ``posix_members`` — наблюдения ``memberUid`` с признаком первичности.
    Значения — публичные идентификаторы каталога, не секреты.
    """
    attributes: dict[str, Any] = {"cn": group["name"]}
    attributes["object_classes"] = list(group.get("object_classes", []))
    # Отсутствующая/неизвестная модель — fail-closed ``unsupported``: молчание
    # каталога не выдаёт writable-класс (нет legacy-fallback к записи DN).
    support = group.get("membership_support")
    if support not in _KNOWN_GROUP_SUPPORT:
        support = "unsupported"
    attributes["membership_support"] = support
    if group.get("member_dns"):
        attributes["members"] = list(group["member_dns"])
    posix_members = group.get("posix_members") or []
    if posix_members:
        attributes["posix_members"] = [
            {
                "uid": member["uid"],
                "primary": bool(member.get("primary")),
                "secondary": bool(member.get("secondary")),
                **({"dn": member["dn"]} if member.get("dn") else {}),
                **({"gid_number": member["gid_number"]} if member.get("gid_number") else {}),
            }
            for member in posix_members
        ]
    if group.get("unsupported_member_uids"):
        attributes["unsupported_member_uids"] = list(group["unsupported_member_uids"])
    return attributes


def build_batch(
    source_id: str,
    users: list[dict[str, Any]],
    groups: list[dict[str, Any]],
) -> SyncBatch:
    """Собрать батч из ответов ``directory.list_users``/``list_groups``.

    Членство, указывающее на DN вне списка людей (служебная учётка, вложенная
    группа), опускается: API отвергает батч целиком за ссылку, которая не
    резолвится, а такие члены — нормальное содержимое каталога, не ошибка
    конфигурации. ``member_dns`` уже несёт разрешённые ``memberUid`` POSIX.
    """
    account_dns: dict[str, str] = {}
    for user in users:
        key = user["dn"].casefold()
        if key in account_dns:
            raise ValueError("directory snapshot contains duplicate account DNs")
        account_dns[key] = user["external_id"]
    pairs = list(
        dict.fromkeys(
            (account_dns[member_dn.casefold()], group["external_id"])
            for group in groups
            for member_dn in group.get("member_dns", [])
            if member_dn.casefold() in account_dns
        )
    )
    memberships = [
        {"account_external_id": account_dn, "group_external_id": group_dn}
        for account_dn, group_dn in pairs
    ]
    return SyncBatch.model_validate(
        {
            "source_id": source_id,
            "accounts": [
                {
                    "external_id": user["external_id"],
                    "locator_dn": user["dn"],
                    "attributes": _account_attributes(user),
                    "manager_external_id": account_dns.get(user["manager"].casefold())
                    if user.get("manager")
                    else None,
                }
                for user in users
            ],
            "groups": [
                {
                    "external_id": group["external_id"],
                    "locator_dn": group["dn"],
                    "attributes": _group_attributes(group),
                }
                for group in groups
            ],
            "memberships": memberships,
        }
    )


async def read_directory_snapshot(ctx: ActionContext, source: SourceRecord) -> SyncBatch:
    """One canonical whole-directory read and batch builder for every sync caller."""
    with span("directory.snapshot", {"urm.source_id": source.id, "urm.source_kind": source.kind}):
        return await _read_directory_snapshot(ctx, source)


async def _read_directory_snapshot(ctx: ActionContext, source: SourceRecord) -> SyncBatch:
    if source.kind == IDP_KEYCLOAK:
        return await _keycloak_snapshot(ctx, source)
    started = perf_counter()
    users_out = await find_action(LIST_USERS_ACTION).invoke(ctx, {"source": source.config})
    users_read = perf_counter()
    groups_out = await find_action(LIST_GROUPS_ACTION).invoke(ctx, {"source": source.config})
    groups_read = perf_counter()
    batch = build_batch(
        source.id, users_out.model_dump()["users"], groups_out.model_dump()["groups"]
    )
    _LOGGER.info(
        "directory snapshot read duration",
        extra={
            "users_read_ms": (users_read - started) * 1000,
            "groups_read_ms": (groups_read - users_read) * 1000,
            "batch_build_ms": (perf_counter() - groups_read) * 1000,
            "temporal_run_id": activity.info().workflow_run_id if activity.in_activity() else None,
        },
    )
    return batch


async def _keycloak_snapshot(ctx: ActionContext, source: SourceRecord) -> SyncBatch:
    if not source.sync_enabled:
        raise ResourceError("unsupported")
    pins = [
        ResourceProviderPin(plugin.package, source.kind, plugin.content_digest, provider.resources)
        for plugin in load_manifest().plugins
        for provider in plugin.providers
        if provider.kind == source.kind
    ]
    if len(pins) != 1:
        raise ResourceError("unsupported")
    provider = select_resource_provider(pins[0])
    if not issubclass(provider, DirectoryProvider):
        raise ResourceError("unsupported")
    config = provider.config_schema.model_validate(source.config)
    users, groups, pairs = await provider().membership_snapshot(ctx, config)
    user_ids = {user["external_id"] for user in users}
    group_ids = {group["external_id"] for group in groups}
    if any(user not in user_ids or group not in group_ids for user, group in pairs):
        raise ResourceError("invalid_provider_response")
    return SyncBatch.model_validate(
        {
            "source_id": source.id,
            "accounts": [
                {
                    "external_id": user["external_id"],
                    "locator_dn": f"users/{user['external_id']}",
                    "attributes": user["attributes"],
                }
                for user in users
            ],
            "groups": [
                {
                    "external_id": group["external_id"],
                    "locator_dn": f"groups/{group['external_id']}",
                    "attributes": {**group["attributes"], "cn": group["name"]},
                }
                for group in groups
            ],
            "memberships": [
                {"account_external_id": user, "group_external_id": group} for user, group in pairs
            ],
        }
    )


@dataclass(frozen=True)
class SyncActivities:
    """Activities синхронизации, связанные с конфигурацией процесса.

    Методы регистрируются в воркере как обычные activities
    (``temporal.ACTIVITIES``); конфигурация приходит сюда, а не через аргументы
    воркфлоу, чтобы адрес API и внутренний токен не попадали в историю
    воркфлоу.
    """

    config: WorkerConfig

    def _internal_token(self) -> str:
        token = self.config.internal_token
        if token is None:
            message = "синхронизация требует URM_INTERNAL_WORKER_TOKEN"
            raise RuntimeError(message)
        return token

    @activity.defn(name=LOAD_SOURCE_ACTIVITY)
    async def load_source(self, source_id: str) -> SourceRecord:
        """Конфигурация источника из ``GET /internal/sources`` — по id, чтобы
        воркфлоу не таскало конфигурацию (с именами секретов) в своей истории
        дольше одного шага."""
        sources = await list_sources(
            api_url=str(self.config.api_url),
            internal_token=self._internal_token(),
        )
        for source in sources:
            if source.id == source_id:
                return source
        message = f"источник {source_id} больше не существует"
        raise LookupError(message)

    @activity.defn(name=READ_DIRECTORY_ACTIVITY)
    async def read_directory(self, request: SourceReadInput) -> SyncBatch:
        """Прочитать людей и группы источника и собрать батч для API."""

        async def read(ctx: ActionContext) -> SyncBatch:
            return await read_directory_snapshot(ctx, request.source)

        return await self._journal_read(request, READ_DIRECTORY_ACTIVITY, read)

    @activity.defn(name=PUSH_SNAPSHOT_ACTIVITY)
    async def push_snapshot(self, batch: SyncBatch) -> SyncResult:
        """Отправить батч в ``POST /internal/sync/people`` (идемпотентный upsert)."""
        summary = await sync_people(
            batch.model_dump(mode="json"),
            api_url=str(self.config.api_url),
            internal_token=self._internal_token(),
        )
        return SyncResult(**summary)

    @activity.defn(name=READ_MAILBOXES_ACTIVITY)
    async def read_mailboxes(self, request: SourceReadInput) -> MailboxBatch:
        """Прочитать ящики источника Stalwart и собрать батч для API."""

        async def read(ctx: ActionContext) -> MailboxBatch:
            source = request.source
            out = await find_action(LIST_MAILBOXES_ACTION).invoke(ctx, {"source": source.config})
            return MailboxBatch(
                source_id=source.id,
                mailboxes=[
                    MailboxRecord(
                        external_id=box["id"],
                        address=box["address"],
                        enabled=box["enabled"],
                        quota_bytes=box["quota_bytes"],
                        used_bytes=box["used_bytes"],
                    )
                    for box in out.model_dump()["mailboxes"]
                ],
            )

        return await self._journal_read(request, READ_MAILBOXES_ACTIVITY, read)

    async def _journal_read[BatchT: (SyncBatch, MailboxBatch)](
        self,
        request: SourceReadInput,
        node_id: str,
        call: Callable[[ActionContext], Awaitable[BatchT]],
    ) -> BatchT:
        info = activity.info()
        if request.node_id != node_id or not info.workflow_run_id:
            raise ApplicationError(
                "Source read journal identity is unavailable",
                type="JournalIdentityUnavailable",
                non_retryable=True,
            )
        if request.max_attempts < info.attempt:
            raise ApplicationError(
                "Source read attempt exceeds its allowance",
                type="JournalAttemptInvalid",
                non_retryable=True,
            )
        api_url, token = str(self.config.api_url), self._internal_token()
        opened = await open_journal_step(
            info.workflow_run_id,
            JournalStepOpen(
                node_id=node_id,
                phase="execution",
                name=node_id,
                attempt=info.attempt,
                max_attempts=request.max_attempts,
                started_at=info.current_attempt_scheduled_time,
                inputs={"source_id": request.source.id, "kind": request.source.kind},
            ),
            api_url=api_url,
            internal_token=token,
        )

        async def logs(lines: Sequence[StepLogLine]) -> None:
            await report_step_logs(
                opened.step_id,
                StepLogBatch(attempt=info.attempt, lines=list(lines)),
                api_url=api_url,
                internal_token=token,
            )

        async def tools(batch: ToolResultBatch) -> None:
            await report_step_tools(opened.step_id, batch, api_url=api_url, internal_token=token)

        collector = StepLogCollector(
            post=logs, provider=request.source.kind, seq_offset=opened.next_seq - 1
        )
        results = ToolResultCollector(
            attempt=info.attempt,
            post=tools,
            provider=request.source.kind,
            sensitive_values=collector.sensitive_values,
            invocation_offset=opened.next_invocation - 1,
            artifact_bytes=opened.artifact_bytes,
        )
        ctx = journal_action_context(
            collector,
            results,
            resolver=secret_resolver(api_url=api_url, internal_token=token),
            token=step_idempotency_token(
                temporal_run_id=info.workflow_run_id, node_id=node_id, phase="execution"
            ),
        )
        status: Literal["succeeded", "failed"] | None = None
        detail: str | None = None
        counts: dict[str, Any] | None = None
        try:
            with capture_step_logs(collector):
                result = await call(ctx)
            counts = (
                {"mailboxes": len(result.mailboxes)}
                if isinstance(result, MailboxBatch)
                else {
                    "accounts": len(result.accounts),
                    "groups": len(result.groups),
                    "memberships": len(result.memberships),
                }
            )
            status = "succeeded"
            return result
        except Exception as error:
            status, detail = "failed", type(error).__name__
            raise
        finally:
            try:
                await collector.aclose()
            finally:
                await results.aclose()
            if status is not None:
                if collector.delivery_incomplete or results.delivery_incomplete:
                    detail = (detail or "") + "; журнал синхронизации доставлен не полностью"
                try:
                    await close_journal_attempt(
                        opened.step_id,
                        info.attempt,
                        JournalAttemptClose(
                            status=status,
                            finished_at=datetime.now(tz=UTC),
                            detail=detail,
                            outputs=counts,
                        ),
                        api_url=api_url,
                        internal_token=token,
                    )
                except JournalCloseError:
                    _LOGGER.warning("source read close delivery gap; attempt outcome stays unknown")

    @activity.defn(name=PUSH_MAILBOXES_ACTIVITY)
    async def push_mailboxes(self, batch: MailboxBatch) -> SyncResult:
        """Отправить батч в ``POST /internal/sync/mailboxes`` (идемпотентный upsert)."""
        count = await sync_mailboxes(
            batch.model_dump(),
            api_url=str(self.config.api_url),
            internal_token=self._internal_token(),
        )
        return SyncResult(mailboxes=count)

    @activity.defn(name=SYNC_SOURCE_DIRECT_ACTIVITY)
    async def sync_source_direct(self, source_id: str) -> SyncResult:
        """Read the snapshot and push atomically so payloads stay out of workflow history."""
        source = await self.load_source(source_id)
        if activity.in_activity():
            activity.heartbeat(f"loaded {source.kind}")
        if source.kind == "mail.stalwart":
            mailbox_batch = await self.read_mailboxes(
                SourceReadInput(
                    source=source,
                    node_id=READ_MAILBOXES_ACTIVITY,
                    max_attempts=3,
                )
            )
            if activity.in_activity():
                activity.heartbeat(f"read mailboxes={len(mailbox_batch.mailboxes)}")
            return await self.push_mailboxes(mailbox_batch)
        if source.sync_enabled:
            people_batch = await self.read_directory(
                SourceReadInput(
                    source=source,
                    node_id=READ_DIRECTORY_ACTIVITY,
                    max_attempts=3,
                )
            )
            if activity.in_activity():
                activity.heartbeat(
                    f"read accounts={len(people_batch.accounts)} groups={len(people_batch.groups)}"
                )
            return await self.push_snapshot(people_batch)
        return SyncResult()

    @activity.defn(name=APPLY_SYNC_REQUESTS_ACTIVITY)
    async def apply_sync_requests(self) -> SyncRequestResult:
        """Разобрать заявки «синхронизировать сейчас».

        Клиент Temporal берётся у воркера (``activity.client()``): запустить
        расписание можно только клиентом, а activity — единственное место в
        воркфлоу, где допустимо внешнее взаимодействие.
        """
        return await trigger_pending_syncs(activity.client(), self.config)


async def _existing_schedule_ids(client: Client) -> set[str]:
    ids = set()
    async for description in await client.list_schedules():
        if description.id.startswith(_SCHEDULE_ID_PREFIX):
            ids.add(description.id)
    return ids


async def reconcile_schedules(client: Client, config: WorkerConfig) -> set[str]:
    """Привести расписания Temporal в соответствие с источниками API.

    Удаляет расписания удалённых источников и отключённых интеграций.
    Возвращает итоговый набор идентификаторов расписаний.

    Недоступный API — не отказ старта воркера: он должен обслуживать очередь и
    без свежих расписаний (уже созданные продолжают работать), поэтому
    вызывающий (``runner``) логирует и продолжает.
    """
    if config.internal_token is None:
        _LOGGER.warning("sync schedules skipped: no internal token configured")
        return set()

    sources = await list_sources(
        api_url=str(config.api_url),
        internal_token=config.internal_token,
    )
    wanted = {schedule_id(source.id): source for source in sources if source.sync_enabled}
    existing = await _existing_schedule_ids(client)

    for stale_id in existing - set(wanted):
        await client.get_schedule_handle(stale_id).delete()
        _LOGGER.info("removed the schedule of a source that no longer exists: %s", stale_id)

    for new_id in set(wanted) - existing:
        source = wanted[new_id]
        try:
            await client.create_schedule(
                new_id,
                Schedule(
                    action=ScheduleActionStartWorkflow(
                        SYNC_SOURCE_WORKFLOW,
                        source.id,
                        id=f"{new_id}-run",
                        task_queue=config.task_queue,
                    ),
                    spec=ScheduleSpec(
                        intervals=[ScheduleIntervalSpec(every=sync_interval(source))],
                    ),
                ),
                trigger_immediately=True,
            )
        except ScheduleAlreadyRunningError:
            # Гонка двух реплик воркера: обе посчитали недостающие расписания до
            # того, как первая записала своё. Для сверки «уже есть» — успех, а не
            # отказ старта; ScheduleAlreadyRunningError не наследует RPCError и
            # иначе улетела бы мимо перехвата в runner'е и уронила процесс.
            _LOGGER.debug("the schedule of source %s already exists", source.name)
            continue
        _LOGGER.info("scheduled the sync of source %s", source.name)

    return set(wanted)


async def trigger_pending_syncs(client: Client, config: WorkerConfig) -> SyncRequestResult:
    """Разобрать заявки «синхронизировать сейчас»: запустить расписание
    каждого источника с заявкой и погасить её.

    Перед запуском сверяет расписания тем же путём, что и при старте воркера:
    источник, добавленный позже, не требует перезапуска. Несинхронизируемый
    вид пропускается; сбой сверки сохраняет все заявки. Сбой запуска одного
    источника не отменяет остальные. Заявка снимается только после успешного
    запуска: иначе сетевой сбой оставил бы источник без синхронизации вовсе.
    """
    if config.internal_token is None:
        _LOGGER.warning("pending sync requests skipped: no internal token configured")
        return SyncRequestResult()

    pending = await list_pending_sync_sources(
        api_url=str(config.api_url),
        internal_token=config.internal_token,
    )
    result = SyncRequestResult()
    syncable = [source for source in pending if source.kind in SYNCABLE_KINDS]
    result.skipped = len(pending) - len(syncable)
    if not syncable:
        return result
    try:
        schedules = await reconcile_schedules(client, config)
    except (InternalApiError, RPCError):
        # No request is acknowledged when the current schedule set is unproved.
        _LOGGER.warning("sync schedule reconciliation failed; pending requests are retained")
        result.failed = len(syncable)
        return result
    for source in syncable:
        if schedule_id(source.id) not in schedules:
            result.skipped += 1
            continue
        try:
            await client.get_schedule_handle(schedule_id(source.id)).trigger()
        except RPCError:
            result.failed += 1
            _LOGGER.warning(
                "failed to trigger the schedule of source %s; the batch continues",
                source.name,
            )
            continue
        try:
            await mark_sync_started(
                source.id,
                api_url=str(config.api_url),
                internal_token=config.internal_token,
            )
        except InternalApiError:
            result.failed += 1
            _LOGGER.warning(
                "failed to clear the sync request of source %s; the batch continues",
                source.name,
            )
            continue
        result.triggered += 1
    return result


async def reconcile_sync_request_schedule(client: Client, config: WorkerConfig) -> bool:
    """Завести короткое расписание разбора заявок, если его ещё нет.

    Отдельное расписание, а не существующее расписание жизненного цикла:
    заявку может оставить любой источник, а расписание жизненного цикла
    заводится только при наличии ``notify.smtp`` и идёт раз в час — оператору
    нужно быстрее. ``ScheduleAlreadyRunningError`` — гонка двух реплик, успех.
    """
    if config.internal_token is None:
        _LOGGER.warning("sync request schedule skipped: no internal token configured")
        return False

    try:
        await client.create_schedule(
            SYNC_REQUESTS_SCHEDULE_ID,
            Schedule(
                action=ScheduleActionStartWorkflow(
                    SYNC_REQUESTS_WORKFLOW,
                    id=f"{SYNC_REQUESTS_SCHEDULE_ID}-run",
                    task_queue=config.task_queue,
                ),
                spec=ScheduleSpec(
                    intervals=[ScheduleIntervalSpec(every=DEFAULT_SYNC_REQUESTS_INTERVAL)],
                ),
            ),
            trigger_immediately=True,
        )
    except ScheduleAlreadyRunningError:
        _LOGGER.debug("the sync request schedule already exists")
        return False

    _LOGGER.info("scheduled the sync request drain")
    return True

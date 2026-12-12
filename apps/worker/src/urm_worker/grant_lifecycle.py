"""Grant membership activities and hourly scheduling; notice policy belongs to API."""

from __future__ import annotations

import logging
from dataclasses import dataclass
from typing import Literal
from uuid import uuid4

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
from urm_worker.grant_contract import (
    APPLY_PENDING_GRANTS_ACTIVITY,
    DEFAULT_GRANT_LIFECYCLE_INTERVAL,
    GRANT_LIFECYCLE_SCHEDULE_ID,
    GRANT_LIFECYCLE_WORKFLOW,
    PREPARE_GRANT_NOTICES_ACTIVITY,
    REMOVE_REVOKED_MEMBERSHIPS_ACTIVITY,
    REVOKE_EXPIRED_GRANTS_ACTIVITY,
    AcquiredGrantWrite,
    ExpiryRevokeResult,
    GrantNoticePreparationResult,
    MembershipRemoveResult,
    MembershipWriteResult,
)
from urm_worker.internal_api import (
    claim_grant_write,
    list_expired_unrevoked,
    list_pending_grants_for_apply,
    list_pending_grants_for_remove,
    prepare_grant_notices,
    report_grant_apply,
    report_grant_removed,
    revoke_expired_grant,
    secret_resolver,
)
from urm_worker.plugins import ActionContext, DirectoryProvider
from urm_worker.plugins.capabilities import MembershipWriteOutcome, MembershipWriteRequest
from urm_worker.plugins.loader import ResourceProviderPin, select_resource_provider
from urm_worker.plugins.resources import ResourceError

_LOGGER = logging.getLogger(__name__)


async def _write_membership(
    grant: AcquiredGrantWrite,
    kind: Literal["apply", "remove"],
    *,
    api_url: str,
    internal_token: str,
) -> MembershipWriteOutcome:
    request = MembershipWriteRequest(
        member_ref=grant.member_ref, group_ref=grant.group_ref, kind=kind
    )
    provider = select_resource_provider(
        ResourceProviderPin(
            package=grant.package,
            kind=grant.source_kind,
            content_digest=grant.content_digest,
            resource_spec=grant.resource_spec,
        )
    )
    if not issubclass(provider, DirectoryProvider):
        raise ResourceError("unsupported")
    config = provider.config_schema.model_validate(grant.source_config)
    ctx = ActionContext(
        secret_resolver=secret_resolver(api_url=api_url, internal_token=internal_token)
    )
    outcome = await provider().membership_write(ctx, config, request)
    if not isinstance(outcome, MembershipWriteOutcome) or type(outcome.changed) is not bool:
        raise ValueError("membership provider returned an invalid outcome")
    return outcome


async def apply_grant_membership(
    grant_id: str, *, api_url: str, internal_token: str
) -> Literal["written", "preexisting", "failed", "unclaimed"]:
    """The single apply writer shared by process commands and independent sweeps."""
    operation_id = str(uuid4())
    grant = await claim_grant_write(
        grant_id,
        operation_id=operation_id,
        kind="apply",
        api_url=api_url,
        internal_token=internal_token,
    )
    if grant is None:
        return "unclaimed"
    try:
        grant = AcquiredGrantWrite.model_validate(grant.model_dump())
        if grant.grant_id != grant_id:
            raise ValueError("claimed grant identity mismatch")
        outcome = await _write_membership(
            grant, "apply", api_url=api_url, internal_token=internal_token
        )
    except Exception as error:  # Report failure without releasing an uncertain write claim.
        _LOGGER.warning("grant membership write failed for grant %s", grant_id)
        await report_grant_apply(
            grant_id,
            operation_id=operation_id,
            ok=False,
            owned=False,
            error=str(error),
            api_url=api_url,
            internal_token=internal_token,
        )
        return "failed"
    owned = outcome.changed
    await report_grant_apply(
        grant_id,
        operation_id=operation_id,
        ok=True,
        owned=owned,
        error=None,
        api_url=api_url,
        internal_token=internal_token,
    )
    return "written" if owned else "preexisting"


async def remove_grant_membership(
    grant_id: str, *, api_url: str, internal_token: str
) -> Literal["removed", "failed", "unclaimed"]:
    """The single remove writer; losing a claim never invokes a provider."""
    operation_id = str(uuid4())
    grant = await claim_grant_write(
        grant_id,
        operation_id=operation_id,
        kind="remove",
        api_url=api_url,
        internal_token=internal_token,
    )
    if grant is None:
        return "unclaimed"
    try:
        grant = AcquiredGrantWrite.model_validate(grant.model_dump())
        if grant.grant_id != grant_id:
            raise ValueError("claimed grant identity mismatch")
        await _write_membership(grant, "remove", api_url=api_url, internal_token=internal_token)
    except Exception as error:  # Report failure without releasing an uncertain write claim.
        _LOGGER.warning("grant membership removal failed for grant %s", grant_id)
        await report_grant_removed(
            grant_id,
            operation_id=operation_id,
            ok=False,
            error=str(error),
            api_url=api_url,
            internal_token=internal_token,
        )
        return "failed"
    await report_grant_removed(
        grant_id,
        operation_id=operation_id,
        ok=True,
        error=None,
        api_url=api_url,
        internal_token=internal_token,
    )
    return "removed"


@dataclass(frozen=True)
class GrantLifecycleActivities:
    """Activities жизненного цикла, связанные с конфигурацией процесса.

    Конфигурация приходит сюда, а не через аргументы воркфлоу, чтобы адрес API
    и внутренний токен не попадали в историю воркфлоу, — тот же приём, что у
    ``SyncActivities``.
    """

    config: WorkerConfig

    def _internal_token(self) -> str:
        token = self.config.internal_token
        if token is None:
            message = "жизненный цикл доступа требует URM_INTERNAL_WORKER_TOKEN"
            raise RuntimeError(message)
        return token

    @activity.defn(name=PREPARE_GRANT_NOTICES_ACTIVITY)
    async def prepare_notices(self) -> GrantNoticePreparationResult:
        """Prepare API-owned stages without recipients or text in Temporal."""
        return await prepare_grant_notices(
            api_url=str(self.config.api_url),
            internal_token=self._internal_token(),
        )

    @activity.defn(name=APPLY_PENDING_GRANTS_ACTIVITY)
    async def apply_pending_memberships(self) -> MembershipWriteResult:
        """Записать членства, которых ждёт API.

        Каждая запись использует свежий claim и приватный метод провайдера.
        Сбой одной записи отчитывается в API и не отменяет остальные.
        """
        grants = await list_pending_grants_for_apply(
            api_url=str(self.config.api_url),
            internal_token=self._internal_token(),
        )
        result = MembershipWriteResult()
        for candidate in grants:
            outcome = await apply_grant_membership(
                candidate.grant_id,
                api_url=str(self.config.api_url),
                internal_token=self._internal_token(),
            )
            if outcome == "written":
                result.written += 1
            elif outcome == "preexisting":
                result.preexisting += 1
            elif outcome == "failed":
                result.failed += 1
        return result

    @activity.defn(name=REVOKE_EXPIRED_GRANTS_ACTIVITY)
    async def revoke_expired_grants(self) -> ExpiryRevokeResult:
        """Отметить отозванными доступы, у которых истёк срок.

        Идентификаторы приходят из ``GET /internal/grants/expired-unrevoked``.
        Сбой одного отзыва не отменяет остальные: он виден в логе, а запуск на
        следующем тике повторит неудавшееся.
        """
        grant_ids = await list_expired_unrevoked(
            api_url=str(self.config.api_url),
            internal_token=self._internal_token(),
        )
        result = ExpiryRevokeResult()
        for grant_id in grant_ids:
            try:
                await revoke_expired_grant(
                    grant_id,
                    api_url=str(self.config.api_url),
                    internal_token=self._internal_token(),
                )
            except Exception as error:  # один сбой не отменяет остальные отзывы
                _LOGGER.warning("grant expiry revoke failed: %s", error)
                continue
            result.revoked += 1
        return result

    @activity.defn(name=REMOVE_REVOKED_MEMBERSHIPS_ACTIVITY)
    async def remove_revoked_memberships(self) -> MembershipRemoveResult:
        """Снять членства отозванных доступов.

        Каждое снятие использует свежий claim и приватный метод провайдера.
        Сбой одного снятия отчитывается в API и не отменяет остальные.
        """
        grants = await list_pending_grants_for_remove(
            api_url=str(self.config.api_url),
            internal_token=self._internal_token(),
        )
        result = MembershipRemoveResult()
        for candidate in grants:
            outcome = await remove_grant_membership(
                candidate.grant_id,
                api_url=str(self.config.api_url),
                internal_token=self._internal_token(),
            )
            if outcome == "removed":
                result.removed += 1
            elif outcome == "failed":
                result.failed += 1
        return result


async def reconcile_grant_lifecycle_schedule(client: Client, config: WorkerConfig) -> bool:
    """Create the installation-wide schedule before sources can be added.

    Reconciliation runs at worker startup, not when a source is created.
    Empty installations need the schedule too; activities find no work.
    """
    if config.internal_token is None:
        _LOGGER.warning("grant lifecycle schedule skipped: no internal token configured")
        return False

    try:
        await client.create_schedule(
            GRANT_LIFECYCLE_SCHEDULE_ID,
            Schedule(
                action=ScheduleActionStartWorkflow(
                    GRANT_LIFECYCLE_WORKFLOW,
                    id=f"{GRANT_LIFECYCLE_SCHEDULE_ID}-run",
                    task_queue=config.task_queue,
                ),
                spec=ScheduleSpec(
                    intervals=[ScheduleIntervalSpec(every=DEFAULT_GRANT_LIFECYCLE_INTERVAL)],
                ),
            ),
            trigger_immediately=True,
        )
    except ScheduleAlreadyRunningError:
        # Гонка двух реплик воркера: вторая считает расписание недостающим до
        # того, как первая его запишет. Это не отказ старта.
        _LOGGER.debug("the grant lifecycle schedule already exists")
        return False

    _LOGGER.info("scheduled the grant lifecycle")
    return True

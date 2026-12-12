"""Canonical grant lifecycle activity names and counter-only workflow payloads."""

from __future__ import annotations

from datetime import timedelta
from typing import Any, Self
from uuid import UUID

from pydantic import BaseModel, ConfigDict, Field, model_validator

from urm_worker.plugins.capabilities import MembershipWriteRequest
from urm_worker.plugins.resources import ResourceProviderSpec, ResourceRef

GRANT_LIFECYCLE_WORKFLOW = "urm.grant-lifecycle"
PREPARE_GRANT_NOTICES_ACTIVITY = "urm.prepare-grant-notices"
APPLY_PENDING_GRANTS_ACTIVITY = "urm.apply-pending-grants"
REVOKE_EXPIRED_GRANTS_ACTIVITY = "urm.revoke-expired-grants"
REMOVE_REVOKED_MEMBERSHIPS_ACTIVITY = "urm.remove-revoked-memberships"
GRANT_LIFECYCLE_SCHEDULE_ID = "urm-grant-lifecycle"
DEFAULT_GRANT_LIFECYCLE_INTERVAL = timedelta(hours=1)


class GrantNoticePreparationResult(BaseModel):
    """Only counts cross Temporal; recipients and rendered text stay in the API."""

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)
    queued: int = Field(ge=0, strict=True)
    skipped: int = Field(ge=0, strict=True)


def _validate_membership_source(ref: object) -> None:
    if not isinstance(ref, dict):
        return
    source = ref.get("source_id")
    if not isinstance(source, str):
        return
    try:
        canonical = str(UUID(source))
    except ValueError as exc:
        raise ValueError("membership source must be a canonical UUID") from exc
    if canonical != source:
        raise ValueError("membership source must be a canonical UUID")


class PendingGrantWrite(BaseModel):
    """Одна запись членства из ``GET /internal/grants/pending-apply`` или
    ``.../pending-remove``: кого, в какую группу и с какой конфигурацией
    источника писать. Это кандидат, не разрешение на внешний эффект: activity
    получает свежую запись через одноразовый write-claim. ``source_config``
    несёт только ссылки на секреты, не значения."""

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    grant_id: str
    member_ref: ResourceRef
    group_ref: ResourceRef
    source_kind: str
    source_config: dict[str, Any]

    @model_validator(mode="before")
    @classmethod
    def validate_source_uuid_encoding(cls, value: object) -> object:
        if isinstance(value, dict):
            for name in ("member_ref", "group_ref"):
                _validate_membership_source(value.get(name))
        return value

    @model_validator(mode="after")
    def validate_membership(self) -> Self:
        MembershipWriteRequest(member_ref=self.member_ref, group_ref=self.group_ref, kind="apply")
        return self


class AcquiredGrantWrite(PendingGrantWrite):
    """A winning claim binds the installed provider before configuration or I/O."""

    package: str
    content_digest: str
    resource_spec: ResourceProviderSpec


class GrantWriteClaim(BaseModel):
    """Одноразовое разрешение API на внешний эффект; без срока и освобождения."""

    claimed: bool = Field(strict=True)
    record: AcquiredGrantWrite | None


class MembershipWriteResult(BaseModel):
    """Итог записи членств: сколько URM реально создал (``written``), сколько
    членств уже было в каталоге и потому URM не принадлежит (``preexisting``),
    и сколько записей не удалось (``failed``). Сбой одного доступа не отменяет
    остальные — он виден в счётчике и в логе. ``preexisting`` отделён от
    ``written``, чтобы «URM записал» не смешивалось с «участие уже было»."""

    written: int = 0
    preexisting: int = 0
    failed: int = 0


class ExpiryRevokeResult(BaseModel):
    """Итог отзыва истёкших доступов: сколько отмечено отозванными."""

    revoked: int = 0


class MembershipRemoveResult(BaseModel):
    """Итог снятия членств: сколько снято и сколько не удалось. Сбой одного
    доступа не отменяет остальные."""

    removed: int = 0
    failed: int = 0


class GrantLifecycleResult(BaseModel):
    """Preparation and membership counters for one hourly lifecycle tick."""

    queued: int = 0
    skipped: int = 0
    preparation_failed: int = 0
    applied: int = 0
    preexisting: int = 0
    apply_failed: int = 0
    revoked: int = 0
    removed: int = 0
    remove_failed: int = 0

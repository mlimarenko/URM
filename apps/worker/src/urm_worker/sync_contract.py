"""Контракт синхронизации источника: имена и модели, общие для
воркфлоу и activities.

Отдельный модуль не ради вкуса: sandbox воркфлоу переимпортирует модуль, в
котором объявлен воркфлоу, и запрещает в нём недетерминированные модули —
``httpx`` (через ``urllib``) под запрет попадает. Поэтому воркфлоу
(``workflows.py``) видит только этот модуль, а сеть живёт в ``sync.py``,
который sandbox не трогает: activities исполняются вне его.
"""

from __future__ import annotations

from datetime import datetime, timedelta
from typing import Annotated, Any
from uuid import UUID

from pydantic import AfterValidator, BaseModel, Field, model_validator

SYNC_SOURCE_WORKFLOW = "urm.sync-source"

LOAD_SOURCE_ACTIVITY = "urm.load-source"
READ_DIRECTORY_ACTIVITY = "urm.read-directory"
PUSH_SNAPSHOT_ACTIVITY = "urm.push-snapshot"
READ_MAILBOXES_ACTIVITY = "urm.read-mailboxes"
PUSH_MAILBOXES_ACTIVITY = "urm.push-mailboxes"
SYNC_SOURCE_DIRECT_ACTIVITY = "urm.sync-source-direct"

#: Вид источника, у которого есть каталог людей.
DIRECTORY_LDAP = "directory.ldap"
IDP_KEYCLOAK = "idp.keycloak"

#: Вид источника с почтовыми ящиками Stalwart.
MAIL_STALWART = "mail.stalwart"

SYNCABLE_KINDS = frozenset({DIRECTORY_LDAP, MAIL_STALWART, IDP_KEYCLOAK})

#: Интервал по умолчанию, когда у источника нет своего ``sync_schedule``.
DEFAULT_SYNC_INTERVAL = timedelta(minutes=15)

#: Потолок одной activity: чтение большого каталога по LDAPS — минуты, не часы.
ACTIVITY_TIMEOUT = timedelta(minutes=5)

#: Расписание разбора заявок «синхронизировать сейчас»: воркфлоу, который
#: забирает у API источники с непогашенной заявкой и немедленно запускает их
#: расписания, и одна activity этого воркфлоу.
SYNC_REQUESTS_WORKFLOW = "urm.sync-requests"
APPLY_SYNC_REQUESTS_ACTIVITY = "urm.apply-sync-requests"

#: Идентификатор единственного расписания заявок — фиксирован, как у
#: расписания жизненного цикла.
SYNC_REQUESTS_SCHEDULE_ID = "urm-sync-requests"

#: Тридцать секунд — настолько быстро оператор видит отклик. Существующее
#: расписание жизненного цикла идёт раз в час и заводится при любом
#: настроенном источнике, а не только при ``notify.smtp``: ни частота, ни
#: условие появления не подходят для «прямо сейчас», поэтому у заявок своё
#: короткое расписание.
DEFAULT_SYNC_REQUESTS_INTERVAL = timedelta(seconds=30)


class SourceRecord(BaseModel):
    """Один источник из ``GET /internal/sources``: конфигурация несёт только
    ссылки на секреты (``*_ref``), не значения — контракт ``sources.rs``."""

    id: str
    name: str
    kind: str
    config: dict[str, Any] = Field(default_factory=dict)
    sync_schedule: dict[str, Any] | None = None

    @property
    def sync_enabled(self) -> bool:
        if self.kind == IDP_KEYCLOAK:
            return self.config.get("sync_memberships") is True
        return self.kind in SYNCABLE_KINDS


class SourceReadInput(BaseModel):
    """Explicit stage identity and retry allowance of a source read activity."""

    source: SourceRecord
    node_id: str = Field(min_length=1)
    max_attempts: int = Field(ge=1)


def _canonical_uuid(value: str) -> str:
    return str(UUID(value))


CanonicalUUID = Annotated[str, AfterValidator(_canonical_uuid)]


class AccountRecord(BaseModel):
    external_id: CanonicalUUID
    locator_dn: str = Field(min_length=1)
    attributes: dict[str, Any]
    manager_external_id: CanonicalUUID | None = None


class GroupRecord(BaseModel):
    external_id: CanonicalUUID
    locator_dn: str = Field(min_length=1)
    attributes: dict[str, Any]


class MembershipRecord(BaseModel):
    account_external_id: CanonicalUUID
    group_external_id: CanonicalUUID


class SyncBatch(BaseModel):
    """Тело ``POST /internal/sync/people`` — зеркало ``internal.rs::SyncBatch``."""

    source_id: str
    accounts: list[AccountRecord] = Field(default_factory=list)
    groups: list[GroupRecord] = Field(default_factory=list)
    memberships: list[MembershipRecord] = Field(default_factory=list)

    @model_validator(mode="after")
    def unique_objects(self) -> SyncBatch:
        objects: list[AccountRecord | GroupRecord] = [*self.accounts, *self.groups]
        if len({item.external_id for item in objects}) != len(objects):
            raise ValueError("directory snapshot contains duplicate identities")
        if len({item.locator_dn.casefold() for item in objects}) != len(objects):
            raise ValueError("directory snapshot contains duplicate DNs")
        return self


class MailboxRecord(BaseModel):
    """Один ящик в теле ``POST /internal/sync/mailboxes`` — зеркало
    ``internal.rs::MailboxInput``. ``external_id`` — идентификатор ящика у
    провайдера; ``quota_bytes``/``used_bytes`` необязательны: не всякий
    провайдер отдаёт квоту, и отсутствие значит ``null``, а не выдуманный 0."""

    external_id: str
    address: str
    enabled: bool
    quota_bytes: int | None = None
    used_bytes: int | None = None


class MailboxBatch(BaseModel):
    """Тело ``POST /internal/sync/mailboxes`` — зеркало
    ``internal.rs::MailboxSyncBatch``."""

    source_id: str
    mailboxes: list[MailboxRecord] = Field(default_factory=list)


class SyncResult(BaseModel):
    """Сколько сущностей приняло API за один прогон."""

    accounts: int = 0
    groups: int = 0
    memberships: int = 0
    mailboxes: int = 0


class PendingSyncSource(BaseModel):
    """Один источник из ``GET /internal/sources/pending-sync``: у него есть
    непогашенная заявка «синхронизировать сейчас»."""

    id: str
    name: str
    kind: str
    sync_requested_at: datetime


class SyncRequestResult(BaseModel):
    """Итог одного разбора заявок: сколько расписаний запущено, сколько
    пропущено без расписания и сколько не поднялось. Сбой одного источника не
    роняет остальные — он виден в счётчике и в логе."""

    triggered: int = 0
    skipped: int = 0
    failed: int = 0

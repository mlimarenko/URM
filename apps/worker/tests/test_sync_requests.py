"""Заявки «синхронизировать сейчас»: разбор непогашенных заявок, пропуск
источника без расписания и независимость источников друг от друга.

Сеть API подменяется, как в ``test_sync.py``: здесь проверяется решение
разбора, а не транспорт.
"""

from __future__ import annotations

from collections.abc import AsyncIterator
from datetime import UTC, datetime
from typing import cast

import pytest
from temporalio.client import Client, Schedule, ScheduleActionStartWorkflow
from temporalio.service import RPCError, RPCStatusCode

from urm_worker import sync as sync_module
from urm_worker.config import WorkerConfig
from urm_worker.internal_api import InternalApiError
from urm_worker.sync import (
    reconcile_schedules,
    reconcile_sync_request_schedule,
    schedule_id,
    trigger_pending_syncs,
)
from urm_worker.sync_contract import (
    DEFAULT_SYNC_REQUESTS_INTERVAL,
    DIRECTORY_LDAP,
    IDP_KEYCLOAK,
    MAIL_STALWART,
    SYNC_REQUESTS_SCHEDULE_ID,
    SYNC_SOURCE_WORKFLOW,
    PendingSyncSource,
    SourceRecord,
    SyncRequestResult,
)

SOURCE_A = "11111111-2222-4333-8444-555555555555"
SOURCE_B = "66666666-7777-4888-8999-aaaaaaaaaaaa"


def _pending(source_id: str, name: str, kind: str = DIRECTORY_LDAP) -> PendingSyncSource:
    return PendingSyncSource(
        id=source_id,
        name=name,
        kind=kind,
        sync_requested_at=datetime(2026, 1, 1, 12, 0, tzinfo=UTC),
    )


class _FakeHandle:
    def __init__(
        self, handle_id: str, triggers: list[str], failure: Exception | None, schedules: set[str]
    ) -> None:
        self._id = handle_id
        self._triggers = triggers
        self._failure = failure
        self._schedules = schedules

    async def trigger(self) -> None:
        if self._id not in self._schedules:
            raise RPCError("schedule not found", RPCStatusCode.NOT_FOUND, b"")
        if self._failure is not None:
            raise self._failure
        self._triggers.append(self._id)

    async def delete(self) -> None:
        self._schedules.remove(self._id)


class _FakeDescription:
    def __init__(self, schedule_id_: str) -> None:
        self.id = schedule_id_


class _FakeClient:
    """Клиент Temporal ровно в том объёме, который трогает разбор заявок."""

    def __init__(
        self, failures: dict[str, Exception] | None = None, existing: set[str] | None = None
    ) -> None:
        self.triggers: list[str] = []
        self.failures = failures or {}
        self.created: dict[str, Schedule] = {}
        self.existing = set() if existing is None else set(existing)

    async def list_schedules(self) -> AsyncIterator[_FakeDescription]:
        async def iterate() -> AsyncIterator[_FakeDescription]:
            for id_ in sorted(self.existing):
                yield _FakeDescription(id_)

        return iterate()

    def get_schedule_handle(self, handle_id: str) -> _FakeHandle:
        return _FakeHandle(handle_id, self.triggers, self.failures.get(handle_id), self.existing)

    async def create_schedule(
        self, schedule_id_: str, schedule: Schedule, **_kwargs: object
    ) -> None:
        self.created[schedule_id_] = schedule
        self.existing.add(schedule_id_)


def _config(monkeypatch: pytest.MonkeyPatch) -> WorkerConfig:
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "token")
    return WorkerConfig(health_listen="127.0.0.1:0")


@pytest.fixture(autouse=True)
def configured_sources(monkeypatch: pytest.MonkeyPatch) -> list[SourceRecord]:
    sources = [
        SourceRecord(id=SOURCE_A, name="ldap-a", kind=DIRECTORY_LDAP),
        SourceRecord(id=SOURCE_B, name="ldap-b", kind=DIRECTORY_LDAP),
    ]

    async def current_sources(**_kwargs: object) -> list[SourceRecord]:
        return list(sources)

    monkeypatch.setattr(sync_module, "list_sources", current_sources)
    return sources


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("kind", [DIRECTORY_LDAP, MAIL_STALWART, IDP_KEYCLOAK])
async def test_source_added_after_startup_is_reconciled_before_manual_sync(
    monkeypatch: pytest.MonkeyPatch,
    kind: str,
) -> None:
    config = _config(monkeypatch)
    sources: list[SourceRecord] = []
    cleared: list[str] = []

    async def current_sources(**_kwargs: object) -> list[SourceRecord]:
        return list(sources)

    async def pending(**_kwargs: object) -> list[PendingSyncSource]:
        return [_pending(SOURCE_A, "new-source", kind=kind)]

    async def mark(source_id: str, **_kwargs: object) -> None:
        assert schedule_id(source_id) in client.triggers
        cleared.append(source_id)

    monkeypatch.setattr(sync_module, "list_sources", current_sources)
    monkeypatch.setattr(sync_module, "list_pending_sync_sources", pending)
    monkeypatch.setattr(sync_module, "mark_sync_started", mark)
    client = _FakeClient()
    assert await reconcile_schedules(cast("Client", client), config) == set()
    assert client.created == {}
    source = SourceRecord(id=SOURCE_A, name="new-source", kind=kind)
    sources.append(source)
    if kind == IDP_KEYCLOAK:
        assert await trigger_pending_syncs(cast("Client", client), config) == SyncRequestResult(
            skipped=1
        )
        assert not client.triggers
        assert not cleared
        source.config["sync_memberships"] = True

    result = await trigger_pending_syncs(cast("Client", client), config)

    assert result == SyncRequestResult(triggered=1, skipped=0, failed=0)
    assert set(client.created) == {schedule_id(SOURCE_A)}
    assert client.triggers == [schedule_id(SOURCE_A)]
    assert cleared == [SOURCE_A]
    action = client.created[schedule_id(SOURCE_A)].action
    assert isinstance(action, ScheduleActionStartWorkflow)
    assert action.workflow == SYNC_SOURCE_WORKFLOW
    assert action.args == [SOURCE_A]
    assert action.task_queue == config.task_queue


@pytest.mark.asyncio(loop_scope="session")
async def test_pending_sources_trigger_their_schedule_and_clear_the_flag(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    config = _config(monkeypatch)
    cleared: list[str] = []

    async def pending(**_kwargs: object) -> list[PendingSyncSource]:
        return [_pending(SOURCE_A, "ldap-a"), _pending(SOURCE_B, "ldap-b")]

    async def mark(source_id: str, **_kwargs: object) -> None:
        cleared.append(source_id)

    monkeypatch.setattr(sync_module, "list_pending_sync_sources", pending)
    monkeypatch.setattr(sync_module, "mark_sync_started", mark)
    client = _FakeClient()

    result = await trigger_pending_syncs(cast("Client", client), config)

    assert result == SyncRequestResult(triggered=2, skipped=0, failed=0)
    assert client.triggers == [schedule_id(SOURCE_A), schedule_id(SOURCE_B)]
    assert cleared == [SOURCE_A, SOURCE_B]


@pytest.mark.asyncio(loop_scope="session")
async def test_nonsyncable_source_is_skipped_and_not_cleared(
    monkeypatch: pytest.MonkeyPatch,
    configured_sources: list[SourceRecord],
) -> None:
    config = _config(monkeypatch)
    cleared: list[str] = []
    configured_sources[0].kind = "notify.smtp"

    async def pending(**_kwargs: object) -> list[PendingSyncSource]:
        return [_pending(SOURCE_A, "notify-a", kind="notify.smtp")]

    async def mark(source_id: str, **_kwargs: object) -> None:
        cleared.append(source_id)

    monkeypatch.setattr(sync_module, "list_pending_sync_sources", pending)
    monkeypatch.setattr(sync_module, "mark_sync_started", mark)
    client = _FakeClient()

    result = await trigger_pending_syncs(cast("Client", client), config)

    assert result == SyncRequestResult(triggered=0, skipped=1, failed=0)
    assert client.triggers == []
    assert client.created == {}
    assert cleared == [], "an untriggered source must keep its pending request"


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("status", [RPCStatusCode.INTERNAL, RPCStatusCode.NOT_FOUND])
async def test_one_failing_source_does_not_stop_the_batch(
    monkeypatch: pytest.MonkeyPatch,
    status: RPCStatusCode,
) -> None:
    config = _config(monkeypatch)
    cleared: list[str] = []

    async def pending(**_kwargs: object) -> list[PendingSyncSource]:
        return [_pending(SOURCE_A, "ldap-a"), _pending(SOURCE_B, "ldap-b")]

    async def mark(source_id: str, **_kwargs: object) -> None:
        cleared.append(source_id)

    monkeypatch.setattr(sync_module, "list_pending_sync_sources", pending)
    monkeypatch.setattr(sync_module, "mark_sync_started", mark)
    failed = RPCError("temporal unavailable", status, b"")
    client = _FakeClient(failures={schedule_id(SOURCE_A): failed})

    result = await trigger_pending_syncs(cast("Client", client), config)

    assert result == SyncRequestResult(triggered=1, skipped=0, failed=1)
    assert client.triggers == [schedule_id(SOURCE_B)]
    assert cleared == [SOURCE_B], "the failing source must not be cleared"


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("failure_at", ["sources", "list", "create", "delete"])
async def test_failed_reconciliation_keeps_pending_requests_unacknowledged(
    monkeypatch: pytest.MonkeyPatch,
    failure_at: str,
) -> None:
    config = _config(monkeypatch)
    cleared: list[str] = []

    async def pending(**_kwargs: object) -> list[PendingSyncSource]:
        return [
            _pending(SOURCE_A, "ldap-a"),
            _pending(SOURCE_B, "ldap-b"),
            _pending("notify-source", "notify", kind="notify.smtp"),
        ]

    async def mark(source_id: str, **_kwargs: object) -> None:
        cleared.append(source_id)

    async def unavailable(*_args: object, **_kwargs: object) -> None:
        if failure_at == "sources":
            message = "source API unavailable"
            raise InternalApiError(message)
        raise RPCError("temporal unavailable", RPCStatusCode.INTERNAL, b"")

    client = _FakeClient(existing={schedule_id("removed-source")})
    monkeypatch.setattr(sync_module, "list_pending_sync_sources", pending)
    monkeypatch.setattr(sync_module, "mark_sync_started", mark)
    if failure_at == "sources":
        monkeypatch.setattr(sync_module, "list_sources", unavailable)
    elif failure_at == "list":
        monkeypatch.setattr(client, "list_schedules", unavailable)
    elif failure_at == "create":
        monkeypatch.setattr(client, "create_schedule", unavailable)
    else:
        monkeypatch.setattr(_FakeHandle, "delete", unavailable)

    result = await trigger_pending_syncs(cast("Client", client), config)

    assert result == SyncRequestResult(triggered=0, skipped=1, failed=2)
    assert client.triggers == []
    assert cleared == []


@pytest.mark.asyncio(loop_scope="session")
async def test_failed_acknowledgement_does_not_stop_other_sources(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    config = _config(monkeypatch)
    cleared: list[str] = []

    async def pending(**_kwargs: object) -> list[PendingSyncSource]:
        return [_pending(SOURCE_A, "ldap-a"), _pending(SOURCE_B, "ldap-b")]

    async def mark(source_id: str, **_kwargs: object) -> None:
        if source_id == SOURCE_A:
            message = "acknowledgement unavailable"
            raise InternalApiError(message)
        cleared.append(source_id)

    monkeypatch.setattr(sync_module, "list_pending_sync_sources", pending)
    monkeypatch.setattr(sync_module, "mark_sync_started", mark)
    client = _FakeClient()

    result = await trigger_pending_syncs(cast("Client", client), config)

    assert result == SyncRequestResult(triggered=1, skipped=0, failed=1)
    assert client.triggers == [schedule_id(SOURCE_A), schedule_id(SOURCE_B)]
    assert cleared == [SOURCE_B]


@pytest.mark.asyncio(loop_scope="session")
async def test_currently_nonsyncable_source_is_not_triggered_from_a_stale_pending_kind(
    monkeypatch: pytest.MonkeyPatch,
    configured_sources: list[SourceRecord],
) -> None:
    config = _config(monkeypatch)
    configured_sources[0].kind = "notify.smtp"
    cleared: list[str] = []

    async def pending(**_kwargs: object) -> list[PendingSyncSource]:
        return [_pending(SOURCE_A, "ldap-a")]

    async def mark(source_id: str, **_kwargs: object) -> None:
        cleared.append(source_id)

    monkeypatch.setattr(sync_module, "list_pending_sync_sources", pending)
    monkeypatch.setattr(sync_module, "mark_sync_started", mark)
    client = _FakeClient(existing={schedule_id(SOURCE_A)})

    result = await trigger_pending_syncs(cast("Client", client), config)

    assert result == SyncRequestResult(triggered=0, skipped=1, failed=0)
    assert schedule_id(SOURCE_A) not in client.existing
    assert client.triggers == []
    assert cleared == []


@pytest.mark.asyncio(loop_scope="session")
async def test_without_an_internal_token_nothing_is_read_or_triggered() -> None:
    config = WorkerConfig(health_listen="127.0.0.1:0")
    client = _FakeClient()

    result = await trigger_pending_syncs(cast("Client", client), config)

    assert result == SyncRequestResult()
    assert client.triggers == []


@pytest.mark.asyncio(loop_scope="session")
async def test_reconcile_creates_the_short_interval_schedule(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    config = _config(monkeypatch)
    client = _FakeClient()

    created = await reconcile_sync_request_schedule(cast("Client", client), config)

    assert created is True
    schedule = client.created[SYNC_REQUESTS_SCHEDULE_ID]
    assert schedule.spec.intervals[0].every == DEFAULT_SYNC_REQUESTS_INTERVAL

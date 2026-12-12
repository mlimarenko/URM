"""The people sweep only admits and settles API-owned operations."""

from collections.abc import AsyncIterator
from dataclasses import dataclass
from typing import cast
from unittest.mock import AsyncMock

import pytest
from pydantic import ValidationError
from temporalio.client import Client, Schedule, ScheduleAlreadyRunningError

from urm_worker import internal_api, plugins
from urm_worker import people_lifecycle as people_lifecycle_module
from urm_worker.config import WorkerConfig
from urm_worker.people_contract import PEOPLE_CREATE_SCHEDULE_ID, PendingPersonCreate
from urm_worker.people_lifecycle import PeopleCreateActivities, reconcile_people_create_schedule

_TOKEN = "token"
_IDS = [
    "11111111-1111-4111-8111-111111111111",
    "22222222-2222-4222-8222-222222222222",
    "33333333-3333-4333-8333-333333333333",
    "44444444-4444-4444-8444-444444444444",
]


def test_pending_request_rejects_injected_fields_and_invalid_identity() -> None:
    for value in (
        {"request_id": _IDS[0], "source_config": {}},
        {"request_id": _IDS[0], "password": "test"},
        {"request_id": "not-a-uuid"},
        {"request_id": 1},
        {"request_id": "00000000-0000-0000-0000-000000000000"},
    ):
        with pytest.raises(ValidationError):
            PendingPersonCreate.model_validate(value)


@pytest.mark.asyncio
async def test_sweep_settles_even_after_admission_failure_and_counts_only_terminal(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    monkeypatch.setattr(plugins, "find_action", lambda *_args: pytest.fail("provider lookup"))
    monkeypatch.setattr(
        internal_api, "secret_resolver", lambda **_kwargs: pytest.fail("secret resolver")
    )
    pending = [PendingPersonCreate(request_id=value) for value in _IDS]
    monkeypatch.setattr(
        people_lifecycle_module, "list_pending_people_creates", AsyncMock(return_value=pending)
    )

    async def admit(request_id: str, **_kwargs: object) -> None:
        if request_id == _IDS[0]:
            raise RuntimeError("private-error-canary")

    admission = AsyncMock(side_effect=admit)
    settlement = AsyncMock(
        side_effect=["created", "failed", "pending", RuntimeError("private-error-canary")]
    )
    monkeypatch.setattr(people_lifecycle_module, "admit_person_create", admission)
    monkeypatch.setattr(people_lifecycle_module, "report_person_create_result", settlement)
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", _TOKEN)
    activities = PeopleCreateActivities(config=WorkerConfig(health_listen="127.0.0.1:0"))
    assert await activities.apply_pending_people_creates() == len(["created", "failed"])
    assert [call.args[0] for call in admission.await_args_list] == _IDS
    assert [call.args[0] for call in settlement.await_args_list] == _IDS
    assert "private-error-canary" not in caplog.text


@pytest.mark.asyncio
async def test_pending_result_is_not_counted_or_retried(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(
        people_lifecycle_module,
        "list_pending_people_creates",
        AsyncMock(return_value=[PendingPersonCreate(request_id=_IDS[0])]),
    )
    admission = AsyncMock()
    settlement = AsyncMock(return_value="pending")
    monkeypatch.setattr(people_lifecycle_module, "admit_person_create", admission)
    monkeypatch.setattr(people_lifecycle_module, "report_person_create_result", settlement)
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", _TOKEN)
    assert (
        await PeopleCreateActivities(
            config=WorkerConfig(health_listen="127.0.0.1:0")
        ).apply_pending_people_creates()
        == 0
    )
    admission.assert_awaited_once()
    settlement.assert_awaited_once()


class _FakeScheduleHandle:
    def __init__(self, schedule_id: str, deleted: list[str]) -> None:
        self._schedule_id = schedule_id
        self._deleted = deleted

    async def delete(self) -> None:
        self._deleted.append(self._schedule_id)


class _FakeDescription:
    def __init__(self, schedule_id: str) -> None:
        self.id = schedule_id


@dataclass
class _FakeClient:
    """Клиент ровно в объёме сверки расписания: time-skipping test server не
    реализует ``CreateSchedule``, поэтому решение сверки проверяется здесь."""

    existing: list[str]

    def __post_init__(self) -> None:
        self.created: dict[str, Schedule] = {}
        self.deleted: list[str] = []

    async def list_schedules(self) -> AsyncIterator[_FakeDescription]:
        async def iterate() -> AsyncIterator[_FakeDescription]:
            for schedule_id in self.existing:
                yield _FakeDescription(schedule_id)

        return iterate()

    def get_schedule_handle(self, schedule_id: str) -> _FakeScheduleHandle:
        return _FakeScheduleHandle(schedule_id, self.deleted)

    async def create_schedule(
        self, schedule_id: str, schedule: Schedule, **_kwargs: object
    ) -> None:
        self.created[schedule_id] = schedule


@pytest.mark.asyncio(loop_scope="session")
async def test_the_schedule_is_created_when_an_internal_token_is_configured(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", _TOKEN)
    client = _FakeClient([])

    assert (
        await reconcile_people_create_schedule(
            cast("Client", client), WorkerConfig(health_listen="127.0.0.1:0")
        )
        is True
    )
    assert set(client.created) == {PEOPLE_CREATE_SCHEDULE_ID}


@pytest.mark.asyncio(loop_scope="session")
async def test_the_schedule_is_not_touched_without_an_internal_token() -> None:
    client = _FakeClient([])

    assert (
        await reconcile_people_create_schedule(
            cast("Client", client), WorkerConfig(health_listen="127.0.0.1:0")
        )
        is False
    )
    assert client.created == {}


@pytest.mark.asyncio(loop_scope="session")
async def test_an_existing_schedule_is_not_a_startup_failure(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", _TOKEN)
    client = _FakeClient([PEOPLE_CREATE_SCHEDULE_ID])

    async def already_running(*_args: object, **_kwargs: object) -> None:
        raise ScheduleAlreadyRunningError

    monkeypatch.setattr(client, "create_schedule", already_running)

    assert (
        await reconcile_people_create_schedule(
            cast("Client", client), WorkerConfig(health_listen="127.0.0.1:0")
        )
        is False
    )


def test_people_create_activities_require_a_token() -> None:
    activities = PeopleCreateActivities(config=WorkerConfig(health_listen="127.0.0.1:0"))

    with pytest.raises(RuntimeError, match="URM_INTERNAL_WORKER_TOKEN"):
        activities._internal_token()

"""Отключение человека: воркфлоу ``urm.person-offboarding``, его activities и
разбор заявок ``urm.drain-offboarding``.

Воркфлоу проверяется на time-skipping test server: проверка закрытия доступов идёт
перед выключением ящиков, падение шага завершает и прогон, и заявку неудачей.
Activities проверяются с подменённым реестром действий и транспортом API:
важно, что выключаются только включённые ящики ``mail.stalwart``, что сбой
одного ящика собирается в остаток, а не глотается, и что повторный проход
берёт лишь тот ящик, который остался включённым.
"""

from __future__ import annotations

import json
import logging
import uuid
from collections.abc import AsyncIterator
from dataclasses import dataclass
from typing import Any, cast

import httpx
import pytest
from temporalio import activity
from temporalio.client import Client, Schedule
from temporalio.exceptions import ApplicationError, WorkflowAlreadyStartedError
from temporalio.testing import WorkflowEnvironment
from temporalio.worker import Worker

from urm_worker import person_offboarding as offboarding_module
from urm_worker.config import WorkerConfig
from urm_worker.logging import JsonFormatter
from urm_worker.person_offboarding import (
    PersonOffboardingActivities,
    reconcile_offboarding_schedule,
    start_pending_offboardings,
)
from urm_worker.person_offboarding_contract import (
    APPLY_PENDING_OFFBOARDINGS_ACTIVITY,
    CHECK_ACCESS_STEP,
    CHECK_OFFBOARDING_ACCESS_ACTIVITY,
    DEFAULT_OFFBOARDING_DRAIN_INTERVAL,
    DISABLE_MAILBOXES_STEP,
    DISABLE_OFFBOARDING_MAILBOXES_ACTIVITY,
    DRAIN_OFFBOARDING_SCHEDULE_ID,
    MAIL_STALWART_KIND,
    PERSON_OFFBOARDING_WORKFLOW,
    REPORT_OFFBOARDING_RESULT_ACTIVITY,
    AccessClosureResult,
    DisableMailboxesResult,
    DrainOffboardingResult,
    OffboardingMailbox,
    OffboardingResult,
    PendingOffboarding,
)
from urm_worker.run_contract import (
    REPORT_RUN_ACTIVITY,
    REPORT_RUN_STEPS_ACTIVITY,
    RunReport,
    RunStepsReport,
)
from urm_worker.temporal import activities as registered_activities
from urm_worker.workflows import WORKFLOWS, DrainPersonOffboarding, PersonOffboarding

_TOKEN = "token"
_REQUEST_ID = "11111111-1111-4111-8111-111111111111"
_DRAIN_INTERVAL_SECONDS = 30


@pytest.mark.asyncio(loop_scope="session")
async def test_unclosed_access_blocks_mailbox_callback(
    monkeypatch: pytest.MonkeyPatch,
    temporal_env: WorkflowEnvironment,
) -> None:
    """A retained request must not touch mail until process access is closed."""
    requests: list[str] = []
    mail_calls: list[str] = []
    reports: list[RunReport] = []
    steps: list[RunStepsReport] = []
    results: list[OffboardingResult] = []

    def handler(request: httpx.Request) -> httpx.Response:
        assert request.method == "GET"
        assert request.content == b""
        requests.append(request.url.path)
        return httpx.Response(200, json={"closed": False})

    client_factory = httpx.AsyncClient
    monkeypatch.setattr(
        httpx,
        "AsyncClient",
        lambda **kwargs: client_factory(**{**kwargs, "transport": httpx.MockTransport(handler)}),
    )
    activities = PersonOffboardingActivities(config=_config(monkeypatch))

    @activity.defn(name=DISABLE_OFFBOARDING_MAILBOXES_ACTIVITY)
    async def disable(request_id: str) -> DisableMailboxesResult:
        mail_calls.append(request_id)
        return DisableMailboxesResult(disabled=1, total=1)

    @activity.defn(name=REPORT_RUN_ACTIVITY)
    async def report_run(report: RunReport) -> None:
        reports.append(report)

    @activity.defn(name=REPORT_RUN_STEPS_ACTIVITY)
    async def report_steps(report: RunStepsReport) -> None:
        steps.append(report)

    @activity.defn(name=REPORT_OFFBOARDING_RESULT_ACTIVITY)
    async def report_result(result: OffboardingResult) -> None:
        results.append(result)

    task_queue = f"urm-offboarding-closure-{uuid.uuid4()}"
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[PersonOffboarding],
        activities=[activities.check_access, disable, report_run, report_steps, report_result],
    ):
        result = await temporal_env.client.execute_workflow(
            PersonOffboarding.run,
            _pending(),
            id=f"closure-{uuid.uuid4()}",
            task_queue=task_queue,
        )

    assert mail_calls == []
    assert len(requests) == 1
    assert requests == [f"/internal/offboarding/{_REQUEST_ID}/access-closure"]
    assert result.ok is False
    assert [report.status for report in reports] == ["running", "failed"]
    assert len(steps[-1].steps) == 1
    assert steps[-1].steps[0].status == "failed"
    assert steps[-1].steps[0].name == CHECK_ACCESS_STEP
    assert result.error is not None
    assert "access closure not confirmed" in result.error
    assert "access must be closed by an explicit configured process" in result.error
    assert "disable-mailboxes" in result.error
    assert results == [result]


def _pending(**overrides: object) -> PendingOffboarding:
    payload: dict[str, object] = {
        "request_id": _REQUEST_ID,
        "person_id": "22222222-2222-4222-8222-222222222222",
        "display_name": "Alice Adams",
        "source_id": "33333333-3333-4333-8333-333333333333",
        "reason": "left the company",
    }
    payload.update(overrides)
    return PendingOffboarding.model_validate(payload)


def _mailbox(
    address: str,
    *,
    enabled: bool = True,
    kind: str = MAIL_STALWART_KIND,
) -> OffboardingMailbox:
    return OffboardingMailbox(
        address=address,
        enabled=enabled,
        source_id="44444444-4444-4444-8444-444444444444",
        source_kind=kind,
        source_config={"base_url": "http://stalwart", "admin_password_ref": "mail.admin"},
    )


class _RecordingAction:
    """Действие, запоминающее сырой вход; для выбранных адресов падает."""

    def __init__(self, invoked: list[dict[str, Any]], *, failing: set[str] | None = None) -> None:
        self._invoked = invoked
        self._failing = failing or set()

    async def invoke(self, _ctx: object, raw_input: dict[str, Any]) -> dict[str, Any]:
        self._invoked.append(raw_input)
        address = str(raw_input["address"])
        if address in self._failing:
            message = "stalwart refused"
            raise RuntimeError(message)
        return {
            "id": "1",
            "address": address,
            "enabled": raw_input["enabled"],
            "quota_bytes": None,
            "used_bytes": None,
        }


def _config(monkeypatch: pytest.MonkeyPatch) -> WorkerConfig:
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", _TOKEN)
    return WorkerConfig(health_listen="127.0.0.1:0")


async def _disable(
    monkeypatch: pytest.MonkeyPatch,
    mailboxes: list[OffboardingMailbox],
    action: object,
) -> DisableMailboxesResult:
    async def load(_request_id: str, **_kwargs: object) -> list[OffboardingMailbox]:
        return mailboxes

    monkeypatch.setattr(offboarding_module, "load_offboarding_mailboxes", load)
    monkeypatch.setattr(offboarding_module, "find_action", lambda _name: action)
    activities = PersonOffboardingActivities(config=_config(monkeypatch))
    return await activities.disable_mailboxes(_REQUEST_ID)


@pytest.mark.asyncio(loop_scope="session")
async def test_only_enabled_stalwart_mailboxes_are_disabled(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Ящик, который уже выключен, и ящик чужого вида не трогаются: действие
    ``mail.set_enabled`` вызывается только для включённого ``mail.stalwart``."""
    invoked: list[dict[str, Any]] = []
    mailboxes = [
        _mailbox("a@example.org"),
        _mailbox("b@example.org", enabled=False),
        _mailbox("c@example.org", kind="other.mail"),
    ]

    result = await _disable(monkeypatch, mailboxes, _RecordingAction(invoked))

    assert result == DisableMailboxesResult(disabled=1, total=1)
    assert [raw["address"] for raw in invoked] == ["a@example.org"]
    assert invoked[0]["enabled"] is False


@pytest.mark.asyncio(loop_scope="session")
async def test_a_mailbox_that_stays_enabled_is_collected_not_swallowed(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Сбой одного ящика не отменяет остальные и не глотается: адрес, который
    остался включённым, возвращается вызывающему и попадает в ``detail``, а
    диагностика несёт только безопасный исход пакета без адреса и текста ошибки."""
    invoked: list[dict[str, Any]] = []
    action = _RecordingAction(invoked, failing={"b@example.org"})
    mailboxes = [_mailbox("a@example.org"), _mailbox("b@example.org")]

    with caplog.at_level(logging.WARNING, logger="urm_worker.person_offboarding"):
        result = await _disable(monkeypatch, mailboxes, action)

    assert result.disabled == 1
    assert result.total == len(mailboxes)
    assert result.remaining == ["b@example.org"]
    assert result.detail() == "disabled 1 of 2 mailbox(es); remaining: b@example.org"
    assert [raw["address"] for raw in invoked] == ["a@example.org", "b@example.org"]

    records = [
        record for record in caplog.records if record.name == "urm_worker.person_offboarding"
    ]
    assert len(records) == 1
    rendered = JsonFormatter().format(records[0])
    payload = json.loads(rendered)
    assert payload["message"] == "person offboarding mailbox disable finished"
    assert payload["outcome"] == "partial"
    assert payload["disabled"] == 1
    assert payload["remaining"] == 1
    assert payload["total"] == len(mailboxes)
    assert "example.org" not in rendered
    assert "stalwart refused" not in rendered
    assert "mail.admin" not in rendered


@pytest.mark.asyncio(loop_scope="session")
async def test_a_retry_disables_only_the_mailbox_that_stayed_enabled(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Повторный проход видит выключенный API ящик выключенным и берёт только
    тот, что остался включённым: повтор идемпотентен по своей природе."""
    invoked: list[dict[str, Any]] = []
    action = _RecordingAction(invoked, failing={"b@example.org"})

    first = await _disable(
        monkeypatch,
        [_mailbox("a@example.org"), _mailbox("b@example.org")],
        action,
    )
    assert first.remaining == ["b@example.org"]

    invoked.clear()
    second = await _disable(
        monkeypatch,
        [_mailbox("a@example.org", enabled=False), _mailbox("b@example.org")],
        _RecordingAction(invoked),
    )

    assert second == DisableMailboxesResult(disabled=1, total=1)
    assert [raw["address"] for raw in invoked] == ["b@example.org"]


@pytest.mark.asyncio(loop_scope="session")
async def test_access_closure_check_stays_read_only(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Closure checks do not invoke directory or process actions."""
    calls: list[str] = []

    async def check(request_id: str, **_kwargs: object) -> AccessClosureResult:
        calls.append(request_id)
        return AccessClosureResult(closed=True)

    def forbidden(_name: str) -> object:
        message = "offboarding must not invoke access actions"
        raise AssertionError(message)

    monkeypatch.setattr(offboarding_module, "check_offboarding_access", check)
    monkeypatch.setattr(offboarding_module, "find_action", forbidden)
    activities = PersonOffboardingActivities(config=_config(monkeypatch))

    await activities.check_access(_REQUEST_ID)
    assert calls == [_REQUEST_ID]


@pytest.mark.asyncio(loop_scope="session")
async def test_unclosed_access_is_a_nonretryable_process_requirement(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    async def check(_request_id: str, **_kwargs: object) -> AccessClosureResult:
        return AccessClosureResult(closed=False)

    def forbidden(_name: str) -> object:
        message = "closure must not execute directory, mailbox or process actions"
        raise AssertionError(message)

    monkeypatch.setattr(offboarding_module, "check_offboarding_access", check)
    monkeypatch.setattr(offboarding_module, "find_action", forbidden)
    activities = PersonOffboardingActivities(config=_config(monkeypatch))
    with pytest.raises(ApplicationError, match="explicit configured process") as caught:
        await activities.check_access(_REQUEST_ID)
    assert caught.value.type == "ProcessAccessRequired"
    assert caught.value.non_retryable is True


class _Handle:
    def __init__(self, run_id: str) -> None:
        self.result_run_id: str | None = run_id


class _RecordingClient:
    """Клиент Temporal в объёме старта воркфлоу."""

    def __init__(self) -> None:
        self.started: list[tuple[str, str]] = []

    async def start_workflow(
        self,
        workflow_type: str,
        request: PendingOffboarding,
        *,
        id: str,
        task_queue: str,
    ) -> _Handle:
        del workflow_type, task_queue
        self.started.append((id, request.request_id))
        return _Handle(f"run-{request.request_id}")


class _AlreadyStartedClient:
    def __init__(self, run_id: str | None) -> None:
        self._run_id = run_id

    async def start_workflow(
        self,
        workflow_type: str,
        request: PendingOffboarding,
        *,
        id: str,
        task_queue: str,
    ) -> _Handle:
        del request, task_queue
        raise WorkflowAlreadyStartedError(id, workflow_type, run_id=self._run_id)


@pytest.mark.asyncio(loop_scope="session")
async def test_pending_offboardings_are_started_and_marked(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    config = _config(monkeypatch)
    request = _pending()
    marked: list[tuple[str, str]] = []

    async def pending(**_kwargs: object) -> list[PendingOffboarding]:
        return [request]

    async def mark(request_id: str, *, temporal_run_id: str, **_kwargs: object) -> None:
        marked.append((request_id, temporal_run_id))

    monkeypatch.setattr(offboarding_module, "list_pending_offboardings", pending)
    monkeypatch.setattr(offboarding_module, "mark_offboarding_started", mark)
    client = _RecordingClient()

    result = await start_pending_offboardings(cast("Client", client), config)

    assert result == DrainOffboardingResult(started=1, already_started=0, failed=0)
    assert client.started == [(f"offboarding-{_REQUEST_ID}", _REQUEST_ID)]
    assert marked == [(_REQUEST_ID, f"run-{_REQUEST_ID}")]


@pytest.mark.asyncio(loop_scope="session")
async def test_an_already_started_offboarding_is_not_a_failure(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Повторный разбор заявки идемпотентен: уже стартовавший воркфлоу не
    запускается второй раз, а заявка всё равно гасится его run id."""
    config = _config(monkeypatch)
    request = _pending()
    marked: list[tuple[str, str]] = []

    async def pending(**_kwargs: object) -> list[PendingOffboarding]:
        return [request]

    async def mark(request_id: str, *, temporal_run_id: str, **_kwargs: object) -> None:
        marked.append((request_id, temporal_run_id))

    monkeypatch.setattr(offboarding_module, "list_pending_offboardings", pending)
    monkeypatch.setattr(offboarding_module, "mark_offboarding_started", mark)
    client = _AlreadyStartedClient(run_id="existing-run")

    result = await start_pending_offboardings(cast("Client", client), config)

    assert result == DrainOffboardingResult(started=0, already_started=1, failed=0)
    assert marked == [(_REQUEST_ID, "existing-run")]


@pytest.mark.asyncio(loop_scope="session")
async def test_one_failing_offboarding_does_not_stop_the_batch(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    config = _config(monkeypatch)
    first = _pending()
    second = _pending(request_id="55555555-5555-4555-8555-555555555555")
    marked: list[str] = []

    class _FailFirstClient(_RecordingClient):
        async def start_workflow(
            self,
            workflow_type: str,
            request: PendingOffboarding,
            *,
            id: str,
            task_queue: str,
        ) -> _Handle:
            if request.request_id == first.request_id:
                message = "temporal refused"
                raise RuntimeError(message)
            return await super().start_workflow(
                workflow_type, request, id=id, task_queue=task_queue
            )

    async def pending(**_kwargs: object) -> list[PendingOffboarding]:
        return [first, second]

    async def mark(request_id: str, **_kwargs: object) -> None:
        marked.append(request_id)

    monkeypatch.setattr(offboarding_module, "list_pending_offboardings", pending)
    monkeypatch.setattr(offboarding_module, "mark_offboarding_started", mark)
    client = _FailFirstClient()

    result = await start_pending_offboardings(cast("Client", client), config)

    assert result == DrainOffboardingResult(started=1, already_started=0, failed=1)
    assert marked == [second.request_id]
    assert [request_id for _, request_id in client.started] == [second.request_id]


@pytest.mark.asyncio(loop_scope="session")
async def test_without_an_internal_token_nothing_is_read(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    async def must_not_be_called(**_kwargs: object) -> list[PendingOffboarding]:
        message = "no token means no API call"
        raise AssertionError(message)

    monkeypatch.setattr(offboarding_module, "list_pending_offboardings", must_not_be_called)
    client = _RecordingClient()

    result = await start_pending_offboardings(
        cast("Client", client), WorkerConfig(health_listen="127.0.0.1:0")
    )

    assert result == DrainOffboardingResult()
    assert client.started == []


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
async def test_the_drain_schedule_is_created_when_a_token_is_configured(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", _TOKEN)
    client = _FakeClient([])

    assert (
        await reconcile_offboarding_schedule(
            cast("Client", client), WorkerConfig(health_listen="127.0.0.1:0")
        )
        is True
    )
    assert set(client.created) == {DRAIN_OFFBOARDING_SCHEDULE_ID}


@pytest.mark.asyncio(loop_scope="session")
async def test_the_drain_schedule_is_not_touched_without_a_token() -> None:
    client = _FakeClient([])

    assert (
        await reconcile_offboarding_schedule(
            cast("Client", client), WorkerConfig(health_listen="127.0.0.1:0")
        )
        is False
    )
    assert client.created == {}


def test_the_drain_interval_matches_the_contract() -> None:
    """Тридцать секунд — как у заявок синхронизации и создания учёток."""
    assert DEFAULT_OFFBOARDING_DRAIN_INTERVAL.total_seconds() == _DRAIN_INTERVAL_SECONDS


def test_offboarding_activities_are_registered() -> None:
    """Класс дефекта: activity, запланированная воркфлоу и не обслуживаемая
    воркером, роняет прогон первым workflow task'ом."""
    registered = {
        function.__temporal_activity_definition.name  # type: ignore[attr-defined]
        for function in registered_activities(WorkerConfig(health_listen="127.0.0.1:0"))
    }

    assert registered >= {
        APPLY_PENDING_OFFBOARDINGS_ACTIVITY,
        CHECK_OFFBOARDING_ACCESS_ACTIVITY,
        DISABLE_OFFBOARDING_MAILBOXES_ACTIVITY,
        REPORT_OFFBOARDING_RESULT_ACTIVITY,
    }


def test_offboarding_workflows_are_registered() -> None:
    registered = {workflow_class.__name__ for workflow_class in WORKFLOWS}

    assert registered >= {"PersonOffboarding", "DrainPersonOffboarding"}


@pytest.mark.asyncio(loop_scope="session")
async def test_offboarding_checks_closed_access_then_disables_mailboxes(
    monkeypatch: pytest.MonkeyPatch,
    temporal_env: WorkflowEnvironment,
) -> None:
    task_queue = f"urm-offboarding-{uuid.uuid4()}"
    invoked: list[str] = []
    reports: list[RunReport] = []
    steps_reported: list[RunStepsReport] = []
    results: list[OffboardingResult] = []
    request = _pending()

    async def check(request_id: str, **_kwargs: object) -> AccessClosureResult:
        invoked.append(f"check:{request_id}")
        return AccessClosureResult(closed=True)

    monkeypatch.setattr(offboarding_module, "check_offboarding_access", check)
    activities = PersonOffboardingActivities(config=_config(monkeypatch))

    @activity.defn(name=DISABLE_OFFBOARDING_MAILBOXES_ACTIVITY)
    async def disable(request_id: str) -> DisableMailboxesResult:
        invoked.append(f"disable:{request_id}")
        return DisableMailboxesResult(disabled=1, total=1)

    @activity.defn(name=REPORT_RUN_ACTIVITY)
    async def report_run(report: RunReport) -> None:
        reports.append(report)

    @activity.defn(name=REPORT_RUN_STEPS_ACTIVITY)
    async def report_steps(report: RunStepsReport) -> None:
        steps_reported.append(report)

    @activity.defn(name=REPORT_OFFBOARDING_RESULT_ACTIVITY)
    async def report_result(result: OffboardingResult) -> None:
        results.append(result)

    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[PersonOffboarding],
        activities=[activities.check_access, disable, report_run, report_steps, report_result],
    ):
        result = await temporal_env.client.execute_workflow(
            PersonOffboarding.run,
            request,
            id=f"offboarding-{uuid.uuid4()}",
            task_queue=task_queue,
        )

    assert invoked == [f"check:{_REQUEST_ID}", f"disable:{_REQUEST_ID}"]
    assert [report_.status for report_ in reports] == ["running", "succeeded"]
    assert reports[0].workflow_type == PERSON_OFFBOARDING_WORKFLOW
    assert reports[0].source_id == request.source_id
    assert [step.name for step in steps_reported[-1].steps] == [
        CHECK_ACCESS_STEP,
        DISABLE_MAILBOXES_STEP,
    ]
    assert [step.status for step in steps_reported[-1].steps] == ["succeeded", "succeeded"]
    assert [step.detail for step in steps_reported[-1].steps] == [
        "access closed by process",
        "disabled 1 of 1 mailbox(es)",
    ]
    assert result == OffboardingResult(request_id=_REQUEST_ID, ok=True)
    assert results == [OffboardingResult(request_id=_REQUEST_ID, ok=True)]


@pytest.mark.asyncio(loop_scope="session")
async def test_a_mailbox_that_stays_enabled_fails_the_run_and_the_request(
    temporal_env: WorkflowEnvironment,
) -> None:
    task_queue = f"urm-offboarding-fail-{uuid.uuid4()}"
    reports: list[RunReport] = []
    steps_reported: list[RunStepsReport] = []
    results: list[OffboardingResult] = []

    @activity.defn(name=CHECK_OFFBOARDING_ACCESS_ACTIVITY)
    async def check(_request_id: str) -> None:
        return None

    @activity.defn(name=DISABLE_OFFBOARDING_MAILBOXES_ACTIVITY)
    async def disable(_request_id: str) -> DisableMailboxesResult:
        return DisableMailboxesResult(disabled=1, total=2, remaining=["b@example.org"])

    @activity.defn(name=REPORT_RUN_ACTIVITY)
    async def report_run(report: RunReport) -> None:
        reports.append(report)

    @activity.defn(name=REPORT_RUN_STEPS_ACTIVITY)
    async def report_steps(report: RunStepsReport) -> None:
        steps_reported.append(report)

    @activity.defn(name=REPORT_OFFBOARDING_RESULT_ACTIVITY)
    async def report_result(result: OffboardingResult) -> None:
        results.append(result)

    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[PersonOffboarding],
        activities=[check, disable, report_run, report_steps, report_result],
    ):
        result = await temporal_env.client.execute_workflow(
            PersonOffboarding.run,
            _pending(),
            id=f"offboarding-fail-{uuid.uuid4()}",
            task_queue=task_queue,
        )

    assert [report_.status for report_ in reports] == ["running", "failed"]
    failed_step = next(
        step for step in steps_reported[-1].steps if step.name == DISABLE_MAILBOXES_STEP
    )
    assert failed_step.status == "failed"
    assert failed_step.detail == "disabled 1 of 2 mailbox(es); remaining: b@example.org"
    assert result.ok is False
    assert results[-1].ok is False
    assert results[-1].error is not None
    assert "remaining: b@example.org" in results[-1].error


@pytest.mark.asyncio(loop_scope="session")
async def test_a_raising_mail_step_names_what_remains(
    temporal_env: WorkflowEnvironment,
) -> None:
    task_queue = f"urm-offboarding-raise-{uuid.uuid4()}"
    reports: list[RunReport] = []
    steps_reported: list[RunStepsReport] = []
    results: list[OffboardingResult] = []

    @activity.defn(name=CHECK_OFFBOARDING_ACCESS_ACTIVITY)
    async def check(_request_id: str) -> None:
        return None

    @activity.defn(name=DISABLE_OFFBOARDING_MAILBOXES_ACTIVITY)
    async def disable(_request_id: str) -> DisableMailboxesResult:
        message = "stalwart refused"
        raise RuntimeError(message)

    @activity.defn(name=REPORT_RUN_ACTIVITY)
    async def report_run(report: RunReport) -> None:
        reports.append(report)

    @activity.defn(name=REPORT_RUN_STEPS_ACTIVITY)
    async def report_steps(report: RunStepsReport) -> None:
        steps_reported.append(report)

    @activity.defn(name=REPORT_OFFBOARDING_RESULT_ACTIVITY)
    async def report_result(result: OffboardingResult) -> None:
        results.append(result)

    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[PersonOffboarding],
        activities=[check, disable, report_run, report_steps, report_result],
    ):
        result = await temporal_env.client.execute_workflow(
            PersonOffboarding.run,
            _pending(),
            id=f"offboarding-raise-{uuid.uuid4()}",
            task_queue=task_queue,
        )

    assert [report_.status for report_ in reports] == ["running", "failed"]
    failed_step = next(
        step for step in steps_reported[-1].steps if step.name == DISABLE_MAILBOXES_STEP
    )
    assert failed_step.status == "failed"
    assert failed_step.detail is not None
    assert "access closed by process" in failed_step.detail
    assert f"remaining: {DISABLE_MAILBOXES_STEP}" in failed_step.detail
    assert result.ok is False
    assert results[-1].ok is False


@pytest.mark.asyncio(loop_scope="session")
async def test_drain_workflow_returns_the_activity_result(
    temporal_env: WorkflowEnvironment,
) -> None:
    task_queue = f"urm-offboarding-drain-{uuid.uuid4()}"

    @activity.defn(name=APPLY_PENDING_OFFBOARDINGS_ACTIVITY)
    async def apply() -> DrainOffboardingResult:
        return DrainOffboardingResult(started=2, already_started=1)

    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[DrainPersonOffboarding],
        activities=[apply],
    ):
        result = await temporal_env.client.execute_workflow(
            DrainPersonOffboarding.run,
            id=f"drain-{uuid.uuid4()}",
            task_queue=task_queue,
        )

    assert result == DrainOffboardingResult(started=2, already_started=1, failed=0)

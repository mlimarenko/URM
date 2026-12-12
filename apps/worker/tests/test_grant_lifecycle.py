"""Membership guards, API-owned notice preparation and hourly lifecycle scheduling."""

from __future__ import annotations

import asyncio
import json
import uuid
from collections.abc import AsyncIterator
from dataclasses import dataclass, field
from functools import partial
from typing import Any, Literal, cast

import httpx
import pytest
from temporalio import activity
from temporalio.client import (
    Client,
    Schedule,
    ScheduleActionStartWorkflow,
    ScheduleAlreadyRunningError,
    ScheduleIntervalSpec,
    WorkflowFailureError,
)
from temporalio.exceptions import ApplicationError, CancelledError
from temporalio.testing import WorkflowEnvironment
from temporalio.worker import Worker
from test_grant_membership_private import FakeProvider, acquired_record, provider

from urm_worker import grant_lifecycle as grant_lifecycle_module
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
    GrantLifecycleResult,
    GrantNoticePreparationResult,
    MembershipRemoveResult,
    MembershipWriteResult,
    PendingGrantWrite,
)
from urm_worker.grant_lifecycle import GrantLifecycleActivities, reconcile_grant_lifecycle_schedule
from urm_worker.internal_api import GrantLifecycleError, claim_grant_write, prepare_grant_notices
from urm_worker.plugins.resources import ResourceRef
from urm_worker.sync_contract import SourceRecord
from urm_worker.workflows import GrantLifecycle

__all__ = ["provider"]  # Expose the shared frozen-provider fixture to pytest.

_TOKEN = "token"
_UUID4_VERSION = 4
_SOURCE_ID = "11111111-2222-4333-8444-555555555555"


@dataclass(frozen=True)
class _MembershipFixture:
    grant_id: str
    person_display_name: str
    group_external_id: str


ALICE_MEMBERSHIP = _MembershipFixture("11111111-1111-4111-8111-111111111111", "Alice", "admins")
BOB_MEMBERSHIP = _MembershipFixture("22222222-2222-4222-8222-222222222222", "Bob", "operators")


def _source(**overrides: object) -> SourceRecord:
    payload: dict[str, object] = {
        "id": _SOURCE_ID,
        "name": "directory",
        "kind": "directory.ldap",
        "config": {},
        "sync_schedule": None,
    }
    payload.update(overrides)
    return SourceRecord.model_validate(payload)


def _pending(grant: _MembershipFixture) -> PendingGrantWrite:
    return PendingGrantWrite(
        grant_id=grant.grant_id,
        member_ref=ResourceRef(
            source_id=uuid.UUID(_SOURCE_ID),
            resource_type="user",
            external_id=str(uuid.uuid5(uuid.NAMESPACE_OID, grant.person_display_name)),
        ),
        group_ref=ResourceRef(
            source_id=uuid.UUID(_SOURCE_ID),
            resource_type="group",
            external_id=str(uuid.uuid5(uuid.NAMESPACE_OID, grant.group_external_id)),
        ),
        source_kind="directory.test",
        source_config={"host": "directory.example"},
    )


async def _apply_activity(
    monkeypatch: pytest.MonkeyPatch,
    grants: list[PendingGrantWrite],
    provider_class: type[FakeProvider],
    reports: list[tuple[str, bool, str | None, bool]],
    *,
    failing_id: str | None = None,
) -> MembershipWriteResult:
    """Собрать activity записи с подменёнными транспортом и реестром действий:
    живой каталог не поднимается."""

    async def list_pending(**_kwargs: object) -> list[PendingGrantWrite]:
        return grants

    operations: dict[str, str] = {}

    async def claim(
        grant_id: str, *, operation_id: str, kind: str, **_kwargs: object
    ) -> AcquiredGrantWrite:
        assert kind == "apply"
        assert uuid.UUID(operation_id).version == _UUID4_VERSION
        assert operation_id not in operations.values()
        operations[grant_id] = operation_id
        if failing_id is not None:
            provider_class.result = "error" if grant_id == failing_id else True
        candidate = next(grant for grant in grants if grant.grant_id == grant_id)
        return AcquiredGrantWrite.model_validate(acquired_record(candidate.model_dump(mode="json")))

    async def report(
        grant_id: str,
        *,
        operation_id: str,
        ok: bool,
        error: str | None,
        owned: bool = False,
        **_kwargs: object,
    ) -> None:
        assert operations[grant_id] == operation_id
        reports.append((grant_id, ok, error, owned))

    monkeypatch.setattr(grant_lifecycle_module, "list_pending_grants_for_apply", list_pending)
    monkeypatch.setattr(grant_lifecycle_module, "claim_grant_write", claim)
    monkeypatch.setattr(grant_lifecycle_module, "report_grant_apply", report)
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", _TOKEN)
    activities = GrantLifecycleActivities(config=WorkerConfig(health_listen="127.0.0.1:0"))
    return await activities.apply_pending_memberships()


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("kind", ["apply", "remove"])
async def test_stale_removal_losing_claim_never_invokes_or_reports(
    monkeypatch: pytest.MonkeyPatch,
    kind: Literal["apply", "remove"],
) -> None:
    invoked: list[object] = []
    reported: list[object] = []

    async def list_pending(**_kwargs: object) -> list[PendingGrantWrite]:
        return [_pending(ALICE_MEMBERSHIP)]

    async def claim(*_args: object, **_kwargs: object) -> None:
        return None

    async def report(*args: object, **_kwargs: object) -> None:
        reported.append(args)

    def forbidden_provider(_pin: object) -> None:
        invoked.append("unexpected provider lookup")

    monkeypatch.setattr(grant_lifecycle_module, f"list_pending_grants_for_{kind}", list_pending)
    monkeypatch.setattr(grant_lifecycle_module, "claim_grant_write", claim)
    report_name = "report_grant_apply" if kind == "apply" else "report_grant_removed"
    monkeypatch.setattr(grant_lifecycle_module, report_name, report)
    monkeypatch.setattr(grant_lifecycle_module, "select_resource_provider", forbidden_provider)
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", _TOKEN)
    activities = GrantLifecycleActivities(config=WorkerConfig(health_listen="127.0.0.1:0"))

    result: MembershipWriteResult | MembershipRemoveResult
    if kind == "apply":
        result = await activities.apply_pending_memberships()
    else:
        result = await activities.remove_revoked_memberships()

    assert invoked == []
    assert reported == []
    assert result == (MembershipWriteResult() if kind == "apply" else MembershipRemoveResult())


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("kind", ["apply", "remove"])
@pytest.mark.parametrize("outcome", ["success", "no_op", "error", "cancelled", "report_error"])
async def test_directory_effect_uses_fresh_claim_and_cannot_replay(  # noqa: PLR0915 -- one claim/replay scenario covers all outcomes
    monkeypatch: pytest.MonkeyPatch,
    provider: type[FakeProvider],
    kind: Literal["apply", "remove"],
    outcome: str,
) -> None:
    stale = _pending(ALICE_MEMBERSHIP)
    fresh = stale.model_copy(
        update={
            "member_ref": stale.member_ref.model_copy(
                update={"external_id": "00000000-0000-4000-8000-000000000011"}
            ),
            "group_ref": stale.group_ref.model_copy(
                update={"external_id": "00000000-0000-4000-8000-000000000012"}
            ),
            "source_config": {"host": "fresh.example.org"},
        }
    )
    accepted = AcquiredGrantWrite.model_validate(acquired_record(fresh.model_dump(mode="json")))
    operation_ids: list[str] = []
    reports: list[dict[str, object]] = []
    provider.calls.clear()

    class CancelledResult:
        __hash__ = object.__hash__

        def __eq__(self, _other: object) -> bool:
            raise asyncio.CancelledError

    if outcome == "cancelled":
        cast("Any", provider).result = CancelledResult()
    else:
        provider.result = "error" if outcome == "error" else outcome != "no_op"

    def handler(request: httpx.Request) -> httpx.Response:
        payload = json.loads(request.content)
        assert payload["kind"] == kind
        operation_ids.append(payload["operation_id"])
        won = len(operation_ids) == 1
        return httpx.Response(
            200, json={"claimed": won, "record": accepted.model_dump(mode="json") if won else None}
        )

    claim = partial(claim_grant_write, transport=httpx.MockTransport(handler))

    async def list_pending(**_kwargs: object) -> list[PendingGrantWrite]:
        return [stale]

    async def report(grant_id: str, **kwargs: object) -> None:
        assert grant_id == fresh.grant_id
        assert kwargs["operation_id"] == operation_ids[0]
        reports.append(kwargs)
        if outcome == "report_error":
            raise GrantLifecycleError("result acknowledgement lost")

    monkeypatch.setattr(grant_lifecycle_module, f"list_pending_grants_for_{kind}", list_pending)
    monkeypatch.setattr(grant_lifecycle_module, "claim_grant_write", claim)
    report_name = "report_grant_apply" if kind == "apply" else "report_grant_removed"
    monkeypatch.setattr(grant_lifecycle_module, report_name, report)
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", _TOKEN)
    activities = GrantLifecycleActivities(config=WorkerConfig(health_listen="127.0.0.1:0"))
    run = (
        activities.apply_pending_memberships
        if kind == "apply"
        else activities.remove_revoked_memberships
    )
    if outcome == "cancelled":
        with pytest.raises(asyncio.CancelledError):
            await run()
    elif outcome == "report_error":
        with pytest.raises(GrantLifecycleError):
            await run()
    else:
        await run()
    await run()

    assert len(provider.calls) == 1
    config, request = provider.calls[0]
    assert config.model_dump() == fresh.source_config
    assert request.kind == kind
    assert request.member_ref == fresh.member_ref
    assert request.group_ref == fresh.group_ref
    first, replay = operation_ids
    assert first != replay
    assert all(uuid.UUID(value).version == _UUID4_VERSION for value in operation_ids)
    if outcome == "cancelled":
        assert reports == []
    else:
        assert len(reports) == 1
        assert reports[0]["ok"] is (outcome != "error")
        if kind == "apply":
            assert reports[0]["owned"] is (outcome not in ("error", "no_op"))


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("kind", ["apply", "remove"])
async def test_uncertain_write_claim_aborts_without_action_or_report(
    monkeypatch: pytest.MonkeyPatch, kind: Literal["apply", "remove"]
) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        raise httpx.ReadTimeout("claim response lost", request=request)

    claim = partial(claim_grant_write, transport=httpx.MockTransport(handler))

    async def list_pending(**_kwargs: object) -> list[PendingGrantWrite]:
        return [_pending(ALICE_MEMBERSHIP)]

    async def report(*_args: object, **_kwargs: object) -> None:
        pytest.fail("uncertain claim must not report an action result")

    def forbidden_provider(_pin: object) -> None:
        pytest.fail("uncertain claim must not load a provider")

    monkeypatch.setattr(grant_lifecycle_module, f"list_pending_grants_for_{kind}", list_pending)
    monkeypatch.setattr(grant_lifecycle_module, "claim_grant_write", claim)
    report_name = "report_grant_apply" if kind == "apply" else "report_grant_removed"
    monkeypatch.setattr(grant_lifecycle_module, report_name, report)
    monkeypatch.setattr(grant_lifecycle_module, "select_resource_provider", forbidden_provider)
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", _TOKEN)
    activities = GrantLifecycleActivities(config=WorkerConfig(health_listen="127.0.0.1:0"))
    run = (
        activities.apply_pending_memberships
        if kind == "apply"
        else activities.remove_revoked_memberships
    )
    with pytest.raises(GrantLifecycleError, match="failed to claim"):
        await run()


@pytest.mark.asyncio(loop_scope="session")
async def test_apply_pending_memberships_writes_and_reports_each_grant(
    monkeypatch: pytest.MonkeyPatch,
    provider: type[FakeProvider],
) -> None:
    """Успешная запись отчитывается в API как принадлежащая URM и считается;
    запрос несёт конфигурацию и неизменяемые ссылки из API."""
    grants = [_pending(ALICE_MEMBERSHIP), _pending(BOB_MEMBERSHIP)]
    reports: list[tuple[str, bool, str | None, bool]] = []
    provider.calls.clear()
    provider.result = True
    result = await _apply_activity(monkeypatch, grants, provider, reports)

    assert result == MembershipWriteResult(written=2)
    assert len(provider.calls) == len(grants)
    for (config, request), grant in zip(provider.calls, grants, strict=True):
        assert config.model_dump() == grant.source_config
        assert request.kind == "apply"
        assert request.member_ref == grant.member_ref
        assert request.group_ref == grant.group_ref
    assert reports == [(grant.grant_id, True, None, True) for grant in grants]


@pytest.mark.asyncio(loop_scope="session")
async def test_a_preexisting_membership_is_never_reported_as_owned(
    monkeypatch: pytest.MonkeyPatch,
    provider: type[FakeProvider],
) -> None:
    """Участие, которое уже было в каталоге, URM не создавал: оно не считается
    записанным и отчитывается как не принадлежащее URM, поэтому отзыв его не
    удалит."""
    grant = _pending(ALICE_MEMBERSHIP)
    reports: list[tuple[str, bool, str | None, bool]] = []

    provider.result = False
    result = await _apply_activity(monkeypatch, [grant], provider, reports)

    assert result == MembershipWriteResult(preexisting=1)
    assert reports == [(grant.grant_id, True, None, False)]


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("changed", [None, "1", -1, 2])
async def test_an_unknown_membership_result_cannot_authorize_removal(
    monkeypatch: pytest.MonkeyPatch,
    provider: type[FakeProvider],
    changed: object,
) -> None:
    cast("Any", provider).result = changed
    grant = _pending(ALICE_MEMBERSHIP)
    reports: list[tuple[str, bool, str | None, bool]] = []
    result = await _apply_activity(monkeypatch, [grant], provider, reports)
    assert result == MembershipWriteResult(failed=1)
    assert len(reports) == 1
    assert reports[0][0] == grant.grant_id
    assert reports[0][1] is False
    assert reports[0][2] is not None
    assert reports[0][3] is False


@pytest.mark.asyncio(loop_scope="session")
async def test_a_failing_apply_is_counted_and_does_not_stop_the_batch(
    monkeypatch: pytest.MonkeyPatch,
    provider: type[FakeProvider],
) -> None:
    """Сбой одного действия не отменяет остальную пачку: он отчитывается в API
    как неудача, и следующий доступ всё равно пишется."""
    failing = _pending(ALICE_MEMBERSHIP)
    healthy = _pending(BOB_MEMBERSHIP)
    reports: list[tuple[str, bool, str | None, bool]] = []

    result = await _apply_activity(
        monkeypatch, [failing, healthy], provider, reports, failing_id=failing.grant_id
    )

    assert result == MembershipWriteResult(written=1, failed=1)
    assert reports == [
        (failing.grant_id, False, "uncertain directory result", False),
        (healthy.grant_id, True, None, True),
    ]


async def _remove_activity(
    monkeypatch: pytest.MonkeyPatch,
    grants: list[PendingGrantWrite],
    provider_class: type[FakeProvider],
    reports: list[tuple[str, bool, str | None]],
    *,
    failing_id: str | None = None,
) -> MembershipRemoveResult:
    """Собрать activity снятия — та же подмена, что у activity записи."""

    async def list_pending(**_kwargs: object) -> list[PendingGrantWrite]:
        return grants

    operations: dict[str, str] = {}

    async def claim(
        grant_id: str, *, operation_id: str, kind: str, **_kwargs: object
    ) -> AcquiredGrantWrite:
        assert kind == "remove"
        assert uuid.UUID(operation_id).version == _UUID4_VERSION
        assert operation_id not in operations.values()
        operations[grant_id] = operation_id
        if failing_id is not None:
            provider_class.result = "error" if grant_id == failing_id else True
        candidate = next(grant for grant in grants if grant.grant_id == grant_id)
        return AcquiredGrantWrite.model_validate(acquired_record(candidate.model_dump(mode="json")))

    async def report(
        grant_id: str, *, operation_id: str, ok: bool, error: str | None, **_kwargs: object
    ) -> None:
        assert operations[grant_id] == operation_id
        reports.append((grant_id, ok, error))

    monkeypatch.setattr(grant_lifecycle_module, "list_pending_grants_for_remove", list_pending)
    monkeypatch.setattr(grant_lifecycle_module, "claim_grant_write", claim)
    monkeypatch.setattr(grant_lifecycle_module, "report_grant_removed", report)
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", _TOKEN)
    activities = GrantLifecycleActivities(config=WorkerConfig(health_listen="127.0.0.1:0"))
    return await activities.remove_revoked_memberships()


@pytest.mark.asyncio(loop_scope="session")
async def test_a_failing_removal_is_counted_and_does_not_stop_the_batch(
    monkeypatch: pytest.MonkeyPatch,
    provider: type[FakeProvider],
) -> None:
    failing = _pending(ALICE_MEMBERSHIP)
    healthy = _pending(BOB_MEMBERSHIP)
    reports: list[tuple[str, bool, str | None]] = []

    result = await _remove_activity(
        monkeypatch, [failing, healthy], provider, reports, failing_id=failing.grant_id
    )

    assert result == MembershipRemoveResult(removed=1, failed=1)
    assert reports == [
        (failing.grant_id, False, "uncertain directory result"),
        (healthy.grant_id, True, None),
    ]


@pytest.mark.asyncio(loop_scope="session")
async def test_revoke_expired_grants_revokes_each_id_and_survives_one_failure(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Сбой одного отзыва не отменяет остальные; отозванными считаются
    только те, что API подтвердил."""
    revoked_ids: list[str] = []

    async def list_expired(**_kwargs: object) -> list[str]:
        return [ALICE_MEMBERSHIP.grant_id, BOB_MEMBERSHIP.grant_id]

    async def revoke(grant_id: str, **_kwargs: object) -> None:
        if grant_id == ALICE_MEMBERSHIP.grant_id:
            message = "grant is unknown"
            raise RuntimeError(message)
        revoked_ids.append(grant_id)

    monkeypatch.setattr(grant_lifecycle_module, "list_expired_unrevoked", list_expired)
    monkeypatch.setattr(grant_lifecycle_module, "revoke_expired_grant", revoke)
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", _TOKEN)
    activities = GrantLifecycleActivities(config=WorkerConfig(health_listen="127.0.0.1:0"))

    result = await activities.revoke_expired_grants()

    assert result == ExpiryRevokeResult(revoked=1)
    assert revoked_ids == [BOB_MEMBERSHIP.grant_id]


@pytest.mark.asyncio(loop_scope="session")
@dataclass(frozen=True)
class _RunOptions:
    preparation_failing: bool = False
    preparation_cancelled: bool = False
    failing_membership: str | None = None
    prepared: GrantNoticePreparationResult = field(
        default_factory=lambda: GrantNoticePreparationResult(queued=0, skipped=0)
    )
    write: MembershipWriteResult = field(default_factory=MembershipWriteResult)
    removed: MembershipRemoveResult = field(default_factory=MembershipRemoveResult)
    revoked: int = 0


@dataclass
class _RunState:
    calls: list[str] = field(default_factory=list)
    preparation_started: asyncio.Event = field(default_factory=asyncio.Event)
    preparation_released: asyncio.Event = field(default_factory=asyncio.Event)


def _stub_activities(state: _RunState, options: _RunOptions) -> list[Any]:
    @activity.defn(name=APPLY_PENDING_GRANTS_ACTIVITY)
    async def apply_pending() -> MembershipWriteResult:
        state.calls.append(APPLY_PENDING_GRANTS_ACTIVITY)
        if options.failing_membership == "apply":
            raise ApplicationError("membership unavailable", non_retryable=True)
        return options.write

    @activity.defn(name=PREPARE_GRANT_NOTICES_ACTIVITY)
    async def prepare_notices() -> GrantNoticePreparationResult:
        state.calls.append(PREPARE_GRANT_NOTICES_ACTIVITY)
        if options.preparation_cancelled:
            state.preparation_started.set()
            await state.preparation_released.wait()
        if options.preparation_failing:
            raise ApplicationError("notice preparation unavailable", non_retryable=True)
        return options.prepared

    @activity.defn(name=REVOKE_EXPIRED_GRANTS_ACTIVITY)
    async def revoke_expired() -> ExpiryRevokeResult:
        state.calls.append(REVOKE_EXPIRED_GRANTS_ACTIVITY)
        if options.failing_membership == "revoke":
            raise ApplicationError("membership unavailable", non_retryable=True)
        return ExpiryRevokeResult(revoked=options.revoked)

    @activity.defn(name=REMOVE_REVOKED_MEMBERSHIPS_ACTIVITY)
    async def remove_revoked() -> MembershipRemoveResult:
        state.calls.append(REMOVE_REVOKED_MEMBERSHIPS_ACTIVITY)
        if options.failing_membership == "remove":
            raise ApplicationError("membership unavailable", non_retryable=True)
        return options.removed

    return [apply_pending, prepare_notices, revoke_expired, remove_revoked]


async def _run_workflow_state(
    temporal_env: WorkflowEnvironment,
    options: _RunOptions,
    state: _RunState | None = None,
) -> tuple[GrantLifecycleResult, _RunState]:
    run_state = state if state is not None else _RunState()
    task_queue = f"urm-grant-lifecycle-{uuid.uuid4()}"
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[GrantLifecycle],
        activities=_stub_activities(run_state, options),
    ):
        result = await temporal_env.client.execute_workflow(
            GrantLifecycle.run,
            id=f"grant-lifecycle-{uuid.uuid4()}",
            task_queue=task_queue,
        )
    return result, run_state


@pytest.mark.asyncio(loop_scope="session")
async def test_notice_preparation_failure_does_not_block_expiry_cleanup(
    temporal_env: WorkflowEnvironment,
) -> None:
    state = _RunState()
    result, state = await _run_workflow_state(
        temporal_env,
        _RunOptions(preparation_failing=True, revoked=4, removed=MembershipRemoveResult(removed=3)),
        state,
    )
    assert result == GrantLifecycleResult(revoked=4, removed=3, preparation_failed=1)
    assert result.preparation_failed == 1
    assert REVOKE_EXPIRED_GRANTS_ACTIVITY in state.calls
    assert REMOVE_REVOKED_MEMBERSHIPS_ACTIVITY in state.calls


@pytest.mark.asyncio(loop_scope="session")
async def test_prepared_stage_counts_and_membership_order(
    temporal_env: WorkflowEnvironment,
) -> None:
    result, state = await _run_workflow_state(
        temporal_env,
        _RunOptions(
            prepared=GrantNoticePreparationResult(queued=3, skipped=2),
            write=MembershipWriteResult(written=2, preexisting=5, failed=1),
            removed=MembershipRemoveResult(removed=3, failed=2),
            revoked=4,
        ),
    )
    assert state.calls == [
        APPLY_PENDING_GRANTS_ACTIVITY,
        PREPARE_GRANT_NOTICES_ACTIVITY,
        REVOKE_EXPIRED_GRANTS_ACTIVITY,
        REMOVE_REVOKED_MEMBERSHIPS_ACTIVITY,
    ]
    assert result == GrantLifecycleResult(
        queued=3,
        skipped=2,
        applied=2,
        preexisting=5,
        apply_failed=1,
        revoked=4,
        removed=3,
        remove_failed=2,
    )


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("step", ["apply", "revoke", "remove"])
async def test_membership_activity_failure_is_not_masked(
    temporal_env: WorkflowEnvironment,
    step: str,
) -> None:
    options = _RunOptions(failing_membership=step)
    with pytest.raises(WorkflowFailureError):
        await _run_workflow_state(temporal_env, options)


@pytest.mark.asyncio(loop_scope="session")
async def test_no_implicit_notice_and_repeated_ticks(temporal_env: WorkflowEnvironment) -> None:
    state = _RunState()
    ticks = 2
    for _ in range(ticks):
        result, state = await _run_workflow_state(temporal_env, _RunOptions(), state)
        assert result == GrantLifecycleResult()
    assert state.calls.count(PREPARE_GRANT_NOTICES_ACTIVITY) == ticks
    assert state.calls.count(REMOVE_REVOKED_MEMBERSHIPS_ACTIVITY) == ticks


@pytest.mark.asyncio(loop_scope="session")
async def test_lifecycle_cancellation_is_not_a_notice_preparation_failure(
    temporal_cancellation_env: WorkflowEnvironment,
) -> None:
    state = _RunState()
    task_queue = f"grant-cancel-{uuid.uuid4()}"
    async with Worker(
        temporal_cancellation_env.client,
        task_queue=task_queue,
        workflows=[GrantLifecycle],
        activities=_stub_activities(state, _RunOptions(preparation_cancelled=True)),
    ):
        handle = await temporal_cancellation_env.client.start_workflow(
            GrantLifecycle.run,
            id=f"grant-cancel-{uuid.uuid4()}",
            task_queue=task_queue,
        )
        try:
            await asyncio.wait_for(state.preparation_started.wait(), timeout=10)
            await handle.cancel()
            with pytest.raises(WorkflowFailureError) as raised:
                await handle.result()
        finally:
            # TRY_CANCEL does not wait for the activity; release the controlled
            # collaborator before shutting down this isolated test server.
            state.preparation_released.set()
    assert isinstance(raised.value.cause, CancelledError)
    assert REMOVE_REVOKED_MEMBERSHIPS_ACTIVITY not in state.calls


@pytest.mark.asyncio(loop_scope="session")
async def test_prepare_endpoint_sends_empty_input_and_returns_only_counts() -> None:
    async def handler(request: httpx.Request) -> httpx.Response:
        assert request.method == "POST"
        assert request.url.path == "/internal/grants/notices/prepare"
        assert json.loads(request.content) == {}
        return httpx.Response(200, json={"queued": 3, "skipped": 2})

    result = await prepare_grant_notices(
        api_url="http://api", internal_token=_TOKEN, transport=httpx.MockTransport(handler)
    )
    assert result.model_dump() == {"queued": 3, "skipped": 2}


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize(
    "payload",
    [
        {"queued": -1, "skipped": 0},
        {"queued": True, "skipped": 0},
        {"queued": 1, "skipped": 0, "body": "private-canary"},
        {"queued": "private-canary", "skipped": 0},
    ],
)
async def test_preparation_rejects_invalid_payload_without_exposing_it(
    payload: dict[str, object],
) -> None:
    async def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(200, json=payload)

    transport = httpx.MockTransport(handler)
    with pytest.raises(GrantLifecycleError, match=r"^failed to prepare grant notices$") as raised:
        await prepare_grant_notices(
            api_url="http://api", internal_token=_TOKEN, transport=transport
        )
    assert raised.value.__cause__ is None
    assert raised.value.__suppress_context__


class _FakeScheduleHandle:
    def __init__(self, schedule_id: str, deleted: list[str]) -> None:
        self._schedule_id = schedule_id
        self._deleted = deleted

    async def delete(self) -> None:
        self._deleted.append(self._schedule_id)


class _FakeDescription:
    def __init__(self, schedule_id: str) -> None:
        self.id = schedule_id


class _FakeClient:
    """Клиент ровно в объёме сверки расписания: time-skipping test server не
    реализует ``CreateSchedule``, поэтому решение сверки проверяется здесь, а
    транспорт расписаний — на стенде."""

    def __init__(self, existing: list[str]) -> None:
        self.existing = list(existing)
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
async def test_the_schedule_exists_before_the_first_source_is_added(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", _TOKEN)
    config = WorkerConfig(health_listen="127.0.0.1:0")

    directory_client = _FakeClient([])
    assert (
        await reconcile_grant_lifecycle_schedule(cast("Client", directory_client), config) is True
    )
    assert set(directory_client.created) == {GRANT_LIFECYCLE_SCHEDULE_ID}
    schedule = directory_client.created[GRANT_LIFECYCLE_SCHEDULE_ID]
    assert schedule.spec.intervals == [ScheduleIntervalSpec(every=DEFAULT_GRANT_LIFECYCLE_INTERVAL)]
    assert isinstance(schedule.action, ScheduleActionStartWorkflow)
    assert schedule.action.workflow == GRANT_LIFECYCLE_WORKFLOW
    assert schedule.action.args == []


@pytest.mark.asyncio(loop_scope="session")
async def test_the_schedule_is_not_touched_without_an_internal_token() -> None:
    client = _FakeClient([])

    assert (
        await reconcile_grant_lifecycle_schedule(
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
    config = WorkerConfig(health_listen="127.0.0.1:0")

    client = _FakeClient([GRANT_LIFECYCLE_SCHEDULE_ID])

    async def already_running(*_args: object, **_kwargs: object) -> None:
        raise ScheduleAlreadyRunningError

    monkeypatch.setattr(client, "create_schedule", already_running)

    assert await reconcile_grant_lifecycle_schedule(cast("Client", client), config) is False


def test_grant_lifecycle_activities_require_a_token() -> None:
    activities = GrantLifecycleActivities(config=WorkerConfig(health_listen="127.0.0.1:0"))

    with pytest.raises(RuntimeError, match="URM_INTERNAL_WORKER_TOKEN"):
        activities._internal_token()

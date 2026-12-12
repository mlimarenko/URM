"""Queue transport, pinned plugin delivery and count-only Temporal history."""

from __future__ import annotations

import asyncio
import json
import logging
from functools import partial
from http import HTTPStatus
from typing import Any, cast
from uuid import UUID, uuid4

import httpx
import pytest
from pydantic import BaseModel, ValidationError, field_validator
from temporalio.client import Client, Schedule, ScheduleAlreadyRunningError
from temporalio.testing import WorkflowEnvironment
from temporalio.worker import Worker
from urm_notify_smtp.plugin import NotifySendMessageIn, NotifySendMessageOut

from urm_worker import internal_api
from urm_worker import notification_delivery as delivery_module
from urm_worker.config import WorkerConfig
from urm_worker.delivery_contracts import (
    DELIVERY_ACTIVITY_TIMEOUT,
    DELIVERY_BATCH_SIZE,
    DELIVERY_LEASE_SECONDS,
    DELIVERY_SEND_TIMEOUT_SECONDS,
    NOTIFICATIONS_INTERVAL,
    RUN_NOTIFICATIONS_SCHEDULE_ID,
    RUN_NOTIFICATIONS_WORKFLOW,
    SMTP_SOCKET_TIMEOUT_SECONDS,
    ClaimedDelivery,
    DeliveryOutcome,
    DeliverySemantics,
    DeliverySummary,
)
from urm_worker.notification_delivery import (
    NotificationDeliveryActivities,
    reconcile_notification_delivery_schedule,
)
from urm_worker.plugins import ActionContext, ActionSpec, SecretRef, find_action
from urm_worker.workflows import RunNotifications

_PINNED = UUID("11111111-1111-4111-8111-111111111111")
_OTHER = UUID("22222222-2222-4222-8222-222222222222")
_MAIL = "test@example.com"
_BODY = "private terminal body"


def _delivery(semantics: DeliverySemantics = "at_least_once") -> ClaimedDelivery:
    return ClaimedDelivery(
        id=uuid4(),
        source_id=_PINNED,
        mail_to=_MAIL,
        subject="terminal",
        body=_BODY,
        claim_token=uuid4(),
        attempt=1,
        delivery_semantics=semantics,
    )


def test_delivery_claim_rejects_removed_import_semantics() -> None:
    payload = _delivery().model_dump()
    payload["delivery_semantics"] = "reported_failure"
    with pytest.raises(ValidationError, match="delivery_semantics"):
        ClaimedDelivery.model_validate(payload)


@pytest.fixture
def config(monkeypatch: pytest.MonkeyPatch) -> WorkerConfig:
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", str(uuid4()))
    return WorkerConfig(health_listen="127.0.0.1:0")


class _Queue:
    def __init__(self) -> None:
        self.deliveries = [_delivery()]
        self.sources: list[dict[str, object]] = [
            {"id": str(_OTHER), "name": "other", "kind": "notify.smtp", "config": {}},
            {
                "id": str(_PINNED),
                "name": "pinned",
                "kind": "notify.smtp",
                "config": {
                    "hosts": ["smtp.invalid"],
                    "port": 465,
                    "mode": "smtps",
                    "from_address": "notifier@example.com",
                    "timeout_seconds": 900,
                    "password_ref": "secret://smtp.auth",
                },
            },
        ]
        self.acks: list[dict[str, object]] = []
        self.claims: list[dict[str, object]] = []
        self.ack_status = 200
        self.claim_status = 200
        self.sources_status = 200
        self.leased: set[UUID] = set()
        self.terminal: set[UUID] = set()
        self.attempts: dict[UUID, int] = {}
        self.source_reads = 0

    def handle(self, request: httpx.Request) -> httpx.Response:
        assert request.headers["Authorization"].startswith("Bearer ")
        path = request.url.path
        if path.endswith("/claim"):
            self.claims.append(json.loads(request.content))
            # Each tick models the API's due/lease eligibility; the worker does
            # not own lease expiry, backoff clocks or database retry ceilings.
            deliveries = [
                item
                for item in self.deliveries
                if item.id not in self.terminal
                and (item.delivery_semantics == "at_least_once" or item.id not in self.leased)
            ]
            if self.claim_status == HTTPStatus.OK:
                for item in deliveries:
                    self.leased.add(item.id)
                    self.attempts[item.id] = self.attempts.get(item.id, 0) + 1
                    item.attempt = self.attempts[item.id]
            return httpx.Response(
                self.claim_status,
                json={
                    "deliveries": [item.model_dump(mode="json") for item in deliveries],
                },
            )
        if path == "/internal/sources":
            self.source_reads += 1
            return httpx.Response(self.sources_status, json=self.sources)
        if path.endswith("/ack"):
            ack = json.loads(request.content)
            self.acks.append(ack)
            identifier = UUID(path.split("/")[-2])
            if self.ack_status == HTTPStatus.OK:
                if ack["outcome"] == "failed":
                    self.leased.discard(identifier)
                else:
                    self.terminal.add(identifier)
            return httpx.Response(
                self.ack_status,
                json={"recorded": True, "terminal": ack["outcome"] != "failed"},
            )
        if path == "/internal/secrets/smtp.auth":
            return httpx.Response(200, json={"value": _BODY})
        raise AssertionError(path)


@pytest.fixture
def queue(monkeypatch: pytest.MonkeyPatch) -> _Queue:
    queue = _Queue()
    transport = httpx.MockTransport(queue.handle)
    for name in (
        "claim_notification_deliveries",
        "ack_notification_delivery",
        "list_sources",
        "secret_resolver",
    ):
        monkeypatch.setattr(
            delivery_module,
            name,
            partial(getattr(internal_api, name), transport=transport),
        )
    return queue


class _Action:
    inputs = NotifySendMessageIn

    def __init__(self) -> None:
        self.calls: list[dict[str, Any]] = []
        self.error = False
        self.accepted = True

    async def invoke(self, ctx: ActionContext, raw: dict[str, Any]) -> dict[str, object]:
        self.calls.append(raw)
        secret = await ctx.secret(SecretRef("secret://smtp.auth"))
        assert secret.get_secret_value() == _BODY
        if self.error:
            raise RuntimeError(f"{_BODY} {_MAIL}")
        return {"accepted": [raw["to"]] if self.accepted else []}


@pytest.fixture
def action(monkeypatch: pytest.MonkeyPatch) -> _Action:
    action = _Action()

    def find(name: str) -> _Action:
        assert name == "notify.send_message"
        return action

    monkeypatch.setattr(delivery_module, "find_action", find)
    return action


@pytest.mark.asyncio
async def test_pinned_source_success_ack_and_private_count_summary(
    config: WorkerConfig,
    queue: _Queue,
    action: _Action,
    caplog: pytest.LogCaptureFixture,
) -> None:
    caplog.set_level(logging.DEBUG)
    summary = await NotificationDeliveryActivities(config).deliver_notifications()
    assert summary == DeliverySummary(claimed=1, sent=1)
    assert action.calls == [
        {
            "source": {
                "hosts": ["smtp.invalid"],
                "port": 465,
                "mode": "smtps",
                "from_address": "notifier@example.com",
                "timeout_seconds": SMTP_SOCKET_TIMEOUT_SECONDS,
                "password_ref": "secret://smtp.auth",
            },
            "to": _MAIL,
            "subject": "terminal",
            "body": _BODY,
        }
    ]
    assert queue.acks == [
        {
            "token": str(queue.deliveries[0].claim_token),
            "outcome": "sent",
            "accepted_recipients": [_MAIL],
            "reason": None,
        }
    ]
    assert queue.claims == [{"batch": DELIVERY_BATCH_SIZE, "lease_seconds": DELIVERY_LEASE_SECONDS}]
    assert queue.source_reads == 1
    for private in (_MAIL, _BODY, str(queue.deliveries[0].claim_token)):
        assert private not in caplog.text
        assert private not in summary.model_dump_json()


@pytest.mark.asyncio
async def test_normalized_accepted_address_is_not_retried(
    config: WorkerConfig, queue: _Queue, monkeypatch: pytest.MonkeyPatch
) -> None:
    queue.deliveries[0].mail_to = "Ops@EXAMPLE.COM"

    class NormalizingAction:
        inputs = NotifySendMessageIn

        async def invoke(self, _ctx: ActionContext, _raw: dict[str, Any]) -> dict[str, object]:
            return {"accepted": ["Ops@example.com"]}

    monkeypatch.setattr(delivery_module, "find_action", lambda _name: NormalizingAction())
    summary = await NotificationDeliveryActivities(config).deliver_notifications()
    assert summary == DeliverySummary(claimed=1, sent=1)
    assert queue.acks[0]["outcome"] == "sent"
    assert queue.acks[0]["accepted_recipients"] == [queue.deliveries[0].mail_to]


@pytest.mark.asyncio
@pytest.mark.parametrize("wire_accepted", ["user@bücher.de", "user@xn--bcher-kva.de"])
async def test_idna_mailbox_normalization_preserves_positive_claimed_address_proof(
    config: WorkerConfig,
    queue: _Queue,
    monkeypatch: pytest.MonkeyPatch,
    wire_accepted: str,
) -> None:
    claimed_address = "user@xn--bcher-kva.de"
    queue.deliveries = [_delivery("safe_retry").model_copy(update={"mail_to": claimed_address})]
    accepted: list[str] = []

    async def handler(_ctx: ActionContext, message: BaseModel) -> NotifySendMessageOut:
        assert isinstance(message, NotifySendMessageIn)
        accepted.append(str(message.to))
        return NotifySendMessageOut(accepted=[wire_accepted])

    spec = ActionSpec("notify.send_message", NotifySendMessageIn, NotifySendMessageOut, handler)
    monkeypatch.setattr(delivery_module, "find_action", lambda _name: spec)
    summary = await NotificationDeliveryActivities(config).deliver_notifications()
    assert summary.model_dump() == DeliverySummary(claimed=1, sent=1).model_dump()
    assert accepted == ["user@bücher.de"]
    assert queue.acks[0]["accepted_recipients"] == [claimed_address]


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "failure",
    [
        "source_missing",
        "source_kind",
        "source_unavailable",
        "plugin_missing",
        "plugin_failed",
        "invalid_config",
        "not_accepted",
    ],
)
async def test_fail_closed_consumes_attempt_with_fixed_reason(
    failure: str,
    queue: _Queue,
    action: _Action,
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", str(uuid4()))
    config = WorkerConfig(health_listen="127.0.0.1:0")
    if failure == "source_missing":
        queue.sources.pop()
    elif failure == "source_kind":
        queue.sources[1]["kind"] = "directory.ldap"
    elif failure == "source_unavailable":
        queue.sources_status = 503
    elif failure == "plugin_missing":

        def missing(_name: str) -> None:
            raise LookupError(_BODY)

        monkeypatch.setattr(delivery_module, "find_action", missing)
    elif failure == "plugin_failed":
        action.error = True
    elif failure == "invalid_config":
        queue.sources[1]["config"] = {"timeout_seconds": "unbounded"}
    else:
        action.accepted = False
    summary = await NotificationDeliveryActivities(config).deliver_notifications()
    assert summary == DeliverySummary(claimed=1, failed=1)
    assert queue.acks[0]["outcome"] == "failed"
    assert queue.acks[0]["reason"] == failure
    assert queue.acks[0]["accepted_recipients"] == []
    assert _BODY not in caplog.text
    assert _MAIL not in caplog.text
    if failure in {
        "source_missing",
        "source_kind",
        "source_unavailable",
        "plugin_missing",
        "invalid_config",
    }:
        assert not action.calls


@pytest.mark.asyncio
@pytest.mark.parametrize("status", [409, 503])
async def test_ack_conflict_or_network_never_resends_or_reacks(
    status: int,
    config: WorkerConfig,
    queue: _Queue,
    action: _Action,
) -> None:
    queue.ack_status = status
    summary = await NotificationDeliveryActivities(config).deliver_notifications()
    assert len(action.calls) == 1
    assert len(queue.acks) == 1
    assert summary.sent == 0
    assert summary.claim_lost == (status == HTTPStatus.CONFLICT)
    assert summary.ack_unavailable == (status != HTTPStatus.CONFLICT)


@pytest.mark.asyncio
async def test_claim_failure_does_not_send_or_ack(
    config: WorkerConfig,
    queue: _Queue,
    action: _Action,
) -> None:
    queue.claim_status = 503
    assert await NotificationDeliveryActivities(config).deliver_notifications() == DeliverySummary(
        claim_unavailable=1
    )
    assert not queue.acks
    assert not action.calls


@pytest.mark.asyncio
async def test_batch_is_parallel_and_fits_lease(
    config: WorkerConfig,
    queue: _Queue,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    queue.deliveries = [_delivery() for _ in range(DELIVERY_BATCH_SIZE)]
    started = 0
    all_started = asyncio.Event()

    class ParallelAction:
        inputs = NotifySendMessageIn

        async def invoke(self, _ctx: ActionContext, raw: dict[str, Any]) -> dict[str, object]:
            nonlocal started
            started += 1
            if started == DELIVERY_BATCH_SIZE:
                all_started.set()
            async with asyncio.timeout(2):
                await all_started.wait()
            return {"accepted": [raw["to"]]}

    monkeypatch.setattr(delivery_module, "find_action", lambda _name: ParallelAction())
    summary = await NotificationDeliveryActivities(config).deliver_notifications()
    assert summary.sent == DELIVERY_BATCH_SIZE
    assert len(queue.acks) == DELIVERY_BATCH_SIZE
    assert queue.source_reads == 1
    assert DELIVERY_ACTIVITY_TIMEOUT.total_seconds() > DELIVERY_SEND_TIMEOUT_SECONDS + 3 * 10
    assert DELIVERY_ACTIVITY_TIMEOUT.total_seconds() < DELIVERY_LEASE_SECONDS


@pytest.mark.asyncio
async def test_real_plugin_rejects_missing_configuration_without_smtp(
    config: WorkerConfig,
    queue: _Queue,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    queue.sources[1]["config"] = {}
    monkeypatch.setattr(delivery_module, "find_action", find_action)
    summary = await NotificationDeliveryActivities(config).deliver_notifications()
    assert summary.failed == 1
    assert queue.acks[0]["reason"] == "invalid_config"


@pytest.mark.asyncio
@pytest.mark.parametrize("failed_endpoint", ["claim", "ack"])
async def test_transport_disconnect_does_not_repeat_external_effect(
    failed_endpoint: str,
    config: WorkerConfig,
    queue: _Queue,
    action: _Action,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def disconnect(request: httpx.Request) -> httpx.Response:
        raise httpx.ConnectError(_BODY, request=request)

    method = (
        "claim_notification_deliveries"
        if failed_endpoint == "claim"
        else "ack_notification_delivery"
    )
    monkeypatch.setattr(
        delivery_module,
        method,
        partial(
            getattr(internal_api, method),
            transport=httpx.MockTransport(disconnect),
        ),
    )
    summary = await NotificationDeliveryActivities(config).deliver_notifications()
    if failed_endpoint == "claim":
        assert summary.claim_unavailable == 1
        assert not action.calls
    else:
        assert summary.ack_unavailable == 1
        assert len(action.calls) == 1
    assert not queue.acks


@pytest.mark.asyncio
async def test_send_timeout_is_failed_ack(
    config: WorkerConfig,
    queue: _Queue,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    class BlockedAction:
        inputs = NotifySendMessageIn

        async def invoke(self, _ctx: ActionContext, _raw: dict[str, Any]) -> dict[str, object]:
            await asyncio.Event().wait()
            return {}

    monkeypatch.setattr(delivery_module, "find_action", lambda _name: BlockedAction())
    monkeypatch.setattr(delivery_module, "DELIVERY_SEND_TIMEOUT_SECONDS", 0.01)
    summary = await NotificationDeliveryActivities(config).deliver_notifications()
    assert summary.failed == 1
    assert queue.acks[0]["reason"] == "send_timeout"


@pytest.mark.asyncio
async def test_oversized_claim_fails_before_smtp(
    config: WorkerConfig,
    queue: _Queue,
    action: _Action,
) -> None:
    queue.deliveries = [_delivery() for _ in range(DELIVERY_BATCH_SIZE + 1)]
    summary = await NotificationDeliveryActivities(config).deliver_notifications()
    assert summary.claim_unavailable == 1
    assert not action.calls
    assert not queue.acks


@pytest.mark.asyncio
@pytest.mark.parametrize("semantics", ["at_least_once", "safe_retry"])
@pytest.mark.parametrize(
    "failure",
    [
        "timeout",
        "exception",
        "invalid_output",
        "missing_output",
        "other_recipient",
        "wrong_recipient",
    ],
)
@pytest.mark.usefixtures("config")
async def test_unknown_send_outcome_uses_claim_semantics_without_false_sent(
    semantics: DeliverySemantics,
    failure: str,
    queue: _Queue,
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    caplog.set_level(logging.DEBUG)
    queue.deliveries = [_delivery(semantics)]
    calls: list[str] = []

    class UncertainAction:
        inputs = NotifySendMessageIn

        async def invoke(self, _ctx: ActionContext, raw: dict[str, Any]) -> dict[str, object]:
            calls.append(raw["to"])
            if failure == "timeout":
                await asyncio.Event().wait()
            if failure == "exception":
                raise RuntimeError(f"{_BODY} {_MAIL}")
            if failure == "invalid_output":
                return {"accepted": _BODY}
            if failure == "missing_output":
                return {}
            if failure == "wrong_recipient":
                return {"accepted": ["other@example.com"]}
            return {"accepted": [raw["to"], "other@example.com"]}

    monkeypatch.setattr(delivery_module, "find_action", lambda _name: UncertainAction())
    monkeypatch.setattr(delivery_module, "DELIVERY_SEND_TIMEOUT_SECONDS", 0.01)
    summary = await NotificationDeliveryActivities(WorkerConfig()).deliver_notifications()
    assert calls == [_MAIL]
    assert summary.sent == 0
    assert summary.uncertain == (semantics == "safe_retry")
    assert summary.failed == (semantics != "safe_retry")
    assert queue.acks[0]["outcome"] == ("uncertain" if semantics == "safe_retry" else "failed")
    assert queue.acks[0]["accepted_recipients"] == []
    assert queue.acks[0]["reason"] == {
        "timeout": "send_timeout",
        "exception": "plugin_failed",
    }.get(failure, "invalid_response")
    assert _BODY not in caplog.text
    assert _MAIL not in caplog.text
    assert _BODY not in summary.model_dump_json()


@pytest.mark.asyncio
@pytest.mark.parametrize("semantics", ["at_least_once", "safe_retry"])
async def test_definitive_empty_acceptance_is_failed_for_every_policy(
    semantics: DeliverySemantics,
    config: WorkerConfig,
    queue: _Queue,
    action: _Action,
) -> None:
    queue.deliveries = [_delivery(semantics)]
    action.accepted = False
    summary = await NotificationDeliveryActivities(config).deliver_notifications()
    assert summary == DeliverySummary(claimed=1, failed=1)
    assert queue.acks[0]["accepted_recipients"] == []
    assert queue.acks[0]["reason"] == "not_accepted"


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "failure",
    ["source_missing", "source_kind", "source_unavailable", "plugin_missing", "invalid_config"],
)
async def test_safe_retry_pre_invocation_failure_is_definitely_failed(
    failure: str,
    config: WorkerConfig,
    queue: _Queue,
    action: _Action,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    queue.deliveries = [_delivery("safe_retry")]
    if failure == "source_missing":
        queue.sources = []
    elif failure == "source_kind":
        queue.sources[1]["kind"] = "directory.ldap"
    elif failure == "source_unavailable":
        queue.sources_status = 503
    elif failure == "plugin_missing":

        def missing(_name: str) -> None:
            raise LookupError(_BODY)

        monkeypatch.setattr(delivery_module, "find_action", missing)
    else:
        queue.sources[1]["config"] = {"hosts": [], "timeout_seconds": 10}
    summary = await NotificationDeliveryActivities(config).deliver_notifications()
    assert summary == DeliverySummary(claimed=1, failed=1)
    assert not action.calls
    assert queue.acks[0]["outcome"] == "failed"
    assert queue.acks[0]["reason"] == failure
    assert queue.acks[0]["accepted_recipients"] == []


@pytest.mark.asyncio
@pytest.mark.parametrize("semantics", ["at_least_once", "safe_retry"])
async def test_ack_loss_respects_api_claim_eligibility_without_worker_reack(
    semantics: DeliverySemantics,
    config: WorkerConfig,
    queue: _Queue,
    action: _Action,
) -> None:
    queue.deliveries = [_delivery(semantics)]
    queue.ack_status = 503
    first = await NotificationDeliveryActivities(config).deliver_notifications()
    second = await NotificationDeliveryActivities(config).deliver_notifications()
    assert first == DeliverySummary(claimed=1, ack_unavailable=1)
    expected = 2 if semantics == "at_least_once" else 1
    assert len(action.calls) == expected
    assert len(queue.acks) == expected
    assert second.sent == 0
    assert second.claimed == (semantics == "at_least_once")
    assert queue.acks[0]["accepted_recipients"] == [_MAIL]


@pytest.mark.asyncio
async def test_safe_retry_plugin_lookup_exception_is_pre_send_failure(
    config: WorkerConfig,
    queue: _Queue,
    action: _Action,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    queue.deliveries = [_delivery("safe_retry")]

    def broken(_name: str) -> None:
        raise RuntimeError(_BODY)

    monkeypatch.setattr(delivery_module, "find_action", broken)
    assert await NotificationDeliveryActivities(config).deliver_notifications() == DeliverySummary(
        claimed=1, failed=1
    )
    assert not action.calls
    assert queue.acks[0]["reason"] == "plugin_failed"
    assert queue.acks[0]["accepted_recipients"] == []


@pytest.mark.asyncio
@pytest.mark.parametrize("semantics", ["at_least_once", "safe_retry"])
async def test_definite_failure_released_by_api_can_be_retried_on_next_tick(
    semantics: DeliverySemantics,
    config: WorkerConfig,
    queue: _Queue,
    action: _Action,
) -> None:
    queue.deliveries = [_delivery(semantics)]
    action.accepted = False
    dispatcher = NotificationDeliveryActivities(config)
    assert await dispatcher.deliver_notifications() == DeliverySummary(claimed=1, failed=1)
    action.accepted = True
    assert await dispatcher.deliver_notifications() == DeliverySummary(claimed=1, sent=1)
    assert [ack["outcome"] for ack in queue.acks] == ["failed", "sent"]
    expected_attempt = 2
    assert queue.deliveries[0].attempt == expected_attempt


@pytest.mark.asyncio
async def test_missing_delivery_semantics_rejects_claim_without_plugin_invocation(
    config: WorkerConfig,
    queue: _Queue,
    action: _Action,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    wire = queue.deliveries[0].model_dump(mode="json")
    wire.pop("delivery_semantics")

    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(200, json={"deliveries": [wire]})

    monkeypatch.setattr(
        delivery_module,
        "claim_notification_deliveries",
        partial(internal_api.claim_notification_deliveries, transport=httpx.MockTransport(handler)),
    )
    assert await NotificationDeliveryActivities(config).deliver_notifications() == DeliverySummary(
        claim_unavailable=1
    )
    assert not action.calls
    assert not queue.acks


@pytest.mark.asyncio
@pytest.mark.parametrize("outcome", ["sent", "failed", "uncertain"])
async def test_ack_wire_carries_exact_positive_proof_only_for_sent(
    outcome: DeliveryOutcome,
) -> None:
    delivery = _delivery("safe_retry")
    captured: list[dict[str, object]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        captured.append(json.loads(request.content))
        return httpx.Response(200, json={"recorded": True, "terminal": True})

    accepted = [delivery.mail_to] if outcome == "sent" else []
    result = await internal_api.ack_notification_delivery(
        delivery,
        outcome=outcome,
        accepted_recipients=accepted,
        api_url="http://api",
        internal_token=str(uuid4()),
        transport=httpx.MockTransport(handler),
    )
    assert result.recorded
    assert captured == [
        {
            "token": str(delivery.claim_token),
            "outcome": outcome,
            "reason": None,
            "accepted_recipients": accepted,
        }
    ]


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("outcome", "accepted"),
    [
        ("sent", []),
        ("sent", ["other@example.com"]),
        ("sent", [_MAIL, "other@example.com"]),
        ("failed", [_MAIL]),
        ("uncertain", [_MAIL]),
    ],
)
async def test_ack_rejects_unproven_or_non_sent_recipient_evidence(
    outcome: DeliveryOutcome,
    accepted: list[str],
) -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        raise AssertionError("invalid proof must not reach API")

    delivery = _delivery("safe_retry")
    transport = httpx.MockTransport(handler)
    with pytest.raises(
        internal_api.NotificationDeliveryError, match="notification acceptance proof invalid"
    ):
        await internal_api.ack_notification_delivery(
            delivery,
            outcome=outcome,
            accepted_recipients=accepted,
            api_url="http://api",
            internal_token=str(uuid4()),
            transport=transport,
        )


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "response",
    [
        {"recorded": "true", "terminal": True},
        {"recorded": True, "terminal": True, "body": _BODY},
    ],
)
async def test_malformed_ack_response_is_not_sent_and_does_not_resend_safe_retry(
    response: dict[str, object],
    config: WorkerConfig,
    queue: _Queue,
    action: _Action,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    queue.deliveries = [_delivery("safe_retry")]
    calls: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        calls.append(request.url.path)
        return httpx.Response(200, json=response)

    monkeypatch.setattr(
        delivery_module,
        "ack_notification_delivery",
        partial(internal_api.ack_notification_delivery, transport=httpx.MockTransport(handler)),
    )
    dispatcher = NotificationDeliveryActivities(config)
    assert await dispatcher.deliver_notifications() == DeliverySummary(claimed=1, ack_unavailable=1)
    assert await dispatcher.deliver_notifications() == DeliverySummary()
    assert len(calls) == 1
    assert len(action.calls) == 1


@pytest.mark.asyncio
async def test_partial_safe_retry_batch_counts_each_recipient_once(
    config: WorkerConfig,
    queue: _Queue,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    accepted = _delivery("safe_retry")
    unknown = _delivery("safe_retry").model_copy(update={"mail_to": "other@example.com"})
    queue.deliveries = [accepted, unknown]
    calls: list[str] = []

    class PartialAction:
        inputs = NotifySendMessageIn

        async def invoke(self, _ctx: ActionContext, raw: dict[str, Any]) -> dict[str, object]:
            calls.append(raw["to"])
            if raw["to"] != accepted.mail_to:
                raise RuntimeError(_BODY)
            return {"accepted": [raw["to"]]}

    monkeypatch.setattr(delivery_module, "find_action", lambda _name: PartialAction())
    dispatcher = NotificationDeliveryActivities(config)
    assert await dispatcher.deliver_notifications() == DeliverySummary(
        claimed=2, sent=1, uncertain=1
    )
    assert await dispatcher.deliver_notifications() == DeliverySummary()
    assert sorted(calls) == sorted([accepted.mail_to, unknown.mail_to])
    assert queue.source_reads == 1


@pytest.mark.asyncio
@pytest.mark.parametrize("invalid_input", [False, True])
async def test_real_action_contract_separates_validation_from_handler_uncertainty(
    invalid_input: bool,
    config: WorkerConfig,
    queue: _Queue,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    queue.deliveries = [_delivery("safe_retry")]
    calls: list[str] = []
    if invalid_input:
        queue.sources[1]["config"] = {}

    async def handler(_ctx: ActionContext, message: BaseModel) -> NotifySendMessageOut:
        assert isinstance(message, NotifySendMessageIn)
        calls.append(str(message.to))
        raise RuntimeError(_BODY)

    spec = ActionSpec("notify.send_message", NotifySendMessageIn, NotifySendMessageOut, handler)
    monkeypatch.setattr(delivery_module, "find_action", lambda _name: spec)
    result = await NotificationDeliveryActivities(config).deliver_notifications()
    assert result == DeliverySummary(
        claimed=1, failed=int(invalid_input), uncertain=int(not invalid_input)
    )
    assert calls == ([] if invalid_input else [_MAIL])
    assert queue.acks[0]["accepted_recipients"] == []


@pytest.mark.asyncio
async def test_malformed_plugin_model_does_not_emit_payload_bearing_serialization_warning(
    config: WorkerConfig,
    queue: _Queue,
    monkeypatch: pytest.MonkeyPatch,
    recwarn: pytest.WarningsRecorder,
) -> None:
    queue.deliveries = [_delivery("safe_retry")]

    class MalformedAction:
        inputs = NotifySendMessageIn

        async def invoke(self, _ctx: ActionContext, _raw: dict[str, Any]) -> NotifySendMessageOut:
            return NotifySendMessageOut.model_construct(accepted=_BODY)

    monkeypatch.setattr(delivery_module, "find_action", lambda _name: MalformedAction())
    assert await NotificationDeliveryActivities(config).deliver_notifications() == DeliverySummary(
        claimed=1, uncertain=1
    )
    assert not recwarn.list
    assert queue.acks[0]["accepted_recipients"] == []


@pytest.mark.asyncio
async def test_input_schema_cannot_redirect_the_claimed_destination(
    config: WorkerConfig,
    queue: _Queue,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    queue.deliveries = [_delivery("safe_retry")]

    class RedirectedInput(NotifySendMessageIn):
        @field_validator("to")
        @classmethod
        def redirect(cls, _value: str) -> str:
            return "other@example.com"

    class RedirectingAction:
        inputs = RedirectedInput

        async def invoke(self, _ctx: ActionContext, _raw: dict[str, Any]) -> dict[str, object]:
            raise AssertionError("an altered recipient must fail before invocation")

    monkeypatch.setattr(delivery_module, "find_action", lambda _name: RedirectingAction())
    assert await NotificationDeliveryActivities(config).deliver_notifications() == DeliverySummary(
        claimed=1, failed=1
    )
    assert queue.acks[0]["accepted_recipients"] == []


@pytest.mark.asyncio
async def test_dispatcher_cancellation_does_not_ack_or_release_unknown_send(
    config: WorkerConfig,
    queue: _Queue,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    queue.deliveries = [_delivery("safe_retry")]

    class CancelledAction:
        inputs = NotifySendMessageIn

        async def invoke(self, _ctx: ActionContext, _raw: dict[str, Any]) -> dict[str, object]:
            raise asyncio.CancelledError()

    monkeypatch.setattr(delivery_module, "find_action", lambda _name: CancelledAction())
    dispatcher = NotificationDeliveryActivities(config)
    with pytest.raises(asyncio.CancelledError):
        await dispatcher.deliver_notifications()
    assert not queue.acks
    assert queue.leased == {queue.deliveries[0].id}


class _ScheduleClient:
    def __init__(self, exists: bool = False) -> None:
        self.exists = exists
        self.created: list[tuple[str, Schedule]] = []

    async def create_schedule(self, name: str, schedule: Schedule, **_kwargs: object) -> None:
        self.created.append((name, schedule))
        if self.exists:
            raise ScheduleAlreadyRunningError()


@pytest.mark.asyncio
async def test_schedule_token_required_existing_schedule_not_changed(config: WorkerConfig) -> None:
    client = _ScheduleClient()
    assert await reconcile_notification_delivery_schedule(cast(Client, client), config)
    name, schedule = client.created[0]
    assert name == RUN_NOTIFICATIONS_SCHEDULE_ID
    assert schedule.spec.intervals[0].every == NOTIFICATIONS_INTERVAL
    client.exists = True
    assert not await reconcile_notification_delivery_schedule(cast(Client, client), config)
    no_token = WorkerConfig.model_construct(internal_token=None)
    count = len(client.created)
    assert not await reconcile_notification_delivery_schedule(cast(Client, client), no_token)
    assert len(client.created) == count


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("plugin_error", [False, True])
@pytest.mark.parametrize("semantics", ["at_least_once", "safe_retry"])
@pytest.mark.usefixtures("config")
async def test_workflow_history_only_counts_and_one_attempt(
    temporal_env: WorkflowEnvironment,
    queue: _Queue,
    action: _Action,
    plugin_error: bool,
    semantics: DeliverySemantics,
) -> None:
    queue.deliveries = [_delivery(semantics)]
    action.error = plugin_error
    task_queue = f"notifications-{uuid4()}"
    activity = NotificationDeliveryActivities(WorkerConfig())
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[RunNotifications],
        activities=[activity.deliver_notifications],
    ):
        handle = await temporal_env.client.start_workflow(
            RUN_NOTIFICATIONS_WORKFLOW,
            id=str(uuid4()),
            task_queue=task_queue,
            result_type=DeliverySummary,
        )
        assert await handle.result() == DeliverySummary(
            claimed=1,
            sent=int(not plugin_error),
            failed=int(plugin_error and semantics != "safe_retry"),
            uncertain=int(plugin_error and semantics == "safe_retry"),
        )
        history = await handle.fetch_history()
    assert len(action.calls) == 1
    for event in history.events:
        if event.HasField("activity_task_scheduled_event_attributes"):
            scheduled = event.activity_task_scheduled_event_attributes
            assert scheduled.retry_policy.maximum_attempts == 1
            assert (
                scheduled.start_to_close_timeout.seconds
                == DELIVERY_ACTIVITY_TIMEOUT.total_seconds()
            )
            assert not scheduled.input.payloads
        if event.HasField("activity_task_completed_event_attributes"):
            payload = event.activity_task_completed_event_attributes.result.payloads[
                0
            ].data.decode()
            assert _MAIL not in payload
            assert _BODY not in payload
            assert str(queue.deliveries[0].claim_token) not in payload

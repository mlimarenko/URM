"""Один bounded batch SMTP в памяти activity. API владеет retry и арендой.

API задаёт delivery semantics: safe_retry не повторяет неизвестный исход,
at_least_once сохраняет повторы. Автоповторы Temporal отключены в workflow. Ошибки плагинов
никогда не попадают в лог или историю: только фиксированный код и счётчики.
"""

from __future__ import annotations

import asyncio
import logging
from dataclasses import dataclass, field
from typing import Any, Literal

from pydantic import BaseModel, ConfigDict, StrictStr, ValidationError
from pydantic.networks import validate_email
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
from urm_worker.delivery_contracts import (
    DELIVER_NOTIFICATIONS_ACTIVITY,
    DELIVERY_SEND_TIMEOUT_SECONDS,
    NOTIFICATIONS_INTERVAL,
    RUN_NOTIFICATIONS_SCHEDULE_ID,
    RUN_NOTIFICATIONS_WORKFLOW,
    SMTP_SOCKET_TIMEOUT_SECONDS,
    ClaimedDelivery,
    DeliveryOutcome,
    DeliveryReason,
    DeliverySummary,
)
from urm_worker.internal_api import (
    NotificationClaimLostError,
    NotificationDeliveryError,
    ack_notification_delivery,
    claim_notification_deliveries,
    list_sources,
    secret_resolver,
)
from urm_worker.plugins import ActionContext, ActionSpec, find_action
from urm_worker.sync_contract import SourceRecord

_LOGGER = logging.getLogger(__name__)


class _AcceptedMessage(BaseModel):
    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)
    accepted: list[StrictStr]


@dataclass(frozen=True)
class _SendOutcome:
    outcome: DeliveryOutcome
    reason: DeliveryReason | None
    accepted_recipients: tuple[str, ...] = field(default=(), repr=False)


@dataclass(frozen=True)
class NotificationDeliveryActivities:
    config: WorkerConfig

    @staticmethod
    def _unknown(delivery: ClaimedDelivery, reason: DeliveryReason) -> _SendOutcome:
        """Retry policy is immutable claim data, not a second dispatch path."""
        outcome: DeliveryOutcome = (
            "uncertain" if delivery.delivery_semantics == "safe_retry" else "failed"
        )
        return _SendOutcome(outcome, reason)

    async def _send(
        self, delivery: ClaimedDelivery, sources: list[SourceRecord] | None, token: str
    ) -> _SendOutcome:
        if sources is None:
            return _SendOutcome("failed", "source_unavailable")
        source = next((item for item in sources if item.id == str(delivery.source_id)), None)
        if source is None:
            return _SendOutcome("failed", "source_missing")
        if source.kind != "notify.smtp":
            return _SendOutcome("failed", "source_kind")
        try:
            spec = find_action("notify.send_message")
        except LookupError:
            return _SendOutcome("failed", "plugin_missing")
        except Exception:  # Plugin lookup cannot have sent; do not expose its raw error.
            return _SendOutcome("failed", "plugin_failed")
        return await self._invoke(delivery, source, token, spec)

    @staticmethod
    def _validated_input(
        delivery: ClaimedDelivery, source: SourceRecord, spec: ActionSpec
    ) -> tuple[dict[str, Any], str] | None:
        config = dict(source.config)
        socket_timeout = config.get("timeout_seconds", SMTP_SOCKET_TIMEOUT_SECONDS)
        if type(socket_timeout) is not int or socket_timeout <= 0:
            return None
        config["timeout_seconds"] = min(socket_timeout, SMTP_SOCKET_TIMEOUT_SECONDS)
        payload = {
            "source": config,
            "to": delivery.mail_to,
            "subject": delivery.subject,
            "body": delivery.body,
        }
        try:
            # Validate the installed action contract before authorising invocation.
            parsed = spec.inputs.model_validate(payload)
            destination = parsed.model_dump(warnings="error").get("to")
            if not isinstance(destination, str):
                return None
            # Reuse EmailStr's mailbox owner: IDNA and domain-case forms can
            # differ without changing the destination; arbitrary redirection cannot.
            destination = validate_email(destination)[1]
            if destination != validate_email(delivery.mail_to)[1]:
                return None
        except Exception:  # A pre-invocation validation failure is definitely not sent.
            return None
        return payload, destination

    def _acceptance(
        self, delivery: ClaimedDelivery, destination: str, accepted: list[str]
    ) -> _SendOutcome:
        if not accepted:
            return _SendOutcome("failed", "not_accepted")
        if len(accepted) != 1:
            return self._unknown(delivery, "invalid_response")
        try:
            if validate_email(accepted[0])[1] != destination:
                return self._unknown(delivery, "invalid_response")
        except ValueError:  # Malformed plugin evidence must not expose an address in its error.
            return self._unknown(delivery, "invalid_response")
        # The plugin validates/normalizes its scalar destination. API fences the
        # exact claimed identity; acceptance evidence stays inside activity memory.
        return _SendOutcome("sent", None, (delivery.mail_to,))

    async def _invoke(
        self, delivery: ClaimedDelivery, source: SourceRecord, token: str, spec: ActionSpec
    ) -> _SendOutcome:
        prepared = self._validated_input(delivery, source, spec)
        if prepared is None:
            return _SendOutcome("failed", "invalid_config")
        payload, destination = prepared
        ctx = ActionContext(
            secret_resolver=secret_resolver(api_url=str(self.config.api_url), internal_token=token)
        )
        try:
            async with asyncio.timeout(DELIVERY_SEND_TIMEOUT_SECONDS):
                output = await spec.invoke(ctx, payload)
                # Invalid constructed models must fail, not emit payload-bearing warnings.
                wire = (
                    output.model_dump(warnings="error") if isinstance(output, BaseModel) else output
                )
                accepted = _AcceptedMessage.model_validate(wire).accepted
        except TimeoutError:
            return self._unknown(delivery, "send_timeout")
        except ValidationError:
            return self._unknown(delivery, "invalid_response")
        except Exception:  # After invocation starts, a raw error cannot prove non-delivery.
            return self._unknown(delivery, "plugin_failed")
        return self._acceptance(delivery, destination, accepted)

    async def _deliver(
        self, delivery: ClaimedDelivery, sources: list[SourceRecord] | None, token: str
    ) -> Literal["sent", "failed", "uncertain", "claim_lost", "ack_unavailable"]:
        sent = await self._send(delivery, sources, token)
        try:
            ack = await ack_notification_delivery(
                delivery,
                outcome=sent.outcome,
                reason=sent.reason,
                accepted_recipients=sent.accepted_recipients,
                api_url=str(self.config.api_url),
                internal_token=token,
            )
        except NotificationClaimLostError:
            return "claim_lost"
        except NotificationDeliveryError:
            return "ack_unavailable"
        return sent.outcome if ack.recorded else "claim_lost"

    @activity.defn(name=DELIVER_NOTIFICATIONS_ACTIVITY)
    async def deliver_notifications(self) -> DeliverySummary:
        """10 параллельных отправок: claim + sources + send + ack < 300s < lease600."""
        summary = DeliverySummary()
        token = self.config.internal_token
        if token is None:
            summary.claim_unavailable += 1
            return summary
        try:
            claim = await claim_notification_deliveries(
                api_url=str(self.config.api_url),
                internal_token=token,
            )
        except NotificationDeliveryError:
            summary.claim_unavailable += 1
            return summary
        if not claim.deliveries:
            return DeliverySummary()
        try:
            sources = await list_sources(api_url=str(self.config.api_url), internal_token=token)
        except Exception:  # некорректный/недоступный source snapshot потребляет попытку без утечки
            sources = None
        outcomes = await asyncio.gather(
            *(self._deliver(delivery, sources, token) for delivery in claim.deliveries)
        )
        summary.claimed = len(claim.deliveries)
        summary.sent += outcomes.count("sent")
        summary.failed += outcomes.count("failed")
        summary.uncertain += outcomes.count("uncertain")
        summary.claim_lost += outcomes.count("claim_lost")
        summary.ack_unavailable += outcomes.count("ack_unavailable")
        _LOGGER.info(
            "notification delivery batch completed",
            extra={
                "claimed": summary.claimed,
                "sent": summary.sent,
                "failed": summary.failed,
                "uncertain": summary.uncertain,
                "claim_lost": summary.claim_lost,
                "ack_unavailable": summary.ack_unavailable,
                "claim_unavailable": summary.claim_unavailable,
            },
        )
        return summary


async def reconcile_notification_delivery_schedule(client: Client, config: WorkerConfig) -> bool:
    """Curated schedule: повторный старт не меняет существующие/чужие расписания."""
    if config.internal_token is None:
        return False
    try:
        await client.create_schedule(
            RUN_NOTIFICATIONS_SCHEDULE_ID,
            Schedule(
                action=ScheduleActionStartWorkflow(
                    RUN_NOTIFICATIONS_WORKFLOW,
                    id=f"{RUN_NOTIFICATIONS_SCHEDULE_ID}-run",
                    task_queue=config.task_queue,
                ),
                spec=ScheduleSpec(intervals=[ScheduleIntervalSpec(every=NOTIFICATIONS_INTERVAL)]),
            ),
            trigger_immediately=True,
        )
    except ScheduleAlreadyRunningError:
        return False
    return True

"""SMTP-очередь: внутренний транспорт и count-only контракт Temporal."""

from datetime import timedelta
from typing import Literal
from uuid import UUID

from pydantic import BaseModel, ConfigDict, Field

RUN_NOTIFICATIONS_WORKFLOW = "urm.run-notifications"
DELIVER_NOTIFICATIONS_ACTIVITY = "urm.deliver-notifications"
RUN_NOTIFICATIONS_SCHEDULE_ID = "urm-run-notifications"
NOTIFICATIONS_INTERVAL = timedelta(seconds=60)
DELIVERY_ACTIVITY_TIMEOUT = timedelta(seconds=300)
DELIVERY_BATCH_SIZE = 10
DELIVERY_LEASE_SECONDS = 600
DELIVERY_SEND_TIMEOUT_SECONDS = 180
SMTP_SOCKET_TIMEOUT_SECONDS = 10

DeliveryReason = Literal[
    "source_unavailable",
    "source_missing",
    "source_kind",
    "plugin_missing",
    "invalid_config",
    "plugin_failed",
    "send_timeout",
    "not_accepted",
    "invalid_response",
]

DeliverySemantics = Literal["at_least_once", "safe_retry"]
DeliveryOutcome = Literal["sent", "failed", "uncertain"]


class ClaimedDelivery(BaseModel):
    """Только память activity; не аргумент или результат Temporal."""

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    id: UUID
    source_id: UUID
    mail_to: str = Field(min_length=1, repr=False)
    subject: str = Field(repr=False)
    body: str = Field(repr=False)
    claim_token: UUID = Field(repr=False)
    attempt: int = Field(ge=1, strict=True)
    delivery_semantics: DeliverySemantics


class DeliveryClaim(BaseModel):
    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    deliveries: list[ClaimedDelivery] = Field(max_length=DELIVERY_BATCH_SIZE, repr=False)


class DeliveryAck(BaseModel):
    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    recorded: bool = Field(strict=True)
    terminal: bool = Field(strict=True)


class DeliverySummary(BaseModel):
    """Единственный результат activity в истории: никаких адресов и токенов."""

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    claimed: int = 0
    sent: int = 0
    failed: int = 0
    uncertain: int = 0
    claim_lost: int = 0
    ack_unavailable: int = 0
    claim_unavailable: int = 0

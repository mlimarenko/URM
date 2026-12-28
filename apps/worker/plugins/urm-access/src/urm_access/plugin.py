"""Managed access actions; the activity owns provenance and all transport."""

from __future__ import annotations

import re
import unicodedata
from datetime import datetime
from typing import Annotated, Any, Literal, Self
from uuid import UUID

from pydantic import BaseModel, ConfigDict, Field, field_validator, model_validator
from temporalio.exceptions import ApplicationError

from urm_worker.access_contract import (
    AccessActionResult,
    ResolveAccountInputs,
    ResolvedAccount,
    SingleGrantActionResult,
)
from urm_worker.plugins import ActionContext, action

_PLACEHOLDERS = ("{person_display_name}", "{group_external_id}", "{expiry}", "{days}")
_MAX_MAILBOX_CHARS = 254
_MAX_LOCAL_CHARS = 64


class _StrictModel(BaseModel):
    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)


class BeforeExpiry(_StrictModel):
    kind: Literal["before_expiry"]
    offset_seconds: int = Field(strict=True, ge=0, le=315_360_000)


class Expired(_StrictModel):
    kind: Literal["expired"]


class Holder(_StrictModel):
    kind: Literal["holder"]


class Manager(_StrictModel):
    kind: Literal["manager"]


class Addresses(_StrictModel):
    kind: Literal["addresses"]
    addresses: list[Annotated[str, Field(strict=True)]] = Field(min_length=1, max_length=100)

    @field_validator("addresses")
    @classmethod
    def plain_unique_mailboxes(cls, values: list[str]) -> list[str]:
        # Same plain-mailbox grammar as the graph contract; no display names or whitespace.
        if any(not _plain_mailbox(value) for value in values):
            raise ValueError("notice addresses must be valid plain mailboxes")
        if len({value.lower() for value in values}) != len(values):
            raise ValueError("notice addresses must be unique")
        return values


def _plain_mailbox(value: str) -> bool:
    if not value.isascii() or len(value) > _MAX_MAILBOX_CHARS or value.count("@") != 1:
        return False
    local, domain = value.split("@")
    if (
        not 1 <= len(local) <= _MAX_LOCAL_CHARS
        or local.startswith(".")
        or local.endswith(".")
        or ".." in local
    ):
        return False
    if re.fullmatch(r"[A-Za-z0-9!#$%&'*+/=?^_`{|}~.\-]+", local) is None or "." not in domain:
        return False
    return all(
        re.fullmatch(r"[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?", label) is not None
        for label in domain.split(".")
    )


class GrantNoticeStage(_StrictModel):
    id: str = Field(strict=True, pattern=r"^[A-Za-z0-9_-]{1,64}$")
    timing: Annotated[BeforeExpiry | Expired, Field(discriminator="kind")]
    source_id: UUID
    recipients: Annotated[Holder | Manager | Addresses, Field(discriminator="kind")]
    subject: str = Field(strict=True, min_length=1, max_length=160)
    body: str = Field(strict=True, max_length=4000)

    @field_validator("subject", "body")
    @classmethod
    def safe_text(cls, value: str, info: object) -> str:
        subject = getattr(info, "field_name", None) == "subject"
        if any(
            unicodedata.category(char) == "Cc" and (subject or char not in "\n\t") for char in value
        ):
            raise ValueError("notice text contains unsafe control characters")
        literal = value
        for placeholder in _PLACEHOLDERS:
            literal = literal.replace(placeholder, "")
        if "{" in literal or "}" in literal:
            raise ValueError("notice text contains an unsupported placeholder")
        return value


class GrantNoticePolicy(_StrictModel):
    stages: list[GrantNoticeStage] = Field(max_length=20)

    @field_validator("stages")
    @classmethod
    def unique_ids(cls, stages: list[GrantNoticeStage]) -> list[GrantNoticeStage]:
        if len({stage.id for stage in stages}) != len(stages):
            raise ValueError("notice stage ids must be unique")
        return stages


def _rfc3339(value: str) -> str:
    if (
        re.fullmatch(
            r"\d{4}-\d{2}-\d{2}[Tt]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:[Zz]|[+-]\d{2}:\d{2})", value
        )
        is None
    ):
        raise ValueError("expires_at must be RFC3339")
    datetime.fromisoformat(value.upper())
    return value


class GrantInputs(_StrictModel):
    person_id: UUID
    account_id: UUID
    group_id: UUID
    expires_at: Annotated[str, Field(strict=True)] | None
    notice_policy: GrantNoticePolicy

    @field_validator("expires_at")
    @classmethod
    def expiry(cls, value: str | None) -> str | None:
        return None if value is None else _rfc3339(value)


class AdoptInputs(GrantInputs):
    accept_management: Literal[True]

    @field_validator("accept_management", mode="before")
    @classmethod
    def explicit_consent(cls, value: object) -> object:
        if value is not True:
            raise ValueError("accept_management must be true")
        return value


class RenewInputs(_StrictModel):
    person_id: UUID
    grant_id: UUID
    expires_at: str = Field(strict=True)
    notice_policy: GrantNoticePolicy | Literal["retain"]

    @field_validator("expires_at")
    @classmethod
    def expiry(cls, value: str) -> str:
        return _rfc3339(value)


class RevokeInputs(_StrictModel):
    person_id: UUID
    scope: Literal["grant", "person"]
    grant_id: UUID | None = None

    @model_validator(mode="after")
    def scoped_target(self) -> Self:
        if self.scope == "grant" and self.grant_id is None:
            raise ValueError("grant scope requires grant_id")
        if self.scope == "person" and "grant_id" in self.model_fields_set:
            raise ValueError("person scope forbids grant_id")
        return self


async def _execute(ctx: ActionContext, inputs: BaseModel) -> AccessActionResult:
    if ctx.access_action is None:
        raise ApplicationError(
            "Access actions require an opened activity step.",
            type="AccessActivityRequired",
            non_retryable=True,
        )
    return await ctx.access_action(inputs.model_dump(mode="json", exclude_unset=True))


def _example(name: str) -> dict[str, Any]:
    # Dry-run never claims a real command or grant; empty inventory is illustrative only.
    return {
        "command_id": "00000000-0000-0000-0000-000000000000",
        "action": name,
        "grant_ids": [],
        "command_state": "complete",
        "grants": [],
    }


def _single_example(name: str) -> dict[str, Any]:
    return {
        "command_id": "00000000-0000-4000-8000-000000000001",
        "action": name,
        "command_state": "complete",
        "grant": {
            "id": "00000000-0000-4000-8000-000000000002",
            "state": "active",
            "apply_state": "applied",
            "ownership": "adopted" if name == "access.adopt" else "urm",
            "expires_at": None,
            "applied_at": None,
            "revoked_at": None,
            "membership_removed_at": None,
            "write_in_flight": False,
            "required_write": None,
            "effect_state": "complete",
            "reason_code": None,
        },
    }


async def _execute_single(
    ctx: ActionContext,
    inputs: BaseModel,
    action: Literal["access.grant", "access.adopt", "access.renew"],
) -> SingleGrantActionResult:
    receipt = await _execute(ctx, inputs)
    if (
        receipt.action != action
        or receipt.command_state != "complete"
        or len(receipt.grant_ids) != 1
        or len(receipt.grants) != 1
        or receipt.grant_ids[0] != receipt.grants[0].id
        or receipt.grants[0].effect_state != "complete"
    ):
        raise ApplicationError(
            "Access command effect is unproved; reconciliation is required.",
            type="AccessEffectUncertain",
            non_retryable=True,
        )
    try:
        return SingleGrantActionResult(
            command_id=receipt.command_id,
            action=action,
            command_state="complete",
            grant=receipt.grants[0],
        )
    except ValueError:
        raise ApplicationError(
            "Access command effect is unproved; reconciliation is required.",
            type="AccessEffectUncertain",
            non_retryable=True,
        ) from None


@action(
    "access.grant",
    inputs=GrantInputs,
    outputs=SingleGrantActionResult,
    example_output=_single_example("access.grant"),
)
async def grant(ctx: ActionContext, inputs: GrantInputs) -> SingleGrantActionResult:
    """Grant managed membership through the current process authority."""
    return await _execute_single(ctx, inputs, "access.grant")


@action(
    "access.adopt",
    inputs=AdoptInputs,
    outputs=SingleGrantActionResult,
    example_output=_single_example("access.adopt"),
)
async def adopt(ctx: ActionContext, inputs: AdoptInputs) -> SingleGrantActionResult:
    """Explicitly accept management of an existing membership."""
    return await _execute_single(ctx, inputs, "access.adopt")


@action(
    "access.renew",
    inputs=RenewInputs,
    outputs=SingleGrantActionResult,
    example_output=_single_example("access.renew"),
)
async def renew(ctx: ActionContext, inputs: RenewInputs) -> SingleGrantActionResult:
    """Renew a managed grant with a complete notice policy."""
    return await _execute_single(ctx, inputs, "access.renew")


@action(
    "access.revoke",
    inputs=RevokeInputs,
    outputs=AccessActionResult,
    example_output=_example("access.revoke"),
)
async def revoke(ctx: ActionContext, inputs: RevokeInputs) -> AccessActionResult:
    """Revoke a grant or all managed grants of a person."""
    return await _execute(ctx, inputs)


@action(
    "access.resolve_account",
    inputs=ResolveAccountInputs,
    outputs=ResolvedAccount,
    example_output={
        "person_id": "00000000-0000-0000-0000-000000000001",
        "account_id": "00000000-0000-0000-0000-000000000002",
        "source_id": "00000000-0000-0000-0000-000000000003",
        "external_id": "00000000-0000-0000-0000-000000000004",
    },
)
async def resolve_account(ctx: ActionContext, inputs: ResolveAccountInputs) -> ResolvedAccount:
    """Resolve authoritative inventory IDs for the pinned selector."""
    if ctx.account_resolution is None:
        raise ApplicationError(
            "Account resolution requires an opened activity step.",
            type="AccessActivityRequired",
            non_retryable=True,
        )
    return await ctx.account_resolution(inputs.model_dump(mode="json"))

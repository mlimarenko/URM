"""Internal receipts for process-bound managed-access commands."""

from __future__ import annotations

from typing import Annotated, Literal, Self
from uuid import UUID

from pydantic import BaseModel, ConfigDict, Field, field_validator, model_validator

AccessActionName = Literal["access.grant", "access.adopt", "access.renew", "access.revoke"]
EffectState = Literal["pending", "complete", "failed", "uncertain"]


class AccessAdmissionRefusal(BaseModel):
    """Proof that this particular fresh command was rolled back before acceptance."""

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)
    code: Literal["access_admission_rejected"]
    temporal_run_id: str = Field(strict=True, min_length=1)
    step_id: UUID
    attempt: int = Field(strict=True, ge=1)
    action: AccessActionName


def _canonical_uuid(value: str) -> str:
    try:
        parsed = UUID(value)
    except ValueError as exc:
        raise ValueError("external_id must be a canonical UUID") from exc
    # The directory identity is a real immutable object ID; the API rejects nil
    # directly, so the worker must reject it too.
    if parsed.int == 0 or str(parsed) != value:
        raise ValueError("external_id must be a canonical UUID")
    return value


class ExternalSelector(BaseModel):
    """Directory identity: the pinned source and the canonical directory UUID."""

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    kind: Literal["external"]
    source_id: UUID
    external_id: str = Field(strict=True)

    @field_validator("external_id")
    @classmethod
    def canonical_identity(cls, value: str) -> str:
        return _canonical_uuid(value)


class RegistrySelector(BaseModel):
    """Already-known inventory account, selected by its authoritative IDs."""

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    kind: Literal["registry"]
    account_id: UUID
    person_id: UUID
    source_id: UUID


AccountSelector = Annotated[ExternalSelector | RegistrySelector, Field(discriminator="kind")]


class ResolveAccountInputs(BaseModel):
    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    selector: AccountSelector


class ResolvedAccount(BaseModel):
    """Authoritative inventory IDs; the worker never infers account identity."""

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)
    person_id: UUID
    account_id: UUID
    source_id: UUID
    external_id: str = Field(strict=True)

    @field_validator("external_id")
    @classmethod
    def canonical_identity(cls, value: str) -> str:
        return _canonical_uuid(value)


class AccountResolutionResult(BaseModel):
    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)
    source_id: UUID
    account: ResolvedAccount | None

    @model_validator(mode="after")
    def consistent_source(self) -> Self:
        if self.account is not None and self.account.source_id != self.source_id:
            raise ValueError("resolved account belongs to a different source")
        return self


def selector_matches(selector: AccountSelector, result: AccountResolutionResult) -> bool:
    """The selector is the only accepted identity; a usable receipt agrees with it in full."""
    account = result.account
    if account is None or result.source_id != selector.source_id:
        return False
    if isinstance(selector, RegistrySelector):
        return account.account_id == selector.account_id and account.person_id == selector.person_id
    return account.external_id == selector.external_id


class AccessGrantReceipt(BaseModel):
    """API-owned effect evidence, not permission to invoke a directory provider."""

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)
    id: UUID
    state: Literal["active", "expired", "revoked"]
    apply_state: Literal["pending", "applied", "recorded", "failed"]
    ownership: Literal["unknown", "urm", "adopted"]
    expires_at: Annotated[str, Field(strict=True)] | None
    applied_at: Annotated[str, Field(strict=True)] | None
    revoked_at: Annotated[str, Field(strict=True)] | None
    membership_removed_at: Annotated[str, Field(strict=True)] | None
    write_in_flight: bool = Field(strict=True)
    required_write: Literal["apply", "remove"] | None
    effect_state: EffectState
    reason_code: Annotated[str, Field(strict=True)] | None


class SingleGrantActionResult(BaseModel):
    """Public result for a proved single-grant command."""

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)
    command_id: UUID
    action: Literal["access.grant", "access.adopt", "access.renew"]
    command_state: Literal["complete"]
    grant: AccessGrantReceipt

    @model_validator(mode="after")
    def complete_effect(self) -> Self:
        if (
            self.grant.effect_state != "complete"
            or self.grant.write_in_flight
            or self.grant.required_write is not None
        ):
            raise ValueError("grant effect is not complete")
        return self


class AccessActionResult(BaseModel):
    """Immutable command identity plus current, bounded effect status."""

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)
    command_id: UUID
    action: AccessActionName
    grant_ids: list[UUID]
    command_state: EffectState
    grants: list[AccessGrantReceipt]

    @model_validator(mode="after")
    def consistent_receipt(self) -> Self:
        if self.grant_ids != sorted(set(self.grant_ids)):
            raise ValueError("grant_ids must be sorted and unique")
        if sorted(grant.id for grant in self.grants) != self.grant_ids:
            raise ValueError("grant receipt identities do not match the command")
        states = {grant.effect_state for grant in self.grants}
        aggregate = next(
            (state for state in ("uncertain", "failed", "pending") if state in states), "complete"
        )
        if aggregate != self.command_state:
            raise ValueError("command state does not match grant effect evidence")
        return self

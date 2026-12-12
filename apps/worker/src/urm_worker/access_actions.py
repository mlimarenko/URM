"""Activity-bound commands drive the same writer as the independent expiry sweep."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any, Literal

from temporalio.exceptions import ApplicationError

from urm_worker.access_contract import AccessActionResult, AccessGrantReceipt
from urm_worker.grant_lifecycle import apply_grant_membership, remove_grant_membership
from urm_worker.internal_api import (
    AccessActionEndpoint,
    AccessAdmissionRejectedError,
    InternalApiError,
)


def _required_membership_write(grant: AccessGrantReceipt) -> Literal["apply", "remove"] | None:
    """Only pending, unclaimed effects may enter the claim-guarded writer."""
    if grant.effect_state != "pending" or grant.write_in_flight:
        return None
    return grant.required_write


@dataclass(frozen=True)
class ProcessAccessAction:
    endpoint: AccessActionEndpoint

    async def __call__(self, inputs: Mapping[str, Any]) -> AccessActionResult:
        try:
            return await self._execute(inputs)
        except (InternalApiError, ValueError):
            # A lost claim/result acknowledgement is never permission to repeat LDAP.
            raise ApplicationError(
                "Access command effect is unproved; reconciliation is required.",
                type="AccessEffectUncertain",
                non_retryable=True,
            ) from None

    async def _execute(self, inputs: Mapping[str, Any]) -> AccessActionResult:
        try:
            result = await self.endpoint.submit(inputs)
        except AccessAdmissionRejectedError:
            raise ApplicationError(
                "Access command admission was rejected before acceptance.",
                type="AccessAdmissionRejected",
                non_retryable=True,
            ) from None
        if result.command_state == "pending":
            for grant in result.grants:
                write = _required_membership_write(grant)
                if write is None:
                    continue
                writer = {"apply": apply_grant_membership, "remove": remove_grant_membership}[write]
                await writer(
                    str(grant.id),
                    api_url=self.endpoint.api_url,
                    internal_token=self.endpoint.internal_token,
                )
        result = await self.endpoint.read(str(result.command_id))
        if result.command_state != "complete":
            raise ApplicationError(
                f"Access command is {result.command_state}; no successful effect is proved.",
                type="AccessEffectIncomplete",
                non_retryable=True,
            )
        return result

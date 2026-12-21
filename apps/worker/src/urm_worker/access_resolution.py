"""In-process account resolution through the existing sole directory ingest."""

from __future__ import annotations

import asyncio
from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any

from temporalio import activity
from temporalio.exceptions import ApplicationError

from urm_worker.access_contract import (
    AccountResolutionResult,
    AccountSelector,
    RegistrySelector,
    ResolveAccountInputs,
    ResolvedAccount,
    selector_matches,
)
from urm_worker.internal_api import AccessAccountResolutionEndpoint, list_sources, sync_people
from urm_worker.plugins import ActionContext
from urm_worker.sync import read_directory_snapshot
from urm_worker.sync_contract import DIRECTORY_LDAP, IDP_KEYCLOAK


def _check_cancellation() -> None:
    task = asyncio.current_task()
    if (task is not None and task.cancelling()) or (
        activity.in_activity() and activity.is_cancelled()
    ):
        raise asyncio.CancelledError


@dataclass(frozen=True)
class ProcessAccountResolution:
    endpoint: AccessAccountResolutionEndpoint
    ctx: ActionContext

    async def __call__(self, inputs: Mapping[str, Any]) -> ResolvedAccount:
        _check_cancellation()
        selector = ResolveAccountInputs.model_validate(inputs).selector
        initial = await self.endpoint.resolve(inputs)
        _check_cancellation()
        if isinstance(selector, RegistrySelector):
            # A known inventory account is read as-is: no source listing, directory
            # read or ingest can widen or repair it.
            if initial.account is None:
                raise ApplicationError(
                    "Registry selector resolved no usable account.",
                    type="UnresolvedAccount",
                    non_retryable=True,
                )
            return self._matched(selector, initial)
        if initial.account is not None:
            return self._matched(selector, initial)
        sources = await list_sources(
            api_url=self.endpoint.api_url,
            internal_token=self.endpoint.internal_token,
        )
        _check_cancellation()
        source = next((source for source in sources if source.id == str(initial.source_id)), None)
        if (
            source is None
            or source.kind not in {DIRECTORY_LDAP, IDP_KEYCLOAK}
            or not source.sync_enabled
        ):
            raise ApplicationError(
                "Pinned directory source is unavailable.",
                type="ResolutionSourceUnavailable",
                non_retryable=True,
            )
        batch = await read_directory_snapshot(self.ctx, source)
        _check_cancellation()
        # A long directory read cannot carry stale rights into the sole ingest writer.
        fresh = await self.endpoint.resolve(inputs)
        self._same_source(initial, fresh)
        _check_cancellation()
        if fresh.account is not None:
            return self._matched(selector, fresh)
        await sync_people(
            batch.model_dump(),
            api_url=self.endpoint.api_url,
            internal_token=self.endpoint.internal_token,
        )
        _check_cancellation()
        resolved = await self.endpoint.resolve(inputs)
        self._same_source(initial, resolved)
        _check_cancellation()
        if resolved.account is None:
            raise ApplicationError(
                "Account remains unresolved after directory synchronisation.",
                type="UnresolvedAccount",
                non_retryable=True,
            )
        return self._matched(selector, resolved)

    @staticmethod
    def _matched(selector: AccountSelector, result: AccountResolutionResult) -> ResolvedAccount:
        if not selector_matches(selector, result):
            raise ApplicationError(
                "Resolved account does not match the pinned selector.",
                type="ResolutionIdentityMismatch",
                non_retryable=True,
            )
        account = result.account
        assert account is not None
        return account

    @staticmethod
    def _same_source(initial: AccountResolutionResult, current: AccountResolutionResult) -> None:
        if current.source_id != initial.source_id:
            raise ApplicationError(
                "Pinned resolution source changed.",
                type="ResolutionSourceChanged",
                non_retryable=True,
            )

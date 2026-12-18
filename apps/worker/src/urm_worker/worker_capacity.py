"""Taskonaut-style multi-queue Temporal capacity isolation and shared worker pool shutdown."""

from __future__ import annotations

import asyncio
from collections.abc import Sequence
from contextlib import suppress
from types import TracebackType
from typing import Any, Self

from temporalio.worker import (
    Interceptor,
    StartActivityInput,
    StartLocalActivityInput,
    Worker,
    WorkflowInboundInterceptor,
    WorkflowInterceptorClassInput,
    WorkflowOutboundInterceptor,
)

from urm_worker.grant_contract import (
    APPLY_PENDING_GRANTS_ACTIVITY,
    REMOVE_REVOKED_MEMBERSHIPS_ACTIVITY,
)
from urm_worker.person_offboarding_contract import (
    CHECK_OFFBOARDING_ACCESS_ACTIVITY,
    DISABLE_OFFBOARDING_MAILBOXES_ACTIVITY,
)
from urm_worker.resource_read_contract import APPLY_RESOURCE_READS_ACTIVITY
from urm_worker.sync_contract import (
    READ_DIRECTORY_ACTIVITY,
    READ_MAILBOXES_ACTIVITY,
    SYNC_SOURCE_DIRECT_ACTIVITY,
)
from urm_worker.template_contract import (
    COMPENSATE_ACTION_ACTIVITY,
    EXECUTE_ACTION_ACTIVITY,
)

ACTION_POOL_ACTIVITIES: frozenset[str] = frozenset(
    {
        EXECUTE_ACTION_ACTIVITY,
        COMPENSATE_ACTION_ACTIVITY,
        SYNC_SOURCE_DIRECT_ACTIVITY,
        READ_DIRECTORY_ACTIVITY,
        READ_MAILBOXES_ACTIVITY,
        APPLY_RESOURCE_READS_ACTIVITY,
        APPLY_PENDING_GRANTS_ACTIVITY,
        REMOVE_REVOKED_MEMBERSHIPS_ACTIVITY,
        CHECK_OFFBOARDING_ACCESS_ACTIVITY,
        DISABLE_OFFBOARDING_MAILBOXES_ACTIVITY,
    }
)


def action_task_queue(base_queue: str) -> str:
    """Dedicated Temporal task queue for external provider/connector activities."""
    return f"{base_queue}-actions"


class _CapacityOutbound(WorkflowOutboundInterceptor):
    def __init__(self, next_interceptor: WorkflowOutboundInterceptor, base_queue: str) -> None:
        super().__init__(next_interceptor)
        self._actions_queue = action_task_queue(base_queue)

    def start_activity(self, input: StartActivityInput) -> Any:  # noqa: ANN401 — SDK interceptor signature
        if input.activity in ACTION_POOL_ACTIVITIES:
            input.task_queue = self._actions_queue
        return super().start_activity(input)

    def start_local_activity(self, input: StartLocalActivityInput) -> Any:  # noqa: ANN401 — SDK interceptor signature
        return super().start_local_activity(input)


class _CapacityInbound(WorkflowInboundInterceptor):
    def __init__(self, next_interceptor: WorkflowInboundInterceptor, base_queue: str) -> None:
        super().__init__(next_interceptor)
        self._base_queue = base_queue

    def init(self, outbound: WorkflowOutboundInterceptor) -> None:
        super().init(_CapacityOutbound(outbound, self._base_queue))


class ActivityCapacity(Interceptor):
    """Routes external provider/sync activities to ``{queue}-actions``."""

    def __init__(self, base_queue: str) -> None:
        self._base_queue = base_queue

    def intercept_workflow(
        self, input: WorkflowInterceptorClassInput
    ) -> WorkflowInboundInterceptor | None:
        del input
        return None

    def workflow_interceptor_class(
        self, input: WorkflowInterceptorClassInput
    ) -> type[WorkflowInboundInterceptor] | None:
        del input
        base_queue = self._base_queue

        class BoundInbound(_CapacityInbound):
            def __init__(self, next_interceptor: WorkflowInboundInterceptor) -> None:
                super().__init__(next_interceptor, base_queue)

        return BoundInbound


class WorkerPools:
    """Runs multiple Temporal pollers concurrently with a shared graceful shutdown budget."""

    def __init__(self, workers: Sequence[Worker]) -> None:
        self._workers = list(workers)
        self._tasks: list[asyncio.Task[None]] = []

    @property
    def workers(self) -> tuple[Worker, ...]:
        """Configured Temporal worker instances belonging to this pool."""
        return tuple(self._workers)

    async def __aenter__(self) -> Self:
        self._tasks = [asyncio.create_task(worker.run()) for worker in self._workers]
        return self

    async def __aexit__(
        self,
        exc_type: type[BaseException] | None,
        exc_val: BaseException | None,
        exc_tb: TracebackType | None,
    ) -> None:
        del exc_type, exc_val, exc_tb
        try:
            await asyncio.shield(
                asyncio.gather(
                    *(worker.shutdown() for worker in self._workers), return_exceptions=True
                )
            )
        finally:
            if self._tasks:
                await asyncio.gather(*self._tasks, return_exceptions=True)
                for task in self._tasks:
                    if not task.done():
                        task.cancel()
                        with suppress(asyncio.CancelledError):
                            await task
                self._tasks.clear()

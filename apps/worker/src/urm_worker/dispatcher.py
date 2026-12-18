"""Event-driven background dispatch loop replacing 1s/30s polling schedules.

Subscribes to ``GET /internal/events/wakeups`` (backed by PostgreSQL
``LISTEN/NOTIFY`` on the API side), wakes immediately on dirty topics with
bounded concurrency, falls back to short polling while disconnected, and runs a
30-second safety sweep so missed wakeup edges always heal cleanly.
"""

from __future__ import annotations

import asyncio
import logging
from contextlib import suppress

from temporalio.client import Client
from temporalio.service import RPCError, RPCStatusCode

from urm_worker.config import WorkerConfig
from urm_worker.internal_api import (
    iter_wakeup_events,
    list_due_decisions,
)
from urm_worker.people_lifecycle import PeopleCreateActivities
from urm_worker.person_offboarding import start_pending_offboardings
from urm_worker.resource_operation_runs import start_pending_resource_operations
from urm_worker.resource_reads import ResourceReadActivities
from urm_worker.run_cancel import drain_cancel_requests
from urm_worker.sync import trigger_pending_syncs
from urm_worker.template_activities import (
    deliver_run_form_hints,
    start_pending_template_runs,
)
from urm_worker.template_schedules import reconcile_template_schedules

_LOGGER = logging.getLogger(__name__)

_DEFAULT_CONCURRENCY = 10
_SSE_RECONNECT_SECONDS = 2.0

_ALL_TOPICS = (
    "template_runs",
    "forms",
    "decisions",
    "cancels",
    "sync_requests",
    "people_create",
    "offboarding",
    "resource_reads",
    "resource_operations",
)


async def dispatch_due_decisions(client: Client, config: WorkerConfig) -> int:
    """Wake workflows with waiting/decided/expired decision waits via signal."""
    if config.internal_token is None:
        return 0
    due = await list_due_decisions(
        api_url=str(config.api_url),
        internal_token=config.internal_token,
    )
    signaled = 0
    for item in due:
        handle = client.get_workflow_handle(
            item.temporal_workflow_id,
            run_id=item.temporal_run_id,
        )
        try:
            await handle.signal(
                "decision_changed",
                {"wait_id": item.wait_id, "revision": item.revision},
            )
            signaled += 1
        except RPCError as error:
            if error.status == RPCStatusCode.NOT_FOUND:
                continue
            _LOGGER.warning("decision wakeup signal failed", extra={"wait_id": item.wait_id})
    return signaled


class DispatchLoop:
    """Coordinates event-driven dispatchers from wakeups and fallback sweeps."""

    def __init__(
        self,
        client: Client,
        config: WorkerConfig,
        *,
        fallback_poll_seconds: float = 5.0,
        sweep_seconds: float = 30.0,
        concurrency: int = _DEFAULT_CONCURRENCY,
    ) -> None:
        self._client = client
        self._config = config
        self._fallback_poll_seconds = fallback_poll_seconds
        self._sweep_seconds = sweep_seconds
        self._semaphore = asyncio.Semaphore(concurrency)
        self._dirty: set[str] = set(_ALL_TOPICS)
        self._wake = asyncio.Event()
        self._wake.set()
        self._stream_connected = False

    def mark_dirty(self, topic: str) -> None:
        """Mark one topic or ``all`` dirty and wake the loop."""
        if topic == "all":
            self._dirty.update(_ALL_TOPICS)
        else:
            self._dirty.add(topic)
        self._wake.set()

    async def dispatch_topic(self, topic: str) -> None:
        """Run one topic handler bounded by semaphore with full error isolation."""
        async with self._semaphore:
            try:
                if topic == "template_runs":
                    await start_pending_template_runs(self._client, self._config)
                    await deliver_run_form_hints(self._client, self._config)
                elif topic == "forms":
                    await deliver_run_form_hints(self._client, self._config)
                elif topic == "decisions":
                    await dispatch_due_decisions(self._client, self._config)
                elif topic == "cancels":
                    await drain_cancel_requests(self._client, self._config)
                elif topic == "sync_requests":
                    await trigger_pending_syncs(self._client, self._config)
                elif topic == "people_create":
                    await PeopleCreateActivities(self._config).apply_pending_people_creates()
                elif topic == "offboarding":
                    await start_pending_offboardings(self._client, self._config)
                elif topic == "resource_reads":
                    await ResourceReadActivities(self._config).apply_resource_reads()
                elif topic == "resource_operations":
                    await start_pending_resource_operations(self._client, self._config)
                elif topic == "template_schedules":
                    await reconcile_template_schedules(self._client, self._config)
            except asyncio.CancelledError:
                raise
            except Exception:
                _LOGGER.warning("dispatch handler failed", extra={"topic": topic}, exc_info=True)

    async def drain_once(self, *, sweep: bool = False) -> None:
        """Drain dirty topics (or every standard topic on a safety sweep)."""
        topics = set(_ALL_TOPICS) if sweep else set(self._dirty)
        self._dirty.clear()
        if not topics:
            return
        await asyncio.gather(*(self.dispatch_topic(topic) for topic in sorted(topics)))

    async def _listen(self, stop: asyncio.Event) -> None:
        if self._config.internal_token is None:
            return
        while not stop.is_set():
            try:
                async for topic in iter_wakeup_events(
                    api_url=str(self._config.api_url),
                    internal_token=self._config.internal_token,
                ):
                    if stop.is_set():
                        return
                    self._stream_connected = True
                    self.mark_dirty(topic)
            except asyncio.CancelledError:
                raise
            except Exception:
                _LOGGER.debug("wakeup stream disconnected; falling back to timer", exc_info=True)
            finally:
                self._stream_connected = False
            if stop.is_set():
                return
            with suppress(TimeoutError):
                await asyncio.wait_for(stop.wait(), timeout=_SSE_RECONNECT_SECONDS)

    async def run(self, stop: asyncio.Event) -> None:
        """Run wakeup listener and dispatch sweep until ``stop`` is set."""
        if self._config.internal_token is None:
            await stop.wait()
            return
        listener = asyncio.create_task(self._listen(stop), name="urm-wakeup-listener")
        try:
            while not stop.is_set():
                await self.drain_once(sweep=False)
                if stop.is_set():
                    break
                timeout = (
                    self._sweep_seconds if self._stream_connected else self._fallback_poll_seconds
                )
                stop_waiter = asyncio.create_task(stop.wait(), name="urm-dispatch-stop-wait")
                wake_waiter = asyncio.create_task(self._wake.wait(), name="urm-dispatch-wake-wait")
                try:
                    done, pending = await asyncio.wait(
                        {stop_waiter, wake_waiter},
                        timeout=timeout,
                        return_when=asyncio.FIRST_COMPLETED,
                    )
                    for task in pending:
                        task.cancel()
                    with suppress(asyncio.CancelledError):
                        await asyncio.gather(*pending, return_exceptions=True)
                    if stop.is_set():
                        break
                    self._wake.clear()
                    if not done:
                        # Periodic fallback / safety sweep when no wakeup edge fired.
                        self._dirty.update(_ALL_TOPICS)
                except Exception:
                    stop_waiter.cancel()
                    wake_waiter.cancel()
                    raise
        finally:
            listener.cancel()
            with suppress(asyncio.CancelledError):
                await listener

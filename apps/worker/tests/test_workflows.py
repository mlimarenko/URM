from __future__ import annotations

import asyncio
import uuid
from datetime import timedelta

import pytest
from temporalio.testing import WorkflowEnvironment
from temporalio.worker import Worker

from urm_worker.workflows import AccessExpiryTimer

EXPIRES_IN = timedelta(days=7)
WALL_CLOCK_BUDGET_SECONDS = 10
TASK_QUEUE = "urm-test"


@pytest.mark.asyncio(loop_scope="session")
async def test_seven_day_timer_completes_in_seconds(
    temporal_timer_env: WorkflowEnvironment,
) -> None:
    async with Worker(
        temporal_timer_env.client, task_queue=TASK_QUEUE, workflows=[AccessExpiryTimer]
    ):
        async with asyncio.timeout(WALL_CLOCK_BUDGET_SECONDS):
            handle = await temporal_timer_env.client.start_workflow(
                AccessExpiryTimer.run,
                EXPIRES_IN,
                id=f"access-expiry-{uuid.uuid4()}",
                task_queue=TASK_QUEUE,
            )
            elapsed = await handle.result()
            history = await handle.fetch_history()

    assert elapsed >= EXPIRES_IN
    # История проверяет длительность таймера независимо от задержки доставки.
    started_timers = [
        event.timer_started_event_attributes.start_to_fire_timeout.ToTimedelta()
        for event in history.events
        if event.HasField("timer_started_event_attributes")
    ]
    assert started_timers == [EXPIRES_IN]

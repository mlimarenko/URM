"""Queue drain and binding for the single-action managed operation workflow."""

from datetime import timedelta
from uuid import UUID

import httpx
from pydantic import BaseModel, ConfigDict, Field
from temporalio import activity
from temporalio.client import (
    Client,
    Schedule,
    ScheduleActionStartWorkflow,
    ScheduleAlreadyRunningError,
    ScheduleIntervalSpec,
    ScheduleSpec,
)
from temporalio.common import WorkflowIDReusePolicy
from temporalio.exceptions import WorkflowAlreadyStartedError

from urm_worker.config import WorkerConfig
from urm_worker.internal_api import InternalApiError, _Endpoint
from urm_worker.resource_operation_contract import (
    APPLY_RESOURCE_OPERATIONS_ACTIVITY,
    BIND_RESOURCE_OPERATION_ACTIVITY,
    RESOURCE_OPERATION_DRAIN_WORKFLOW,
    RESOURCE_OPERATION_SCHEDULE_ID,
    RESOURCE_OPERATION_WORKFLOW,
    ResourceOperationBind,
    ResourceOperationStart,
)


class PendingOperation(BaseModel):
    model_config = ConfigDict(extra="forbid")
    id: UUID


class PendingOperations(BaseModel):
    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)
    items: list[PendingOperation] = Field(max_length=10)


class ResourceOperationRunActivities:
    def __init__(self, config: WorkerConfig) -> None:
        self.config = config

    def endpoint(self) -> _Endpoint:
        if self.config.internal_token is None:
            raise InternalApiError("operation transport is unavailable")
        return _Endpoint(str(self.config.api_url), self.config.internal_token)

    @activity.defn(name=BIND_RESOURCE_OPERATION_ACTIVITY)
    async def bind_operation(self, request: ResourceOperationBind) -> ResourceOperationStart:
        try:
            response = await self.endpoint().request(
                "POST",
                f"/internal/resource-operations/{request.operation_id}/bind",
                json=request.model_dump(mode="json", exclude={"operation_id"}),
            )
            result = ResourceOperationStart.model_validate(response.json())
            if result.id != request.operation_id:
                raise ValueError("operation identity mismatch")
            return result
        except (httpx.HTTPError, ValueError):
            raise InternalApiError("operation binding failed") from None

    @activity.defn(name=APPLY_RESOURCE_OPERATIONS_ACTIVITY)
    async def apply_operations(self) -> int:
        try:
            endpoint = self.endpoint()
        except InternalApiError:
            return 0
        return await start_pending_resource_operations(
            activity.client(), self.config, endpoint=endpoint
        )


async def start_pending_resource_operations(
    client: Client,
    config: WorkerConfig,
    *,
    endpoint: _Endpoint | None = None,
) -> int:
    if endpoint is None:
        if config.internal_token is None:
            return 0
        endpoint = _Endpoint(str(config.api_url), config.internal_token)
    try:
        response = await endpoint.request("GET", "/internal/resource-operations/pending")
        pending = PendingOperations.model_validate(response.json())
    except (httpx.HTTPError, ValueError):
        raise InternalApiError("operation queue read failed") from None
    started = 0
    for item in pending.items:
        try:
            await client.start_workflow(
                RESOURCE_OPERATION_WORKFLOW,
                str(item.id),
                id=f"resource-operation/{item.id}",
                task_queue=config.task_queue,
                id_reuse_policy=WorkflowIDReusePolicy.REJECT_DUPLICATE,
            )
            started += 1
        except WorkflowAlreadyStartedError:
            continue
    return started


async def reconcile_resource_operation_schedule(client: Client, config: WorkerConfig) -> bool:
    if config.internal_token is None:
        return False
    try:
        await client.create_schedule(
            RESOURCE_OPERATION_SCHEDULE_ID,
            Schedule(
                action=ScheduleActionStartWorkflow(
                    RESOURCE_OPERATION_DRAIN_WORKFLOW,
                    id=f"{RESOURCE_OPERATION_SCHEDULE_ID}-run",
                    task_queue=config.task_queue,
                ),
                spec=ScheduleSpec(intervals=[ScheduleIntervalSpec(every=timedelta(seconds=1))]),
            ),
            trigger_immediately=True,
        )
    except ScheduleAlreadyRunningError:
        return False
    return True

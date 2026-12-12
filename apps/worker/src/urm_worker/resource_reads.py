"""Bounded read-only provider work, claimed from the API inside Temporal activities."""

from __future__ import annotations

import asyncio
import logging
from datetime import timedelta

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
from urm_worker.internal_api import (
    ClaimedResourceRead,
    InternalApiError,
    ResourceReadEndpoint,
    secret_resolver,
)
from urm_worker.plugins import ActionContext, Secret, SecretRef
from urm_worker.plugins.loader import ResourceProviderPin
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceErrorCode,
    ResourceGetRequest,
    ResourceObject,
    ResourcePage,
    ResourceProbeResult,
    dispatch_resource_read,
)
from urm_worker.resource_read_contract import (
    APPLY_RESOURCE_READS_ACTIVITY,
    MAX_RESOURCE_READ_BYTES,
    RESOURCE_READS_SCHEDULE_ID,
    RESOURCE_READS_WORKFLOW,
)

_LOGGER = logging.getLogger(__name__)
_READ_TIMEOUT_SECONDS = 10.0


async def execute_resource_read(
    claim: ClaimedResourceRead,
    endpoint: ResourceReadEndpoint,
) -> bool:
    """Only safe result/error data is sent to API; no resource payload enters workflow history."""
    resolver = secret_resolver(
        api_url=endpoint.api_url,
        internal_token=endpoint.internal_token,
        transport=endpoint.transport,
    )

    async def resolve(ref: SecretRef) -> Secret:
        try:
            return await resolver(ref)
        except InternalApiError:
            raise ResourceError("invalid_secret") from None

    result: ResourcePage | ResourceObject | ResourceProbeResult | None = None
    error: ResourceErrorCode | None = None
    try:
        request_source = (
            claim.request.ref.source_id
            if isinstance(claim.request, ResourceGetRequest)
            else claim.request.source_id
        )
        if request_source != claim.source_id:
            raise ResourceError("invalid_request")
        async with asyncio.timeout(_READ_TIMEOUT_SECONDS):
            result = await dispatch_resource_read(
                pin=ResourceProviderPin(
                    package=claim.package,
                    kind=claim.kind,
                    content_digest=claim.content_digest,
                    resource_spec=claim.resource_spec,
                ),
                ctx=ActionContext(secret_resolver=resolve),
                config=claim.config,
                request=claim.request,
            )
        if len(result.model_dump_json().encode()) > MAX_RESOURCE_READ_BYTES:
            raise ResourceError("invalid_provider_response")
    except ResourceError as failure:
        result, error = None, failure.code
    except TimeoutError:
        result, error = None, "timeout"
    except Exception:
        result, error = None, "unavailable"
    try:
        await endpoint.complete(claim, result=result, error=error)
    except InternalApiError:
        _LOGGER.warning("resource read result could not be recorded")
        return False
    return True


class ResourceReadActivities:
    def __init__(self, config: WorkerConfig) -> None:
        self.config = config

    @activity.defn(name=APPLY_RESOURCE_READS_ACTIVITY)
    async def apply_resource_reads(self) -> int:
        if self.config.internal_token is None:
            return 0
        endpoint = ResourceReadEndpoint(
            api_url=str(self.config.api_url),
            internal_token=self.config.internal_token,
        )
        claims = await endpoint.claim()
        return sum(
            await asyncio.gather(*(execute_resource_read(claim, endpoint) for claim in claims))
        )


async def reconcile_resource_read_schedule(client: Client, config: WorkerConfig) -> bool:
    if config.internal_token is None:
        return False
    try:
        await client.create_schedule(
            RESOURCE_READS_SCHEDULE_ID,
            Schedule(
                action=ScheduleActionStartWorkflow(
                    RESOURCE_READS_WORKFLOW,
                    id=f"{RESOURCE_READS_SCHEDULE_ID}-run",
                    task_queue=config.task_queue,
                ),
                spec=ScheduleSpec(intervals=[ScheduleIntervalSpec(every=timedelta(seconds=1))]),
            ),
            trigger_immediately=True,
        )
    except ScheduleAlreadyRunningError:
        return False
    return True

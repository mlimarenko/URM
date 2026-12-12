import json
from datetime import UTC, datetime
from importlib.metadata import entry_points
from types import SimpleNamespace
from unittest.mock import AsyncMock
from uuid import UUID

import httpx
import pytest
from pydantic import ValidationError
from temporalio import activity, workflow
from temporalio.common import WorkflowIDReusePolicy
from temporalio.exceptions import ActivityError, ApplicationError, WorkflowAlreadyStartedError
from temporalio.worker.workflow_sandbox import SandboxedWorkflowRunner

from urm_worker.config import WorkerConfig
from urm_worker.internal_api import InternalApiError, _Endpoint
from urm_worker.plugins import ActionContext, Secret, SecretRef, find_action, load_manifest, loader
from urm_worker.plugins.resources import ResourceExecutionReceipt, ResourceRef
from urm_worker.resource_operation_contract import (
    BIND_RESOURCE_OPERATION_ACTIVITY,
    RESOURCE_OPERATION_WORKFLOW,
    ResourceOperationBind,
    ResourceOperationStart,
)
from urm_worker.resource_operation_runs import ResourceOperationRunActivities
from urm_worker.resource_operation_workflows import ResourceOperationDrain, RunResourceOperation
from urm_worker.run_contract import REPORT_RUN_ACTIVITY, RunReport
from urm_worker.template_contract import EXECUTE_ACTION_ACTIVITY, ActionPin, ExecuteActionInput


async def _no_secrets(_ref: SecretRef) -> Secret:
    raise AssertionError("wrapper must not resolve a provider credential")


@pytest.mark.asyncio
async def test_managed_plugin_requires_activity_context() -> None:
    spec = find_action("resource.execute")
    action_context = ActionContext(secret_resolver=_no_secrets)
    payload = {"operation_id": str(UUID(int=7))}
    with pytest.raises(RuntimeError, match="managed run activity"):
        await spec.invoke(action_context, payload)


@pytest.mark.asyncio
async def test_managed_plugin_passes_only_operation_identity() -> None:
    seen: list[UUID] = []

    receipt = ResourceExecutionReceipt(
        status="unchanged",
        ref=ResourceRef(source_id=UUID(int=1), resource_type="user", external_id="id-1"),
    )

    async def execute(operation_id: UUID) -> ResourceExecutionReceipt:
        seen.append(operation_id)
        return receipt

    spec = find_action("resource.execute")
    ctx = ActionContext(secret_resolver=_no_secrets, resource_operation=execute)
    result = await spec.invoke(ctx, {"operation_id": str(UUID(int=7))})
    assert seen == [UUID(int=7)]
    assert result == receipt
    payload = {"operation_id": str(UUID(int=7)), "values": {"password": "not-a-ref"}}
    with pytest.raises(ValidationError):
        await spec.invoke(ctx, payload)
    assert seen == [UUID(int=7)]


@pytest.mark.asyncio
@pytest.mark.parametrize("definition", [RunResourceOperation, ResourceOperationDrain])
async def test_operation_workflow_imports_pass_native_sandbox(definition: type) -> None:
    SandboxedWorkflowRunner().prepare_workflow(workflow._Definition.must_from_class(definition))


def _start() -> ResourceOperationStart:
    plugin = next(p for p in load_manifest().plugins if p.package == "urm-resource-operations")
    spec = next(a for a in plugin.actions if a.name == "resource.execute")
    return ResourceOperationStart(
        id=UUID(int=7),
        source_id=UUID(int=3),
        inputs={"operation_id": str(UUID(int=7))},
        pin=ActionPin(
            name=spec.name,
            package=plugin.package,
            content_digest=plugin.content_digest,
            inputs_schema=spec.inputs.model_json_schema(),
            outputs_schema=spec.outputs.model_json_schema(),
            form_check=False,
            undo=None,
        ),
    )


@pytest.mark.asyncio
async def test_binding_checks_operation_identity(monkeypatch: pytest.MonkeyPatch) -> None:
    start = _start()
    operation_id = start.id
    sent: list[dict[str, object]] = []

    def handle(request: httpx.Request) -> httpx.Response:
        assert request.url.path == f"/internal/resource-operations/{operation_id}/bind"
        sent.append(json.loads(request.content))
        return httpx.Response(200, json=start.model_dump(mode="json"))

    activities = ResourceOperationRunActivities(WorkerConfig())
    endpoint = _Endpoint("http://api", "fixture-token", httpx.MockTransport(handle))
    monkeypatch.setattr(activities, "endpoint", lambda: endpoint)
    request = ResourceOperationBind(
        operation_id=start.id,
        temporal_run_id="run",
        temporal_workflow_id=f"resource-operation/{start.id}",
    )
    assert await activities.bind_operation(request) == start
    assert sent == [
        {"temporal_run_id": "run", "temporal_workflow_id": f"resource-operation/{start.id}"}
    ]
    start = start.model_copy(update={"id": UUID(int=8)})
    with pytest.raises(InternalApiError, match="binding failed"):
        await activities.bind_operation(request)


@pytest.mark.asyncio
async def test_duplicate_pending_operation_never_allows_workflow_reuse(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    operation_id = str(UUID(int=7))
    pending = [{"id": operation_id}, {"id": operation_id}]
    endpoint = _Endpoint(
        "http://api",
        "fixture-token",
        httpx.MockTransport(
            lambda _request: httpx.Response(200, json={"items": pending}),
        ),
    )
    activities = ResourceOperationRunActivities(WorkerConfig())
    monkeypatch.setattr(activities, "endpoint", lambda: endpoint)
    start = AsyncMock(
        side_effect=[
            None,
            WorkflowAlreadyStartedError(
                f"resource-operation/{operation_id}",
                RESOURCE_OPERATION_WORKFLOW,
            ),
        ]
    )
    monkeypatch.setattr(activity, "client", lambda: SimpleNamespace(start_workflow=start))
    assert await activities.apply_operations() == 1
    assert start.await_count == len(pending)
    for called in start.await_args_list:
        assert called.args == (RESOURCE_OPERATION_WORKFLOW, operation_id)
        assert called.kwargs["id"] == f"resource-operation/{operation_id}"
        assert called.kwargs["id_reuse_policy"] == WorkflowIDReusePolicy.REJECT_DUPLICATE


@pytest.mark.asyncio
@pytest.mark.parametrize("fails", [False, True])
async def test_ui_operation_uses_the_existing_action_activity_once(
    monkeypatch: pytest.MonkeyPatch,
    fails: bool,
) -> None:
    discovered = tuple(entry_points(group=loader.PLUGIN_GROUP))
    monkeypatch.setattr(
        loader,
        "entry_points",
        lambda **_kwargs: tuple(ep for ep in discovered if ep.name == "urm-resource-operations"),
    )
    start = _start()
    failure = ActivityError(
        "unsafe-provider-detail",
        scheduled_event_id=1,
        started_event_id=2,
        identity="worker",
        activity_type=EXECUTE_ACTION_ACTIVITY,
        activity_id="operation",
        retry_state=None,
    )
    execute = AsyncMock(side_effect=[start, None, failure if fails else None, None])
    monkeypatch.setattr(workflow, "execute_activity", execute)
    monkeypatch.setattr(
        workflow,
        "info",
        lambda: SimpleNamespace(
            run_id="run",
            workflow_id=f"resource-operation/{start.id}",
        ),
    )
    monkeypatch.setattr(workflow, "now", lambda: datetime(2026, 11, 4, tzinfo=UTC))
    if fails:
        run_resource_operation = RunResourceOperation()
        operation_id = str(start.id)
        with pytest.raises(ApplicationError, match="Resource operation failed") as caught:
            await run_resource_operation.run(operation_id)
        assert caught.value.non_retryable
        assert "unsafe-provider-detail" not in str(caught.value)
    else:
        await RunResourceOperation().run(str(start.id))
    assert [call.args[0] for call in execute.await_args_list] == [
        BIND_RESOURCE_OPERATION_ACTIVITY,
        REPORT_RUN_ACTIVITY,
        EXECUTE_ACTION_ACTIVITY,
        REPORT_RUN_ACTIVITY,
    ]
    call = execute.await_args_list[2]
    action = call.args[1]
    assert isinstance(action, ExecuteActionInput)
    assert action.action == "resource.execute"
    assert action.inputs == {"operation_id": str(start.id)}
    assert action.occurrence == 1
    assert action.max_attempts == 1
    assert call.kwargs["retry_policy"].maximum_attempts == 1
    report = execute.await_args_list[3].args[1]
    assert isinstance(report, RunReport)
    assert report.status == ("failed" if fails else "succeeded")
    assert report.template_run_request_id is None
    assert report.error == ("Resource operation failed" if fails else None)

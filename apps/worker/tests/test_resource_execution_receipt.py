"""The managed execution receipt is derived only from an API-owned success."""

from typing import Any
from uuid import UUID

import httpx
import pytest
from temporalio.exceptions import ApplicationError

from urm_worker.expressions import ExpressionEngine
from urm_worker.graph import ActionNode, Graph
from urm_worker.internal_api import ResourceOperationEndpoint
from urm_worker.plugins import ActionContext, Secret, SecretRef, load_manifest
from urm_worker.resource_operations import ProcessResourceOperation
from urm_worker.template_activities import _validate_output_bindings
from urm_worker.template_contract import ActionPin, InlineFormOrigin, PinnedExecutionManifest

SOURCE = "00000000-0000-0000-0000-000000000001"
IDENTITY = {"source_id": SOURCE, "resource_type": "user", "external_id": "immutable-1"}


def _pin(name: str) -> ActionPin:
    for plugin in load_manifest().plugins:
        for spec in plugin.actions:
            if spec.name == name:
                return ActionPin(
                    name=name,
                    package=plugin.package,
                    content_digest=plugin.content_digest,
                    inputs_schema=spec.inputs.model_json_schema(),
                    outputs_schema=spec.outputs.model_json_schema(),
                    form_check=False,
                    undo=None,
                )
    raise AssertionError(name)


async def _no_secret(_ref: SecretRef) -> Secret:
    raise AssertionError("replay must not invoke a provider")


def _runtime(body: dict[str, Any], status: int = 200) -> ProcessResourceOperation:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(status, json=body)

    endpoint = ResourceOperationEndpoint(
        "run",
        str(UUID(int=2)),
        1,
        _pin("resource.execute"),
        "http://api.invalid",
        "test",
        httpx.MockTransport(handler),
    )
    return ProcessResourceOperation(endpoint, ActionContext(secret_resolver=_no_secret))


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ["create", "object", "delete"])
async def test_saved_success_replay_exposes_immutable_ref(kind: str) -> None:
    resource = None
    if kind != "delete":
        resource = {
            "ref": IDENTITY,
            "freshness": {"origin": "live", "observed_at": "2026-11-04T12:00:00Z"},
        }
    result = await _runtime(
        {
            "state": "completed",
            "result": {"status": "applied", "resource": resource},
            "ref": IDENTITY,
        }
    )(UUID(int=3))
    assert result.ref.external_id == "immutable-1"
    assert (result.resource is None) == (kind == "delete")


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("body", "status"),
    [
        ({"state": "completed", "result": {"status": "applied"}}, 200),
        ({"state": "completed", "result": {"status": "applied"}, "ref": None}, 200),
        ({"error": "effect_unknown"}, 409),
        ({"error": "failed"}, 409),
    ],
)
async def test_unproved_or_unsuccessful_claim_has_no_receipt(
    body: dict[str, Any], status: int
) -> None:
    uuid = UUID(int=3)
    runtime = _runtime(body, status)
    with pytest.raises(ApplicationError, match="claim"):
        await runtime(uuid)


@pytest.mark.asyncio
async def test_replay_rejects_resource_disagreeing_with_persisted_ref() -> None:
    resource = {
        "ref": IDENTITY | {"external_id": "other"},
        "freshness": {"origin": "live", "observed_at": "2026-11-04T12:00:00Z"},
    }
    body = {
        "state": "completed",
        "result": {"status": "applied", "resource": resource},
        "ref": IDENTITY,
    }
    uuid = UUID(int=3)
    runtime = _runtime(body)
    with pytest.raises(ApplicationError, match="recorded result"):
        await runtime(uuid)


def test_required_identity_binds_to_real_plan_schema_and_optional_object_does_not() -> None:
    execute, plan = _pin("resource.execute"), _pin("resource.plan")
    manifest = PinnedExecutionManifest(
        actions=[execute, plan],
        launch_form={},
        launch_form_origin=InlineFormOrigin(kind="inline"),
        late_forms={},
        late_form_origins={},
        subflows={},
    )
    inputs: dict[str, Any] = {
        "target": {
            "kind": "object",
            "ref": {
                "source_id": SOURCE,
                "resource_type": "user",
                "external_id": "{{ steps.create.output.ref.external_id }}",
            },
        },
        "operation": "update",
        "required_guarantee": "backend_atomic",
    }
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "create",
            "nodes": [
                {
                    "id": "create",
                    "type": "action",
                    "action": "resource.execute",
                    "inputs": {"operation_id": str(UUID(int=3))},
                },
                {"id": "resolve", "type": "action", "action": "resource.plan", "inputs": inputs},
            ],
            "edges": [{"from": "create", "to": "resolve"}, {"from": "resolve", "to": None}],
        }
    )
    _validate_output_bindings(graph, manifest)
    rendered = ExpressionEngine(salt="run").render(
        inputs, {"steps": {"create": {"output": {"ref": IDENTITY}}}}
    )
    assert isinstance(rendered, dict)
    assert rendered["target"]["ref"]["external_id"] == "immutable-1"
    inputs["target"]["ref"]["external_id"] = "{{ steps.create.output.resource.ref.external_id }}"
    assert isinstance(graph.nodes[1], ActionNode)
    graph.nodes[1].inputs["target"] = inputs["target"]
    with pytest.raises(ValueError, match="steps_reference"):
        _validate_output_bindings(graph, manifest)

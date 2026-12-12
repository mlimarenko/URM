"""Resource launch metadata remains validated in a frozen worker snapshot."""

from copy import deepcopy
from typing import Any

import pytest
from execution_fixtures import manifest_from_test_specs
from pydantic import BaseModel, ValidationError

from urm_worker.graph import Graph
from urm_worker.plugins import ActionContext, ActionSpec
from urm_worker.plugins.resources import ResourceOperationIntent
from urm_worker.template_activities import SnapshotUnavailableError, build_snapshot
from urm_worker.template_contract import CatalogFormOrigin, RunTemplateSnapshot


class _PlanOutput(BaseModel):
    operation_id: str


async def _plan(_context: ActionContext, _input: BaseModel) -> BaseModel:
    raise AssertionError("snapshot validation must not invoke a provider")


def _spec(name: str) -> ActionSpec:
    return ActionSpec(name=name, inputs=ResourceOperationIntent, outputs=_PlanOutput, handler=_plan)


def _body() -> dict[str, Any]:
    return {
        "schema_version": 1,
        "start": "plan",
        "nodes": [
            {
                "id": "plan",
                "type": "action",
                "action": "resource.plan",
                "inputs": {
                    "target": {
                        "kind": "object",
                        "ref": {
                            "source_id": "{{ form.source }}",
                            "resource_type": "{{ form.type }}",
                            "external_id": "{{ form.key }}",
                        },
                    },
                    "operation": "edit",
                    "required_guarantee": "observed_precondition",
                },
            }
        ],
        "edges": [{"from": "plan", "to": None}],
        "launch_form": {
            "kind": "inline",
            "schema": {
                "type": "object",
                "title": "Launch",
                "additionalProperties": False,
                "properties": {
                    "source": {"type": "string", "title": "Source"},
                    "type": {"type": "string", "title": "Type"},
                    "key": {"type": "string", "title": "Key"},
                },
                "required": ["source", "type", "key"],
            },
        },
        "resource_context": {
            "accepts": [{"provider_kind": "idp.keycloak", "resource_type": "user"}],
            "bindings": {"source_id": "source", "resource_type": "type", "external_id": "key"},
            "plan_nodes": ["plan"],
        },
    }


def test_context_survives_ordinary_frozen_snapshot() -> None:
    graph = Graph.model_validate(_body())
    snapshot = build_snapshot(
        graph,
        template_run_request_id="context-run",
        execution_manifest=manifest_from_test_specs(graph, _spec),
    )
    restored = RunTemplateSnapshot.model_validate_json(snapshot.model_dump_json())
    assert restored.graph.resource_context == graph.resource_context
    assert restored.graph.resource_context is not None
    assert restored.graph.resource_context.bindings.external_id == "key"


@pytest.mark.parametrize(
    "defect",
    [
        "null",
        "extra",
        "extra_context",
        "extra_acceptance",
        "accepts_empty",
        "duplicate_pair",
        "invalid_provider",
        "duplicate_bindings",
        "missing_field",
        "secret_field",
        "wrong_type",
        "duplicate_nodes",
        "missing_node",
        "wrong_action",
        "collection",
        "dynamic_kind",
        "wrong_reference",
        "interpolated_reference",
        "wrong_operation",
        "wrong_guarantee",
    ],
)
def test_invalid_context_declaration_is_rejected(defect: str) -> None:  # noqa: PLR0912 — each case mutates a distinct boundary
    body = deepcopy(_body())
    context = body["resource_context"]
    node = body["nodes"][0]
    ref = node["inputs"]["target"]["ref"]
    properties = body["launch_form"]["schema"]["properties"]
    if defect == "null":
        body["resource_context"] = None
    elif defect == "extra":
        context["bindings"]["unknown"] = "key"
    elif defect == "extra_context":
        context["unknown"] = True
    elif defect == "extra_acceptance":
        context["accepts"][0]["unknown"] = True
    elif defect == "accepts_empty":
        context["accepts"] = []
    elif defect == "duplicate_pair":
        context["accepts"].append(deepcopy(context["accepts"][0]))
    elif defect == "invalid_provider":
        context["accepts"][0]["provider_kind"] = "INVALID"
    elif defect == "duplicate_bindings":
        context["bindings"]["external_id"] = "source"
    elif defect == "missing_field":
        context["bindings"]["external_id"] = "missing"
    elif defect == "secret_field":
        properties["key"]["format"] = "password"
    elif defect == "wrong_type":
        properties["key"]["type"] = "integer"
    elif defect == "duplicate_nodes":
        context["plan_nodes"].append("plan")
    elif defect == "missing_node":
        context["plan_nodes"] = ["missing"]
    elif defect == "wrong_action":
        node["action"] = "other.action"
    elif defect == "collection":
        node["inputs"]["target"]["kind"] = "collection"
    elif defect == "dynamic_kind":
        node["inputs"]["target"]["kind"] = "{{ form.type }}"
    elif defect == "wrong_reference":
        ref["external_id"] = "{{ form.source }}"
    elif defect == "interpolated_reference":
        ref["external_id"] = "prefix {{ form.key }}"
    elif defect == "wrong_operation":
        node["inputs"]["operation"] = "{{ form.key }}"
    elif defect == "wrong_guarantee":
        node["inputs"]["required_guarantee"] = "{{ form.key }}"
    with pytest.raises(ValidationError):
        Graph.model_validate(body)


def test_context_can_declare_identity_without_plan_nodes() -> None:
    body = _body()
    body["resource_context"]["plan_nodes"] = []
    assert Graph.model_validate(body).resource_context is not None


def test_catalog_launch_form_can_be_checked_after_resolution() -> None:
    body = _body()
    schema = body["launch_form"]["schema"]
    body["launch_form"] = {"kind": "catalog", "name": "identity-form"}
    graph = Graph.model_validate(body)
    graph.validate_resource_context_form(schema)
    schema["properties"]["key"]["format"] = "password"
    with pytest.raises(ValueError, match="nonsecret string"):
        graph.validate_resource_context_form(schema)


def _catalog_snapshot_inputs() -> tuple[Graph, Any]:
    body = _body()
    inline_graph = Graph.model_validate(body)
    manifest = manifest_from_test_specs(inline_graph, _spec).model_copy(deep=True)
    manifest.launch_form_origin = CatalogFormOrigin(
        kind="catalog", name="identity-form", revision=1
    )
    body["launch_form"] = {"kind": "catalog", "name": "identity-form"}
    return Graph.model_validate(body), manifest


def test_catalog_context_validates_in_ordinary_snapshot_intake() -> None:
    graph, manifest = _catalog_snapshot_inputs()
    snapshot = build_snapshot(
        graph, template_run_request_id="catalog-run", execution_manifest=manifest
    )
    restored = RunTemplateSnapshot.model_validate_json(snapshot.model_dump_json())
    assert restored.graph.resource_context == graph.resource_context
    assert restored.execution_manifest.launch_form == manifest.launch_form


@pytest.mark.parametrize("defect", ["secret", "nonstring", "missing"])
def test_catalog_context_rejects_invalid_pinned_form_at_intake_and_decode(defect: str) -> None:
    graph, manifest = _catalog_snapshot_inputs()
    snapshot = build_snapshot(
        graph, template_run_request_id="catalog-run", execution_manifest=manifest
    )
    if defect == "secret":
        manifest.launch_form["properties"]["key"]["format"] = "password"
    elif defect == "nonstring":
        manifest.launch_form["properties"]["key"]["type"] = "integer"
    else:
        del manifest.launch_form["properties"]["key"]
        manifest.launch_form["required"].remove("key")
    with pytest.raises(SnapshotUnavailableError, match="nonsecret string"):
        build_snapshot(graph, template_run_request_id="catalog-run", execution_manifest=manifest)
    serialized = snapshot.model_dump(mode="json")
    serialized["execution_manifest"]["launch_form"] = manifest.launch_form
    with pytest.raises(ValidationError, match="nonsecret string"):
        RunTemplateSnapshot.model_validate(serialized)

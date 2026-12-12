"""New intake proves available, present, typed outputs from publication only."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import pytest
from execution_fixtures import subflow_pin

from urm_worker import template_activities
from urm_worker.graph import Graph, step_binding_sites
from urm_worker.template_contract import (
    ActionPin,
    CatalogFormOrigin,
    InlineFormOrigin,
    PinnedExecutionManifest,
    RunTemplateSnapshot,
)


def _form() -> dict[str, Any]:
    return {
        "type": "object",
        "title": "Form",
        "properties": {},
        "required": [],
        "additionalProperties": False,
    }


def _object(property_schema: dict[str, Any], *, required: bool = True) -> dict[str, Any]:
    return {
        "type": "object",
        "properties": {"value": property_schema},
        "required": ["value"] if required else [],
    }


def _graph(text: str = "{{ steps.producer.output.value }}") -> Graph:
    return Graph.model_validate(
        {
            "schema_version": 1,
            "start": "producer",
            "nodes": [
                {"id": "producer", "type": "action", "action": "pins.producer"},
                {
                    "id": "consumer",
                    "type": "action",
                    "action": "pins.consumer",
                    "inputs": {"value": text},
                },
            ],
            "edges": [{"from": "producer", "to": "consumer"}],
        }
    )


def _manifest(
    outputs: dict[str, Any],
    destination: dict[str, Any],
    *,
    subflows: dict[str, Any] | None = None,
) -> PinnedExecutionManifest:
    return PinnedExecutionManifest(
        actions=[
            ActionPin(
                name=name,
                package="frozen",
                content_digest="sha256:" + "a" * 64,
                inputs_schema=destination if name == "pins.consumer" else {},
                outputs_schema=outputs if name == "pins.producer" else {},
                form_check=False,
                undo=None,
            )
            for name in ["pins.consumer", "pins.producer"]
        ],
        launch_form=_form(),
        late_forms={},
        launch_form_origin=InlineFormOrigin(kind="inline"),
        late_form_origins={},
        subflows=subflows or {},
    )


def _intake(graph: Graph, manifest: PinnedExecutionManifest) -> RunTemplateSnapshot:
    return template_activities.build_snapshot(
        graph, template_run_request_id="published", execution_manifest=manifest
    )


@pytest.mark.parametrize(
    "case",
    json.loads((Path(__file__).parent / "fixtures/output_bindings.json").read_text())["cases"],
    ids=lambda case: case["name"],
)
def test_shared_frozen_output_binding_proof(case: dict[str, Any]) -> None:
    outputs = _object(case["source"], required=case.get("required", True))
    if "defs" in case:
        outputs["$defs"] = case["defs"]
    if "reference_depth" in case:
        depth = case["reference_depth"]
        outputs["$defs"] = {
            f"Level{index}": {"$ref": f"#/$defs/Level{index + 1}"} for index in range(depth - 1)
        }
        outputs["$defs"][f"Level{depth - 1}"] = {"type": "string"}
    graph = _graph(case.get("text", "{{ steps.producer.output.value }}"))
    manifest = _manifest(outputs, _object(case["destination"]))
    if case["accept"]:
        _intake(graph, manifest)
    else:
        with pytest.raises(template_activities.SnapshotUnavailableError, match="steps_reference"):
            _intake(graph, manifest)


@pytest.mark.parametrize(
    "case",
    json.loads((Path(__file__).parent / "fixtures/path_availability.json").read_text())["cases"],
    ids=lambda case: case["name"],
)
def test_shared_structural_availability(case: dict[str, Any]) -> None:
    graph = Graph.model_validate(case["body"])
    if case["accept"]:
        step_binding_sites(graph)
    else:
        with pytest.raises(ValueError, match="steps_reference"):
            step_binding_sites(graph)


@pytest.mark.parametrize(
    "case",
    [
        case
        for case in json.loads((Path(__file__).parent / "fixtures/step_bindings.json").read_text())[
            "cases"
        ]
        if case.get("secret_guard")
    ],
)
def test_shared_escaped_secret_guard(case: dict[str, Any]) -> None:
    graph = _graph("literal")
    graph.edges[0].when = case["text"]
    manifest = _manifest(
        _object({"type": "string", "writeOnly": True}), _object({"type": "string"})
    )
    with pytest.raises(template_activities.SnapshotUnavailableError, match="steps_reference"):
        _intake(graph, manifest)


@pytest.mark.parametrize("reverse", [False, True])
@pytest.mark.parametrize(
    ("source", "destination", "accepted"),
    [
        ({"type": "string"}, {"type": "string"}, True),
        ({"type": "integer"}, {"type": "number"}, True),
        ({"type": "number"}, {"type": "integer"}, False),
        ({"type": "boolean"}, {"type": "number"}, False),
        ({"type": "integer"}, {"type": "string"}, False),
        ({"type": "string"}, {"type": "boolean"}, False),
        ({"anyOf": [{"type": "string"}, {"type": "null"}]}, {"type": "string"}, False),
        ({"type": "string"}, {"anyOf": [{"type": "string"}, {"type": "null"}]}, True),
        (
            {"anyOf": [{"type": "string"}, {"type": "null"}]},
            {"anyOf": [{"type": "string"}, {"type": "null"}]},
            True,
        ),
        ({"anyOf": [{"type": "integer"}, {"type": "number"}]}, {"type": "number"}, True),
        (
            {"type": "array", "items": {"type": "string"}},
            {"type": "array", "items": {"type": "string"}},
            True,
        ),
        (
            {"type": "array", "items": {"type": "integer"}},
            {"type": "array", "items": {"type": "integer"}},
            False,
        ),
        ({"type": "object", "properties": {}}, {"type": "object"}, False),
        ({"type": "string", "allOf": [{"type": "string"}]}, {"type": "string"}, False),
        ({"type": ["string", "null"]}, {"type": "string"}, False),
        ({"$ref": "#/missing"}, {"type": "string"}, False),
    ],
)
def test_native_type_proof_uses_every_source_branch(
    source: dict[str, Any], destination: dict[str, Any], accepted: bool, reverse: bool
) -> None:
    graph = _graph()
    if reverse:
        graph.nodes.reverse()
    manifest = _manifest(_object(source), _object(destination))
    if accepted:
        snapshot = _intake(graph, manifest)
        assert snapshot.execution_manifest == manifest
    else:
        with pytest.raises(template_activities.SnapshotUnavailableError, match="steps_reference"):
            _intake(graph, manifest)


@pytest.mark.parametrize("policy", ["continue", "pause", "fail", "rollback", None])
@pytest.mark.parametrize("phase", ["node", "edge"])
def test_success_required_for_node_and_after_source_guard(policy: str | None, phase: str) -> None:
    data = _graph().model_dump(mode="json", by_alias=True)
    data["nodes"][0]["on_fail"] = policy
    if phase == "edge":
        data["nodes"][1]["inputs"] = {}
        data["edges"] = [
            {"from": "producer", "to": "consumer", "when": "steps.producer.output.value == 'ok'"},
            {"from": "producer", "to": None},
        ]
    graph = Graph.model_validate(data)
    manifest = _manifest(_object({"type": "string"}), _object({"type": "string"}))
    if policy in ("continue", "pause"):
        with pytest.raises(template_activities.SnapshotUnavailableError, match="not guaranteed"):
            _intake(graph, manifest)
    else:
        _intake(graph, manifest)


@pytest.mark.parametrize("producer", ["producer", "consumer", "unknown"])
def test_start_entry_and_backedge_cannot_supply_fresh_self_output(producer: str) -> None:
    data = _graph().model_dump(mode="json", by_alias=True)
    data["nodes"][0]["inputs"] = {"value": f"{{{{ steps.{producer}.output.value }}}}"}
    data["edges"] += [
        {"from": "consumer", "to": "producer", "when": "true"},
        {"from": "consumer", "to": None},
    ]
    graph = Graph.model_validate(data)
    manifest = _manifest(_object({"type": "string"}), _object({"type": "string"}))
    with pytest.raises(template_activities.SnapshotUnavailableError, match="not guaranteed"):
        _intake(graph, manifest)


def test_nonproducer_does_not_gain_outputs_by_dominating() -> None:
    data = _graph().model_dump(mode="json", by_alias=True)
    data["nodes"][0] = {"id": "producer", "type": "set", "values": {"value": "text"}}
    target_graph = Graph.model_validate(data)
    with pytest.raises(ValueError, match="not guaranteed"):
        step_binding_sites(target_graph)


@pytest.mark.parametrize("required", [False, True])
def test_optional_is_not_nullable_and_action_defaults_do_not_guarantee_presence(
    required: bool,
) -> None:
    manifest = _manifest(
        _object({"type": "string", "default": "text"}, required=required),
        _object({"type": "string"}),
    )
    if required:
        _intake(_graph(), manifest)
    else:
        target_graph = _graph()
        with pytest.raises(template_activities.SnapshotUnavailableError, match="optional"):
            _intake(target_graph, manifest)


@pytest.mark.parametrize("required_parent", [False, True])
@pytest.mark.parametrize("secret_parent", [False, True])
def test_nested_local_ref_requires_present_nonsecret_object_chain(
    required_parent: bool, secret_parent: bool
) -> None:
    output = {
        "type": "object",
        "properties": {"person": {"$ref": "#/$defs/Person"}},
        "required": ["person"] if required_parent else [],
        "$defs": {"Person": {**_object({"type": "string"}), "writeOnly": secret_parent}},
    }
    graph = _graph("{{ steps['producer'].output.person['value'] }}")
    manifest = _manifest(output, _object({"type": "string"}))
    if required_parent and not secret_parent:
        _intake(graph, manifest)
    else:
        with pytest.raises(template_activities.SnapshotUnavailableError, match="steps_reference"):
            _intake(graph, manifest)


@pytest.mark.parametrize("ref", ["#/$defs/Cycle", "https://untrusted.invalid/schema"])
def test_cyclic_and_external_references_fail_closed(ref: str) -> None:
    output = {**_object({"$ref": ref}), "$defs": {"Cycle": {"$ref": "#/$defs/Cycle"}}}
    target_graph = _graph()
    manifest = _manifest(output, _object({"type": "string"}))
    with pytest.raises(template_activities.SnapshotUnavailableError, match="steps_reference"):
        _intake(target_graph, manifest)


@pytest.mark.parametrize(
    ("text", "destination", "accepted"),
    [
        ("prefix {{ steps.producer.output.value }}", {"type": "string"}, True),
        ("prefix {{ steps.producer.output.value }}", {"type": "integer"}, False),
        ("{{ steps.producer.output.value | lower }}", {"type": "string"}, False),
        ("{{ steps.producer.output.value + 1 }}", {"type": "integer"}, False),
        ("{{ 'steps.unknown.output.value' }}", {"type": "string"}, True),
        ("{# steps.unknown.output.value #}text", {"type": "string"}, True),
    ],
)
def test_mixed_text_is_string_but_native_computation_is_not_authorized(
    text: str, destination: dict[str, Any], accepted: bool
) -> None:
    manifest = _manifest(_object({"type": "integer"}), _object(destination))
    if accepted:
        _intake(_graph(text), manifest)
    else:
        target_graph = _graph(text)
        with pytest.raises(template_activities.SnapshotUnavailableError, match="steps_reference"):
            _intake(target_graph, manifest)


@pytest.mark.parametrize("direct", [False, True])
@pytest.mark.parametrize("secret_target", [False, True])
def test_secret_output_only_directly_feeds_classified_secret_input(
    direct: bool, secret_target: bool
) -> None:
    text = "{{ steps.producer.output.value }}"
    if not direct:
        text = "prefix " + text
    manifest = _manifest(
        _object({"type": "string", "writeOnly": True}),
        _object({"type": "string", "writeOnly": secret_target}),
    )
    if direct and secret_target:
        _intake(_graph(text), manifest)
    else:
        target_graph = _graph(text)
        with pytest.raises(template_activities.SnapshotUnavailableError, match="secret outputs"):
            _intake(target_graph, manifest)


def test_secret_name_marker_and_dropped_ref_follow_runtime_output_policy() -> None:
    output = {
        "type": "object",
        "properties": {"password": {"type": "string"}, "value_ref": {"type": "string"}},
        "required": ["password", "value_ref"],
    }
    manifest = _manifest(output, _object({"type": "string", "writeOnly": True}))
    _intake(_graph("{{ steps.producer.output.password }}"), manifest)
    target_graph = _graph("{{ steps.producer.output.value_ref }}")
    with pytest.raises(template_activities.SnapshotUnavailableError, match="dropped reference"):
        _intake(target_graph, manifest)


@pytest.mark.parametrize("field", ["name", "values", "guard", "subflow"])
def test_secret_outputs_never_escape_unclassified_fields(field: str) -> None:
    data = _graph().model_dump(mode="json", by_alias=True)
    text = "{{ steps.producer.output.value }}"
    if field == "name":
        data["nodes"][1]["inputs"] = {}
        data["nodes"][1]["name"] = text
    elif field == "values":
        data["nodes"][1] = {"id": "consumer", "type": "set", "values": {"value": text}}
    elif field == "subflow":
        data["nodes"][1] = {
            "id": "consumer",
            "type": "subflow",
            "template": "other",
            "inputs": {"value": text},
        }
    else:
        data["nodes"][1]["inputs"] = {}
        data["edges"] = [
            {"from": "producer", "to": "consumer", "when": "steps.producer.output.value == 'ok'"},
            {"from": "producer", "to": None},
        ]
    manifest = _manifest(
        _object({"type": "string", "writeOnly": True}), _object({"type": "string"})
    )
    if field in ("values", "subflow"):
        manifest.actions = [pin for pin in manifest.actions if pin.name != "pins.consumer"]
    if field == "subflow":
        child_form = {
            "type": "object",
            "title": "Child",
            "properties": {"value": {"type": "string", "title": "Value"}},
            "required": ["value"],
            "additionalProperties": False,
        }
        child_graph = Graph.model_validate(
            {
                "schema_version": 1,
                "start": "done",
                "nodes": [{"id": "done", "type": "wait", "until": "PT0S"}],
                "edges": [{"from": "done", "to": None}],
            }
        )
        child_manifest = PinnedExecutionManifest(
            actions=[],
            launch_form=child_form,
            launch_form_origin=InlineFormOrigin(kind="inline"),
            late_forms={},
            late_form_origins={},
            subflows={},
        )
        manifest.subflows = {
            "consumer": subflow_pin(child_graph, child_manifest, template_name="other")
        }
    target_graph = Graph.model_validate(data)
    with pytest.raises(template_activities.SnapshotUnavailableError, match="secret outputs"):
        _intake(target_graph, manifest)


def test_nested_input_diagnostic_escapes_pointer_and_frozen_pins_need_no_live_lookup(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    data = _graph().model_dump(mode="json", by_alias=True)
    data["nodes"][1]["inputs"] = {"nested/~": {"value": "{{ steps.producer.output.value }}"}}
    graph = Graph.model_validate(data)
    destination = {"type": "object", "properties": {"nested/~": _object({"type": "integer"})}}
    manifest = _manifest(_object({"type": "string"}), destination)
    monkeypatch.setattr(
        template_activities, "find_action", lambda *_args: pytest.fail("live lookup")
    )
    with pytest.raises(
        template_activities.SnapshotUnavailableError, match="/inputs/nested~1~0/value"
    ):
        _intake(graph, manifest)
    manifest.actions[0].inputs_schema = {
        "type": "object",
        "properties": {"nested/~": _object({"type": "string"})},
    }
    snapshot = _intake(graph, manifest)
    assert snapshot.execution_manifest == manifest


@pytest.mark.parametrize("default", [False, True])
@pytest.mark.parametrize("required", [False, True])
def test_frozen_late_form_presence_uses_applied_default(default: bool, required: bool) -> None:
    schema = _form()
    schema["properties"] = {"value": {"type": "string", "title": "Value"}}
    schema["required"] = ["value"] if required else []
    if default:
        schema["properties"]["value"]["default"] = "applied"
    data = _graph().model_dump(mode="json", by_alias=True)
    data["nodes"][0] = {
        "id": "producer",
        "type": "form",
        "form": {"kind": "inline", "schema": schema},
    }
    manifest = _manifest({}, _object({"type": "string"}))
    manifest.actions = [manifest.actions[0]]
    manifest.late_forms = {"producer": schema}
    manifest.late_form_origins = {"producer": InlineFormOrigin(kind="inline")}
    graph = Graph.model_validate(data)
    if default or required:
        _intake(graph, manifest)
    else:
        with pytest.raises(template_activities.SnapshotUnavailableError, match="optional"):
            _intake(graph, manifest)


def test_snapshot_decode_rejects_unavailable_step_bindings() -> None:
    graph = _graph("{{ steps.unknown.output.value }}")
    manifest = _manifest(_object({"type": "string"}), _object({"type": "string"}))
    safe = _intake(_graph(), manifest).model_dump(mode="json", by_alias=True)
    safe["graph"] = graph.model_dump(mode="json", by_alias=True)
    with pytest.raises(ValueError, match="not guaranteed"):
        RunTemplateSnapshot.model_validate(safe)


@pytest.mark.parametrize(
    ("field", "value"),
    [("version", "unsupported"), ("version", "sandboxed-jinja2-typed-filters-v2"), ("filters", [])],
)
def test_snapshot_decode_rejects_unsupported_expression_engine(field: str, value: object) -> None:
    manifest = _manifest(_object({"type": "string"}), _object({"type": "string"}))
    payload = _intake(_graph(), manifest).model_dump(mode="json", by_alias=True)
    payload["expression_engine"][field] = value
    with pytest.raises(ValueError, match="unsupported snapshot expression engine"):
        RunTemplateSnapshot.model_validate(payload)


@pytest.mark.parametrize("secret", [False, True])
def test_late_form_secret_marker_uses_frozen_schema(secret: bool) -> None:
    schema = _form()
    schema["properties"] = {"value": {"type": "string", "title": "Value", "writeOnly": secret}}
    schema["required"] = ["value"]
    data = _graph().model_dump(mode="json", by_alias=True)
    data["nodes"][0] = {
        "id": "producer",
        "type": "form",
        "form": {"kind": "catalog", "name": "answer"},
    }
    manifest = _manifest({}, _object({"type": "string", "writeOnly": True}))
    manifest.actions = [manifest.actions[0]]
    manifest.late_forms = {"producer": schema}
    manifest.late_form_origins = {
        "producer": CatalogFormOrigin(kind="catalog", name="answer", revision=1)
    }
    if secret:
        _intake(Graph.model_validate(data), manifest)
    else:
        target_graph = Graph.model_validate(data)
        with pytest.raises(template_activities.SnapshotUnavailableError, match="classified secret"):
            _intake(target_graph, manifest)


@pytest.mark.parametrize(
    "property_schema",
    [
        {"anyOf": [_object({"type": "string"}), {"type": "null"}]},
        {"oneOf": [_object({"type": "string"}), _object({"type": "integer"})]},
    ],
)
def test_nullable_and_composed_object_parent_cannot_guarantee_nested_leaf(
    property_schema: dict[str, Any],
) -> None:
    target_graph = _graph("{{ steps.producer.output.value.value }}")
    manifest = _manifest(_object(property_schema), _object({"type": "string"}))
    with pytest.raises(template_activities.SnapshotUnavailableError, match="steps_reference"):
        _intake(target_graph, manifest)


def test_deep_local_reference_chain_is_bounded() -> None:
    definitions = {f"Level{index}": {"$ref": f"#/$defs/Level{index + 1}"} for index in range(9)}
    definitions["Level9"] = {"type": "string"}
    output = {**_object({"$ref": "#/$defs/Level0"}), "$defs": definitions}
    target_graph = _graph()
    manifest = _manifest(output, _object({"type": "string"}))
    with pytest.raises(template_activities.SnapshotUnavailableError, match="steps_reference"):
        _intake(target_graph, manifest)


@pytest.mark.parametrize(
    "text", ["{{ steps.producer.output.value }}", "prefix {{ steps.producer.output.value }}"]
)
def test_secret_list_items_are_not_promised_native_outputs(text: str) -> None:
    output = _object({"type": "array", "items": {"type": "string", "writeOnly": True}})
    manifest = _manifest(output, _object({"type": "array", "items": {"type": "string"}}))
    target_graph = _graph(text)
    with pytest.raises(template_activities.SnapshotUnavailableError, match="steps_reference"):
        _intake(target_graph, manifest)


def test_global_metadata_does_not_have_a_step_execution_phase() -> None:
    data = _graph().model_dump(mode="json", by_alias=True)
    data["launch_form"] = {
        "kind": "inline",
        "schema": {**_form(), "description": "{{ steps.producer.output.value }}"},
    }
    target_graph = Graph.model_validate(data)
    with pytest.raises(ValueError, match="/launch_form/schema/description: steps_reference"):
        step_binding_sites(target_graph)


def test_valid_backedge_does_not_remove_the_start_producer_dominator() -> None:
    data = _graph().model_dump(mode="json", by_alias=True)
    data["edges"] += [
        {"from": "consumer", "to": "producer", "when": "true"},
        {"from": "consumer", "to": None},
    ]
    _intake(
        Graph.model_validate(data),
        _manifest(_object({"type": "string"}), _object({"type": "string"})),
    )

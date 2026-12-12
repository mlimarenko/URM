"""Focused schema-guided resource input and intent transport behavior."""

from datetime import UTC, datetime
from types import SimpleNamespace
from typing import Any, cast
from unittest.mock import AsyncMock, MagicMock

import pytest
from pydantic import ValidationError
from temporalio import activity

from urm_worker import template_activities
from urm_worker.config import WorkerConfig
from urm_worker.expressions import ExpressionEngine
from urm_worker.graph import ActionNode, Graph
from urm_worker.plugins.resources import (
    ResourceCollectionTarget,
    ResourceObjectTarget,
    ResourceOperationIntent,
)
from urm_worker.template_activities import (
    _binding_property,
    _schema_is_secret,
    resolve_action_inputs,
)
from urm_worker.template_contract import (
    ActionPin,
    ExecuteActionInput,
    ExecuteActionResult,
    InlineFormOrigin,
    JournalStepOpen,
    PinnedExecutionManifest,
    TemplateRunRequest,
)


def test_map_binding_selects_only_literal_discriminator() -> None:
    schema = ResourceOperationIntent.model_json_schema()
    inputs = {"values": {"quota": {"kind": "integer", "value": "{{ form.quota }}"}}}
    leaf = _binding_property(
        schema, ("values", "quota", "value"), require_presence=False, instance=inputs
    )
    assert isinstance(leaf, dict)
    assert leaf["type"] == "integer"
    inputs["values"]["quota"]["kind"] = "{{ form.kind }}"
    with pytest.raises(ValueError, match="supported non-null objects"):
        _binding_property(
            schema, ("values", "quota", "value"), require_presence=False, instance=inputs
        )


def test_literal_string_list_destination_is_typed_and_output_index_is_closed() -> None:
    schema = ResourceOperationIntent.model_json_schema()
    inputs = {"values": {"login_names": {"kind": "string_list", "value": ["{{ form.login }}"]}}}
    path = ("values", "login_names", "value", "0")
    leaf = _binding_property(schema, path, require_presence=False, instance=inputs)
    assert isinstance(leaf, dict)
    assert leaf["type"] == "string"
    with pytest.raises(ValueError, match=r"binding|output"):
        _binding_property(schema, path, require_presence=True, instance=inputs)
    for index in ("01", "1", "{{ form.index }}"):
        with pytest.raises(ValueError, match="binding"):
            _binding_property(schema, (*path[:-1], index), require_presence=False, instance=inputs)


@pytest.mark.parametrize(
    ("target_type", "kind", "ref"),
    [
        (
            ResourceObjectTarget,
            "object",
            {
                "source_id": "e8153ce5-a769-469a-b377-428eb2a62905",
                "resource_type": "user",
                "external_id": "user-1",
            },
        ),
        (
            ResourceCollectionTarget,
            "collection",
            {"source_id": "e8153ce5-a769-469a-b377-428eb2a62905", "resource_type": "user"},
        ),
    ],
)
def test_target_requires_matching_discriminator(
    target_type: type[ResourceObjectTarget] | type[ResourceCollectionTarget],
    kind: str,
    ref: dict[str, str],
) -> None:
    assert target_type.model_validate({"kind": kind, "ref": ref}).kind == kind
    with pytest.raises(ValidationError):
        target_type.model_validate({"ref": ref})
    with pytest.raises(ValidationError):
        target_type.model_validate({"kind": "wrong", "ref": ref})


def test_secret_map_leaf_is_classified_and_dynamic_key_rejected() -> None:
    schema = ResourceOperationIntent.model_json_schema()
    inputs = {"secret_refs": {"password": "{{ form.password }}"}}
    leaf = _binding_property(
        schema, ("secret_refs", "password"), require_presence=False, instance=inputs
    )
    assert _schema_is_secret(leaf, schema) is True
    with pytest.raises(ValueError, match="binding keys must be literal"):
        _binding_property(
            schema, ("secret_refs", "{{ form.key }}"), require_presence=False, instance=inputs
        )


def _plan_launch_request(
    secret_expression: str, public_expression: str = "{{ form.count }}"
) -> TemplateRunRequest:
    launch = {
        "type": "object",
        "title": "Launch",
        "additionalProperties": False,
        "properties": {
            "password": {"type": "string", "title": "Password", "format": "password"},
            "count": {"type": "integer", "title": "Count"},
        },
        "required": ["password", "count"],
    }
    inputs = {
        "target": {
            "kind": "collection",
            "ref": {"source_id": "e8153ce5-a769-469a-b377-428eb2a62905", "resource_type": "user"},
        },
        "operation": "create",
        "required_guarantee": "create",
        "values": {"quota": {"kind": "integer", "value": public_expression}},
        "secret_refs": {"password": secret_expression},
    }
    body = {
        "schema_version": 1,
        "start": "plan",
        "nodes": [{"id": "plan", "type": "action", "action": "resource.plan", "inputs": inputs}],
        "edges": [{"from": "plan", "to": None}],
        "launch_form": {"kind": "inline", "schema": launch},
    }
    pin = ActionPin(
        name="resource.plan",
        package="fixture",
        content_digest="sha256:" + "a" * 64,
        inputs_schema=ResourceOperationIntent.model_json_schema(),
        outputs_schema={},
        form_check=False,
        undo=None,
    )
    return TemplateRunRequest(
        id="request",
        template_name="plan",
        template_revision=1,
        body=body,
        variables={"password": "secret://opaque", "count": 3},
        install_vars={"password": "public"},
        execution_manifest=PinnedExecutionManifest(
            actions=[pin],
            launch_form=launch,
            late_forms={},
            launch_form_origin=InlineFormOrigin(kind="inline"),
            late_form_origins={},
        ),
    )


def test_launch_intake_accepts_nested_secret_and_preserves_reference() -> None:
    request = _plan_launch_request("{{ form.password }}")
    graph = Graph.model_validate(request.body)
    variables = template_activities.validate_launch_variables(request, graph)
    assert isinstance(graph.nodes[0], ActionNode)
    rendered = ExpressionEngine(salt="run").render(
        graph.nodes[0].inputs, {"form": variables, "vars": request.install_vars}
    )
    normalized = ResourceOperationIntent.model_validate(rendered).model_dump(mode="json")
    assert normalized["secret_refs"]["password"] == request.variables["password"]
    assert normalized["values"]["quota"]["value"] == request.variables["count"]


def test_launch_intake_renders_literal_string_list_element() -> None:
    request = _plan_launch_request("{{ form.password }}")
    request.execution_manifest.launch_form["properties"]["login"] = {
        "type": "string",
        "title": "Login",
    }
    request.execution_manifest.launch_form["required"].append("login")
    request.variables = {**request.variables, "login": "alice"}
    request.body["nodes"][0]["inputs"]["values"]["login_names"] = {
        "kind": "string_list",
        "value": ["{{ form.login }}"],
    }
    graph = Graph.model_validate(request.body)
    variables = template_activities.validate_launch_variables(request, graph)
    assert isinstance(graph.nodes[0], ActionNode)
    rendered = ExpressionEngine(salt="run").render(graph.nodes[0].inputs, {"form": variables})
    intent = ResourceOperationIntent.model_validate(rendered)
    assert intent.model_dump(mode="json")["values"]["login_names"]["value"] == ["alice"]


@pytest.mark.asyncio
async def test_pending_drain_starts_plan_with_opaque_form_reference(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    request = _plan_launch_request("{{ form.password }}")
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "test-only")
    monkeypatch.setattr(
        template_activities, "list_pending_template_runs", AsyncMock(return_value=[request])
    )
    monkeypatch.setattr(template_activities, "mark_template_run_started", AsyncMock())
    finish = AsyncMock()
    monkeypatch.setattr(template_activities, "mark_template_run_finished", finish)
    client = MagicMock()
    client.start_workflow = AsyncMock(return_value=SimpleNamespace(result_run_id="run-test"))
    result = await template_activities.start_pending_template_runs(
        client, WorkerConfig(health_listen="127.0.0.1:0")
    )
    assert result.started == 1
    assert result.failed == 0
    finish.assert_not_awaited()
    prepared = client.start_workflow.call_args.args[1]
    assert prepared.variables == request.variables
    assert prepared.variables["password"] == "secret://opaque"


@pytest.mark.parametrize("invalid", ["dynamic", "ambiguous"])
def test_launch_intake_rejects_unclassifiable_nested_destinations(invalid: str) -> None:
    request = _plan_launch_request("{{ form.password }}")
    if invalid == "dynamic":
        request.body["nodes"][0]["inputs"]["secret_refs"] = {
            "{{ form.count }}": "{{ form.password }}"
        }
    else:
        request.execution_manifest.actions[0].inputs_schema["properties"]["secret_refs"][
            "patternProperties"
        ][".*"] = {"type": "string", "format": "urm-secret-ref"}
    graph_value = Graph.model_validate(request.body)
    with pytest.raises(template_activities.SnapshotUnavailableError, match="secret usage"):
        template_activities.validate_launch_variables(request, graph_value)


@pytest.mark.parametrize(
    ("secret_expression", "public_expression"),
    [
        ("prefix {{ form.password }}", "{{ form.count }}"),
        ("{{ vars.password }}", "{{ form.count }}"),
        ("{{ form.password }}", "{{ form.password }}"),
        ("plaintext", "{{ form.count }}"),
        ("{{ 'plaintext' }}", "{{ form.count }}"),
    ],
)
def test_launch_intake_rejects_secret_leaks_and_runtime_provenance(
    secret_expression: str, public_expression: str
) -> None:
    request = _plan_launch_request(secret_expression, public_expression)
    graph_value = Graph.model_validate(request.body)
    with pytest.raises(template_activities.SnapshotUnavailableError, match="secret usage"):
        template_activities.validate_launch_variables(request, graph_value)


@pytest.mark.asyncio
async def test_typed_rendered_intent_retains_opaque_reference() -> None:
    quota = 42
    body = {
        "target": {
            "kind": "collection",
            "ref": {"source_id": "e8153ce5-a769-469a-b377-428eb2a62905", "resource_type": "user"},
        },
        "operation": "create",
        "required_guarantee": "create",
        "values": {
            "quota": {"kind": "integer", "value": "{{ form.quota }}"},
            "enabled": {"kind": "boolean", "value": "{{ vars.enabled }}"},
        },
        "secret_refs": {"password": "{{ form.password }}"},
    }
    rendered = ExpressionEngine(salt="run").render(
        body, {"form": {"quota": quota, "password": "secret://opaque"}, "vars": {"enabled": True}}
    )
    assert isinstance(rendered, dict)
    resolved = await resolve_action_inputs(rendered, resolve_source=None, secret_resolver=None)
    intent = ResourceOperationIntent.model_validate(resolved).model_dump(mode="json")
    assert intent["values"]["quota"]["value"] == quota
    assert intent["values"]["enabled"]["value"] is True
    assert intent["secret_refs"]["password"] == "secret://opaque"


def test_nullable_consumer_object_narrows_only_for_a_literal_container() -> None:
    """`destination: ResourceDestination | null` принимает авторский объект."""
    schema = ResourceOperationIntent.model_json_schema()
    container = {"parent": {"source_id": "{{ steps.resolve.output.source_id }}"}, "name": "jdoe"}
    leaf = _binding_property(
        schema,
        ("destination", "parent", "source_id"),
        require_presence=False,
        instance={"destination": container},
    )
    assert isinstance(leaf, dict)
    assert leaf["type"] == "string"
    with pytest.raises(ValueError, match="supported non-null objects"):
        _binding_property(
            schema,
            ("destination", "parent", "source_id"),
            require_presence=False,
            instance={"destination": "{{ form.destination }}"},
        )


def test_nullable_producer_output_stays_refused_without_instance() -> None:
    """Выход шага с `object | null` не получает доказательства non-null."""
    schema = {
        "type": "object",
        "required": ["plan"],
        "properties": {
            "plan": {"anyOf": [{"$ref": "#/$defs/Plan"}, {"type": "null"}], "default": None},
        },
        "$defs": {"Plan": {"type": "object", "properties": {"id": {"type": "string"}}}},
    }
    with pytest.raises(ValueError, match="supported non-null objects"):
        _binding_property(schema, ("plan", "id"), require_presence=True)


def test_ambiguous_object_union_is_not_narrowed() -> None:
    schema = {
        "type": "object",
        "properties": {
            "destination": {
                "anyOf": [
                    {"type": "object", "properties": {"a": {"type": "string"}}},
                    {"type": "object", "properties": {"b": {"type": "string"}}},
                ]
            }
        },
    }
    with pytest.raises(ValueError, match="supported non-null objects"):
        _binding_property(
            schema,
            ("destination", "a"),
            require_presence=False,
            instance={"destination": {"a": "x"}},
        )


def test_ambiguous_pattern_properties_are_refused() -> None:
    schema = {
        "type": "object",
        "patternProperties": {"^a": {"type": "string"}, "a$": {"type": "string"}},
    }
    with pytest.raises(ValueError, match="ambiguous"):
        _binding_property(schema, ("a",), require_presence=False, instance={"a": "x"})


@pytest.mark.parametrize(
    ("values", "refs"),
    [
        ({}, {"password": "not-a-reference"}),
        ({}, {"password": "prefix secret://opaque"}),
        ({"quota": {"kind": "integer", "value": {"nested": 1}}}, {}),
    ],
)
def test_invalid_intent_leaves_are_rejected(values: dict[str, Any], refs: dict[str, Any]) -> None:
    with pytest.raises(ValueError, match="validation error"):
        ResourceOperationIntent.model_validate(
            {
                "target": {
                    "kind": "collection",
                    "ref": {
                        "source_id": "e8153ce5-a769-469a-b377-428eb2a62905",
                        "resource_type": "user",
                    },
                },
                "operation": "create",
                "required_guarantee": "create",
                "values": values,
                "secret_refs": refs,
            }
        )


@pytest.mark.asyncio
async def test_plan_records_normalized_intent_before_callback(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    intent = {
        "target": {
            "kind": "collection",
            "ref": {"source_id": "e8153ce5-a769-469a-b377-428eb2a62905", "resource_type": "user"},
        },
        "operation": "create",
        "required_guarantee": "create",
        "secret_refs": {"password": "secret://opaque"},
    }
    pin = ActionPin(
        name="resource.plan",
        package="test",
        content_digest="sha256:" + "a" * 64,
        inputs_schema=ResourceOperationIntent.model_json_schema(),
        outputs_schema={},
        form_check=False,
        undo=None,
    )
    action = ExecuteActionInput(
        action="resource.plan", node_id="plan", occurrence=2, inputs=intent, max_attempts=1, pin=pin
    )
    opened: list[JournalStepOpen] = []

    async def open_step(_run: str, payload: JournalStepOpen, **_kwargs: object) -> object:
        opened.append(payload)
        return SimpleNamespace(step_id="step", next_seq=1, next_invocation=1, artifact_bytes=0)

    async def invoke(*_args: object, **_kwargs: object) -> ExecuteActionResult:
        assert opened
        return ExecuteActionResult(detail="ok", outputs={})

    async def close(*_args: object, **_kwargs: object) -> None:
        return None

    monkeypatch.setattr(template_activities, "open_journal_step", open_step)
    monkeypatch.setattr(template_activities, "_invoke_action", invoke)
    monkeypatch.setattr(template_activities, "_close_attempt_quietly", close)
    await template_activities._journaled_action(
        action,
        info=cast(
            activity.Info, SimpleNamespace(workflow_run_id="run", started_time=datetime.now(UTC))
        ),
        attempt=1,
        max_attempts=1,
        api_url="http://api",
        internal_token="test",
        phase="execution",
    )
    assert opened[0].accepted_inputs == ResourceOperationIntent.model_validate(intent).model_dump(
        mode="json"
    )
    assert opened[0].occurrence == action.occurrence

"""Publication-owned launch forms and references-only secret intake."""

import json
from functools import partial
from pathlib import Path
from types import SimpleNamespace
from typing import Any, cast
from unittest.mock import AsyncMock, MagicMock

import pytest
from execution_fixtures import pin_for_spec
from pydantic import BaseModel, ValidationError

from urm_worker import template_activities
from urm_worker.config import WorkerConfig
from urm_worker.dry_run import run_dry_run
from urm_worker.expressions import ExpressionEngine
from urm_worker.graph import Graph
from urm_worker.plugins import ActionContext, ActionSpec
from urm_worker.plugins.resources import ResourceOperationIntent
from urm_worker.run_contract import DryRunResult
from urm_worker.sync_contract import SourceRecord
from urm_worker.template_contract import (
    ActionExecutable,
    ActionPin,
    FormValue,
    InlineFormOrigin,
    LaunchFormSchema,
    PinnedExecutionManifest,
    TemplateRunRequest,
    validate_execution_manifest,
)


def _schema(properties: dict[str, Any], required: list[str] | None = None) -> LaunchFormSchema:
    return LaunchFormSchema.model_validate(
        {
            "type": "object",
            "title": "Launch",
            "properties": properties,
            "required": required or [],
            "additionalProperties": False,
        }
    )


@pytest.mark.asyncio
async def test_source_uuid_form_to_action_binding(monkeypatch: pytest.MonkeyPatch) -> None:
    source_id = "11111111-1111-4111-8111-111111111111"
    config = {"base_dn": "dc=example,dc=com"}
    sources = [
        SourceRecord(id=source_id, name="corp-directory", kind="directory.ldap", config=config)
    ]
    monkeypatch.setattr(template_activities, "list_sources", AsyncMock(return_value=sources))
    schema = _schema(
        {"source": {"type": "string", "title": "Source", "x-urm-source-kind": "directory.*"}},
        ["source"],
    )
    accepted = schema.validate_variables({"source": source_id})
    engine = ExpressionEngine(salt="test")
    rendered = engine.render({"source": "{{ form.source }}"}, {"form": accepted})
    assert isinstance(rendered, dict)
    resolver = template_activities._source_config_resolver(
        api_url="http://api", internal_token="test"
    )
    inputs = await template_activities.resolve_action_inputs(
        rendered, resolve_source=resolver, secret_resolver=None
    )

    class SourceConfig(BaseModel):
        base_dn: str

    assert SourceConfig.model_validate(inputs["source"]).base_dn == config["base_dn"]
    intent = engine.render(
        {
            "target": {
                "kind": "collection",
                "ref": {"source_id": "{{ form.source }}", "resource_type": "user"},
            },
            "operation": "create",
            "required_guarantee": "create",
        },
        {"form": accepted},
    )
    assert str(ResourceOperationIntent.model_validate(intent).target.ref.source_id) == source_id
    for bad in ("corp-directory", "22222222-2222-4222-8222-222222222222"):
        with pytest.raises(RuntimeError):
            await resolver(bad)
    with pytest.raises(ValueError, match="source value must be a UUID"):
        schema.validate_variables({"source": "corp-directory"})
    invalid_schema = schema.model_dump(by_alias=True, exclude_unset=True)
    invalid_schema["properties"]["source"]["default"] = "corp-directory"
    with pytest.raises(ValueError, match="source value must be a UUID"):
        LaunchFormSchema.model_validate(invalid_schema)


@pytest.mark.parametrize(
    ("name", "metadata"),
    [
        ("source", {}),
        ("mail_source", {}),
        ("target", {"x-urm-source-kind": "mail.*"}),
    ],
)
def test_source_uuid_defaults_and_inputs_share_the_picker_contract(
    name: str, metadata: dict[str, Any]
) -> None:
    source_id = "11111111-1111-4111-8111-111111111111"
    schema = _schema(
        {name: {"type": "string", "title": "Source", "default": source_id, **metadata}}
    )
    assert schema.validate_variables({}) == {name: source_id}
    assert schema.validate_variables({name: source_id}) == {name: source_id}
    with pytest.raises(ValueError, match="source value must be a UUID"):
        schema.validate_variables({name: "corp-mail"})


@pytest.mark.parametrize("kind", [" mail.*", "mail.* ", "Mail.*", "mail..smtp", "*", "a" * 101])
def test_source_kind_metadata_is_not_silently_reinterpreted(kind: str) -> None:
    with pytest.raises(ValueError, match=r"invalid source kind|at most 100 characters"):
        _schema({"target": {"type": "string", "title": "Source", "x-urm-source-kind": kind}})


def test_managed_group_requires_a_keycloak_source() -> None:
    source = {"type": "string", "title": "Source", "x-urm-source-kind": "idp.keycloak"}
    group = {
        "type": "string",
        "title": "Group",
        "format": "urm-group-id",
        "x-urm-managed-group-source": "source",
    }
    schema = _schema({"source": source, "group": group}, ["source"])
    assert schema.properties["group"].managed_group_source == "source"
    with pytest.raises(ValidationError):
        _schema({"source": source, "group": group})
    with pytest.raises(ValidationError):
        _schema(
            {"source": {**source, "x-urm-source-kind": "mail.stalwart"}, "group": group}, ["source"]
        )
    with pytest.raises(ValidationError):
        _schema({"source": source, "group": {**group, "format": "urm-person-id"}}, ["source"])


def test_expression_preserves_false_and_zero() -> None:
    engine = ExpressionEngine(salt="test")
    context = {"form": {"enabled": False, "count": 0}}
    assert engine.render("{{ form.enabled }}", context) is False
    assert engine.render("{{ form.count }}", context) == 0
    assert engine.condition("form.enabled", context) is False
    with pytest.raises(ValueError, match="bool"):
        engine.condition("form.count", context)


@pytest.mark.parametrize("source_name", ["directory_source", "z_source"])
@pytest.mark.parametrize(
    ("role", "mapping", "accepted"),
    [
        ({"type": "string", "title": "Role", "enum": ["employee"]}, "employee", True),
        ({"type": "string", "title": "Role", "enum": ["employee"]}, "ad", False),
        (None, "ad", False),
        ({"type": "string", "title": "Role"}, "ad", False),
    ],
)
def test_role_groups_use_only_the_declared_role_enum(
    source_name: str, role: dict[str, Any] | None, mapping: str, accepted: bool
) -> None:
    properties = {
        source_name: {"type": "string", "title": "Source", "enum": ["ad"]},
        "group_id": {
            "type": "string",
            "title": "Group",
            "x-urm-role-groups": {mapping: "CN=staff"},
        },
    }
    if role is not None:
        properties["role"] = role
    if accepted:
        _schema(properties)
    else:
        with pytest.raises(ValidationError, match="role_groups_role"):
            _schema(properties)


def test_read_only_metadata_is_typed_and_never_exposes_a_secret() -> None:
    schema = _schema({"target": {"type": "string", "title": "Target", "readOnly": True}})
    assert schema.validate_variables({"target": "observed"}) == {"target": "observed"}
    for field in [
        {"type": "string", "title": "Target", "readOnly": "true"},
        {"type": "string", "title": "Target", "readOnly": True, "writeOnly": True},
        {"type": "string", "title": "Target", "readOnly": True, "format": "password"},
    ]:
        with pytest.raises(ValidationError):
            _schema({"target": field})


@pytest.mark.parametrize(
    "case",
    json.loads((Path(__file__).parent / "fixtures/form_visibility.json").read_text())["cases"],
    ids=lambda case: case["name"],
)
def test_shared_form_visibility(case: dict[str, Any]) -> None:
    if not case["valid"]:
        with pytest.raises(ValidationError):
            LaunchFormSchema.model_validate(case["schema"])
        return
    schema = LaunchFormSchema.model_validate(case["schema"])
    for answer in case["answers"]:
        if answer.get("error"):
            with pytest.raises(ValueError, match=r"hidden|visibility_numeric_range|secret"):
                schema.validate_variables(answer["input"])
        else:
            assert schema.validate_variables(answer["input"]) == answer["accepted"]


def test_visibility_uses_fixed_expression_and_literal_as_data() -> None:
    text = '" or True or "'
    schema = _schema(
        {
            "controller": {"type": "string", "title": "Controller"},
            "target": {
                "type": "string",
                "title": "Target",
                "default": "visible",
                "x-urm-visible-if": {"field": "controller", "operator": "==", "literal": text},
            },
        }
    )
    assert schema.validate_variables({"controller": text}) == {
        "controller": text,
        "target": "visible",
    }
    assert schema.validate_variables({"controller": "other"}) == {"controller": "other"}


def test_late_answer_intake_applies_visibility_defaults_and_rejects_hidden_keys() -> None:
    schema = _schema(
        {
            "gate": {"type": "boolean", "title": "Gate", "default": False},
            "target": {
                "type": "string",
                "title": "Target",
                "default": "visible",
                "x-urm-visible-if": {"field": "gate", "operator": "==", "literal": True},
            },
        },
        ["target"],
    )
    state = {
        "wait_id": "wait",
        "revision": 1,
        "delivery_revision": 1,
        "temporal_workflow_id": "workflow",
        "temporal_run_id": "run",
        "status": "submitted",
        "schema": schema.model_dump(by_alias=True, exclude_none=True),
        "values": {},
    }
    assert template_activities._RunFormState.model_validate(state).values == {"gate": False}
    state["values"] = {"gate": True}
    assert template_activities._RunFormState.model_validate(state).values == {
        "gate": True,
        "target": "visible",
    }
    state["values"] = {"target": "hidden"}
    with pytest.raises(ValidationError, match="hidden"):
        template_activities._RunFormState.model_validate(state)


def test_visible_secret_intake_still_requires_api_minted_reference() -> None:
    schema = _schema(
        {
            "gate": {"type": "boolean", "title": "Gate", "default": False},
            "token": {
                "type": "string",
                "title": "Token",
                "format": "password",
                "minLength": 4,
                "x-urm-visible-if": {"field": "gate", "operator": "==", "literal": True},
            },
        },
        ["token"],
    )
    assert schema.validate_variables({}) == {"gate": False}
    assert schema.validate_variables({"gate": True, "token": "secret://test-only"}) == {
        "gate": True,
        "token": "secret://test-only",
    }
    with pytest.raises(ValueError, match="requires a secret reference"):
        schema.validate_variables({"gate": True, "token": "plaintext"})
    with pytest.raises(ValueError, match="hidden"):
        schema.validate_variables({"token": "secret://test-only"})


def test_late_manifest_pins_roundtrip_and_required_metadata() -> None:
    schema = _schema({}).model_dump(by_alias=True, exclude_none=True)
    with pytest.raises(ValidationError, match="late_forms"):
        PinnedExecutionManifest.model_validate(
            {"state": "pinned", "actions": [], "launch_form": schema}
        )
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "ask",
            "nodes": [
                {"id": "ask", "type": "form", "form": {"kind": "inline", "schema": schema}},
            ],
            "edges": [{"from": "ask", "to": None}],
        }
    )
    late_form_manifest = PinnedExecutionManifest(
        actions=[],
        launch_form=schema,
        late_forms={},
        launch_form_origin=InlineFormOrigin(kind="inline"),
        late_form_origins={},
    )
    with pytest.raises(ValueError, match="Frozen late forms"):
        validate_execution_manifest(graph, late_form_manifest)
    pinned = PinnedExecutionManifest(
        actions=[],
        launch_form=schema,
        late_forms={"ask": schema},
        launch_form_origin=InlineFormOrigin(kind="inline"),
        late_form_origins={"ask": InlineFormOrigin(kind="inline")},
    )
    validate_execution_manifest(graph, pinned)
    decoded = PinnedExecutionManifest.model_validate_json(pinned.model_dump_json())
    assert decoded.late_forms == {"ask": schema}
    decoded.late_forms["ask"] = {**schema, "title": "Different"}
    with pytest.raises(ValueError, match="does not match inline"):
        validate_execution_manifest(graph, decoded)


def test_typed_defaults_and_bounds() -> None:
    schema = _schema(
        {
            "enabled": {"type": "boolean", "title": "Enabled", "default": False},
            "count": {
                "type": "integer",
                "title": "Count",
                "default": 0,
                "minimum": 0,
                "maximum": 2,
            },
        },
        ["enabled", "count"],
    )
    assert schema.validate_variables({}) == {"enabled": False, "count": 0}
    assert schema.validate_variables({"count": 2}) == {"enabled": False, "count": 2}
    with pytest.raises(ValueError, match="bounds"):
        schema.validate_variables({"count": 3})


def test_false_writeonly_and_exact_integer_bounds_match_api_subset() -> None:
    boundary = 9007199254740993
    schema = _schema(
        {
            "enabled": {"type": "boolean", "title": "Enabled", "writeOnly": False},
            "count": {"type": "integer", "title": "Count", "minimum": boundary},
        }
    )
    assert schema.validate_variables({"enabled": False, "count": boundary}) == {
        "enabled": False,
        "count": boundary,
    }
    with pytest.raises(ValueError, match="bounds"):
        schema.validate_variables({"count": boundary - 1})


def test_compact_schema_size_limit_matches_api() -> None:
    schema: dict[str, Any] = {
        "type": "object",
        "title": "Launch",
        "properties": {"value": {"type": "string", "title": "Value", "enum": [""]}},
        "required": [],
        "additionalProperties": False,
    }
    size = len(json.dumps(schema, ensure_ascii=False, separators=(",", ":")).encode())
    schema["properties"]["value"]["enum"] = ["a" * (65536 - size)]
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "solo",
            "nodes": [{"id": "solo", "type": "set", "values": {}}],
            "edges": [],
        }
    )
    validate_execution_manifest(
        graph,
        PinnedExecutionManifest(
            actions=[],
            launch_form=schema,
            late_forms={},
            launch_form_origin=InlineFormOrigin(kind="inline"),
            late_form_origins={},
        ),
    )
    schema["properties"]["value"]["enum"][0] += "a"
    oversized_manifest = PinnedExecutionManifest(
        actions=[],
        launch_form=schema,
        late_forms={},
        launch_form_origin=InlineFormOrigin(kind="inline"),
        late_form_origins={},
    )
    with pytest.raises(ValueError, match="64 KiB"):
        validate_execution_manifest(graph, oversized_manifest)


@pytest.mark.parametrize("value", [None, {}, float("nan"), float("inf")])
def test_variables_refuse_non_flat_or_non_finite_values(value: object) -> None:
    with pytest.raises(ValidationError):
        TemplateRunRequest.model_validate(
            {
                "id": "r",
                "template_name": "p",
                "template_revision": 1,
                "body": {},
                "install_vars": {},
                "variables": {"value": value},
            }
        )


def test_variables_accept_flat_string_lists() -> None:
    request = TemplateRunRequest.model_validate(
        {
            "id": "r",
            "template_name": "p",
            "template_revision": 1,
            "body": {},
            "install_vars": {},
            "variables": {"value": ["a", "b"]},
            "execution_manifest": {
                "state": "pinned",
                "actions": [],
                "launch_form": _schema({}).model_dump(by_alias=True, exclude_none=True),
                "late_forms": {},
                "launch_form_origin": {"kind": "inline"},
                "late_form_origins": {},
            },
        }
    )

    assert request.variables["value"] == ["a", "b"]


@pytest.mark.parametrize("marker", [{"format": "password"}, {"writeOnly": True}])
def test_unused_secret_is_classified_by_schema(marker: dict[str, Any]) -> None:
    schema = _schema({"opaque": {"type": "string", "title": "Opaque", **marker}})
    assert schema.validate_variables({"opaque": "secret://launch-value"}) == {
        "opaque": "secret://launch-value"
    }
    with pytest.raises(ValueError, match="requires a secret reference"):
        schema.validate_variables({"opaque": "not-a-real-secret"})


@pytest.mark.parametrize(
    ("property_", "value"),
    [
        ({"type": "string", "format": "email"}, "bad"),
        ({"type": "string", "format": "date"}, "2026-02-30"),
        ({"type": "string", "enum": ["a", "b"]}, "c"),
        ({"type": "string", "minLength": 2}, "a"),
        ({"type": "string", "maxLength": 2}, "abc"),
        ({"type": "integer"}, 0.5),
        ({"type": "number"}, True),
        ({"type": "string"}, "secret://launch/value"),
    ],
)
def test_invalid_values(property_: dict[str, Any], value: FormValue) -> None:
    schema = _schema({"value": {"title": "Value", **property_}})
    with pytest.raises(ValueError, match=r"form|enum|bounds|reference"):
        schema.validate_variables({"value": value})
    with pytest.raises(ValidationError):
        _schema({"value": {"title": "Value", **property_, "default": value}})


@pytest.mark.parametrize("name", ["é", "aé", "aЖ", "a١", "a\N{COMBINING ACUTE ACCENT}"])
def test_property_names_remain_ascii_only(name: str) -> None:
    with pytest.raises(ValidationError, match="invalid form property names"):
        _schema({name: {"type": "string", "title": "Value"}})


def test_property_names_accept_ascii_letters_digits_and_underscores() -> None:
    schema = _schema({"_Ascii09_name": {"type": "string", "title": "Value"}})
    assert schema.validate_variables({"_Ascii09_name": "value"}) == {"_Ascii09_name": "value"}


def test_required_unknown_and_unsupported_constraints() -> None:
    schema = _schema({"value": {"type": "string", "title": "Value"}}, ["value"])
    with pytest.raises(ValueError, match="required"):
        schema.validate_variables({})
    with pytest.raises(ValueError, match="unknown"):
        schema.validate_variables({"value": "v", "extra": "e"})
    with pytest.raises(ValidationError):
        _schema({"value": {"type": "string", "title": "Value", "pattern": "x"}})


def _request_with_secret(node: dict[str, Any], *, secret_target: bool = True) -> TemplateRunRequest:
    schema = {
        "type": "object",
        "title": "Launch",
        "properties": {
            "opaque": {"type": "string", "title": "Opaque", "writeOnly": True},
            "normal": {"type": "string", "title": "Normal"},
        },
        "required": [],
        "additionalProperties": False,
    }
    actions = []
    if node["type"] == "action":
        actions = [
            ActionPin(
                name="test.consume",
                package="tests",
                content_digest="sha256:" + "a" * 64,
                inputs_schema={
                    "type": "object",
                    "properties": {"value": {"type": "string", "writeOnly": secret_target}},
                },
                outputs_schema={},
                form_check=False,
                undo=None,
            )
        ]
    return TemplateRunRequest(
        id="r",
        template_name="p",
        template_revision=1,
        body={
            "schema_version": 1,
            "launch_form": {"kind": "inline", "schema": schema},
            "start": "n",
            "nodes": [node],
            "edges": (
                [
                    {"from": "n", "to": None, "when": "form.opaque"},
                    {"from": "n", "to": None},
                ]
                if node["type"] == "condition"
                else [{"from": "n", "to": None}]
            ),
        },
        variables={"opaque": "secret://launch-value"},
        install_vars={},
        execution_manifest=PinnedExecutionManifest(
            actions=actions,
            launch_form=schema,
            late_forms={},
            launch_form_origin=InlineFormOrigin(kind="inline"),
            late_form_origins={},
        ),
    )


def test_direct_secret_input_is_allowed() -> None:
    request = _request_with_secret(
        {
            "id": "n",
            "type": "action",
            "action": "test.consume",
            "inputs": {"value": "{{ form.opaque }}"},
        }
    )
    assert (
        template_activities.validate_launch_variables(request, Graph.model_validate(request.body))
        == request.variables
    )


def test_unassigned_vars_read_is_not_an_undeclared_launch_field() -> None:
    request = _request_with_secret(
        {"id": "n", "type": "set", "values": {"copy": "{{ vars.domain }}"}}
    )
    assert isinstance(request.execution_manifest, PinnedExecutionManifest)
    schema = request.execution_manifest.launch_form
    assert schema is not None
    del schema["properties"]["opaque"]
    request.body["launch_form"]["schema"] = schema
    request.variables = {"normal": "value"}
    graph = Graph.model_validate(request.body)

    assert template_activities.validate_launch_variables(request, graph) == {"normal": "value"}


def test_secret_form_value_cannot_escape_through_an_assigned_vars_alias() -> None:
    request = _request_with_secret(
        {
            "id": "n",
            "type": "action",
            "action": "test.consume",
            "inputs": {"value": "{{ vars.alias }}"},
        }
    )
    request.body["start"] = "copy"
    request.body["nodes"].insert(
        0, {"id": "copy", "type": "set", "values": {"alias": "{{ form.opaque }}"}}
    )
    request.body["edges"] = [
        {"from": "copy", "to": "n"},
        {"from": "n", "to": None},
    ]
    graph = Graph.model_validate(request.body)

    with pytest.raises(template_activities.SnapshotUnavailableError, match="secret usage"):
        template_activities.validate_launch_variables(request, graph)


@pytest.mark.asyncio
@pytest.mark.parametrize("dry_run", [False, True])
@pytest.mark.parametrize("normal_field", [False, True])
async def test_root_secret_action_input_intake(
    monkeypatch: pytest.MonkeyPatch,
    *,
    dry_run: bool,
    normal_field: bool,
) -> None:
    class Input(BaseModel):
        model_config = {"json_schema_extra": {"writeOnly": True}}
        value: str

    class Output(BaseModel):
        ok: bool

    async def handler(_ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
        raise AssertionError("dry intake must not invoke external action")

    spec = ActionSpec(
        name="test.consume",
        inputs=Input,
        outputs=Output,
        handler=handler,
        example_output={"ok": True},
    )
    pin = pin_for_spec(spec)
    field = "normal" if normal_field else "opaque"
    request = _request_with_secret(
        {
            "id": "n",
            "type": "action",
            "action": spec.name,
            "inputs": {"value": "{{ form." + field + " }}"},
        }
    )
    assert isinstance(request.execution_manifest, PinnedExecutionManifest)
    request.execution_manifest.actions = [pin]
    request.dry_run = dry_run
    request.temporal_run_id = "dry-run-test" if dry_run else None
    if normal_field:
        request.variables = {**request.variables, "normal": "ordinary-value"}
    graph = Graph.model_validate(request.body)
    snapshot = template_activities.build_snapshot(
        graph,
        template_run_request_id=request.id,
        execution_manifest=request.execution_manifest,
    )
    assert isinstance(snapshot.execution_manifest, PinnedExecutionManifest)
    assert snapshot.execution_manifest.actions[0].inputs_schema["writeOnly"] is True

    def find(name: str, *, expected: ActionExecutable | None = None) -> ActionSpec:
        assert name == spec.name
        assert expected == pin
        return spec

    plan = AsyncMock(wraps=partial(run_dry_run, find_action=find))
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "test-only")
    monkeypatch.setattr(
        template_activities, "list_pending_template_runs", AsyncMock(return_value=[request])
    )
    monkeypatch.setattr(template_activities, "run_dry_run", plan)
    freeze = AsyncMock(side_effect=_freeze_proposal)
    monkeypatch.setattr(template_activities, "freeze_dry_run_result", freeze)
    for name in (
        "mark_template_run_started",
        "mark_template_run_finished",
        "report_run",
        "report_run_steps",
    ):
        monkeypatch.setattr(template_activities, name, AsyncMock())
    client = MagicMock()
    client.start_workflow = AsyncMock(return_value=SimpleNamespace(result_run_id="run-test"))
    result = await template_activities.start_pending_template_runs(
        client,
        WorkerConfig(health_listen="127.0.0.1:0"),
    )
    if normal_field:
        assert result.failed == 1
        client.start_workflow.assert_not_called()
        plan.assert_not_awaited()
    else:
        assert result.started == 1
        call = plan.call_args if dry_run else client.start_workflow.call_args
        assert call is not None
        prepared = call.args[0] if dry_run else call.args[1]
        assert prepared.variables["opaque"] == request.variables["opaque"]
        assert prepared.variables["opaque"].startswith("secret://")
    if dry_run:
        proposal = freeze.call_args.args[1]
        if normal_field:
            assert proposal.run.status == "failed"
            assert proposal.steps.steps == []
        else:
            assert proposal.run.status == "succeeded"
            assert proposal.steps.steps[0].inputs == {"value": "[redacted]"}


@pytest.mark.parametrize(
    "node",
    [
        {"id": "n", "type": "set", "values": {"copy": "{{ form.opaque }}"}},
        {"id": "n", "type": "condition"},
        {"id": "n", "type": "set", "values": {"copy": "secret://launch-value"}},
        {"id": "n", "type": "wait", "until": "{{ form.opaque }}"},
        {"id": "n", "type": "approval", "assignees": "{{ form.opaque }}"},
        {
            "id": "n",
            "type": "subflow",
            "template": "child",
            "inputs": {"value": "{{ form.opaque }}"},
        },
        {
            "id": "n",
            "type": "subflow",
            "template": "child",
            "inputs": {"value": "{{ form.normal }}"},
        },
        {
            "id": "n",
            "type": "action",
            "action": "test.consume",
            "inputs": {"value": {"nested": "{{ form.opaque }}"}},
        },
        {
            "id": "n",
            "type": "action",
            "action": "test.consume",
            "inputs": {"value": "{{ form.opaque.child }}"},
        },
        {
            "id": "n",
            "type": "action",
            "action": "test.consume",
            "inputs": {"value": "{{ form.opaque | lower }}"},
        },
        {
            "id": "n",
            "type": "action",
            "action": "test.consume",
            "inputs": {"value": "prefix {{ form.opaque }}"},
        },
        {
            "id": "n",
            "type": "action",
            "action": "test.consume",
            "inputs": {"value": "{{ form[form.normal] }}"},
        },
        {"id": "n", "type": "action", "action": "test.consume", "inputs": {"value": "{{ form }}"}},
    ],
)
def test_secret_cannot_escape_through_expressions(node: dict[str, Any]) -> None:
    request = _request_with_secret(node)
    graph = Graph.model_validate(request.body)
    with pytest.raises(template_activities.SnapshotUnavailableError, match="secret usage"):
        template_activities.validate_launch_variables(request, graph)


def test_secret_cannot_target_a_normal_action_input() -> None:
    request = _request_with_secret(
        {
            "id": "n",
            "type": "action",
            "action": "test.consume",
            "inputs": {"value": "{{ form.opaque }}"},
        },
        secret_target=False,
    )
    graph = Graph.model_validate(request.body)
    with pytest.raises(template_activities.SnapshotUnavailableError, match="secret usage"):
        template_activities.validate_launch_variables(request, graph)


@pytest.mark.parametrize(
    "text",
    [
        "{{ form.unknown }}",
        "{{ form[form.normal] }}",
        "{{ vars }}",
        "{{ form.normal.child }}",
        "{{ form.get('normal') }}",
        "{{ form.normal + }}",
    ],
)
def test_undeclared_dynamic_and_nested_reads_fail_even_without_secret_fields(text: str) -> None:
    request = _request_with_secret({"id": "n", "type": "set", "values": {"copy": text}})
    assert isinstance(request.execution_manifest, PinnedExecutionManifest)
    schema = request.execution_manifest.launch_form
    assert schema is not None
    del schema["properties"]["opaque"]
    request.body["launch_form"]["schema"] = schema
    request.variables = {"normal": "value"}
    graph = Graph.model_validate(request.body)
    with pytest.raises(template_activities.SnapshotUnavailableError, match="secret usage"):
        template_activities.validate_launch_variables(request, graph)


@pytest.mark.asyncio
@pytest.mark.parametrize("dry_run", [False, True])
async def test_missing_launch_metadata_never_enters_intake(
    monkeypatch: pytest.MonkeyPatch, dry_run: bool
) -> None:
    request = _request_with_secret({"id": "n", "type": "set", "values": {}})
    request.body.pop("launch_form")
    request.dry_run = dry_run
    request.temporal_run_id = "dry-run-test" if dry_run else None
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "test-only")
    monkeypatch.setattr(
        template_activities, "list_pending_template_runs", AsyncMock(return_value=[request])
    )
    finish = AsyncMock()
    monkeypatch.setattr(template_activities, "mark_template_run_finished", finish)
    report = AsyncMock()
    steps = AsyncMock()
    plan = AsyncMock(wraps=run_dry_run)
    freeze = AsyncMock(side_effect=_freeze_proposal)
    monkeypatch.setattr(template_activities, "report_run", report)
    monkeypatch.setattr(template_activities, "report_run_steps", steps)
    monkeypatch.setattr(template_activities, "run_dry_run", plan)
    monkeypatch.setattr(template_activities, "freeze_dry_run_result", freeze)
    client = MagicMock()
    client.start_workflow = AsyncMock()
    result = await template_activities.start_pending_template_runs(
        client, WorkerConfig(health_listen="127.0.0.1:0")
    )
    assert result.failed == 1
    client.start_workflow.assert_not_called()
    finish.assert_awaited_once()
    plan.assert_not_awaited()
    if dry_run:
        freeze.assert_awaited_once()
        proposal = freeze.call_args.args[1]
        assert proposal.run.status == "failed"
        assert proposal.steps.steps == []
        report.assert_awaited_once_with(
            proposal.run, api_url="http://api:8080/", internal_token="test-only"
        )
        steps.assert_awaited_once_with(
            proposal.steps, api_url="http://api:8080/", internal_token="test-only"
        )
    else:
        freeze.assert_not_awaited()


async def _freeze_proposal(
    _request_id: str,
    proposal: DryRunResult,
    **_kwargs: object,
) -> DryRunResult:
    return DryRunResult.model_validate(proposal.model_dump())


@pytest.mark.asyncio
@pytest.mark.parametrize("dry_run", [False, True])
async def test_new_intake_applies_typed_defaults_before_execution(
    monkeypatch: pytest.MonkeyPatch, dry_run: bool
) -> None:
    request = _request_with_secret(
        {
            "id": "n",
            "type": "set",
            "values": {"count": "{{ form.count }}", "enabled": "{{ form.enabled }}"},
        }
    )
    assert isinstance(request.execution_manifest, PinnedExecutionManifest)
    schema = request.execution_manifest.launch_form
    assert schema is not None
    schema["properties"].update(
        {
            "count": {"type": "number", "title": "Count", "default": 0},
            "enabled": {"type": "boolean", "title": "Enabled", "default": False},
        }
    )
    schema["required"] = ["count", "enabled"]
    request.body["launch_form"]["schema"] = schema
    request.dry_run = dry_run
    request.temporal_run_id = "dry-run-test" if dry_run else None
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "test-only")
    monkeypatch.setattr(
        template_activities, "list_pending_template_runs", AsyncMock(return_value=[request])
    )
    for name in [
        "mark_template_run_started",
        "mark_template_run_finished",
        "report_run",
        "report_run_steps",
    ]:
        monkeypatch.setattr(template_activities, name, AsyncMock())
    plan = AsyncMock(wraps=run_dry_run)
    monkeypatch.setattr(template_activities, "run_dry_run", plan)
    freeze = AsyncMock(side_effect=_freeze_proposal)
    monkeypatch.setattr(template_activities, "freeze_dry_run_result", freeze)
    client = MagicMock()
    client.start_workflow = AsyncMock(return_value=SimpleNamespace(result_run_id="run-test"))
    result = await template_activities.start_pending_template_runs(
        client, WorkerConfig(health_listen="127.0.0.1:0")
    )
    assert result.started == 1
    call = plan.call_args if dry_run else client.start_workflow.call_args
    assert call is not None
    prepared = call.args[0] if dry_run else call.args[1]
    assert prepared.variables["enabled"] is False
    assert prepared.variables["count"] == 0
    assert prepared.snapshot.execution_manifest.launch_form == schema
    if dry_run:
        freeze.assert_awaited_once()
        assert freeze.call_args.args[1].run.status == "succeeded"
    else:
        freeze.assert_not_awaited()


def _list_property(**extra: object) -> dict[str, Any]:
    base: dict[str, Any] = {
        "type": "array",
        "title": "Groups",
        "items": {"type": "string"},
        "uniqueItems": True,
    }
    base.update(extra)
    return base


def test_string_list_property_accepts_a_unique_string_list() -> None:
    schema = _schema({"groups": _list_property(minItems=1, maxItems=3)}, ["groups"])

    assert schema.validate_variables({"groups": ["a", "b"]}) == {"groups": ["a", "b"]}
    for value in ([], ["a", "a"], ["a", "b", "c", "d"], "a", [1], None):
        variables = {"groups": cast("FormValue", value)}
        with pytest.raises(ValueError, match="list"):
            schema.validate_variables(variables)


def test_string_list_requires_unique_items_true() -> None:
    with pytest.raises(ValidationError):
        _schema({"groups": {"type": "array", "title": "Groups", "items": {"type": "string"}}})


@pytest.mark.parametrize(
    "forbidden",
    [
        {"writeOnly": False},
        {"writeOnly": True},
        {"format": "password"},
        {"enum": ["a"]},
        {"minLength": 1},
        {"minItems": 2, "maxItems": 1},
        {"maxItems": 101},
    ],
)
def test_string_list_refuses_scalar_or_secret_constraints(forbidden: dict[str, Any]) -> None:
    properties = {"groups": _list_property(**forbidden)}
    with pytest.raises(ValidationError):
        _schema(properties)


def test_string_list_refuses_nested_items() -> None:
    properties = {"groups": _list_property(items={"type": "object"})}
    with pytest.raises(ValidationError):
        _schema(properties)


def test_string_list_enum_labels_must_match_and_use_the_wire_alias() -> None:
    schema = _schema(
        {
            "groups": _list_property(
                items={"type": "string", "enum": ["a", "b"], "x-urm-enum-labels": ["A", "B"]}
            )
        }
    )
    assert schema.properties["groups"].items is not None
    assert schema.properties["groups"].items.enum_labels == ["A", "B"]
    for items in [
        {"type": "string", "enum": ["a", "b"], "x-urm-enum-labels": ["A"]},
        {"type": "string", "enum": ["a"], "enum_labels": ["A"]},
    ]:
        properties = {"groups": _list_property(items=items)}
        with pytest.raises(ValidationError):
            _schema(properties)


def test_string_list_default_and_enum_refuse_secret_references() -> None:
    default_properties = {"groups": _list_property(default=["secret://ref"])}
    with pytest.raises(ValidationError):
        _schema(default_properties)
    enum_properties = {"groups": _list_property(items={"type": "string", "enum": ["secret://ref"]})}
    with pytest.raises(ValidationError):
        _schema(enum_properties)


def test_root_order_must_name_every_property_exactly_once() -> None:
    body = {
        "type": "object",
        "title": "Launch",
        "properties": {
            "a": {"type": "string", "title": "A"},
            "b": {"type": "string", "title": "B"},
        },
        "required": [],
        "additionalProperties": False,
        "x-urm-order": ["a", "b"],
    }
    LaunchFormSchema.model_validate(body)
    for bad in (["a"], ["a", "b", "c"], ["a", "a"], ["a", "b", "b"]):
        with pytest.raises(ValidationError):
            LaunchFormSchema.model_validate({**body, "x-urm-order": bad})
    with pytest.raises(ValidationError):
        LaunchFormSchema.model_validate({**body, "x-urm-order": None})


def test_list_items_null_enum_and_labels_are_refused() -> None:
    for annotation in ["enum", "x-urm-enum-labels"]:
        properties = {"groups": _list_property(items={"type": "string", annotation: None})}
        with pytest.raises(ValidationError):
            _schema(properties)

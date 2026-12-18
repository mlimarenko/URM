"""Publication expectations are independent of whatever code a worker loads."""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any
from unittest.mock import AsyncMock, MagicMock
from uuid import UUID

import pytest
from execution_fixtures import (
    EMPTY_LAUNCH_FORM,
    manifest_from_registered,
    manifest_from_test_specs,
)
from jinja2 import UndefinedError
from pydantic import SecretStr, ValidationError
from temporalio import workflow
from temporalio.exceptions import ApplicationError

from urm_worker import run_template, template_activities
from urm_worker.config import WorkerConfig
from urm_worker.expressions import ExpressionEngine
from urm_worker.graph import FormCheck, FormNode, Graph
from urm_worker.internal_api import InternalApiError
from urm_worker.plugins import ActionContext, SecretRef, loader
from urm_worker.plugins.identity import PluginIdentityDirtyError
from urm_worker.template_contract import (
    TEMPORAL_PAYLOAD_LIMIT_BYTES,
    ActionExecutable,
    ActionPin,
    ExecuteActionInput,
    FormValue,
    InlineFormOrigin,
    LaunchFormSchema,
    PinnedExecutionManifest,
    RunTemplateInput,
    StepTrace,
    TemplateRunRequest,
    step_idempotency_token,
    validate_execution_manifest,
)

_FORM_CHECK_FIXTURE = json.loads(
    (Path(__file__).parents[3] / "tests/fixtures/form_checks.json").read_text()
)


def test_historical_pin_without_capability_is_rejected_before_execution() -> None:
    old = {
        "name": "access.grant",
        "package": "urm-access",
        "content_digest": "sha256:" + "a" * 64,
        "inputs_schema": {"type": "object"},
        "outputs_schema": {"type": "object"},
        "undo": None,
    }
    with pytest.raises(ValidationError, match="form_check"):
        ActionPin.model_validate(old)
    canonical = {**old, "form_check": False}
    assert ActionPin.model_validate(canonical).model_dump() == canonical
    frozen_activity = _request(ActionPin.model_validate(canonical)).model_dump()
    del frozen_activity["pin"]["form_check"]
    with pytest.raises(ValidationError, match="form_check"):
        ExecuteActionInput.model_validate(frozen_activity)
    overrides: list[dict[str, object]] = [
        {"form_check": True},
        {"form_check": "false"},
        {"extra": False},
    ]
    for override in overrides:
        with pytest.raises(ValidationError):
            ActionPin.model_validate({**canonical, **override})


def _form_check_contract(case: dict[str, Any]) -> tuple[Graph, PinnedExecutionManifest]:
    form = _FORM_CHECK_FIXTURE["form"]
    node = {
        "id": "confirm",
        "type": "form",
        "form": {"kind": "inline", "schema": form},
        **case["node"],
    }
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "producer",
            "nodes": [{"id": "producer", "type": "action", "action": "test.producer"}, node],
            "edges": [{"from": "producer", "to": "confirm"}],
        }
    )
    actions = [
        ActionPin(
            name="test.producer",
            package="frozen",
            content_digest="sha256:" + "a" * 64,
            inputs_schema={"type": "object"},
            outputs_schema=_FORM_CHECK_FIXTURE["outputs"],
            form_check=False,
            undo=None,
        )
    ]
    if node.get("checks"):
        actions.append(
            ActionPin(
                name="test.available",
                package="frozen",
                content_digest="sha256:" + "a" * 64,
                inputs_schema=_FORM_CHECK_FIXTURE["inputs"],
                outputs_schema={"type": "object"},
                form_check=case.get("capability", True),
                undo=None,
            )
        )
    launch = {
        "type": "object",
        "title": "Launch",
        "properties": {"password": {"type": "string", "title": "Password", "writeOnly": True}},
        "required": [],
        "additionalProperties": False,
    }
    manifest = PinnedExecutionManifest(
        actions=sorted(actions, key=lambda pin: pin.name),
        launch_form=launch,
        late_forms={"confirm": form},
        launch_form_origin=InlineFormOrigin(kind="inline"),
        late_form_origins={"confirm": InlineFormOrigin(kind="inline")},
    )
    return graph, manifest


@pytest.mark.parametrize("case", _FORM_CHECK_FIXTURE["cases"], ids=lambda case: case["name"])
def test_form_check_graph_contract_parity(case: dict[str, Any]) -> None:
    try:
        graph, manifest = _form_check_contract(case)
        validate_execution_manifest(graph, manifest)
        template_activities._validate_form_secret_usage(
            graph, manifest, LaunchFormSchema.model_validate(manifest.launch_form)
        )
        template_activities._validate_output_bindings(graph, manifest)
    except ValueError:
        assert not case["accept"], case["name"]
    else:
        assert case["accept"], case["name"]


def test_form_check_snapshot_accepts_pins_and_prefill_uses_native_engine() -> None:
    graph, manifest = _form_check_contract(_FORM_CHECK_FIXTURE["cases"][0])
    snapshot = template_activities.build_snapshot(
        graph, template_run_request_id="published", execution_manifest=manifest
    )
    assert snapshot.execution_manifest == manifest
    node = graph.node("confirm")
    assert isinstance(node, FormNode)
    values = template_activities.evaluate_form_prefill(
        node, manifest.late_forms[node.id], ExpressionEngine(salt="proposal"), {}
    )
    assert values == {"age": 0, "enabled": False, "groups": []}


def test_form_check_manifest_requires_exact_actions_and_readonly_pin() -> None:
    graph, manifest = _form_check_contract(_FORM_CHECK_FIXTURE["cases"][1])
    missing = manifest.model_copy(update={"actions": manifest.actions[1:]})
    with pytest.raises(ValueError, match="манифест"):
        validate_execution_manifest(graph, missing)
    extra = manifest.actions[1].model_copy(update={"name": "test.unused"})
    unused = manifest.model_copy(update={"actions": [*manifest.actions, extra]})
    with pytest.raises(ValueError, match="манифест"):
        validate_execution_manifest(graph, unused)
    check_pin = manifest.actions[0]
    mutated = check_pin.model_copy(update={"undo": manifest.actions[1]})
    mutating = manifest.model_copy(update={"actions": [mutated, manifest.actions[1]]})
    with pytest.raises(ValueError, match="read-only"):
        validate_execution_manifest(graph, mutating)


def test_form_check_candidate_evaluation_uses_strict_native_engine() -> None:
    schema = _FORM_CHECK_FIXTURE["form"]
    engine = ExpressionEngine(salt="candidate")
    check = FormCheck(
        id="available",
        action="test.available",
        inputs={"email": "{{ answer.email }}", "age": "{{ answer.age }}"},
        when="answer.enabled",
    )
    candidate: dict[str, FormValue] = {"email": "corrected@example.test", "age": 0, "enabled": True}
    assert template_activities.evaluate_form_check(check, schema, engine, {}, candidate) == {
        "email": "corrected@example.test",
        "age": 0,
    }
    assert (
        template_activities.evaluate_form_check(
            check, schema, engine, {}, {**candidate, "enabled": False}
        )
        is None
    )
    nonboolean_guard = check.model_copy(update={"when": "answer.age"})
    with pytest.raises(ValueError, match="bool"):
        template_activities.evaluate_form_check(nonboolean_guard, schema, engine, {}, candidate)
    secret_read = check.model_copy(update={"inputs": {"email": "{{ answer.password }}"}})
    with pytest.raises(UndefinedError, match="password"):
        template_activities.evaluate_form_check(
            secret_read,
            schema,
            engine,
            {"answer": {"password": "must-not-use"}},
            {**candidate, "password": "secret-value"},
        )


_CODE = """from pydantic import BaseModel
from urm_worker.plugins import action
CALLS = []
class Inputs(BaseModel):
    value: str = "safe"
class Outputs(BaseModel):
    value: str
@action("pins.forward", inputs=Inputs, outputs=Outputs, undo="pins.undo")
async def forward(ctx, inputs):
    from .delayed import VALUE
    CALLS.append(ctx.idempotency_key)
    return Outputs(value=inputs.value or VALUE)
@action("pins.undo", inputs=Inputs, outputs=Outputs)
async def undo(ctx, inputs):
    CALLS.append(ctx.idempotency_key)
    return Outputs(value=inputs.value)
"""


def test_path_bindings_intake_rejects_diamond_without_producer_on_every_path() -> None:
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "branch",
            "nodes": [
                {"id": "branch", "type": "condition"},
                {"id": "producer", "type": "action", "action": "pins.forward"},
                {
                    "id": "consumer",
                    "type": "action",
                    "action": "pins.forward",
                    "inputs": {"value": "{{ steps.producer.output.value }}"},
                },
            ],
            "edges": [
                {"from": "branch", "to": "producer", "when": "true"},
                {"from": "branch", "to": "consumer"},
                {"from": "producer", "to": "consumer"},
            ],
        }
    )
    schema = {
        "type": "object",
        "properties": {"value": {"type": "string"}},
        "required": ["value"],
    }
    manifest = PinnedExecutionManifest(
        actions=[
            ActionPin(
                name="pins.forward",
                package="frozen",
                content_digest="sha256:" + "a" * 64,
                inputs_schema=schema,
                outputs_schema=schema,
                form_check=False,
                undo=None,
            )
        ],
        late_forms={},
        launch_form_origin=InlineFormOrigin(kind="inline"),
        late_form_origins={},
        launch_form={
            "type": "object",
            "title": "Launch",
            "properties": {},
            "required": [],
            "additionalProperties": False,
        },
    )
    with pytest.raises(template_activities.SnapshotUnavailableError, match="steps_reference"):
        template_activities.build_snapshot(
            graph, template_run_request_id="published", execution_manifest=manifest
        )


@pytest.fixture
def publication(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> tuple[Path, ActionPin]:
    monkeypatch.setattr(loader, "_IDENTITIES", loader._IDENTITIES.copy())
    monkeypatch.setattr(loader, "_ROOTS", loader._ROOTS.copy())
    monkeypatch.setattr(sys, "meta_path", sys.meta_path.copy())
    package = tmp_path / "pinned"
    package.mkdir()
    (package / "__init__.py").write_text(_CODE)
    (package / "delayed.py").write_text('VALUE = "safe"\n')
    monkeypatch.setattr(loader, "PLUGIN_DIRECTORY", tmp_path)
    monkeypatch.setattr(loader, "entry_points", lambda **_kwargs: ())
    manifest = loader.load_manifest().plugins[0]
    specs = {spec.name: spec for spec in manifest.actions}
    undo = specs["pins.undo"]
    forward = specs["pins.forward"]
    return package, ActionPin(
        name=forward.name,
        package=manifest.package,
        content_digest=manifest.content_digest,
        inputs_schema=forward.inputs.model_json_schema(),
        outputs_schema=forward.outputs.model_json_schema(),
        form_check=forward.form_check,
        undo=ActionExecutable(
            name=undo.name,
            package=manifest.package,
            content_digest=manifest.content_digest,
            inputs_schema=undo.inputs.model_json_schema(),
            outputs_schema=undo.outputs.model_json_schema(),
            form_check=undo.form_check,
        ),
    )


def _request(pin: ActionPin) -> ExecuteActionInput:
    return ExecuteActionInput(
        occurrence=1,
        node_id="pinned",
        max_attempts=1,
        action="pins.forward",
        inputs={"value": "safe"},
        pin=pin,
    )


def _graph() -> Graph:
    return Graph.model_validate(
        {
            "schema_version": 1,
            "start": "a",
            "nodes": [
                {"id": "a", "type": "action", "action": "pins.forward", "inputs": {}},
            ],
            "edges": [{"from": "a", "to": None}],
        }
    )


@pytest.mark.asyncio
async def test_unchanged_action_and_frozen_undo_use_distinct_keys(
    publication: tuple[Path, ActionPin],
) -> None:
    _, pin = publication
    token = step_idempotency_token(temporal_run_id="run", node_id="pinned", phase="execution")
    undo_token = step_idempotency_token(
        temporal_run_id="run", node_id="pinned", phase="compensation"
    )
    result = await template_activities.run_action(
        _request(pin),
        api_url="http://unused.invalid",
        token=token,
        internal_token="test-only",
    )
    undo = await template_activities.run_compensation(
        _request(pin),
        api_url="http://unused.invalid",
        token=undo_token,
        internal_token="test-only",
    )
    assert result.outputs == undo.outputs == {"value": "safe"}
    module = sys.modules[loader.find_action("pins.forward").handler.__module__]
    calls = module.CALLS
    assert calls == [token, undo_token]
    assert token != undo_token


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "field", ["package", "content_digest", "inputs_schema", "outputs_schema", "form_check"]
)
async def test_mismatch_refuses_before_secret_or_source_resolution(
    publication: tuple[Path, ActionPin],
    monkeypatch: pytest.MonkeyPatch,
    field: str,
) -> None:
    _, pin = publication
    updates = {
        "package": "uninstalled",
        "content_digest": "sha256:" + "f" * 64,
        "inputs_schema": {},
        "outputs_schema": {},
        "form_check": True,
    }
    secret = AsyncMock(side_effect=AssertionError("must not resolve secrets"))
    monkeypatch.setattr(template_activities, "resolve_action_inputs", secret)
    request = _request(pin.model_copy(update={field: updates[field]}))
    token = step_idempotency_token(temporal_run_id="run", node_id="pinned", phase="execution")
    with pytest.raises(ApplicationError) as refusal:
        await template_activities.run_action(
            request,
            api_url="http://unused.invalid",
            token=token,
            internal_token="test-only",
        )
    assert refusal.value.non_retryable
    assert refusal.value.type == "ExecutableIdentityMismatch"
    secret.assert_not_called()


def test_activity_without_pin_is_rejected_at_decode_boundary() -> None:
    with pytest.raises(ValidationError, match="pin"):
        ExecuteActionInput.model_validate(
            {
                "node_id": "pinned",
                "occurrence": 1,
                "action": "pins.forward",
                "inputs": {},
                "max_attempts": 1,
            }
        )


@pytest.mark.asyncio
async def test_original_undo_binding_is_not_selected_again(
    publication: tuple[Path, ActionPin],
) -> None:
    _, pin = publication
    changed = pin.model_copy(update={"undo": None})
    request = _request(changed)
    token = step_idempotency_token(temporal_run_id="run", node_id="pinned", phase="execution")
    with pytest.raises(ApplicationError, match="ExecutableIdentityMismatch"):
        await template_activities.run_action(
            request,
            api_url="http://unused.invalid",
            token=token,
            internal_token="test-only",
        )


@pytest.mark.asyncio
async def test_drift_during_input_resolution_is_rechecked(
    publication: tuple[Path, ActionPin],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    package, pin = publication
    module = sys.modules[loader.find_action("pins.forward").handler.__module__]

    async def resolve(*_args: object, **_kwargs: object) -> dict[str, str]:
        (package / "resource.txt").write_text("changed during await")
        return {"value": "safe"}

    monkeypatch.setattr(template_activities, "resolve_action_inputs", resolve)
    request = _request(pin)
    token = step_idempotency_token(temporal_run_id="run", node_id="pinned", phase="execution")
    with pytest.raises(ApplicationError, match="ExecutableIdentityMismatch"):
        await template_activities.run_action(
            request,
            api_url="http://unused.invalid",
            token=token,
            internal_token="test-only",
        )
    assert module.CALLS == []


@pytest.mark.asyncio
async def test_changed_undo_refuses_instead_of_claiming_rollback(
    publication: tuple[Path, ActionPin],
) -> None:
    package, pin = publication
    module = sys.modules[loader.find_action("pins.forward").handler.__module__]
    (package / "resource.txt").write_text("new installed version")
    request = _request(pin)
    token = step_idempotency_token(temporal_run_id="run", node_id="pinned", phase="execution")
    with pytest.raises(ApplicationError) as refusal:
        await template_activities.run_compensation(
            request,
            api_url="http://unused.invalid",
            token=token,
            internal_token="test-only",
        )
    assert refusal.value.non_retryable
    assert module.CALLS == []


def test_snapshot_copies_publication_not_current_registry(
    publication: tuple[Path, ActionPin],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _, pin = publication
    manifest = PinnedExecutionManifest(
        actions=[pin],
        late_forms={},
        launch_form_origin=InlineFormOrigin(kind="inline"),
        late_form_origins={},
        launch_form={
            "type": "object",
            "title": "Launch",
            "properties": {},
            "required": [],
            "additionalProperties": False,
        },
    )
    monkeypatch.setattr(
        template_activities,
        "find_action",
        lambda *_args, **_kwargs: pytest.fail("Snapshot must not choose live identity"),
    )
    snapshot = template_activities.build_snapshot(
        _graph(),
        template_run_request_id="published",
        execution_manifest=manifest,
    )
    assert snapshot.execution_manifest == manifest
    assert snapshot.execution_manifest is not manifest


@pytest.mark.parametrize(
    "missing", ["launch_form", "late_forms", "launch_form_origin", "late_form_origins"]
)
def test_snapshot_manifest_requires_complete_form_pins(missing: str) -> None:
    payload = {
        "state": "pinned",
        "actions": [],
        "launch_form": EMPTY_LAUNCH_FORM,
        "late_forms": {},
        "launch_form_origin": {"kind": "inline"},
        "late_form_origins": {},
    }
    del payload[missing]
    with pytest.raises(ValidationError, match=missing):
        PinnedExecutionManifest.model_validate(payload)


def test_unavailable_manifest_is_rejected_at_decode_boundary() -> None:
    with pytest.raises(ValidationError):
        PinnedExecutionManifest.model_validate({"state": "unavailable", "reason": "not-recorded"})


@pytest.mark.parametrize(
    "origin",
    [
        {"kind": "inline"},
        {"kind": "catalog", "name": "launch-details", "revision": 7},
        {"kind": "catalog", "name": "launch-details", "revision": 2**63 - 1},
    ],
)
def test_explicit_form_origins_survive_request_snapshot_roundtrip(origin: dict[str, Any]) -> None:
    definition = (
        {"kind": "inline", "schema": EMPTY_LAUNCH_FORM}
        if origin["kind"] == "inline"
        else {"kind": "catalog", "name": origin["name"]}
    )
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "ask",
            "launch_form": definition,
            "nodes": [{"id": "ask", "type": "form", "form": definition}],
            "edges": [],
        }
    )
    manifest = PinnedExecutionManifest.model_validate(
        {
            "state": "pinned",
            "actions": [],
            "launch_form": EMPTY_LAUNCH_FORM,
            "launch_form_origin": origin,
            "late_forms": {"ask": EMPTY_LAUNCH_FORM},
            "late_form_origins": {"ask": origin},
        }
    )
    snapshot = template_activities.build_snapshot(
        graph, template_run_request_id="frozen-origins", execution_manifest=manifest
    )
    decoded = type(snapshot).model_validate_json(snapshot.model_dump_json())
    frozen = decoded.execution_manifest.model_dump(mode="json")
    assert frozen["launch_form_origin"] == origin
    assert frozen["late_form_origins"] == {"ask": origin}


@pytest.mark.parametrize("field", ["launch_form_origin", "late_form_origins"])
@pytest.mark.parametrize(
    "origin",
    [
        None,
        {},
        {"kind": "unknown"},
        {"kind": "inline", "name": "details"},
        {"kind": "inline", "revision": 1},
        {"kind": "catalog", "name": "details", "version": 1},
        {"kind": "catalog", "name": "details", "revision": 1, "version": 1},
        {"kind": "catalog", "name": "details"},
        {"kind": "catalog", "name": "details", "revision": 0},
        {"kind": "catalog", "name": "details", "revision": -1},
        {"kind": "catalog", "name": "details", "revision": True},
        {"kind": "catalog", "name": "details", "revision": "1"},
        {"kind": "catalog", "name": "details", "revision": 1.0},
        {"kind": "catalog", "name": "details", "revision": 2**63},
        {"kind": "catalog", "name": "Invalid slug", "revision": 1},
        {"kind": "catalog", "name": "a" * 81, "revision": 1},
    ],
)
def test_invalid_form_origins_rejected_at_decode_boundary(field: str, origin: object) -> None:
    payload: dict[str, Any] = {
        "state": "pinned",
        "actions": [],
        "launch_form": EMPTY_LAUNCH_FORM,
        "launch_form_origin": {"kind": "inline"},
        "late_forms": {"ask": EMPTY_LAUNCH_FORM},
        "late_form_origins": {"ask": {"kind": "inline"}},
    }
    payload[field] = origin if field == "launch_form_origin" else {"ask": origin}
    with pytest.raises(ValidationError):
        PinnedExecutionManifest.model_validate(payload)


@pytest.mark.parametrize("keys", [[], ["other"], ["ask", "other"]])
def test_late_form_origins_require_exact_schema_keys(keys: list[str]) -> None:
    with pytest.raises(ValidationError, match="origins do not match"):
        PinnedExecutionManifest.model_validate(
            {
                "state": "pinned",
                "actions": [],
                "launch_form": EMPTY_LAUNCH_FORM,
                "launch_form_origin": {"kind": "inline"},
                "late_forms": {"ask": EMPTY_LAUNCH_FORM},
                "late_form_origins": {key: {"kind": "inline"} for key in keys},
            }
        )


def test_empty_late_forms_and_explicit_origins_remain_valid() -> None:
    manifest = PinnedExecutionManifest(
        actions=[],
        launch_form=EMPTY_LAUNCH_FORM,
        launch_form_origin=InlineFormOrigin(kind="inline"),
        late_forms={},
        late_form_origins={},
    )
    assert manifest.late_forms == {}
    assert manifest.late_form_origins == {}


@pytest.mark.parametrize("site", ["launch", "late"])
def test_inline_fixture_builders_refuse_to_invent_catalog_origins(site: str) -> None:
    payload: dict[str, Any] = {
        "schema_version": 1,
        "start": "solo",
        "nodes": [{"id": "solo", "type": "set", "values": {}}],
        "edges": [],
    }
    definition = {"kind": "catalog", "name": "details"}
    if site == "launch":
        payload["launch_form"] = definition
    else:
        payload["nodes"] = [{"id": "solo", "type": "form", "form": definition}]
    graph = Graph.model_validate(payload)
    with pytest.raises(ValueError, match="genuine revisions"):
        manifest_from_registered(graph)
    resolver = MagicMock()
    with pytest.raises(ValueError, match="genuine revisions"):
        manifest_from_test_specs(graph, resolver)


def test_maximal_unicode_notifications_fit_the_actual_snapshot_limit() -> None:
    notification_count = 20
    schema = {
        "type": "object",
        "title": "Launch",
        "properties": {},
        "required": [],
        "additionalProperties": False,
    }
    principal_ids = [str(UUID(int=index)) for index in range(1, 101)]
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "solo",
            "nodes": [{"id": "solo", "type": "set", "values": {}}],
            "edges": [],
            "launch_form": {"kind": "inline", "schema": schema},
            "notifications": [
                {
                    "id": f"{index:064}",
                    "event": "run.succeeded",
                    "subject": "😀" * 160,
                    "body": "😀" * 4000,
                    "recipients": {"initiator": True, "principal_ids": principal_ids},
                    "channels": ["portal"],
                }
                for index in range(notification_count)
            ],
        }
    )
    snapshot = template_activities.build_snapshot(
        graph,
        template_run_request_id="published",
        execution_manifest=PinnedExecutionManifest(
            actions=[],
            launch_form=schema,
            late_forms={},
            launch_form_origin=InlineFormOrigin(kind="inline"),
            late_form_origins={},
        ),
    )
    size = len(snapshot.model_dump_json().encode())
    assert size < TEMPORAL_PAYLOAD_LIMIT_BYTES
    assert len(snapshot.graph.notifications) == notification_count
    assert snapshot.graph.notifications[0].event == "run.succeeded"
    assert snapshot.graph.notifications[0].subject == "😀" * 160
    assert snapshot.graph.notifications[0].body == "😀" * 4000
    assert snapshot.graph.notifications[0].channels == ["portal"]


def test_empty_pinned_manifest_cannot_authorize_an_action_graph() -> None:
    graph = _graph()
    execution_manifest = PinnedExecutionManifest(
        actions=[],
        launch_form=EMPTY_LAUNCH_FORM,
        late_forms={},
        launch_form_origin=InlineFormOrigin(kind="inline"),
        late_form_origins={},
    )
    with pytest.raises(template_activities.SnapshotUnavailableError, match="не соответствует"):
        template_activities.build_snapshot(
            graph,
            template_run_request_id="published",
            execution_manifest=execution_manifest,
        )


def test_failure_report_uses_frozen_schema_without_live_lookup(
    publication: tuple[Path, ActionPin],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _, pin = publication
    schema = {"type": "object", "properties": {"phrase": {"type": "string", "writeOnly": True}}}
    pinned = pin.model_copy(update={"inputs_schema": schema})
    monkeypatch.setattr(
        template_activities,
        "find_action",
        lambda *_args, **_kwargs: pytest.fail("Report must use frozen input schema"),
    )
    safe = template_activities._masked_step_inputs(
        ExecuteActionInput(
            occurrence=1,
            node_id="a",
            action=pin.name,
            inputs={"phrase": "not-for-storage"},
            pin=pinned,
            max_attempts=1,
        )
    )
    assert safe is not None
    assert safe["phrase"] != "not-for-storage"


@pytest.mark.asyncio
async def test_inconsistent_pending_request_fails_before_temporal_start(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    request = TemplateRunRequest(
        id="old-request",
        template_name="old",
        template_revision=1,
        body=_graph().model_dump(),
        install_vars={},
        execution_manifest=PinnedExecutionManifest(
            actions=[],
            launch_form=EMPTY_LAUNCH_FORM,
            late_forms={},
            launch_form_origin=InlineFormOrigin(kind="inline"),
            late_form_origins={},
        ),
    )
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "test-only")
    monkeypatch.setattr(
        template_activities, "list_pending_template_runs", AsyncMock(return_value=[request])
    )
    finish = AsyncMock()
    monkeypatch.setattr(template_activities, "mark_template_run_finished", finish)
    client = MagicMock()
    client.start_workflow = AsyncMock()
    result = await template_activities.start_pending_template_runs(
        client,
        WorkerConfig(health_listen="127.0.0.1:0"),
    )
    assert result.failed == 1
    assert result.started == 0
    client.start_workflow.assert_not_called()
    finish.assert_awaited_once()
    assert finish.await_args is not None
    assert finish.await_args.kwargs["status"] == "failed"
    assert "не соответствует" in finish.await_args.kwargs["error"]


@pytest.mark.asyncio
async def test_rejected_dry_run_remains_pending_until_its_run_failure_is_saved(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    request = TemplateRunRequest(
        id="old-dry-request",
        template_name="old",
        template_revision=1,
        body=_graph().model_dump(),
        install_vars={},
        execution_manifest=PinnedExecutionManifest(
            actions=[],
            launch_form=EMPTY_LAUNCH_FORM,
            late_forms={},
            launch_form_origin=InlineFormOrigin(kind="inline"),
            late_form_origins={},
        ),
        dry_run=True,
        temporal_run_id="dry-run-test",
    )
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "test-only")
    monkeypatch.setattr(
        template_activities,
        "list_pending_template_runs",
        AsyncMock(return_value=[request]),
    )
    report = AsyncMock(side_effect=[InternalApiError("offline"), None])
    freeze = AsyncMock(side_effect=lambda _id, proposal, **_kwargs: proposal.model_copy(deep=True))
    monkeypatch.setattr(template_activities, "freeze_dry_run_result", freeze)
    monkeypatch.setattr(template_activities, "report_run_steps", AsyncMock())
    finish = AsyncMock()
    monkeypatch.setattr(template_activities, "report_run", report)
    monkeypatch.setattr(template_activities, "mark_template_run_finished", finish)
    config = WorkerConfig(health_listen="127.0.0.1:0")
    first = await template_activities.start_pending_template_runs(MagicMock(), config)
    assert first.failed == 1
    finish.assert_not_called()
    second = await template_activities.start_pending_template_runs(MagicMock(), config)
    assert second.failed == 1
    finish.assert_awaited_once()
    assert report.await_args is not None
    assert report.await_args.args[0].status == "failed"
    assert report.await_args.args[0].is_dry_run
    assert report.await_args.args[0].temporal_workflow_id == "dry-run/dry-run-test"
    assert report.await_args.args[0].template_run_request_id == request.id


@pytest.mark.asyncio
async def test_lazy_import_cannot_load_new_source_after_await(
    publication: tuple[Path, ActionPin],
) -> None:
    package, pin = publication
    spec = loader.find_action(pin.name, expected=pin)
    module = sys.modules[spec.handler.__module__]
    (package / "delayed.py").write_text('VALUE = "changed"\n')

    async def no_secret(_ref: SecretRef) -> SecretStr:
        raise AssertionError("No secrets")

    context = ActionContext(secret_resolver=no_secret)
    with pytest.raises(PluginIdentityDirtyError):
        await spec.invoke(context, {})
    assert module.CALLS == []


@pytest.mark.asyncio
async def test_missing_undo_is_not_successful_compensation(
    publication: tuple[Path, ActionPin],
) -> None:
    _, pin = publication
    request = _request(pin.model_copy(update={"undo": None}))
    token = step_idempotency_token(temporal_run_id="run", node_id="pinned", phase="execution")
    with pytest.raises(ApplicationError) as refusal:
        await template_activities.run_compensation(
            request,
            api_url="http://unused.invalid",
            token=token,
            internal_token="test-only",
        )
    assert refusal.value.type == "CompensationUnavailable"


@pytest.mark.asyncio
@pytest.mark.parametrize("error_type", ["CompensationUnavailable", "ExecutableIdentityMismatch"])
async def test_refused_rollback_never_marks_the_trace_compensated(
    publication: tuple[Path, ActionPin],
    monkeypatch: pytest.MonkeyPatch,
    error_type: str,
) -> None:
    _, pin = publication
    snapshot = template_activities.build_snapshot(
        _graph(),
        template_run_request_id="run",
        execution_manifest=PinnedExecutionManifest(
            actions=[pin],
            late_forms={},
            launch_form_origin=InlineFormOrigin(kind="inline"),
            late_form_origins={},
            launch_form={
                "type": "object",
                "title": "Launch",
                "properties": {},
                "required": [],
                "additionalProperties": False,
            },
        ),
    )
    request = RunTemplateInput(
        id="run",
        template_name="pinned",
        template_revision=1,
        snapshot=snapshot,
    )
    refusal = ApplicationError("Компенсация не выполнена", type=error_type, non_retryable=True)
    execute = AsyncMock(side_effect=refusal)
    monkeypatch.setattr(workflow, "execute_activity", execute)
    trace: list[StepTrace] = []
    await run_template._compensate([("a", pin.name, {}, {}, 0)], trace, request)
    assert len(trace) == 1
    assert trace[0].status == "failed"
    assert trace[0].detail is not None
    assert "не удалась" in trace[0].detail

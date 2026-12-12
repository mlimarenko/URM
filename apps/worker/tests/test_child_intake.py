"""Subflow destinations classify ``form.*`` through the frozen child inputs.

The ordinary pending drain calls ``build_snapshot`` and
``validate_launch_variables``; a plain, nonsecret ``form.count`` aimed at a
pinned integer child input must pass that boundary, while a type mismatch or a
secret form read must still fail. No mutable catalog is consulted.
"""

from __future__ import annotations

from types import SimpleNamespace
from typing import Any
from unittest.mock import AsyncMock, MagicMock

import pytest
from execution_fixtures import manifest_from_test_specs, subflow_pin
from pydantic import BaseModel

from urm_worker import template_activities
from urm_worker.config import WorkerConfig
from urm_worker.graph import Graph
from urm_worker.plugins import ActionContext, ActionSpec
from urm_worker.template_contract import SubflowPin, TemplateRunRequest


class _Empty(BaseModel):
    pass


class _Value(BaseModel):
    value: str


async def _handler(_ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
    return _Value(value="ok")


def _spec(name: str, **_kwargs: object) -> ActionSpec:
    return ActionSpec(
        name=name,
        inputs=_Empty,
        outputs=_Value,
        handler=_handler,
        example_output={"value": "dry"},
    )


def _integer_form() -> dict[str, Any]:
    return {
        "type": "object",
        "title": "Parent launch",
        "properties": {"count": {"type": "integer", "title": "Count"}},
        "required": ["count"],
        "additionalProperties": False,
    }


def _secret_form() -> dict[str, Any]:
    return {
        "type": "object",
        "title": "Parent launch",
        "properties": {
            "count": {"type": "integer", "title": "Count"},
            "opaque": {"type": "string", "title": "Opaque", "format": "password"},
        },
        "required": ["count"],
        "additionalProperties": False,
    }


def _child_body(schema: dict[str, Any]) -> Graph:
    return Graph.model_validate(
        {
            "schema_version": 1,
            "start": "waiting",
            "nodes": [{"id": "waiting", "type": "wait", "until": "PT0S"}],
            "edges": [{"from": "waiting", "to": None}],
            "launch_form": {"kind": "inline", "schema": schema},
        }
    )


def _child_pin(schema: dict[str, Any]) -> SubflowPin:
    child = _child_body(schema)
    return subflow_pin(child, manifest_from_test_specs(child, _spec), template_name="child")


def _request(
    *,
    parent: Graph,
    pin: SubflowPin,
    variables: dict[str, Any],
) -> TemplateRunRequest:
    manifest = manifest_from_test_specs(parent, _spec).model_copy(
        update={"subflows": {"child": pin}}
    )
    return TemplateRunRequest(
        id="request-1",
        template_name="parent",
        template_revision=1,
        body=parent.model_dump(mode="json", by_alias=True),
        variables=variables,
        install_vars={},
        execution_manifest=manifest,
    )


async def _drain(
    monkeypatch: pytest.MonkeyPatch, request: TemplateRunRequest
) -> tuple[Any, MagicMock, AsyncMock]:
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "test-only")
    monkeypatch.setattr(
        template_activities,
        "list_pending_template_runs",
        AsyncMock(return_value=[request]),
    )
    monkeypatch.setattr(template_activities, "mark_template_run_started", AsyncMock())
    finish = AsyncMock()
    monkeypatch.setattr(template_activities, "mark_template_run_finished", finish)
    client = MagicMock()
    client.start_workflow = AsyncMock(return_value=SimpleNamespace(result_run_id="run-test"))
    result = await template_activities.start_pending_template_runs(
        client, WorkerConfig(health_listen="127.0.0.1:0")
    )
    return result, client, finish


@pytest.mark.asyncio
async def test_pinned_integer_child_input_accepts_parent_form_reference(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    parent = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "child",
            "nodes": [
                {
                    "id": "child",
                    "type": "subflow",
                    "template": "child",
                    "inputs": {"count": "{{ form.count }}"},
                }
            ],
            "edges": [{"from": "child", "to": None}],
            "launch_form": {"kind": "inline", "schema": _integer_form()},
        }
    )
    pin = _child_pin(
        {
            "type": "object",
            "title": "Child launch",
            "properties": {"count": {"type": "integer", "title": "Count"}},
            "required": ["count"],
            "additionalProperties": False,
        }
    )
    request = _request(parent=parent, pin=pin, variables={"count": 3})

    result, client, finish = await _drain(monkeypatch, request)

    assert result.failed == 0
    assert result.started == 1
    finish.assert_not_awaited()
    assert client.start_workflow.await_count == 1
    prepared = client.start_workflow.call_args.args[1]
    assert prepared.variables == {"count": 3}
    assert (
        prepared.snapshot.execution_manifest.subflows["child"].inputs_schema["properties"]["count"][
            "type"
        ]
        == "integer"
    )


@pytest.mark.asyncio
async def test_step_output_type_mismatch_into_pinned_child_input_still_fails(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    parent = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "producer",
            "nodes": [
                {"id": "producer", "type": "action", "action": "tests.producer", "inputs": {}},
                {
                    "id": "child",
                    "type": "subflow",
                    "template": "child",
                    "inputs": {"count": "{{ steps.producer.output.value }}"},
                },
            ],
            "edges": [{"from": "producer", "to": "child"}, {"from": "child", "to": None}],
        }
    )
    pin = _child_pin(
        {
            "type": "object",
            "title": "Child launch",
            "properties": {"count": {"type": "integer", "title": "Count"}},
            "required": ["count"],
            "additionalProperties": False,
        }
    )
    request = _request(parent=parent, pin=pin, variables={})

    result, client, finish = await _drain(monkeypatch, request)

    assert result.failed == 1
    client.start_workflow.assert_not_called()
    finish.assert_awaited_once()
    assert finish.await_args is not None
    error = finish.await_args.kwargs["error"]
    assert "type" in error.lower()


@pytest.mark.asyncio
async def test_secret_form_read_into_pinned_child_input_still_fails(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    parent = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "child",
            "nodes": [
                {
                    "id": "child",
                    "type": "subflow",
                    "template": "child",
                    "inputs": {"value": "{{ form.opaque }}"},
                }
            ],
            "edges": [{"from": "child", "to": None}],
            "launch_form": {"kind": "inline", "schema": _secret_form()},
        }
    )
    pin = _child_pin(
        {
            "type": "object",
            "title": "Child launch",
            "properties": {"value": {"type": "string", "title": "Value"}},
            "required": ["value"],
            "additionalProperties": False,
        }
    )
    request = _request(
        parent=parent,
        pin=pin,
        variables={"count": 3, "opaque": "secret://fixture"},
    )

    result, client, finish = await _drain(monkeypatch, request)

    assert result.failed == 1
    client.start_workflow.assert_not_called()
    finish.assert_awaited_once()
    assert finish.await_args is not None
    assert "Invalid launch form input or secret usage" in finish.await_args.kwargs["error"]

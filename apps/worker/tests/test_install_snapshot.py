"""Accepted ``install_vars`` boundary: request -> snapshot -> run/dry-run context.

The API freezes the nonsecret install configuration on the request and always
returns it on the pending/child wire. The worker must decode it as a required
field, carry exactly that value into the snapshot, and keep it separate from the
launch form variables. No live settings source is read in this map.
"""

from __future__ import annotations

from types import SimpleNamespace
from typing import Any
from unittest.mock import AsyncMock, MagicMock

import pytest
from execution_fixtures import manifest_from_test_specs
from pydantic import BaseModel, ValidationError

from urm_worker import template_activities
from urm_worker.config import WorkerConfig
from urm_worker.dry_run import run_dry_run
from urm_worker.expressions import EXPRESSION_ENGINE_VERSION, PRODUCT_FILTERS
from urm_worker.graph import Graph
from urm_worker.plugins import ActionContext, ActionSpec
from urm_worker.template_activities import build_snapshot
from urm_worker.template_contract import (
    ExpressionEngineVersion,
    RunTemplateInput,
    RunTemplateSnapshot,
    TemplateRunRequest,
)

_INSTALL = {"source": "install-value"}
_FORM = {"source": "form-value"}


class _Inputs(BaseModel):
    from_vars: str
    from_form: str


class _Output(BaseModel):
    value: str = ""


async def _handler(_ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
    return _Output()


def _find(name: str, **_kwargs: object) -> ActionSpec:
    return ActionSpec(
        name=name,
        inputs=_Inputs,
        outputs=_Output,
        handler=_handler,
        example_output={"value": "dry"},
    )


def _graph() -> Graph:
    return Graph.model_validate(
        {
            "schema_version": 1,
            "start": "read",
            "nodes": [
                {
                    "id": "read",
                    "type": "action",
                    "action": "tests.read",
                    "inputs": {
                        "from_vars": "{{ vars.source }}",
                        "from_form": "{{ form.source }}",
                    },
                }
            ],
            "edges": [{"from": "read", "to": None}],
        }
    )


def _request(
    *, install_vars: dict[str, Any], variables: dict[str, Any] | None = None
) -> TemplateRunRequest:
    graph = _graph()
    return TemplateRunRequest(
        id="request-1",
        template_name="deploy",
        template_revision=1,
        body=graph.model_dump(mode="json", by_alias=True),
        variables=variables if variables is not None else _FORM,
        install_vars=install_vars,
        execution_manifest=manifest_from_test_specs(graph, _find),
    )


def _workflow_input(request: TemplateRunRequest) -> RunTemplateInput:
    graph = Graph.model_validate(request.body)
    snapshot = build_snapshot(
        graph,
        template_run_request_id=request.id,
        execution_manifest=request.execution_manifest,
        install_vars=request.install_vars,
    )
    return RunTemplateInput(
        id=request.id,
        template_name=request.template_name,
        template_revision=request.template_revision,
        snapshot=snapshot,
        variables=request.variables,
    )


def test_pending_request_without_install_vars_is_refused() -> None:
    """A missing wire field is broken integration, not an empty install level."""
    payload = _request(install_vars=_INSTALL).model_dump(mode="json")
    del payload["install_vars"]

    with pytest.raises(ValidationError, match="install_vars"):
        TemplateRunRequest.model_validate(payload)


def test_authored_snapshot_still_defaults_to_empty_while_the_wire_is_required() -> None:
    """Programmatic snapshots keep the authored default; accepted requests do not."""
    graph = _graph()
    snapshot = RunTemplateSnapshot(
        template_run_request_id="request-1",
        graph=graph,
        execution_manifest=manifest_from_test_specs(graph, _find),
        expression_engine=ExpressionEngineVersion(
            version=EXPRESSION_ENGINE_VERSION, filters=list(PRODUCT_FILTERS)
        ),
    )

    assert snapshot.install_vars == {}
    request_without_install_vars = {
        key: value
        for key, value in _request(install_vars={}).model_dump(mode="json").items()
        if key != "install_vars"
    }
    with pytest.raises(ValidationError):
        TemplateRunRequest.model_validate(request_without_install_vars)


@pytest.mark.asyncio
async def test_dry_run_uses_the_accepted_install_snapshot_not_form_variables() -> None:
    request = _request(install_vars=_INSTALL)
    workflow_input = _workflow_input(request)

    outcome = await run_dry_run(workflow_input, find_action=_find)

    assert outcome.status == "succeeded"
    read = next(trace for trace in outcome.trace if trace.node_id == "read")
    assert read.inputs == {"from_vars": "install-value", "from_form": "form-value"}


def test_refetch_replays_the_same_accepted_snapshot_and_later_edits_do_not_leak() -> None:
    request = _request(install_vars=_INSTALL)
    payload = request.model_dump(mode="json")

    first = TemplateRunRequest.model_validate(payload)
    second = TemplateRunRequest.model_validate(payload)
    workflow_input = _workflow_input(first)

    assert first.install_vars == second.install_vars == _INSTALL
    assert first.variables == second.variables == _FORM
    assert workflow_input.snapshot.install_vars == _INSTALL
    assert workflow_input.variables == _FORM

    # A later change of the source payload cannot mutate the accepted snapshot.
    payload["install_vars"]["source"] = "mutated-after-accept"
    assert workflow_input.snapshot.install_vars == _INSTALL


class _DomainInput(BaseModel):
    domain: str


async def _domain_handler(_ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
    return _Output(value="executed")


def _find_domain(name: str, **_kwargs: object) -> ActionSpec:
    return ActionSpec(
        name=name,
        inputs=_DomainInput,
        outputs=_Output,
        handler=_domain_handler,
        example_output={"value": "dry"},
    )


def _empty_launch_graph(*nodes: dict[str, Any], edges: list[dict[str, Any]]) -> Graph:
    return Graph.model_validate(
        {
            "schema_version": 1,
            "start": nodes[0]["id"],
            "nodes": list(nodes),
            "edges": edges,
            "launch_form": {
                "kind": "inline",
                "schema": {
                    "type": "object",
                    "title": "Launch",
                    "properties": {},
                    "required": [],
                    "additionalProperties": False,
                },
            },
        }
    )


def _request_for(
    graph: Graph, *, variables: dict[str, Any], install_vars: dict[str, Any]
) -> TemplateRunRequest:
    return TemplateRunRequest(
        id="request-1",
        template_name="deploy",
        template_revision=1,
        body=graph.model_dump(mode="json", by_alias=True),
        variables=variables,
        install_vars=install_vars,
        execution_manifest=manifest_from_test_specs(graph, _find_domain),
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
async def test_install_vars_reach_execution_through_the_drain_with_empty_launch_form(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    graph = _empty_launch_graph(
        {"id": "copy", "type": "set", "values": {"copy": "{{ vars.domain }}"}},
        {
            "id": "read",
            "type": "action",
            "action": "tests.read",
            "inputs": {"domain": "{{ vars.copy }}"},
        },
        edges=[{"from": "copy", "to": "read"}, {"from": "read", "to": None}],
    )
    request = _request_for(graph, variables={}, install_vars={"domain": "corp"})

    result, client, finish = await _drain(monkeypatch, request)

    assert result.failed == 0
    assert result.started == 1
    finish.assert_not_awaited()
    prepared = client.start_workflow.call_args.args[1]
    outcome = await run_dry_run(prepared, find_action=_find_domain)
    assert outcome.status == "succeeded"
    read = next(trace for trace in outcome.trace if trace.node_id == "read")
    assert read.inputs == {"domain": "corp"}


@pytest.mark.asyncio
async def test_nonsecret_install_var_is_not_shadowed_by_a_secret_form_name(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    schema = {
        "type": "object",
        "title": "Launch",
        "properties": {"token": {"type": "string", "title": "Token", "format": "password"}},
        "required": [],
        "additionalProperties": False,
    }
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "copy",
            "nodes": [
                {"id": "copy", "type": "set", "values": {"copy": "{{ vars.token }}"}},
                {
                    "id": "read",
                    "type": "action",
                    "action": "tests.read",
                    "inputs": {"domain": "{{ vars.copy }}"},
                },
            ],
            "edges": [{"from": "copy", "to": "read"}, {"from": "read", "to": None}],
            "launch_form": {"kind": "inline", "schema": schema},
        }
    )
    request = _request_for(graph, variables={}, install_vars={"token": "install-token"})

    result, client, finish = await _drain(monkeypatch, request)

    assert result.failed == 0
    assert result.started == 1
    finish.assert_not_awaited()
    prepared = client.start_workflow.call_args.args[1]
    outcome = await run_dry_run(prepared, find_action=_find_domain)
    read = next(trace for trace in outcome.trace if trace.node_id == "read")
    assert read.inputs == {"domain": "install-token"}


@pytest.mark.asyncio
async def test_undeclared_form_reference_still_fails_through_the_drain(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    graph = _empty_launch_graph(
        {
            "id": "read",
            "type": "action",
            "action": "tests.read",
            "inputs": {"domain": "{{ form.missing }}"},
        },
        edges=[{"from": "read", "to": None}],
    )
    request = _request_for(graph, variables={}, install_vars={"domain": "corp"})

    result, client, finish = await _drain(monkeypatch, request)

    assert result.failed == 1
    client.start_workflow.assert_not_called()
    assert finish.await_args is not None
    assert "Invalid launch form input or secret usage" in finish.await_args.kwargs["error"]


@pytest.mark.asyncio
async def test_assigned_secret_alias_still_fails_through_the_drain(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    schema = {
        "type": "object",
        "title": "Launch",
        "properties": {"token": {"type": "string", "title": "Token", "format": "password"}},
        "required": [],
        "additionalProperties": False,
    }
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "copy",
            "nodes": [
                {"id": "copy", "type": "set", "values": {"alias": "{{ form.token }}"}},
                {
                    "id": "read",
                    "type": "action",
                    "action": "tests.read",
                    "inputs": {"domain": "{{ vars.alias }}"},
                },
            ],
            "edges": [{"from": "copy", "to": "read"}, {"from": "read", "to": None}],
            "launch_form": {"kind": "inline", "schema": schema},
        }
    )
    request = _request_for(graph, variables={}, install_vars={})

    result, client, finish = await _drain(monkeypatch, request)

    assert result.failed == 1
    client.start_workflow.assert_not_called()
    assert finish.await_args is not None
    assert "Invalid launch form input or secret usage" in finish.await_args.kwargs["error"]

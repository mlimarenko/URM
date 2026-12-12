"""Secret-marked action inputs accept only approved credential provenance.

The worker cannot classify an install/runtime ``vars`` value as secret, so a
secret action input may not read ``vars`` at all: only a direct secret form
reference (or a direct secret reference literal) keeps its approved provenance.
Normal inputs still accept nonsecret install vars independently of the launch
form. These tests go through the ordinary pending drain (``build_snapshot`` +
``validate_launch_variables``).
"""

from __future__ import annotations

from collections.abc import Callable
from types import SimpleNamespace
from typing import Any
from unittest.mock import AsyncMock, MagicMock

import pytest
from execution_fixtures import manifest_from_test_specs
from pydantic import BaseModel

from urm_worker import template_activities
from urm_worker.config import WorkerConfig
from urm_worker.graph import Graph
from urm_worker.plugins import ActionContext, ActionSpec
from urm_worker.template_contract import TemplateRunRequest, TemplateRunStartResult

_EMPTY_FORM = {
    "type": "object",
    "title": "Launch",
    "properties": {},
    "required": [],
    "additionalProperties": False,
}


class _SecretInput(BaseModel):
    model_config = {"json_schema_extra": {"writeOnly": True}}
    value: str


class _PublicInput(BaseModel):
    value: str


class _Output(BaseModel):
    ok: bool = True


async def _handler(_ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
    return _Output()


def _resolver(name: str, **_kwargs: object) -> ActionSpec:
    return ActionSpec(
        name=name,
        inputs=_SecretInput,
        outputs=_Output,
        handler=_handler,
        example_output={"ok": True},
    )


def _public_resolver(name: str, **_kwargs: object) -> ActionSpec:
    return ActionSpec(
        name=name,
        inputs=_PublicInput,
        outputs=_Output,
        handler=_handler,
        example_output={"ok": True},
    )


def _graph(
    nodes: list[dict[str, Any]],
    edges: list[dict[str, Any]],
    *,
    schema: dict[str, Any] | None = None,
) -> Graph:
    return Graph.model_validate(
        {
            "schema_version": 1,
            "start": nodes[0]["id"],
            "nodes": nodes,
            "edges": edges,
            "launch_form": {"kind": "inline", "schema": schema or _EMPTY_FORM},
        }
    )


def _request(
    graph: Graph,
    *,
    variables: dict[str, Any],
    install_vars: dict[str, Any],
    resolver: Callable[..., ActionSpec] = _resolver,
) -> TemplateRunRequest:
    return TemplateRunRequest(
        id="request-1",
        template_name="deploy",
        template_revision=1,
        body=graph.model_dump(mode="json", by_alias=True),
        variables=variables,
        install_vars=install_vars,
        execution_manifest=manifest_from_test_specs(graph, resolver),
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


def _secret_action(value: str) -> dict[str, Any]:
    return {"id": "read", "type": "action", "action": "tests.read", "inputs": {"value": value}}


def _assert_refused(result: TemplateRunStartResult, client: MagicMock, finish: AsyncMock) -> None:
    assert result.failed == 1
    client.start_workflow.assert_not_called()
    assert finish.await_args is not None
    assert "Invalid launch form input or secret usage" in finish.await_args.kwargs["error"]


@pytest.mark.asyncio
async def test_unassigned_install_var_into_secret_input_is_refused(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    graph = _graph([_secret_action("{{ vars.domain }}")], [{"from": "read", "to": None}])
    request = _request(graph, variables={}, install_vars={"domain": "corp"})

    result, client, finish = await _drain(monkeypatch, request)

    _assert_refused(result, client, finish)


@pytest.mark.asyncio
async def test_set_derived_nonsecret_chain_into_secret_input_is_refused(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    graph = _graph(
        [
            {"id": "copy", "type": "set", "values": {"copy": "{{ vars.domain }}"}},
            _secret_action("{{ vars.copy }}"),
        ],
        [{"from": "copy", "to": "read"}, {"from": "read", "to": None}],
    )
    request = _request(graph, variables={}, install_vars={"domain": "corp"})

    result, client, finish = await _drain(monkeypatch, request)

    _assert_refused(result, client, finish)


@pytest.mark.asyncio
async def test_same_name_secret_form_field_does_not_authorize_an_install_var(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    schema = {
        "type": "object",
        "title": "Launch",
        "properties": {"domain": {"type": "string", "title": "Domain", "format": "password"}},
        "required": [],
        "additionalProperties": False,
    }
    graph = _graph(
        [_secret_action("{{ vars.domain }}")],
        [{"from": "read", "to": None}],
        schema=schema,
    )
    request = _request(graph, variables={}, install_vars={"domain": "corp"})

    result, client, finish = await _drain(monkeypatch, request)

    _assert_refused(result, client, finish)


@pytest.mark.asyncio
async def test_direct_secret_form_into_secret_input_is_still_accepted(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    schema = {
        "type": "object",
        "title": "Launch",
        "properties": {"opaque": {"type": "string", "title": "Opaque", "writeOnly": True}},
        "required": [],
        "additionalProperties": False,
    }
    graph = _graph(
        [_secret_action("{{ form.opaque }}")],
        [{"from": "read", "to": None}],
        schema=schema,
    )
    request = _request(
        graph,
        variables={"opaque": "secret://fixture"},
        install_vars={},
    )

    result, client, finish = await _drain(monkeypatch, request)

    assert result.failed == 0
    assert result.started == 1
    finish.assert_not_awaited()
    assert client.start_workflow.await_count == 1
    assert client.start_workflow.await_count == 1


@pytest.mark.asyncio
async def test_nonsecret_install_var_into_normal_input_is_still_accepted(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    graph = _graph(
        [
            {
                "id": "read",
                "type": "action",
                "action": "tests.read",
                "inputs": {"value": "{{ vars.domain }}"},
            }
        ],
        [{"from": "read", "to": None}],
    )
    request = _request(
        graph,
        variables={},
        install_vars={"domain": "corp"},
        resolver=_public_resolver,
    )

    result, client, finish = await _drain(monkeypatch, request)

    assert result.failed == 0
    assert result.started == 1
    finish.assert_not_awaited()
    assert client.start_workflow.await_count == 1

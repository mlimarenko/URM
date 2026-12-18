"""Canonical action reexecution and compensation command identities."""

from __future__ import annotations

import asyncio
import logging
from datetime import UTC, datetime

import pytest

from urm_worker import run_template
from urm_worker.expressions import EXPRESSION_ENGINE_VERSION, PRODUCT_FILTERS
from urm_worker.graph import ActionNode, Graph
from urm_worker.template_contract import (
    COMPENSATE_ACTION_ACTIVITY,
    EXECUTE_ACTION_ACTIVITY,
    ActionExecutable,
    ActionPin,
    ExecuteActionInput,
    ExecuteActionResult,
    ExpressionEngineVersion,
    InlineFormOrigin,
    PinnedExecutionManifest,
    RunTemplateInput,
    RunTemplateSnapshot,
)

_REEXECUTION_ALLOWANCE = 2
_COMPENSATION_ALLOWANCE = 3


class _CapturedWorkflow:
    """Deterministic workflow replacement capturing current commands."""

    def __init__(self) -> None:
        self.commands: list[tuple[str, object]] = []
        self.logger = logging.getLogger("action-commands-test")

    def now(self) -> datetime:
        return datetime(2026, 1, 1, tzinfo=UTC)

    async def execute_activity(
        self, name: str, arg: object, **_kwargs: object
    ) -> ExecuteActionResult:
        self.commands.append((name, arg))
        return ExecuteActionResult(detail="ok", outputs={})

    def start_activity(
        self, name: str, arg: object, **kwargs: object
    ) -> asyncio.Task[ExecuteActionResult]:
        return asyncio.create_task(self.execute_activity(name, arg, **kwargs))


def _action_node(node_id: str) -> ActionNode:
    return ActionNode(id=node_id, action="tests.first")


def _pin() -> ActionPin:
    return ActionPin(
        name="tests.first",
        package="tests",
        content_digest="sha256:" + "0" * 64,
        inputs_schema={},
        outputs_schema={},
        form_check=False,
        undo=None,
    )


def _sent(fake: _CapturedWorkflow, activity_name: str) -> ExecuteActionInput:
    request = next(arg for name, arg in fake.commands if name == activity_name)
    assert isinstance(request, ExecuteActionInput)
    return request


@pytest.mark.asyncio
async def test_reexecution_keeps_identity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """A resumed node retains identity and its explicit total allowance."""
    fake = _CapturedWorkflow()
    monkeypatch.setattr(run_template, "workflow", fake)

    await run_template._execute_action(
        _action_node("second"),
        ExecuteActionInput(
            node_id="second",
            occurrence=1,
            action="tests.first",
            inputs={},
            attempt_offset=1,
            max_attempts=_REEXECUTION_ALLOWANCE,
            pin=_pin(),
        ),
        run_template.RunTemplate()._await_node,
    )

    sent = _sent(fake, EXECUTE_ACTION_ACTIVITY)
    assert sent.node_id == "second"
    assert sent.max_attempts == _REEXECUTION_ALLOWANCE


@pytest.mark.asyncio
async def test_compensation_carries_phase_and_allowance(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Compensation has its own phase and explicit allowance."""
    fake = _CapturedWorkflow()
    monkeypatch.setattr(run_template, "workflow", fake)

    manifest = PinnedExecutionManifest(
        actions=[
            ActionPin(
                name="tests.first",
                package="tests",
                content_digest="sha256:" + "0" * 64,
                inputs_schema={},
                outputs_schema={},
                form_check=False,
                undo=ActionExecutable(
                    name="tests.first.undo",
                    package="tests",
                    content_digest="sha256:" + "0" * 64,
                    inputs_schema={},
                    outputs_schema={},
                    form_check=False,
                ),
            )
        ],
        launch_form={
            "type": "object",
            "title": "Launch",
            "properties": {},
            "required": [],
            "additionalProperties": False,
        },
        late_forms={},
        launch_form_origin=InlineFormOrigin(kind="inline"),
        late_form_origins={},
    )
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "second",
            "nodes": [
                {"id": "second", "type": "action", "action": "tests.first"},
            ],
            "edges": [{"from": "second", "to": None}],
        }
    )
    request = RunTemplateInput(
        id="run-1",
        template_name="t",
        template_revision=1,
        snapshot=RunTemplateSnapshot(
            template_run_request_id="run-1",
            graph=graph,
            execution_manifest=manifest,
            expression_engine=ExpressionEngineVersion(
                version=EXPRESSION_ENGINE_VERSION, filters=list(PRODUCT_FILTERS)
            ),
        ),
    )

    await run_template._compensate([("second", "tests.first", {}, {}, 1)], [], request)

    sent = _sent(fake, COMPENSATE_ACTION_ACTIVITY)
    assert sent.node_id == "second"
    assert sent.phase == "compensation"
    assert sent.max_attempts == _COMPENSATION_ALLOWANCE
    assert sent.pin == manifest.actions[0]

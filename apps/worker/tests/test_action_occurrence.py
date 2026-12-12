"""Action visits and their compensations retain distinct identities."""

from types import SimpleNamespace
from typing import cast

import pytest
from temporalio import workflow

from urm_worker import run_template
from urm_worker.expressions import ExpressionEngine
from urm_worker.graph import ActionNode, Graph
from urm_worker.run_template import RetryCurrent
from urm_worker.template_contract import (
    ActionPin,
    ExecuteActionInput,
    ExecuteActionResult,
    RunTemplateInput,
    StepTrace,
)


@pytest.mark.asyncio
async def test_repeated_visits_and_reverse_compensation(monkeypatch: pytest.MonkeyPatch) -> None:
    pin = ActionPin(
        name="test.action",
        package="test",
        content_digest="sha256:" + "a" * 64,
        inputs_schema={},
        outputs_schema={},
        form_check=False,
        undo=None,
    )
    node = cast(
        ActionNode,
        SimpleNamespace(
            id="a", action="test.action", inputs={}, retry=None, name="A", type="action"
        ),
    )
    graph = cast(Graph, SimpleNamespace(node=lambda _: node))
    request = cast(
        RunTemplateInput,
        SimpleNamespace(snapshot=SimpleNamespace(graph=graph, execution_manifest=object())),
    )
    walk = run_template._Walk(
        request=request,
        graph=graph,
        engine=ExpressionEngine(salt="run"),
        context={"steps": {}},
        trace=[],
        completed=[],
        node_id="a",
        run_id="run",
    )
    seen: list[ExecuteActionInput] = []

    async def execute(
        _node: object, action: ExecuteActionInput, _await: object
    ) -> ExecuteActionResult:
        seen.append(action)
        if len(seen) == 1:
            trace = StepTrace(node_id="a", node_type="action", status="failed", detail="retry")
            raise run_template._StepFailedError(trace, "retry")
        return ExecuteActionResult(detail="ok", outputs={})

    async def compensate(
        _activity: object, action: ExecuteActionInput, **_kwargs: object
    ) -> ExecuteActionResult:
        seen.append(action)
        return ExecuteActionResult(detail="ok", outputs={})

    monkeypatch.setattr(run_template, "_execute_action", execute)
    monkeypatch.setattr(run_template, "_next_node_id", lambda *_args: None)
    monkeypatch.setattr(run_template, "action_pin", lambda *_args: pin)
    monkeypatch.setattr(workflow, "execute_activity", compensate)
    runner = run_template.RunTemplate()

    async def retry(*_args: object) -> RetryCurrent:
        return RetryCurrent()

    monkeypatch.setattr(runner, "_action_failure", retry)
    await runner._action_node(node, walk)
    await runner._action_node(node, walk)
    await run_template._compensate(walk.completed, walk.trace, request)
    assert [action.occurrence for action in seen] == [1, 1, 2, 2, 1]
    assert [action.phase for action in seen] == [
        "execution",
        "execution",
        "execution",
        "compensation",
        "compensation",
    ]
    assert [action.attempt_offset for action in seen] == [0, 1, 0, 0, 0]

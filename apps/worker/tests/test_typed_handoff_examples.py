"""Preview the shipped example bodies with synthetic frozen pins."""

import json
from pathlib import Path
from typing import Any

import pytest
from execution_fixtures import manifest_from_test_specs, subflow_pin

from urm_worker.dry_run import run_dry_run
from urm_worker.graph import Graph
from urm_worker.plugins import ActionSpec
from urm_worker.template_activities import build_snapshot
from urm_worker.template_contract import RunTemplateInput

EXAMPLES = Path(__file__).resolve().parents[3] / "templates/examples/typed-handoff"


def _no_actions(name: str) -> ActionSpec:
    raise AssertionError(f"Unexpected action: {name}")


def _request(variables: dict[str, Any]) -> RunTemplateInput:
    child = Graph.model_validate(json.loads((EXAMPLES / "child.json").read_text()))
    parent = Graph.model_validate(json.loads((EXAMPLES / "parent.json").read_text()))
    child_manifest = manifest_from_test_specs(child, _no_actions)
    pin = subflow_pin(child, child_manifest, template_name="typed-handoff-child")
    manifest = manifest_from_test_specs(parent, _no_actions).model_copy(
        update={"subflows": {"first": pin, "second": pin}}
    )
    snapshot = build_snapshot(
        parent, template_run_request_id="example", execution_manifest=manifest
    )
    return RunTemplateInput(
        id="example",
        template_name="typed-handoff-parent",
        template_revision=1,
        snapshot=snapshot,
        variables=variables,
    )


@pytest.mark.asyncio(loop_scope="session")
async def test_typed_handoff_preview_and_incompatible_input() -> None:
    values = {"name": "Ada", "count": 3, "enabled": True, "tags": ["one", "two"]}
    outcome = await run_dry_run(_request(values))
    assert outcome.status == "succeeded", outcome.error
    assert outcome.outputs == values
    assert [step.outputs for step in outcome.trace] == [values, values]

    invalid = await run_dry_run(_request({**values, "count": "three"}))
    assert invalid.status == "failed"
    assert invalid.error is not None
    assert "type" in invalid.error
    assert invalid.trace[0].node_id == "first"

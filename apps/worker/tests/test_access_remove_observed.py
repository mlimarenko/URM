"""Explicit adoption and exact-grant revocation through the process interpreter."""

import asyncio
from collections.abc import Mapping
from pathlib import Path
from typing import Any
from unittest.mock import AsyncMock
from uuid import uuid4

import pytest
from execution_fixtures import manifest_from_test_specs
from pydantic import ValidationError
from temporalio import activity
from temporalio.exceptions import ApplicationError
from temporalio.testing import WorkflowEnvironment
from temporalio.worker import Worker
from urm_access import plugin

from urm_worker import template_activities
from urm_worker.access_contract import AccessActionResult, SingleGrantActionResult
from urm_worker.graph import Graph
from urm_worker.plugins import ActionContext, ActionSpec, action_spec
from urm_worker.run_contract import REPORT_RUN_ACTIVITY, RunReport
from urm_worker.run_template import RunTemplate
from urm_worker.template_contract import (
    EXECUTE_ACTION_ACTIVITY,
    FINISH_TEMPLATE_RUN_ACTIVITY,
    ExecuteActionInput,
    ExecuteActionResult,
    FinishTemplateRun,
    LaunchFormSchema,
    PinnedExecutionManifest,
    RunTemplateInput,
)
from urm_worker.temporal import DATA_CONVERTER

PERSON = "11111111-1111-4111-8111-111111111111"
ACCOUNT = "22222222-2222-4222-8222-222222222222"
GROUP = "33333333-3333-4333-8333-333333333333"
GRANT = "44444444-4444-4444-8444-444444444444"
COMMAND = "55555555-5555-4555-8555-555555555555"
ROOT = Path(__file__).resolve().parents[3]


def receipt(action: str = "access.adopt") -> AccessActionResult:
    return AccessActionResult.model_validate(
        {
            "command_id": COMMAND,
            "action": action,
            "grant_ids": [GRANT],
            "command_state": "complete",
            "grants": [
                {
                    "id": GRANT,
                    "state": "revoked" if action == "access.revoke" else "active",
                    "apply_state": "applied",
                    "ownership": "urm" if action == "access.grant" else "adopted",
                    "expires_at": None,
                    "applied_at": None,
                    "revoked_at": "2026-01-01T00:00:00Z" if action == "access.revoke" else None,
                    "membership_removed_at": "2026-01-01T00:00:01Z"
                    if action == "access.revoke"
                    else None,
                    "write_in_flight": False,
                    "required_write": None,
                    "effect_state": "complete",
                    "reason_code": None,
                }
            ],
        }
    )


def inputs(action: str) -> dict[str, Any]:
    if action == "access.renew":
        return {
            "person_id": PERSON,
            "grant_id": GRANT,
            "expires_at": "2030-01-01T00:00:00Z",
            "notice_policy": {"stages": []},
        }
    return {
        "person_id": PERSON,
        "account_id": ACCOUNT,
        "group_id": GROUP,
        "expires_at": None,
        "notice_policy": {"stages": []},
        **({"accept_management": True} if action == "access.adopt" else {}),
    }


@pytest.mark.asyncio
@pytest.mark.parametrize("action", ["access.grant", "access.adopt", "access.renew"])
@pytest.mark.parametrize("case", ["valid", "empty", "multiple", "wrong_action", "incomplete"])
async def test_single_grant_public_projection(action: str, case: str) -> None:
    original = receipt(action)
    data = original.model_dump()
    if case == "empty":
        data.update(grant_ids=[], grants=[])
    elif case == "multiple":
        another = original.grants[0].model_copy(update={"id": uuid4()})
        data.update(
            grant_ids=sorted([original.grant_ids[0], another.id]),
            grants=[original.grants[0], another],
        )
    elif case == "wrong_action":
        data["action"] = "access.revoke"
    elif case == "incomplete":
        data.update(
            command_state="pending",
            grants=[original.grants[0].model_copy(update={"effect_state": "pending"})],
        )
    callback = AsyncMock(return_value=AccessActionResult.model_validate(data))
    ctx = ActionContext(secret_resolver=AsyncMock(), access_action=callback)
    spec = action_spec(getattr(plugin, action.split(".")[1]))
    assert spec is not None
    if case == "valid":
        result = await spec.invoke(ctx, inputs(action))
        assert isinstance(result, SingleGrantActionResult)
        assert str(result.grant.id) == GRANT
        assert "grant_ids" not in result.model_dump()
    else:
        action_inputs = inputs(action)
        with pytest.raises(ApplicationError) as error:
            await spec.invoke(ctx, action_inputs)
        assert error.value.non_retryable
        assert error.value.type == "AccessEffectUncertain"
    callback.assert_awaited_once()


@pytest.mark.asyncio
@pytest.mark.parametrize("action", ["access.grant", "access.adopt", "access.renew"])
@pytest.mark.parametrize(
    "contradiction",
    [{"write_in_flight": True}, {"required_write": "apply"}, {"required_write": "remove"}],
)
async def test_contradictory_complete_receipt_is_unproved(
    action: str, contradiction: dict[str, object]
) -> None:
    aggregate = receipt(action)
    grant = aggregate.grants[0].model_copy(update=contradiction)
    inconsistent = aggregate.model_copy(update={"grants": [grant]})
    with pytest.raises(ValidationError):
        SingleGrantActionResult.model_validate(
            {
                "command_id": aggregate.command_id,
                "action": action,
                "command_state": "complete",
                "grant": grant,
            }
        )
    callback = AsyncMock(return_value=inconsistent)
    spec = action_spec(getattr(plugin, action.split(".")[1]))
    assert spec is not None
    context = ActionContext(secret_resolver=AsyncMock(), access_action=callback)
    action_inputs = inputs(action)
    with pytest.raises(ApplicationError) as error:
        await spec.invoke(context, action_inputs)
    assert error.value.type == "AccessEffectUncertain"
    assert error.value.non_retryable
    assert error.value.__suppress_context__
    callback.assert_awaited_once()


@pytest.mark.parametrize("action", ["access.grant", "access.adopt", "access.renew"])
def test_single_grant_dry_run_example(action: str) -> None:
    result = SingleGrantActionResult.model_validate(plugin._single_example(action))
    assert result.action == action
    assert result.grant.ownership == ("adopted" if action == "access.adopt" else "urm")
    assert result.grant.apply_state == "applied"


def graph_and_manifest() -> tuple[Graph, PinnedExecutionManifest]:
    graph = Graph.model_validate_json((ROOT / "templates/access-remove-observed.json").read_text())

    def resolve(name: str) -> ActionSpec:
        spec = action_spec(getattr(plugin, name.split(".")[1]))
        assert spec is not None
        return spec

    return graph, manifest_from_test_specs(graph, resolve)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "case",
    [
        "success",
        "false",
        "missing",
        "adopt_failure",
        "revoke_unknown",
        "in_flight",
        "apply_pending",
        "remove_pending",
    ],
)
async def test_interpreter_requires_consent_and_preserves_grant(
    case: str, test_server_binary: Path
) -> None:
    graph, manifest = graph_and_manifest()
    snapshot = template_activities.build_snapshot(
        graph, template_run_request_id="proof", execution_manifest=manifest
    )
    values: dict[str, Any] = {
        "person_id": PERSON,
        "account_id": ACCOUNT,
        "group_id": GROUP,
        "accept_management": case != "false",
    }
    if case == "missing":
        values.pop("accept_management")
        launch_form = LaunchFormSchema.model_validate(manifest.launch_form)
        with pytest.raises(ValueError, match="required launch form property absent"):
            launch_form.validate_variables(values)
        return
    calls: list[str] = []

    async def callback(_inputs: Mapping[str, Any]) -> AccessActionResult:
        if case == "adopt_failure":
            raise ApplicationError("refused", non_retryable=True)
        result = receipt()
        if case in {"in_flight", "apply_pending", "remove_pending"}:
            change: dict[str, object] = (
                {"write_in_flight": True}
                if case == "in_flight"
                else {"required_write": "apply" if case == "apply_pending" else "remove"}
            )
            return result.model_copy(
                update={"grants": [result.grants[0].model_copy(update=change)]}
            )
        return result

    @activity.defn(name=EXECUTE_ACTION_ACTIVITY)
    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        calls.append(request.action)
        assert request.max_attempts == 1
        if request.action == "access.adopt":
            spec = action_spec(plugin.adopt)
            assert spec is not None
            result = await spec.invoke(
                ActionContext(secret_resolver=AsyncMock(), access_action=callback), request.inputs
            )
            return ExecuteActionResult(detail="adopted", outputs=result.model_dump(mode="json"))
        assert request.inputs == {"person_id": PERSON, "scope": "grant", "grant_id": GRANT}
        if case == "revoke_unknown":
            raise ApplicationError("effect_unknown", non_retryable=True)
        return ExecuteActionResult(
            detail="revoked", outputs=receipt("access.revoke").model_dump(mode="json")
        )

    @activity.defn(name=REPORT_RUN_ACTIVITY)
    async def report(_report: RunReport) -> None:
        return None

    @activity.defn(name=FINISH_TEMPLATE_RUN_ACTIVITY)
    async def finish(_finish: FinishTemplateRun) -> None:
        return None

    async with await WorkflowEnvironment.start_time_skipping(
        test_server_existing_path=str(test_server_binary), data_converter=DATA_CONVERTER
    ) as env:
        queue = f"remove-observed-{uuid4()}"
        async with Worker(
            env.client,
            task_queue=queue,
            workflows=[RunTemplate],
            activities=[execute, report, finish],
        ):
            result = await asyncio.wait_for(
                env.client.execute_workflow(
                    RunTemplate.run,
                    RunTemplateInput(
                        id="proof",
                        template_name="remove",
                        template_revision=1,
                        snapshot=snapshot,
                        variables=values,
                    ),
                    id=f"run-{uuid4()}",
                    task_queue=queue,
                ),
                timeout=20,
            )
    assert result.status == ("succeeded" if case == "success" else "failed")
    assert calls == (
        ["access.adopt", "access.revoke"]
        if case in {"success", "revoke_unknown"}
        else ["access.adopt"]
    )

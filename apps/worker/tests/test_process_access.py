"""Installed plugin inputs, provenance wire and honest directory-effect completion."""

from __future__ import annotations

import asyncio
import json
from dataclasses import replace
from functools import partial
from typing import Any
from unittest.mock import AsyncMock
from uuid import UUID

import httpx
import pytest
from pydantic import BaseModel, ValidationError
from temporalio.exceptions import ApplicationError
from temporalio.testing import ActivityEnvironment

from urm_worker import access_actions, grant_lifecycle, template_activities
from urm_worker.access_contract import AccessActionResult
from urm_worker.config import WorkerConfig
from urm_worker.internal_api import AccessActionEndpoint, InternalApiError, claim_grant_write
from urm_worker.plugins import ActionContext, DirectoryProvider, loader
from urm_worker.plugins.capabilities import (
    Capabilities,
    MembershipWriteOutcome,
    MembershipWriteRequest,
)
from urm_worker.plugins.resources import ResourceProviderSpec
from urm_worker.template_contract import ActionPin, ExecuteActionInput, JournalStepOpened

_ID = "11111111-1111-4111-8111-111111111111"
_COMMAND = "22222222-2222-4222-8222-222222222222"
_ACTUAL_ATTEMPT = 4
_MEMBER = "33333333-3333-4333-8333-333333333333"
_GROUP = "44444444-4444-4444-8444-444444444444"


def _pin(action: str = "access.grant") -> ActionPin:
    manifest = loader.load_manifest()
    plugin = next(plugin for plugin in manifest.plugins if plugin.package == "urm-access")
    spec = next(spec for spec in plugin.actions if spec.name == action)
    return ActionPin(
        name=spec.name,
        package=plugin.package,
        content_digest=plugin.content_digest,
        inputs_schema=spec.inputs.model_json_schema(),
        outputs_schema=spec.outputs.model_json_schema(),
        form_check=spec.form_check,
        undo=None,
    )


def _inputs() -> dict[str, Any]:
    return {
        "person_id": _ID,
        "account_id": _ID,
        "group_id": _ID,
        "expires_at": None,
        "notice_policy": {"stages": []},
    }


def _receipt(
    state: str = "complete", *, write: str | None = None, in_flight: bool = False
) -> dict[str, Any]:
    return {
        "command_id": _COMMAND,
        "action": "access.grant",
        "grant_ids": [_ID],
        "command_state": state,
        "grants": [
            {
                "id": _ID,
                "state": "active",
                "apply_state": "applied",
                "ownership": "urm",
                "expires_at": None,
                "applied_at": None,
                "revoked_at": None,
                "membership_removed_at": None,
                "write_in_flight": in_flight,
                "required_write": write,
                "effect_state": state,
                "reason_code": None,
            }
        ],
    }


def _claim_record() -> dict[str, Any]:
    """A winning write claim as the API returns it: targets, config and provider identity."""
    return {
        "grant_id": _ID,
        "member_ref": {"source_id": _ID, "resource_type": "user", "external_id": _MEMBER},
        "group_ref": {"source_id": _ID, "resource_type": "group", "external_id": _GROUP},
        "source_kind": "directory.claimed",
        "source_config": {"allow_writes": True},
        "package": "urm-claimed-directory",
        "content_digest": "sha256:" + "0" * 64,
        "resource_spec": {"version": 1},
    }


def _claimed_directory(
    calls: list[tuple[BaseModel, MembershipWriteRequest]], outcome: str
) -> type[DirectoryProvider]:
    """The provider an acquired claim binds: it records the write and touches no directory."""

    class ClaimedConfig(BaseModel):
        allow_writes: bool

    class ClaimedDirectory(DirectoryProvider):
        kind = "directory.claimed"
        config_schema = ClaimedConfig
        resources = ResourceProviderSpec(version=1)

        def capabilities(self) -> Capabilities:
            return Capabilities()

        async def membership_write(
            self,
            _ctx: ActionContext,
            config: BaseModel,
            request: MembershipWriteRequest,
        ) -> MembershipWriteOutcome:
            calls.append((config, request))
            if outcome == "error":
                raise TimeoutError("uncertain")
            if outcome == "cancelled":
                raise asyncio.CancelledError
            # A definite provider response is mandatory, including a no-op.
            return MembershipWriteOutcome(changed=outcome != "preexisting")

    return ClaimedDirectory


def test_installed_access_manifest_is_pinned_and_has_no_undo() -> None:
    for name in ("access.grant", "access.adopt", "access.renew", "access.revoke"):
        pin = _pin(name)
        assert pin.package == "urm-access"
        assert pin.content_digest.startswith("sha256:")
        assert pin.undo is None
        spec = loader.find_action(name, expected=pin)
        assert spec.inputs.model_json_schema()["additionalProperties"] is False
        assert spec.undo is None


@pytest.mark.parametrize(
    "update",
    [
        {"expires_at": "not-a-date"},
        {"expires_at": "2030-02-30T00:00:00Z"},
        {"expires_at": "2030-01-01"},
        {"expires_at": 1},
        {"person_id": "bad"},
        {"actor_id": _ID},
        {"notice_policy": None},
        {"notice_policy": {}},
        {"notice_policy": {"stages": [], "extra": True}},
    ],
)
def test_grant_inputs_reject_invalid_or_implicit_configuration(update: dict[str, Any]) -> None:
    model = loader.find_action("access.grant").inputs
    inputs = _inputs() | update
    with pytest.raises(ValidationError):
        model.model_validate(inputs)


@pytest.mark.parametrize(
    "field", ["person_id", "account_id", "group_id", "expires_at", "notice_policy"]
)
def test_grant_requires_every_configuration_field(field: str) -> None:
    inputs = _inputs()
    del inputs[field]
    model = loader.find_action("access.grant").inputs
    with pytest.raises(ValidationError):
        model.model_validate(inputs)


def test_adopt_renew_and_revoke_have_explicit_targets_and_consent() -> None:
    adopt = loader.find_action("access.adopt").inputs
    for consent in (None, False, 1, "true"):
        inputs = _inputs() | {"accept_management": consent}
        with pytest.raises(ValidationError):
            adopt.model_validate(inputs)
    adopt.model_validate(_inputs() | {"accept_management": True})
    renew = loader.find_action("access.renew").inputs
    renew.model_validate(
        {
            "person_id": _ID,
            "grant_id": _ID,
            "expires_at": "2030-01-01T00:00:00Z",
            "notice_policy": {"stages": []},
        }
    )
    revoke = loader.find_action("access.revoke").inputs
    revoke.model_validate({"person_id": _ID, "scope": "person"})
    revoke.model_validate({"person_id": _ID, "scope": "grant", "grant_id": _ID})
    for inputs in (
        {"person_id": _ID, "scope": "grant"},
        {"person_id": _ID, "scope": "person", "grant_id": _ID},
        {"person_id": _ID, "scope": "person", "grant_id": None},
    ):
        with pytest.raises(ValidationError):
            revoke.model_validate(inputs)


def _stage() -> dict[str, Any]:
    return {
        "id": "expiry",
        "timing": {"kind": "before_expiry", "offset_seconds": 0},
        "source_id": _ID,
        "recipients": {"kind": "holder"},
        "subject": "{person_display_name} {group_external_id} {expiry} {days}",
        "body": "\n\t",
    }


@pytest.mark.parametrize(
    "update",
    [
        {"id": "a b"},
        {"id": "x" * 65},
        {"subject": ""},
        {"subject": "x" * 161},
        {"subject": "line\nbreak"},
        {"body": "x" * 4001},
        {"body": "unsafe\x00"},
        {"body": "{unsupported}"},
        {"body": "{{ form.mail }}"},
        {"timing": {"kind": "before_expiry", "offset_seconds": -1}},
        {"timing": {"kind": "before_expiry", "offset_seconds": 315_360_001}},
        {"timing": {"kind": "before_expiry", "offset_seconds": True}},
        {"timing": {"kind": "expired", "offset_seconds": 0}},
        {"recipients": {"kind": "addresses", "addresses": []}},
        {"recipients": {"kind": "addresses", "addresses": ["a@example.org", "A@example.org"]}},
        {"recipients": {"kind": "addresses", "addresses": ["Name <a@example.org>"]}},
        {"recipients": {"kind": "addresses", "addresses": ["a@-example.org"]}},
        {"source_id": "bad"},
        {"extra": True},
    ],
)
def test_notice_policy_matches_bounds_and_literal_placeholders(update: dict[str, Any]) -> None:
    model = loader.find_action("access.grant").inputs
    inputs = _inputs() | {"notice_policy": {"stages": [_stage() | update]}}
    with pytest.raises(ValidationError):
        model.model_validate(inputs)


def test_policy_count_unique_ids_and_maximum_identity_bound() -> None:
    model = loader.find_action("access.grant").inputs
    for stages in ([_stage()] * 2, [_stage() | {"id": str(i)} for i in range(21)]):
        inputs = _inputs() | {"notice_policy": {"stages": stages}}
        with pytest.raises(ValidationError):
            model.model_validate(inputs)
    stages = [
        _stage()
        | {
            "id": str(i),
            "recipients": {
                "kind": "addresses",
                "addresses": [f"qa{j}@example.org" for j in range(100)],
            },
        }
        for i in range(20)
    ]
    model.model_validate(_inputs() | {"notice_policy": {"stages": stages}})


@pytest.mark.parametrize(
    "update",
    [
        {"grant_ids": []},
        {"grant_ids": [_ID, _ID]},
        {"command_state": "uncertain"},
        {"actor_id": _ID},
    ],
)
def test_receipt_rejects_inconsistent_effect_evidence(update: dict[str, Any]) -> None:
    receipt = _receipt() | update
    with pytest.raises(ValidationError):
        AccessActionResult.model_validate(receipt)


@pytest.mark.asyncio
async def test_plugin_without_activity_callback_cannot_mutate() -> None:
    spec = loader.find_action("access.grant")
    ctx = ActionContext(secret_resolver=AsyncMock())
    inputs = _inputs()
    with pytest.raises(ApplicationError) as refusal:
        await spec.invoke(ctx, inputs)
    assert refusal.value.non_retryable
    assert refusal.value.type == "AccessActivityRequired"


@pytest.mark.asyncio
async def test_matching_fresh_admission_rejection_never_calls_writer(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        assert request.method == "POST"
        return httpx.Response(
            409,
            json={
                "code": "access_admission_rejected",
                "temporal_run_id": "run",
                "step_id": _ID,
                "attempt": 1,
                "action": "access.grant",
            },
        )

    writer = AsyncMock(side_effect=AssertionError("must not invoke writer"))
    monkeypatch.setattr(access_actions, "apply_grant_membership", writer)
    endpoint = AccessActionEndpoint(
        "run", _ID, 1, _pin(), "http://api.invalid", "test", httpx.MockTransport(handler)
    )
    process_access_action = access_actions.ProcessAccessAction(endpoint)
    inputs = _inputs()
    with pytest.raises(ApplicationError) as refusal:
        await process_access_action(inputs)
    assert refusal.value.type == "AccessAdmissionRejected"
    assert refusal.value.non_retryable
    writer.assert_not_awaited()


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "update",
    [
        {"temporal_run_id": "other"},
        {"step_id": _COMMAND},
        {"attempt": 2},
        {"attempt": True},
        {"action": "access.revoke"},
        {"code": "other"},
        {"extra": "unexpected"},
    ],
)
async def test_unmatched_admission_marker_is_uncertain(
    monkeypatch: pytest.MonkeyPatch, update: dict[str, Any]
) -> None:
    marker = {
        "code": "access_admission_rejected",
        "temporal_run_id": "run",
        "step_id": _ID,
        "attempt": 1,
        "action": "access.grant",
    } | update
    transport = httpx.MockTransport(lambda _request: httpx.Response(409, json=marker))
    writer = AsyncMock(side_effect=AssertionError("must not invoke writer"))
    monkeypatch.setattr(access_actions, "apply_grant_membership", writer)
    endpoint = AccessActionEndpoint("run", _ID, 1, _pin(), "http://api.invalid", "test", transport)
    process_access_action = access_actions.ProcessAccessAction(endpoint)
    inputs = _inputs()
    with pytest.raises(ApplicationError) as refusal:
        await process_access_action(inputs)
    assert refusal.value.type == "AccessEffectUncertain"
    assert refusal.value.non_retryable
    writer.assert_not_awaited()


@pytest.mark.asyncio
@pytest.mark.parametrize("response", ["server_error", "success", "malformed", "missing_field"])
async def test_non_refusal_response_never_proves_admission_rejected(
    monkeypatch: pytest.MonkeyPatch, response: str
) -> None:
    marker = {
        "code": "access_admission_rejected",
        "temporal_run_id": "run",
        "step_id": _ID,
        "attempt": 1,
        "action": "access.grant",
    }

    def handler(_request: httpx.Request) -> httpx.Response:
        if response == "malformed":
            return httpx.Response(409, content=b"{")
        if response == "missing_field":
            return httpx.Response(
                409, json={key: value for key, value in marker.items() if key != "step_id"}
            )
        return httpx.Response(500 if response == "server_error" else 200, json=marker)

    writer = AsyncMock(side_effect=AssertionError("must not invoke writer"))
    monkeypatch.setattr(access_actions, "apply_grant_membership", writer)
    endpoint = AccessActionEndpoint(
        "run", _ID, 1, _pin(), "http://api.invalid", "test", httpx.MockTransport(handler)
    )
    process_access_action = access_actions.ProcessAccessAction(endpoint)
    inputs = _inputs()
    with pytest.raises(ApplicationError) as refusal:
        await process_access_action(inputs)
    assert refusal.value.type == "AccessEffectUncertain"
    assert refusal.value.non_retryable
    writer.assert_not_awaited()


@pytest.mark.asyncio
async def test_admission_marker_on_accepted_command_read_remains_uncertain() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        if request.method == "POST":
            return httpx.Response(200, json=_receipt())
        return httpx.Response(
            409,
            json={
                "code": "access_admission_rejected",
                "temporal_run_id": "run",
                "step_id": _ID,
                "attempt": 1,
                "action": "access.grant",
            },
        )

    endpoint = AccessActionEndpoint(
        "run", _ID, 1, _pin(), "http://api.invalid", "test", httpx.MockTransport(handler)
    )
    process_access_action = access_actions.ProcessAccessAction(endpoint)
    inputs = _inputs()
    with pytest.raises(ApplicationError) as refusal:
        await process_access_action(inputs)
    assert refusal.value.type == "AccessEffectUncertain"


@pytest.mark.asyncio
async def test_post_and_get_use_actual_opened_identity_and_full_pin() -> None:
    pin = _pin()
    calls: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        calls.append(request)
        return httpx.Response(200, json=_receipt())

    endpoint = AccessActionEndpoint(
        "run/opaque", _ID, 3, pin, "http://api.invalid", "test", httpx.MockTransport(handler)
    )
    result = await endpoint.submit(_inputs())
    assert result.command_id == UUID(_COMMAND)
    await endpoint.read(_COMMAND)
    assert json.loads(calls[0].content) == {
        "step_id": _ID,
        "attempt": 3,
        "pin": pin.model_dump(mode="json"),
        "inputs": _inputs(),
    }
    assert calls[0].url.raw_path == b"/internal/runs/run%2Fopaque/access-actions"
    assert dict(calls[1].url.params) == {"step_id": _ID, "attempt": "3"}


@pytest.mark.parametrize("state", ["pending", "failed", "uncertain", "complete"])
@pytest.mark.parametrize("in_flight", [False, True])
@pytest.mark.parametrize("write", ["apply", "remove", None])
def test_membership_write_requires_pending_unclaimed_effect(
    state: str, in_flight: bool, write: str | None
) -> None:
    grant = AccessActionResult.model_validate(
        _receipt(state, write=write, in_flight=in_flight)
    ).grants[0]
    expected = write if state == "pending" and not in_flight else None
    assert access_actions._required_membership_write(grant) == expected


@pytest.mark.asyncio
@pytest.mark.parametrize("state", ["pending", "failed", "uncertain", "complete"])
@pytest.mark.parametrize("in_flight", [False, True])
async def test_command_never_succeeds_without_complete_receipt(
    monkeypatch: pytest.MonkeyPatch, state: str, in_flight: bool
) -> None:
    endpoint = AccessActionEndpoint("run", _ID, 2, _pin(), "http://api.invalid", "test")
    submit = AsyncMock(
        return_value=AccessActionResult.model_validate(
            _receipt("pending", write="apply", in_flight=in_flight)
        )
    )
    read = AsyncMock(return_value=AccessActionResult.model_validate(_receipt(state)))
    monkeypatch.setattr(AccessActionEndpoint, "submit", submit)
    monkeypatch.setattr(AccessActionEndpoint, "read", read)
    writer = AsyncMock(return_value="unclaimed")
    monkeypatch.setattr(access_actions, "apply_grant_membership", writer)
    command = access_actions.ProcessAccessAction(endpoint)
    inputs = _inputs()
    if state == "complete":
        assert (await command(_inputs())).command_state == "complete"
    else:
        with pytest.raises(ApplicationError) as refusal:
            await command(inputs)
        assert refusal.value.type == "AccessEffectIncomplete"
        assert refusal.value.non_retryable
    assert writer.await_count == (0 if in_flight else 1)
    read.assert_awaited_once_with(_COMMAND)


@pytest.mark.asyncio
async def test_template_context_binds_opened_step_and_actual_attempt(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    pin = _pin()
    observed: list[AccessActionEndpoint] = []

    async def execute(
        self: access_actions.ProcessAccessAction, inputs: dict[str, Any]
    ) -> AccessActionResult:
        observed.append(self.endpoint)
        assert inputs == _inputs()
        return AccessActionResult.model_validate(_receipt())

    monkeypatch.setattr(access_actions.ProcessAccessAction, "__call__", execute)
    monkeypatch.setattr(template_activities, "report_step_logs", AsyncMock())
    monkeypatch.setattr(template_activities, "report_step_tools", AsyncMock())
    opened = AsyncMock(
        return_value=JournalStepOpened(
            step_id=_ID,
            attempt_id=_COMMAND,
            next_seq=1,
            next_invocation=1,
            artifact_bytes=0,
        )
    )
    closed = AsyncMock()
    monkeypatch.setattr(template_activities, "open_journal_step", opened)
    monkeypatch.setattr(template_activities, "close_journal_attempt", closed)
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "test")
    env = ActivityEnvironment()
    env.info = replace(env.info, workflow_run_id="run", attempt=2)
    activities = template_activities.TemplateActivities(WorkerConfig(health_listen="127.0.0.1:0"))
    result = await env.run(
        activities.execute_action,
        ExecuteActionInput(
            occurrence=1,
            node_id="grant",
            action=pin.name,
            inputs=_inputs(),
            pin=pin,
            attempt_offset=2,
            max_attempts=_ACTUAL_ATTEMPT,
        ),
    )
    assert result.outputs["command_state"] == "complete"
    assert result.outputs["command_id"] == _COMMAND
    assert result.outputs["grant"]["id"] == _ID
    assert "grant_ids" not in result.outputs
    assert "grants" not in result.outputs
    assert observed[0].step_id == _ID
    assert observed[0].attempt == _ACTUAL_ATTEMPT
    assert observed[0].temporal_run_id == "run"
    assert observed[0].pin == pin
    assert opened.call_args.args[1].attempt == _ACTUAL_ATTEMPT
    assert closed.call_args.args[0] == _ID
    assert closed.call_args.args[1] == _ACTUAL_ATTEMPT
    assert closed.call_args.args[2].status == "succeeded"


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "failure", ["forbidden", "conflict", "lost_post", "lost_get", "bad_receipt"]
)
async def test_failed_or_uncertain_transport_never_succeeds_or_invokes_provider(
    monkeypatch: pytest.MonkeyPatch,
    failure: str,
) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        if failure == "forbidden":
            return httpx.Response(403)
        if failure == "conflict":
            return httpx.Response(409)
        if (failure == "lost_post" and request.method == "POST") or (
            failure == "lost_get" and request.method == "GET"
        ):
            raise httpx.ReadTimeout("lost response", request=request)
        if failure == "bad_receipt":
            return httpx.Response(200, json={"command_state": "complete"})
        return httpx.Response(200, json=_receipt())

    writer = AsyncMock(side_effect=AssertionError("must not invoke writer"))
    monkeypatch.setattr(access_actions, "apply_grant_membership", writer)
    endpoint = AccessActionEndpoint(
        "run", _ID, 1, _pin(), "http://api.invalid", "test", httpx.MockTransport(handler)
    )
    command = access_actions.ProcessAccessAction(endpoint)
    inputs = _inputs()
    with pytest.raises(ApplicationError) as refusal:
        await command(inputs)
    assert refusal.value.type == "AccessEffectUncertain"
    assert refusal.value.non_retryable
    writer.assert_not_called()


@pytest.mark.asyncio
@pytest.mark.parametrize("action", ["access.adopt", "access.renew", "access.revoke"])
async def test_complete_domain_changes_do_not_invoke_directory_writers(
    monkeypatch: pytest.MonkeyPatch,
    action: str,
) -> None:
    receipt = AccessActionResult.model_validate(_receipt() | {"action": action})
    monkeypatch.setattr(AccessActionEndpoint, "submit", AsyncMock(return_value=receipt))
    monkeypatch.setattr(AccessActionEndpoint, "read", AsyncMock(return_value=receipt))
    apply = AsyncMock(side_effect=AssertionError("no add"))
    remove = AsyncMock(side_effect=AssertionError("no remove"))
    monkeypatch.setattr(access_actions, "apply_grant_membership", apply)
    monkeypatch.setattr(access_actions, "remove_grant_membership", remove)
    endpoint = AccessActionEndpoint("run", _ID, 1, _pin(action), "http://api.invalid", "test")
    assert await access_actions.ProcessAccessAction(endpoint)({}) == receipt
    apply.assert_not_called()
    remove.assert_not_called()


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ["apply", "remove"])
@pytest.mark.parametrize(
    "outcome", ["success", "unclaimed", "preexisting", "error", "lost_result", "cancelled"]
)
async def test_process_and_sweep_share_claim_guarded_single_writer(
    monkeypatch: pytest.MonkeyPatch,
    kind: str,
    outcome: str,
) -> None:
    calls: list[tuple[BaseModel, MembershipWriteRequest]] = []
    claims: list[str] = []
    reports: list[dict[str, object]] = []
    pin = _pin("access.grant" if kind == "apply" else "access.revoke")
    # Claim record as ``POST /internal/grants/{id}/write-claim`` returns it for a
    # winning claim: the membership targets, the source configuration reference
    # and the frozen provider identity that is bound before any I/O.
    record = _claim_record()

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("write-claim"):
            body = json.loads(request.content)
            assert body["kind"] == kind
            claims.append(body["operation_id"])
            won = outcome != "unclaimed" and len(claims) == 1
            return httpx.Response(200, json={"claimed": won, "record": record if won else None})
        if request.method == "POST":
            receipt = _receipt("pending", write=kind)
        else:
            state = (
                "complete"
                if outcome == "success" or (kind == "remove" and outcome == "preexisting")
                else "uncertain"
            )
            receipt = _receipt(state)
        receipt["action"] = pin.name
        return httpx.Response(200, json=receipt)

    transport = httpx.MockTransport(handler)
    monkeypatch.setattr(
        grant_lifecycle, "claim_grant_write", partial(claim_grant_write, transport=transport)
    )
    monkeypatch.setattr(
        grant_lifecycle,
        "select_resource_provider",
        lambda _pin: _claimed_directory(calls, outcome),
    )

    async def report(_grant_id: str, **kwargs: object) -> None:
        assert kwargs["operation_id"] == claims[0]
        reports.append(kwargs)
        if outcome == "lost_result":
            raise InternalApiError("lost acknowledgement")

    monkeypatch.setattr(grant_lifecycle, "report_grant_apply", report)
    monkeypatch.setattr(grant_lifecycle, "report_grant_removed", report)
    command = access_actions.ProcessAccessAction(
        AccessActionEndpoint(
            "run",
            _ID,
            1,
            pin,
            "http://api.invalid",
            "test",
            transport,
        )
    )
    if outcome == "cancelled":
        with pytest.raises(asyncio.CancelledError):
            await command({})
    elif outcome == "success" or (kind == "remove" and outcome == "preexisting"):
        assert (await command({})).command_state == "complete"
    else:
        with pytest.raises(ApplicationError) as refusal:
            await command({})
        assert refusal.value.non_retryable
    assert len(calls) == (0 if outcome == "unclaimed" else 1)
    if calls:
        config, request = calls[0]
        assert config.model_dump() == {"allow_writes": True}
        assert request.kind == kind
        assert request.member_ref.external_id == _MEMBER
        assert request.group_ref.external_id == _GROUP
        assert request.member_ref.source_id == request.group_ref.source_id
    # A later independent sweep uses the same claim and cannot repeat the effect.
    writer = (
        grant_lifecycle.apply_grant_membership
        if kind == "apply"
        else grant_lifecycle.remove_grant_membership
    )
    assert await writer(_ID, api_url="http://api.invalid", internal_token="test") == "unclaimed"
    assert len(calls) == (0 if outcome == "unclaimed" else 1)
    if kind == "apply" and reports:
        assert reports[0]["owned"] is (outcome not in {"preexisting", "error"})

"""Late-form activities: canonical HTTP journal, state, and revision-only hints."""

from __future__ import annotations

import asyncio
import json
import secrets
from collections.abc import Callable
from dataclasses import replace
from pathlib import Path
from typing import Any
from unittest.mock import AsyncMock, MagicMock, patch

import httpx
import pytest
from execution_fixtures import EMPTY_LAUNCH_FORM
from pydantic import BaseModel, SecretStr, ValidationError
from temporalio import activity
from temporalio.client import Client
from temporalio.exceptions import ApplicationError
from temporalio.service import RPCError, RPCStatusCode
from temporalio.testing import ActivityEnvironment
from test_plugin_directory_ldap import _config_with
from urm_directory_ldap.plugin import check_user_create

from urm_worker import template_activities
from urm_worker.config import WorkerConfig
from urm_worker.graph import FormNode
from urm_worker.internal_api import InternalApiError, _Endpoint
from urm_worker.plugins import (
    ActionContext,
    FormCheckIssue,
    FormCheckResult,
    SecretRef,
    action,
    action_spec,
)
from urm_worker.template_activities import TemplateActivities, resolve_secret_references
from urm_worker.template_contract import (
    ActionPin,
    CompleteRunForm,
    InlineFormOrigin,
    JournalStepOpen,
    OpenRunForm,
    PinnedExecutionManifest,
    TemplateRunStartResult,
)
from urm_worker.temporal import activities

_BATCH_LIMIT = 100


@pytest.mark.asyncio
async def test_shipped_directory_confirmation_invalid_login_produces_successor_not_run_failure(
    config: WorkerConfig,
    monkeypatch: pytest.MonkeyPatch,
    install_http: Callable[[Callable[[httpx.Request], httpx.Response]], None],
) -> None:
    spec = action_spec(check_user_create)
    assert spec is not None
    body = json.loads((Path(__file__).parents[3] / "templates/onboarding.json").read_text())
    raw = next(node for node in body["nodes"] if node["id"] == "confirm_identity")
    node = FormNode.model_validate(raw)
    # Mailbox mode is independent; this scoped integration executes the shipped
    # directory declaration and its actual SDK without replacing validation.
    node = node.model_copy(update={"checks": [node.checks[0]]})
    schema = raw["form"]["schema"]
    pin = ActionPin(
        name=spec.name,
        package="urm-directory-ldap",
        content_digest="sha256:" + "a" * 64,
        inputs_schema=spec.inputs.model_json_schema(),
        outputs_schema=spec.outputs.model_json_schema(),
        form_check=True,
        undo=None,
    )
    candidate = {
        "login": "bad login",
        "given_name": "Jane",
        "surname": "Doe",
        "mail": "jane@example.test",
    }
    state = _state(node_id=node.id, schema=schema, values=candidate)
    secret = AsyncMock(side_effect=AssertionError("invalid candidate cannot resolve secrets"))

    async def invoke(
        _self: TemplateActivities,
        _spec: object,
        rendered: dict[str, Any],
        _state: dict[str, Any],
        _check: str,
    ) -> BaseModel:
        return await spec.invoke(ActionContext(secret_resolver=secret), rendered)

    monkeypatch.setattr(template_activities, "find_action", MagicMock(return_value=spec))
    monkeypatch.setattr(TemplateActivities, "_invoke_form_check", invoke)
    decisions = []

    def http(request: httpx.Request) -> httpx.Response:
        if request.method == "GET":
            return httpx.Response(200, json=state)
        payload = json.loads(request.content)
        decisions.append(payload)
        return httpx.Response(
            200,
            json={
                **state,
                "status": "cleared",
                "outcome": "rejected",
                "revision": 3,
                "successor_id": "correction-wait",
                "values": None,
            },
        )

    install_http(http)
    result = await ActivityEnvironment().run(
        TemplateActivities(config).complete_run_form,
        CompleteRunForm(
            wait_id="wait",
            revision=2,
            node=node,
            manifest=PinnedExecutionManifest(
                actions=[pin],
                launch_form=EMPTY_LAUNCH_FORM,
                late_forms={node.id: schema},
                launch_form_origin=InlineFormOrigin(kind="inline"),
                late_form_origins={node.id: InlineFormOrigin(kind="inline")},
            ),
            expression_salt="original",
            context={
                "form": {
                    "directory_source": _config_with(allow_writes=False).model_dump(mode="json")
                }
            },
        ),
    )
    assert result["successor_id"] == "correction-wait"
    assert decisions == [
        {
            "revision": 2,
            "checks": [
                {
                    "check_id": "directory_identity",
                    "valid": False,
                    "issues": [{"field": "login", "reason_code": "invalid"}],
                }
            ],
        }
    ]
    secret.assert_not_awaited()


@pytest.mark.asyncio
async def test_two_sdk_check_results_preserve_all_34_fields_for_api_aggregation(
    config: WorkerConfig,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    schema = {
        "type": "object",
        "title": "Confirm",
        "additionalProperties": False,
        "properties": {f"field{i}": {"type": "string", "title": f"Field {i}"} for i in range(34)},
        "required": [],
    }
    pin = ActionPin(
        name="test.available",
        package="fixture",
        content_digest="sha256:" + "a" * 64,
        inputs_schema={"type": "object"},
        outputs_schema=FormCheckResult.model_json_schema(),
        form_check=True,
        undo=None,
    )
    node = FormNode.model_validate(
        {
            "id": "form-node",
            "type": "form",
            "form": {"kind": "inline", "schema": schema},
            "checks": [
                {
                    "id": name,
                    "action": pin.name,
                    "inputs": {
                        f"field{i}": "{{ answer.field" + str(i) + " }}"
                        for i in range(offset, offset + 17)
                    },
                }
                for name, offset in [("first", 0), ("second", 17)]
            ],
        }
    )
    request = CompleteRunForm(
        wait_id="wait",
        revision=2,
        node=node,
        manifest=PinnedExecutionManifest(
            actions=[pin],
            launch_form=EMPTY_LAUNCH_FORM,
            late_forms={node.id: schema},
            launch_form_origin=InlineFormOrigin(kind="inline"),
            late_form_origins={node.id: InlineFormOrigin(kind="inline")},
        ),
        expression_salt="original",
    )
    state = _state(schema=schema, values={f"field{i}": "candidate" for i in range(34)})
    monkeypatch.setattr(TemplateActivities, "get_run_form", AsyncMock(return_value=state))
    monkeypatch.setattr(
        template_activities, "find_action", MagicMock(return_value=MagicMock(form_check=True))
    )
    invoke = AsyncMock(
        side_effect=[
            FormCheckResult(
                valid=False,
                issues=[
                    FormCheckIssue(input_path=f"/field{i}", reason_code="occupied")
                    for i in range(offset, offset + 17)
                ],
            )
            for offset in [0, 17]
        ]
    )
    monkeypatch.setattr(TemplateActivities, "_invoke_form_check", invoke)
    receipts = await TemplateActivities(config)._form_checks(request, state)
    assert [len(receipt["issues"]) for receipt in receipts] == [17, 17]
    assert {issue["field"] for receipt in receipts for issue in receipt["issues"]} == {
        f"field{i}" for i in range(34)
    }
    assert invoke.await_count == len(node.checks)


@pytest.mark.asyncio
async def test_authority_change_between_checks_skips_second_handler(
    config: WorkerConfig, monkeypatch: pytest.MonkeyPatch
) -> None:
    schema = {
        "type": "object",
        "title": "Confirm",
        "additionalProperties": False,
        "properties": {},
        "required": [],
    }
    node = FormNode.model_validate(
        {
            "id": "form-node",
            "type": "form",
            "form": {"kind": "inline", "schema": schema},
            "checks": [
                {"id": name, "action": "test.available", "inputs": {}}
                for name in ("first", "second")
            ],
        }
    )
    request = CompleteRunForm(
        wait_id="wait",
        revision=2,
        node=node,
        manifest=PinnedExecutionManifest(
            actions=[],
            launch_form=EMPTY_LAUNCH_FORM,
            late_forms={node.id: schema},
            launch_form_origin=InlineFormOrigin(kind="inline"),
            late_form_origins={node.id: InlineFormOrigin(kind="inline")},
        ),
        expression_salt="original",
    )
    state = _state(schema=schema, values={})
    denied = {**state, "status": "cleared", "outcome": "authorization_denied", "revision": 3}
    monkeypatch.setattr(TemplateActivities, "get_run_form", AsyncMock(side_effect=[state, denied]))
    handler = AsyncMock(return_value=[])
    monkeypatch.setattr(TemplateActivities, "_checked_form_issues", handler)
    activities = TemplateActivities(config)
    with pytest.raises(template_activities._FormAuthorityChangedError):
        await activities._form_checks(request, state)
    assert handler.await_count == 1
    assert handler.await_args is not None
    assert handler.await_args.args[0].id == "first"


@pytest.mark.asyncio
async def test_completion_retry_reads_recorded_rejection_without_rechecking(
    config: WorkerConfig,
    install_http: Callable[[Callable[[httpx.Request], httpx.Response]], None],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    rejected = _state(status="cleared", outcome="rejected", revision=3, successor_id="fresh-wait")
    calls: list[str] = []

    def http(request: httpx.Request) -> httpx.Response:
        calls.append(request.method)
        return httpx.Response(200, json=rejected)

    install_http(http)
    checks = AsyncMock(side_effect=AssertionError("recorded outcome must not invoke checks"))
    monkeypatch.setattr(TemplateActivities, "_form_checks", checks)
    result = await ActivityEnvironment().run(
        TemplateActivities(config).complete_run_form, CompleteRunForm(wait_id="wait", revision=2)
    )
    assert result["successor_id"] == "fresh-wait"
    assert calls == ["GET"]
    checks.assert_not_awaited()


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "mode",
    [
        "occupied",
        "provider-error",
        "missing-source",
        "missing-secret",
        "unmapped",
        "malformed",
        "ineligible",
        "schema-mismatch",
        "code-mismatch",
        "timeout",
        "authorization_denied",
        "run_terminal",
        "cleanup",
        "malformed-result",
        "guard-string",
    ],
)
async def test_form_candidate_checks_use_sdk_and_actual_attempt_identity(  # noqa: PLR0915 — one shared fixture exercises resolution, delivery and authority boundaries
    config: WorkerConfig,
    monkeypatch: pytest.MonkeyPatch,
    install_http: Callable[[Callable[[httpx.Request], httpx.Response]], None],
    mode: str,
) -> None:
    class Inputs(BaseModel):
        email: str
        source: dict[str, str]

    observed = []
    secret_value = secrets.token_hex(16)
    credential = "secret://00000000-0000-0000-0000-000000000001"
    resolve_source = AsyncMock(return_value={"credential": credential})
    resolve_secret = AsyncMock(return_value=SecretStr(secret_value))
    if mode == "missing-source":
        resolve_source.side_effect = RuntimeError("provider-private-text")
    if mode == "missing-secret":
        resolve_secret.side_effect = RuntimeError("provider-private-text")
    monkeypatch.setattr(template_activities, "_source_config_resolver", lambda **_: resolve_source)
    monkeypatch.setattr(template_activities, "secret_resolver", lambda **_: resolve_secret)

    @action("test.available", inputs=Inputs, outputs=FormCheckResult, form_check=True)
    async def check(ctx: ActionContext, inputs: Inputs) -> FormCheckResult:
        observed.append((ctx.idempotency_key, inputs.email))
        resolved_credential = await ctx.secret(SecretRef(inputs.source["credential"]))
        assert resolved_credential.get_secret_value() == secret_value
        if mode == "provider-error":
            raise RuntimeError("provider-private-text")
        await ctx.run_tool(["/usr/bin/true"], tool="availability", timeout_seconds=5)
        if mode == "malformed-result":
            return FormCheckResult.model_construct(valid="true", issues=[])
        if mode in ("timeout", "authorization_denied", "run_terminal"):
            state.update(status="cleared", revision=3, outcome=mode, values=None)
        return FormCheckResult(
            valid=False,
            issues=[
                FormCheckIssue(
                    input_path="/source/credential"
                    if mode == "unmapped"
                    else "/absent"
                    if mode == "malformed"
                    else "/email",
                    reason_code="occupied",
                )
            ],
        )

    spec = action_spec(check)
    assert spec is not None
    pin = ActionPin(
        name="test.available",
        package="fixture",
        content_digest="sha256:" + "a" * 64,
        inputs_schema=Inputs.model_json_schema(),
        outputs_schema=FormCheckResult.model_json_schema(),
        form_check=mode != "ineligible",
        undo=None,
    )

    def load(name: str, *, expected: ActionPin) -> object:
        if mode == "code-mismatch":
            raise RuntimeError("code mismatch")
        assert name == pin.name
        assert expected == pin
        return spec

    monkeypatch.setattr(template_activities, "find_action", load)
    schema = {
        "type": "object",
        "title": "Confirm",
        "properties": {"email": {"type": "string", "title": "Email"}},
        "required": ["email"],
        "additionalProperties": False,
    }
    node = FormNode.model_validate(
        {
            "id": "form-node",
            "type": "form",
            "form": {"kind": "inline", "schema": schema},
            "checks": [
                {
                    "id": "availability",
                    "action": pin.name,
                    "inputs": {"email": "{{ answer.email }}", "source": "configured"},
                }
            ],
        }
    )
    if mode in ("timeout", "authorization_denied", "run_terminal"):
        node = node.model_copy(
            update={"checks": [*node.checks, node.checks[0].model_copy(update={"id": "second"})]}
        )
    if mode == "guard-string":
        node = node.model_copy(
            update={"checks": [node.checks[0].model_copy(update={"when": "answer.email"})]}
        )
    request = CompleteRunForm(
        wait_id="wait",
        revision=2,
        node=node,
        manifest=PinnedExecutionManifest(
            actions=[pin],
            launch_form=EMPTY_LAUNCH_FORM,
            late_forms={node.id: schema},
            launch_form_origin=InlineFormOrigin(kind="inline"),
            late_form_origins={node.id: InlineFormOrigin(kind="inline")},
        ),
        expression_salt="original-request",
    )
    state = _state(
        schema=schema,
        values={"email": "occupied@example.test"},
        journal={"next_seq": 1, "next_invocation": 1, "artifact_bytes": 0},
    )
    if mode == "schema-mismatch":
        state["schema"] = {**schema, "title": "Other"}
    deliveries: list[tuple[str, dict[str, Any]]] = []

    def http(call: httpx.Request) -> httpx.Response:
        if call.method == "GET":
            return httpx.Response(200, json=state)
        deliveries.append((call.url.path, json.loads(call.content)))
        if mode == "cleanup":
            return httpx.Response(410)
        return httpx.Response(204)

    install_http(http)
    if mode in ("timeout", "authorization_denied", "run_terminal"):
        result = await ActivityEnvironment().run(
            TemplateActivities(config).complete_run_form, request
        )
        assert result["outcome"] == mode
        assert len(observed) == 1
        assert not any(path.endswith("/complete") for path, _ in deliveries)
        return
    if mode != "occupied":
        activities = TemplateActivities(config)
        activity_environment = ActivityEnvironment()
        with pytest.raises(
            ApplicationError, match=r"^FormCheckUnavailable: Form availability check failed"
        ) as failure:
            await activity_environment.run(activities.complete_run_form, request)
        assert "provider-private-text" not in str(failure.value)
        assert failure.value.__cause__ is None
        assert secret_value not in json.dumps(deliveries)
        assert not any(path.endswith("/complete") for path, _ in deliveries)
        return
    receipts = await ActivityEnvironment().run(
        TemplateActivities(config)._form_checks, request, state
    )
    assert receipts == [
        {
            "check_id": "availability",
            "valid": False,
            "issues": [{"field": "email", "reason_code": "occupied"}],
        }
    ]
    assert observed == [("urm-form-check:step:1:availability", "occupied@example.test")]
    assert any("/step/" in path for path, _ in deliveries)
    assert all(payload["attempt"] == 1 for _, payload in deliveries)
    resolve_source.assert_awaited_once_with("configured")
    resolve_secret.assert_awaited_once()
    assert secret_value not in json.dumps(deliveries)


@pytest.mark.parametrize("limit", [True, "3", 0, -1])
def test_journal_limit_rejects_non_native_or_nonpositive_values(limit: object) -> None:
    with pytest.raises(ValidationError):
        JournalStepOpen.model_validate(
            {
                "node_id": "answer",
                "phase": "execution",
                "name": "Answer",
                "attempt": 1,
                "max_attempts": limit,
                "started_at": "2026-01-01T00:00:00Z",
            }
        )


def test_journal_limit_requires_a_key_and_respects_positive_bounds() -> None:
    values = {
        "node_id": "answer",
        "phase": "execution",
        "name": "Answer",
        "attempt": 4,
        "started_at": "2026-01-01T00:00:00Z",
    }
    with pytest.raises(ValidationError):
        JournalStepOpen.model_validate(values)
    with pytest.raises(ValidationError):
        JournalStepOpen.model_validate({**values, "max_attempts": 3})
    unlimited = JournalStepOpen.model_validate({**values, "max_attempts": None})
    assert unlimited.attempt == values["attempt"]
    assert unlimited.model_dump()["max_attempts"] is None


@pytest.mark.asyncio
async def test_slow_form_batch_does_not_starve_launches(
    config: WorkerConfig, monkeypatch: pytest.MonkeyPatch
) -> None:
    launched = asyncio.Event()

    async def slow_forms(
        _client: Client, _config: WorkerConfig, _result: TemplateRunStartResult
    ) -> None:
        await launched.wait()

    async def launch(_client: Client, _config: WorkerConfig) -> TemplateRunStartResult:
        launched.set()
        return TemplateRunStartResult(started=1)

    monkeypatch.setattr(template_activities, "_deliver_run_form_hints", slow_forms)
    monkeypatch.setattr(template_activities, "start_pending_template_runs", launch)
    result = await asyncio.wait_for(_drain(MagicMock(spec=Client), config), timeout=1)
    assert result.started == 1


async def _drain(client: Client, config: WorkerConfig) -> TemplateRunStartResult:
    with patch.object(activity, "client", return_value=client):
        return await ActivityEnvironment().run(
            TemplateActivities(config).apply_template_run_requests
        )


@pytest.fixture
def config(monkeypatch: pytest.MonkeyPatch) -> WorkerConfig:
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "test-only")
    monkeypatch.setenv("URM_API_URL", "http://api.test")
    return WorkerConfig(health_listen="127.0.0.1:0")


@pytest.fixture
def install_http(
    monkeypatch: pytest.MonkeyPatch,
) -> Callable[[Callable[[httpx.Request], httpx.Response]], None]:
    original = _Endpoint.request

    def install(handler: Callable[[httpx.Request], httpx.Response]) -> None:
        async def request(
            endpoint: _Endpoint,
            method: str,
            path: str,
            *,
            json: dict[str, Any] | None = None,
        ) -> httpx.Response:
            return await original(
                replace(endpoint, transport=httpx.MockTransport(handler)), method, path, json=json
            )

        monkeypatch.setattr(_Endpoint, "request", request)

    return install


def _state(wait_id: str = "wait", **changes: object) -> dict[str, Any]:
    return {
        "wait_id": wait_id,
        "revision": 2,
        "delivery_revision": 1,
        "status": "submitted",
        "temporal_workflow_id": "template-run-request",
        "temporal_run_id": "exact-run",
        "run_id": "api-run",
        "step_id": "step",
        "attempt": 1,
        "node_id": "form-node",
        "schema": {
            "type": "object",
            "title": "Late form",
            "properties": {"value": {"type": "string", "title": "Value", "writeOnly": True}},
            "required": ["value"],
            "additionalProperties": False,
        },
        "values": {"value": "secret://form-minted-reference"},
        "outcome": None,
        **changes,
    }


def _hint(wait_id: str = "wait", **changes: object) -> dict[str, Any]:
    state = _state(wait_id, **changes)
    return {
        name: state[name]
        for name in (
            "wait_id",
            "revision",
            "delivery_revision",
            "status",
            "temporal_workflow_id",
            "temporal_run_id",
        )
    }


@pytest.mark.asyncio
async def test_late_form_http_intake_returns_effective_visible_answers(
    config: WorkerConfig,
    install_http: Callable[[Callable[[httpx.Request], httpx.Response]], None],
) -> None:
    schema = {
        "type": "object",
        "title": "Conditional",
        "additionalProperties": False,
        "required": ["target"],
        "properties": {
            "gate": {"type": "boolean", "title": "Gate", "default": False},
            "target": {
                "type": "string",
                "title": "Target",
                "default": "visible",
                "x-urm-visible-if": {"field": "gate", "operator": "==", "literal": True},
            },
        },
    }
    values: dict[str, Any] = {}
    install_http(lambda _request: httpx.Response(200, json=_state(schema=schema, values=values)))
    forms = TemplateActivities(config)
    assert (await ActivityEnvironment().run(forms.get_run_form, "wait"))["values"] == {
        "gate": False
    }
    values["gate"] = True
    assert (await ActivityEnvironment().run(forms.get_run_form, "wait"))["values"] == {
        "gate": True,
        "target": "visible",
    }
    values.update(gate=False, target="hidden")
    activity_environment = ActivityEnvironment()
    with pytest.raises(InternalApiError):
        await activity_environment.run(forms.get_run_form, "wait")


@pytest.mark.asyncio
@pytest.mark.parametrize("rpc_status", [None, RPCStatusCode.NOT_FOUND])
async def test_cleared_hint_acks_without_fetching_terminal_replay_values(
    config: WorkerConfig,
    install_http: Callable[[Callable[[httpx.Request], httpx.Response]], None],
    rpc_status: RPCStatusCode | None,
) -> None:
    client = MagicMock(spec=Client)
    signal = AsyncMock()
    if rpc_status is not None:
        signal.side_effect = RPCError("workflow already completed", rpc_status, b"")
    client.get_workflow_handle.return_value.signal = signal
    calls: list[tuple[str, str]] = []
    acked: list[int] = []

    def http(request: httpx.Request) -> httpx.Response:
        calls.append((request.method, request.url.path))
        if request.url.path.endswith("/due"):
            return httpx.Response(200, json=[_hint(status="cleared", revision=3)])
        if request.url.path.endswith("/ack"):
            acked.append(json.loads(request.content)["revision"])
            return httpx.Response(204)
        if request.url.path.endswith("/pending"):
            return httpx.Response(200, json={"requests": []})
        return httpx.Response(409, text="form replay requires a live uncanceled run")

    install_http(http)
    result = await _drain(client, config)
    assert result.failed == 0
    assert acked == [3]
    assert ("GET", "/internal/run-forms/wait") not in calls
    client.get_workflow_handle.assert_called_once_with("template-run-request", run_id="exact-run")
    signal.assert_awaited_once_with("form_changed", {"wait_id": "wait", "revision": 3})


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("status", "rpc_status"),
    [
        ("waiting", RPCStatusCode.NOT_FOUND),
        ("submitted", RPCStatusCode.NOT_FOUND),
        ("cleared", RPCStatusCode.UNAVAILABLE),
        ("cleared", RPCStatusCode.PERMISSION_DENIED),
    ],
)
async def test_hint_delivery_failures_preserve_active_and_transport_debts(
    config: WorkerConfig,
    install_http: Callable[[Callable[[httpx.Request], httpx.Response]], None],
    status: str,
    rpc_status: RPCStatusCode,
) -> None:
    client = MagicMock(spec=Client)
    signal = AsyncMock(side_effect=RPCError("delivery rejected", rpc_status, b""))
    client.get_workflow_handle.return_value.signal = signal
    calls: list[tuple[str, str]] = []

    def http(request: httpx.Request) -> httpx.Response:
        calls.append((request.method, request.url.path))
        if request.url.path.endswith("/due"):
            return httpx.Response(200, json=[_hint(status=status)])
        if request.url.path.endswith("/pending"):
            return httpx.Response(200, json={"requests": []})
        return httpx.Response(200, json=_state(status=status))

    install_http(http)
    assert (await _drain(client, config)).failed == 1
    signal.assert_awaited_once_with("form_changed", {"wait_id": "wait", "revision": 2})
    assert ("POST", "/internal/run-forms/wait/ack") not in calls
    assert ("GET", "/internal/template-runs/pending") in calls
    assert (("GET", "/internal/run-forms/wait") in calls) == (status != "cleared")


@pytest.mark.asyncio
@pytest.mark.parametrize("identity_field", ["wait_id", "temporal_workflow_id", "temporal_run_id"])
async def test_active_hint_rejects_mismatched_execution_identity(
    config: WorkerConfig,
    install_http: Callable[[Callable[[httpx.Request], httpx.Response]], None],
    identity_field: str,
) -> None:
    client = MagicMock(spec=Client)
    acked: list[str] = []

    def http(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/due"):
            return httpx.Response(200, json=[_hint()])
        if request.url.path.endswith("/ack"):
            acked.append(request.url.path)
            return httpx.Response(204)
        if request.url.path.endswith("/pending"):
            return httpx.Response(200, json={"requests": []})
        return httpx.Response(200, json=_state(**{identity_field: "another-execution"}))

    install_http(http)
    assert (await _drain(client, config)).failed == 1
    client.get_workflow_handle.assert_not_called()
    assert acked == []


@pytest.mark.asyncio
async def test_open_retries_reuse_journal_attempt_and_never_close_it(
    config: WorkerConfig,
    install_http: Callable[[Callable[[httpx.Request], httpx.Response]], None],
) -> None:
    calls: list[tuple[str, dict[str, Any]]] = []
    state = _state(status="waiting", revision=1, delivery_revision=0)

    def http(request: httpx.Request) -> httpx.Response:
        payload = json.loads(request.content)
        calls.append((request.url.path, payload))
        if request.url.path.endswith("/journal/open"):
            return httpx.Response(
                200,
                json={
                    "step_id": "step",
                    "attempt_id": "attempt",
                    "next_seq": 1,
                    "next_invocation": 1,
                    "artifact_bytes": 0,
                },
            )
        assert request.url.path.endswith("/forms/open")
        return httpx.Response(200, json=state)

    install_http(http)
    env = ActivityEnvironment()
    forms = TemplateActivities(config)
    request = OpenRunForm(run_id="exact-run", node_id="opaque/node", name="Choose access")
    for retry in (1, 3):
        env.info = replace(env.info, attempt=retry)
        assert await env.run(forms.open_run_form, request) == state
    assert len(calls) == len(("journal", "form", "journal", "form"))
    assert calls[0] == calls[2]
    assert calls[0][1]["node_id"] == "opaque/node"
    assert calls[0][1]["phase"] == "execution"
    assert calls[0][1]["name"] == "Choose access"
    assert calls[0][1]["attempt"] == 1
    assert calls[0][1]["max_attempts"] is None
    assert calls[0][1]["inputs"] is None
    assert (
        calls[1]
        == calls[3]
        == (
            "/internal/runs/exact-run/forms/open",
            {"step_id": "step", "attempt": 1, "initial_values": {}},
        )
    )


@pytest.mark.asyncio
async def test_fetch_and_complete_preserve_api_fields_and_only_send_revision(
    config: WorkerConfig,
    install_http: Callable[[Callable[[httpx.Request], httpx.Response]], None],
) -> None:
    state = _state(wait_id="wait/opaque?x")
    seen: list[httpx.Request] = []

    def http(request: httpx.Request) -> httpx.Response:
        seen.append(request)
        return httpx.Response(200, json=state)

    install_http(http)
    forms = TemplateActivities(config)
    assert await ActivityEnvironment().run(forms.get_run_form, "wait/opaque?x") == state
    completed = await ActivityEnvironment().run(
        forms.complete_run_form, CompleteRunForm(wait_id="wait/opaque?x", revision=2)
    )
    assert completed == state
    assert seen[0].url.raw_path == b"/internal/run-forms/wait%2Fopaque%3Fx"
    assert seen[2].url.raw_path == b"/internal/run-forms/wait%2Fopaque%3Fx/complete"
    assert seen[0].method == "GET"
    assert json.loads(seen[2].content) == {"revision": 2, "checks": []}


@pytest.mark.asyncio
@pytest.mark.parametrize("response_kind", ["http", "invalid-json", "invalid-state"])
async def test_form_boundary_rejects_failure_without_response_text(
    config: WorkerConfig,
    install_http: Callable[[Callable[[httpx.Request], httpx.Response]], None],
    response_kind: str,
) -> None:
    def http(_request: httpx.Request) -> httpx.Response:
        if response_kind == "http":
            return httpx.Response(409, text="untrusted-response-marker")
        if response_kind == "invalid-json":
            return httpx.Response(200, text="untrusted-response-marker")
        return httpx.Response(200, json=_state(revision=True))

    install_http(http)
    forms = TemplateActivities(config)
    activity_environment = ActivityEnvironment()
    with pytest.raises(InternalApiError, match=r"^run form request failed$"):
        await activity_environment.run(forms.get_run_form, "wait")


@pytest.mark.asyncio
async def test_dispatcher_delivers_submitted_form_without_activity_context(
    config: WorkerConfig,
    install_http: Callable[[Callable[[httpx.Request], httpx.Response]], None],
) -> None:
    client = MagicMock(spec=Client)
    signal = AsyncMock()
    client.get_workflow_handle.return_value.signal = signal
    calls: list[tuple[str, str]] = []

    def http(request: httpx.Request) -> httpx.Response:
        calls.append((request.method, request.url.path))
        if request.url.path.endswith("/due"):
            return httpx.Response(200, json=[_hint(status="submitted")])
        if request.url.path == "/internal/run-forms/wait":
            return httpx.Response(200, json=_state(status="submitted"))
        if request.url.path.endswith("/ack"):
            assert json.loads(request.content) == {"revision": 2}
            return httpx.Response(204)
        raise AssertionError(request.url.path)

    install_http(http)
    assert await template_activities.deliver_run_form_hints(client, config) == 0
    client.get_workflow_handle.assert_called_once_with("template-run-request", run_id="exact-run")
    signal.assert_awaited_once_with("form_changed", {"wait_id": "wait", "revision": 2})
    assert calls == [
        ("GET", "/internal/run-forms/due"),
        ("GET", "/internal/run-forms/wait"),
        ("POST", "/internal/run-forms/wait/ack"),
    ]


@pytest.mark.asyncio
@pytest.mark.parametrize("status", ["waiting", "submitted", "cleared"])
@pytest.mark.parametrize("delivered_revision", [0, 1])
async def test_drain_fetches_authority_signals_revision_only_and_acks_actual_revision(
    config: WorkerConfig,
    install_http: Callable[[Callable[[httpx.Request], httpx.Response]], None],
    status: str,
    delivered_revision: int,
) -> None:
    calls: list[tuple[str, str]] = []
    signal = AsyncMock()
    client = MagicMock(spec=Client)
    client.get_workflow_handle.return_value.signal = signal

    def http(request: httpx.Request) -> httpx.Response:
        calls.append((request.method, request.url.path))
        if request.url.path.endswith("/due"):
            return httpx.Response(
                200,
                json=[_hint(status="waiting", revision=1, delivery_revision=delivered_revision)],
            )
        if request.url.path.endswith("/ack"):
            signal.assert_awaited_once_with("form_changed", {"wait_id": "wait", "revision": 2})
            assert json.loads(request.content) == {"revision": 2}
            return httpx.Response(204)
        if request.url.path == "/internal/run-forms/wait":
            return httpx.Response(
                200,
                json=_state(
                    status=status,
                    delivery_revision=delivered_revision,
                    outcome="authorization_denied" if status == "cleared" else None,
                    values=None if status != "submitted" else _state()["values"],
                ),
            )
        assert request.url.path == "/internal/template-runs/pending"
        return httpx.Response(200, json={"requests": []})

    install_http(http)
    result = await _drain(client, config)
    assert result.failed == 0
    client.get_workflow_handle.assert_called_once_with("template-run-request", run_id="exact-run")
    assert calls[:3] == [
        ("GET", "/internal/run-forms/due"),
        ("GET", "/internal/run-forms/wait"),
        ("POST", "/internal/run-forms/wait/ack"),
    ]


@pytest.mark.asyncio
async def test_acknowledged_wait_rechecks_authority_without_signaling_unchanged_revision(
    config: WorkerConfig,
    install_http: Callable[[Callable[[httpx.Request], httpx.Response]], None],
) -> None:
    client = MagicMock(spec=Client)
    acked: list[int] = []
    fetched: list[str] = []

    def http(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/due"):
            return httpx.Response(
                200, json=[_hint(status="waiting", revision=1, delivery_revision=1)]
            )
        if request.url.path.endswith("/ack"):
            acked.append(json.loads(request.content)["revision"])
            return httpx.Response(204)
        if request.url.path.endswith("/pending"):
            return httpx.Response(200, json={"requests": []})
        assert request.url.path == "/internal/run-forms/wait"
        fetched.append(request.url.path)
        return httpx.Response(
            200, json=_state(revision=1, delivery_revision=1, status="waiting", values=None)
        )

    install_http(http)
    assert (await _drain(client, config)).failed == 0
    assert fetched == ["/internal/run-forms/wait"]
    client.get_workflow_handle.assert_not_called()
    assert acked == [], "a rights-only probe must not write an unchanged delivery revision"


@pytest.mark.asyncio
@pytest.mark.parametrize("failure", ["fetch", "signal", "ack"])
async def test_failed_hint_does_not_starve_next_hint_or_launch_queue(
    config: WorkerConfig,
    install_http: Callable[[Callable[[httpx.Request], httpx.Response]], None],
    failure: str,
) -> None:
    client = MagicMock(spec=Client)
    signal = AsyncMock()
    if failure == "signal":
        signal.side_effect = [RPCError("unavailable", RPCStatusCode.UNAVAILABLE, b""), None]
    client.get_workflow_handle.return_value.signal = signal
    acked: list[str] = []
    launches: list[str] = []

    def http(request: httpx.Request) -> httpx.Response:
        path = request.url.path
        if path.endswith("/due"):
            return httpx.Response(
                200,
                json=[
                    _hint(name, status="waiting", revision=1, delivery_revision=0)
                    for name in ("bad", "good")
                ],
            )
        if path.endswith("/pending"):
            launches.append(path)
            return httpx.Response(200, json={"requests": []})
        if path.endswith("/ack"):
            if failure == "ack" and "/bad/" in path:
                return httpx.Response(503)
            acked.append(path)
            return httpx.Response(204)
        if failure == "fetch" and path.endswith("/bad"):
            return httpx.Response(503)
        return httpx.Response(200, json=_state(path.rsplit("/", 1)[-1]))

    install_http(http)
    result = await _drain(client, config)
    assert result.failed == 1
    assert acked == ["/internal/run-forms/good/ack"]
    assert launches == ["/internal/template-runs/pending"]


@pytest.mark.asyncio
@pytest.mark.parametrize("count", [100, 101])
async def test_due_batch_is_bounded_without_blocking_launches(
    config: WorkerConfig,
    install_http: Callable[[Callable[[httpx.Request], httpx.Response]], None],
    count: int,
) -> None:
    fetched: list[str] = []
    launched: list[str] = []

    def http(request: httpx.Request) -> httpx.Response:
        path = request.url.path
        if path.endswith("/due"):
            return httpx.Response(
                200,
                json=[
                    _hint(str(index), status="waiting", revision=1, delivery_revision=0)
                    for index in range(count)
                ],
            )
        if path.endswith("/pending"):
            launched.append(path)
            return httpx.Response(200, json={"requests": []})
        if path.endswith("/ack"):
            return httpx.Response(204)
        fetched.append(path)
        return httpx.Response(200, json=_state(path.rsplit("/", 1)[-1], delivery_revision=2))

    install_http(http)
    result = await _drain(MagicMock(spec=Client), config)
    assert len(fetched) == (_BATCH_LIMIT if count == _BATCH_LIMIT else 0)
    assert result.failed == (0 if count == _BATCH_LIMIT else 1)
    assert len(launched) == 1


def test_form_activities_are_registered_with_exact_names(config: WorkerConfig) -> None:
    names = {
        definition.name
        for handler in activities(config)
        if (definition := activity._Definition.from_callable(handler)) is not None
    }
    assert {"open_run_form", "get_run_form", "complete_run_form"} <= names


@pytest.mark.asyncio
@pytest.mark.parametrize("secret_marker", [{"format": "password"}, {"writeOnly": True}])
async def test_activity_rejects_plaintext_without_exception_chain_or_logs(
    config: WorkerConfig,
    install_http: Callable[[Callable[[httpx.Request], httpx.Response]], None],
    caplog: pytest.LogCaptureFixture,
    secret_marker: dict[str, Any],
) -> None:
    canary = secrets.token_hex(24)
    state = _state(values={"value": canary})
    state["schema"]["properties"]["value"] = {"type": "string", "title": "Value", **secret_marker}
    install_http(lambda _request: httpx.Response(200, json=state))
    env = ActivityEnvironment()
    forms = TemplateActivities(config)
    with pytest.raises(InternalApiError) as raised:
        await env.run(forms.get_run_form, "wait")
    assert canary not in str(raised.value)
    assert raised.value.__cause__ is None
    assert raised.value.__context__ is None
    assert canary not in caplog.text


@pytest.mark.asyncio
@pytest.mark.parametrize("bad_value", [[], {}, None, float("inf"), "secret://invalid/path"])
async def test_form_values_reject_non_scalars_nonfinite_and_noncanonical_refs(
    config: WorkerConfig,
    install_http: Callable[[Callable[[httpx.Request], httpx.Response]], None],
    bad_value: object,
) -> None:
    # Explicit bytes permit nonfinite input, which httpx's JSON encoder otherwise rejects first.
    payload = json.dumps(_state(values={"value": bad_value})).encode()
    install_http(lambda _request: httpx.Response(200, content=payload))
    env = ActivityEnvironment()
    forms = TemplateActivities(config)
    with pytest.raises(InternalApiError, match=r"^run form request failed$"):
        await env.run(forms.get_run_form, "wait")


@pytest.mark.asyncio
@pytest.mark.parametrize("outcome", ["authorization_denied", "run_terminal", "timeout"])
async def test_complete_conflict_refreshes_api_terminal_outcome(
    config: WorkerConfig,
    install_http: Callable[[Callable[[httpx.Request], httpx.Response]], None],
    outcome: str,
) -> None:
    calls: list[tuple[str, str]] = []
    cleared = _state(status="cleared", outcome=outcome, values=None, revision=3)

    def http(request: httpx.Request) -> httpx.Response:
        calls.append((request.method, request.url.path))
        if request.method == "POST":
            assert json.loads(request.content) == {"revision": 2, "checks": []}
            return httpx.Response(409, text="untrusted-conflict-body")
        return httpx.Response(200, json=_state() if len(calls) == 1 else cleared)

    install_http(http)
    result = await ActivityEnvironment().run(
        TemplateActivities(config).complete_run_form, CompleteRunForm(wait_id="wait", revision=2)
    )
    assert result == cleared
    assert calls == [
        ("GET", "/internal/run-forms/wait"),
        ("POST", "/internal/run-forms/wait/complete"),
        ("GET", "/internal/run-forms/wait"),
    ]


@pytest.mark.asyncio
async def test_complete_other_http_errors_do_not_refresh(
    config: WorkerConfig,
    install_http: Callable[[Callable[[httpx.Request], httpx.Response]], None],
) -> None:
    calls: list[str] = []

    def http(request: httpx.Request) -> httpx.Response:
        calls.append(request.method)
        return httpx.Response(503, text="untrusted-error-body")

    install_http(http)
    env = ActivityEnvironment()
    forms = TemplateActivities(config)
    request = CompleteRunForm(wait_id="wait", revision=2)
    with pytest.raises(InternalApiError, match=r"^run form request failed$") as raised:
        await env.run(forms.complete_run_form, request)
    assert calls == ["GET"]
    assert raised.value.__context__ is None


@pytest.mark.asyncio
async def test_form_minted_reference_resolves_in_nested_action_inputs_and_embedded_text() -> None:
    canary = secrets.token_hex(24)
    reference = "secret://form-minted-reference"
    requested: list[str] = []

    async def resolver(ref: SecretRef) -> SecretStr:
        requested.append(str(ref))
        return SecretStr(canary)

    inputs = {"nested": [{"value": reference, "text": f"prefix {reference} suffix"}]}
    resolved = await resolve_secret_references(inputs, resolver)
    assert resolved == {"nested": [{"value": canary, "text": f"prefix {canary} suffix"}]}
    assert inputs == {"nested": [{"value": reference, "text": f"prefix {reference} suffix"}]}
    assert requested == ["form-minted-reference", "form-minted-reference"]

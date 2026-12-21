"""Account resolution shares canonical sync and cannot bypass process authority."""

from __future__ import annotations

import asyncio
import json
from collections.abc import Awaitable, Callable
from dataclasses import replace
from importlib.metadata import entry_points
from pathlib import Path
from typing import Any
from unittest.mock import AsyncMock
from uuid import UUID

import httpx
import pytest
from pydantic import BaseModel, ValidationError
from temporalio import activity
from temporalio.exceptions import ApplicationError
from temporalio.testing import ActivityEnvironment

from urm_worker import access_resolution, sync, template_activities
from urm_worker.access_contract import AccessActionResult, AccountResolutionResult, ResolvedAccount
from urm_worker.config import WorkerConfig
from urm_worker.internal_api import AccessAccountResolutionEndpoint, InternalApiError
from urm_worker.plugins import ActionContext, loader
from urm_worker.sync_contract import (
    READ_DIRECTORY_ACTIVITY,
    SourceReadInput,
    SourceRecord,
    SyncBatch,
)
from urm_worker.template_contract import ActionPin, ExecuteActionInput, JournalStepOpened

_SOURCE = "11111111-1111-4111-8111-111111111111"
_PERSON = "22222222-2222-4222-8222-222222222222"
_ACCOUNT = "33333333-3333-4333-8333-333333333333"
_EXTERNAL = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
_OTHER_ACCOUNT = "44444444-4444-4444-8444-444444444444"
_OTHER_PERSON = "55555555-5555-4555-8555-555555555555"
_OTHER_EXTERNAL = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb"
_INPUTS = {"selector": {"kind": "external", "source_id": _SOURCE, "external_id": _EXTERNAL}}
_REGISTRY_INPUTS = {
    "selector": {
        "kind": "registry",
        "account_id": _ACCOUNT,
        "person_id": _PERSON,
        "source_id": _SOURCE,
    }
}


@pytest.fixture(autouse=True)
def access_plugin_only(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    entries = [
        entry for entry in entry_points(group=loader.PLUGIN_GROUP) if entry.name == "urm-access"
    ]
    assert len(entries) == 1
    monkeypatch.setattr(loader, "entry_points", lambda **_kwargs: entries)
    monkeypatch.setattr(loader, "PLUGIN_DIRECTORY", tmp_path / "no-mounted-plugins")


def _pin() -> ActionPin:
    manifest = loader.load_manifest()
    plugin = next(plugin for plugin in manifest.plugins if plugin.package == "urm-access")
    spec = next(spec for spec in plugin.actions if spec.name == "access.resolve_account")
    return ActionPin(
        name=spec.name,
        package=plugin.package,
        content_digest=plugin.content_digest,
        inputs_schema=spec.inputs.model_json_schema(),
        outputs_schema=spec.outputs.model_json_schema(),
        form_check=spec.form_check,
        undo=None,
    )


def _result(
    present: bool = False,
    *,
    source_id: str = _SOURCE,
    person_id: str = _PERSON,
    account_id: str = _ACCOUNT,
    external_id: str = _EXTERNAL,
) -> AccountResolutionResult:
    return AccountResolutionResult(
        source_id=UUID(source_id),
        account=ResolvedAccount(
            source_id=UUID(source_id),
            person_id=UUID(person_id),
            account_id=UUID(account_id),
            external_id=external_id,
        )
        if present
        else None,
    )


def _account(
    *,
    source_id: str = _SOURCE,
    person_id: str = _PERSON,
    account_id: str = _ACCOUNT,
    external_id: str = _EXTERNAL,
) -> dict[str, str]:
    return {
        "source_id": source_id,
        "person_id": person_id,
        "account_id": account_id,
        "external_id": external_id,
    }


def _endpoint(transport: httpx.AsyncBaseTransport | None = None) -> AccessAccountResolutionEndpoint:
    return AccessAccountResolutionEndpoint(
        "run/opaque", _PERSON, 3, _pin(), "http://api.invalid", "test", transport
    )


@pytest.mark.parametrize(
    "inputs",
    [
        {},
        {"source_id": _SOURCE, "external_id": _EXTERNAL},
        {"selector": {"kind": "external", "source_id": _SOURCE}},
        {"selector": {"kind": "external", "external_id": _EXTERNAL}},
        {"selector": {"kind": "external", "source_id": "directory", "external_id": _EXTERNAL}},
        {"selector": {"kind": "external", "source_id": _SOURCE, "external_id": " "}},
        {"selector": {"kind": "external", "source_id": 1, "external_id": _EXTERNAL}},
        {"selector": {"kind": "external", "source_id": _SOURCE, "external_id": 1}},
        {"selector": {"kind": "external", "source_id": _SOURCE, "external_id": "uid=alice,dc=e"}},
        {"selector": {"kind": "external", "source_id": _SOURCE, "external_id": _EXTERNAL.upper()}},
        {
            "selector": {
                "kind": "external",
                "source_id": _SOURCE,
                "external_id": "00000000-0000-0000-0000-000000000000",
            }
        },
        {"selector": {"kind": "registry", "source_id": _SOURCE, "person_id": _PERSON}},
        {"selector": {"kind": "registry", "account_id": _ACCOUNT, "person_id": _PERSON}},
        {"selector": {"kind": "registry", "account_id": _ACCOUNT, "source_id": _SOURCE}},
        {"selector": {"source_id": _SOURCE, "external_id": _EXTERNAL}},
        {"selector": {"kind": "directory", "source_id": _SOURCE, "external_id": _EXTERNAL}},
        {
            "selector": {
                "kind": "registry",
                "account_id": _ACCOUNT,
                "person_id": _PERSON,
                "source_id": _SOURCE,
                "external_id": _EXTERNAL,
            }
        },
        {
            "selector": {
                "kind": "external",
                "source_id": _SOURCE,
                "external_id": _EXTERNAL,
                "account_id": _ACCOUNT,
            }
        },
        {"selector": "external"},
        {"source": "directory", "selector": _INPUTS["selector"]},
        _INPUTS | {"source": {}},
        _INPUTS | {"actor_id": _PERSON},
    ],
)
def test_strict_selector_schema_forbids_old_shape_mixed_variants_and_reserved_fields(
    inputs: dict[str, Any],
) -> None:
    model = loader.find_action("access.resolve_account").inputs
    with pytest.raises(ValidationError):
        model.model_validate(inputs)


def test_nil_directory_external_id_is_rejected_and_real_one_stays_canonical() -> None:
    model = loader.find_action("access.resolve_account").inputs
    parsed = model.model_validate(_INPUTS)
    assert parsed.model_dump()["selector"]["external_id"] == _EXTERNAL
    with pytest.raises(ValidationError):
        model.model_validate(
            {
                "selector": {
                    "kind": "external",
                    "source_id": _SOURCE,
                    "external_id": "00000000-0000-0000-0000-000000000000",
                }
            }
        )


def test_resolution_receipt_requires_same_source() -> None:
    account = _result(True).account
    assert account is not None
    source_id = UUID(_ACCOUNT)
    with pytest.raises(ValidationError):
        AccountResolutionResult(source_id=source_id, account=account)


@pytest.mark.asyncio
async def test_resolution_has_installed_pin_no_undo_and_no_unbound_live_handler() -> None:
    pin = _pin()
    spec = loader.find_action(pin.name, expected=pin)
    assert spec.undo is None
    assert pin.package == "urm-access"
    assert pin.inputs_schema["additionalProperties"] is False
    assert "source" not in pin.inputs_schema["properties"]
    ctx = ActionContext(secret_resolver=AsyncMock(side_effect=AssertionError("no secret")))
    with pytest.raises(ApplicationError) as refusal:
        await spec.invoke(ctx, _INPUTS)
    assert refusal.value.non_retryable
    result = await spec.invoke(ctx, _INPUTS, dry_run=True)
    assert isinstance(result, ResolvedAccount)
    assert ctx.account_resolution is None


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "mismatch", ["package", "content_digest", "inputs_schema", "outputs_schema"]
)
async def test_resolution_pin_mismatch_refuses_before_source_or_secret_resolution(
    monkeypatch: pytest.MonkeyPatch,
    mismatch: str,
) -> None:
    pin = _pin()
    changes: dict[str, object] = {
        "package": "uninstalled",
        "content_digest": "sha256:" + "f" * 64,
        "inputs_schema": {
            "type": "object",
            "properties": {"source_name": {"type": "string"}, "external_id": {"type": "string"}},
            "required": ["source_name", "external_id"],
            "additionalProperties": False,
        },
        "outputs_schema": {},
    }
    resolve_inputs = AsyncMock(side_effect=AssertionError("must not resolve inputs"))
    monkeypatch.setattr(template_activities, "resolve_action_inputs", resolve_inputs)
    payload = ExecuteActionInput(
        occurrence=1,
        node_id="resolve",
        max_attempts=1,
        action=pin.name,
        inputs=_INPUTS,
        pin=pin.model_copy(update={mismatch: changes[mismatch]}),
    )
    with pytest.raises(ApplicationError) as refusal:
        await template_activities.run_action(
            payload,
            api_url="http://api.invalid",
            internal_token="test",
            token="test",
        )
    assert refusal.value.type == "ExecutableIdentityMismatch"
    assert refusal.value.non_retryable
    resolve_inputs.assert_not_called()


@pytest.mark.asyncio
async def test_resolution_without_opened_step_refuses_before_input_resolution(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    resolve_inputs = AsyncMock(side_effect=AssertionError("must not resolve inputs"))
    monkeypatch.setattr(template_activities, "resolve_action_inputs", resolve_inputs)
    payload = ExecuteActionInput(
        occurrence=1,
        node_id="resolve",
        max_attempts=1,
        action="access.resolve_account",
        inputs=_INPUTS,
        pin=_pin(),
    )
    with pytest.raises(ApplicationError) as refusal:
        await template_activities.run_action(
            payload,
            api_url="http://api.invalid",
            internal_token="test",
            token="test",
        )
    assert refusal.value.type == "AccessActivityRequired"
    assert refusal.value.non_retryable
    resolve_inputs.assert_not_called()


@pytest.mark.asyncio
async def test_resolution_wire_sends_opened_identity_full_pin_and_exact_external_id() -> None:
    requests: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        requests.append(request)
        return httpx.Response(200, json=_result(True).model_dump(mode="json"))

    endpoint = _endpoint(httpx.MockTransport(handler))
    assert await endpoint.resolve(_INPUTS) == _result(True)
    assert requests[0].url.raw_path == b"/internal/runs/run%2Fopaque/access-account-resolution"
    assert json.loads(requests[0].content) == {
        "step_id": _PERSON,
        "attempt": 3,
        "pin": endpoint.pin.model_dump(mode="json"),
        "inputs": _INPUTS,
    }


@pytest.mark.asyncio
async def test_resolution_rejects_wrong_source_response_and_invalid_input_before_http() -> None:
    requests: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        requests.append(request)
        return httpx.Response(200, json={"source_id": _ACCOUNT, "account": None})

    endpoint = _endpoint(httpx.MockTransport(handler))
    invalid = {"selector": _INPUTS["selector"] | {"external_id": "uid=alice,dc=example"}}
    with pytest.raises(InternalApiError, match="preflight failed"):
        await endpoint.resolve(invalid)
    assert not requests
    with pytest.raises(InternalApiError, match="preflight failed"):
        await endpoint.resolve(_INPUTS)
    assert len(requests) == 1


@pytest.mark.asyncio
async def test_resolution_rejects_old_response_shape_and_missing_external_id() -> None:
    payloads = [
        {"source_id": _SOURCE, "account": {"person_id": _PERSON, "account_id": _ACCOUNT}},
        {},
    ]
    for payload in payloads:
        endpoint = _endpoint(
            httpx.MockTransport(lambda _request, body=payload: httpx.Response(200, json=body))
        )
        with pytest.raises(InternalApiError, match="preflight failed"):
            await endpoint.resolve(_INPUTS)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("inputs", "receipt"),
    [
        (
            _INPUTS,
            {"source_id": _OTHER_ACCOUNT, "account": _account(source_id=_OTHER_ACCOUNT)},
        ),
        (_INPUTS, {"source_id": _SOURCE, "account": _account(external_id=_OTHER_EXTERNAL)}),
        (_REGISTRY_INPUTS, {"source_id": _SOURCE, "account": _account(account_id=_OTHER_ACCOUNT)}),
        (_REGISTRY_INPUTS, {"source_id": _SOURCE, "account": _account(person_id=_OTHER_PERSON)}),
        (
            _REGISTRY_INPUTS,
            {"source_id": _OTHER_ACCOUNT, "account": _account(source_id=_OTHER_ACCOUNT)},
        ),
        (
            _REGISTRY_INPUTS,
            {
                "source_id": _SOURCE,
                "account": {"source_id": _SOURCE, "person_id": _PERSON, "account_id": _ACCOUNT},
            },
        ),
    ],
)
async def test_resolution_endpoint_rejects_receipt_that_disagrees_with_selector(
    inputs: dict[str, Any],
    receipt: dict[str, Any],
) -> None:
    endpoint = _endpoint(httpx.MockTransport(lambda _request: httpx.Response(200, json=receipt)))
    with pytest.raises(InternalApiError, match="preflight failed"):
        await endpoint.resolve(inputs)


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ["external", "registry"])
async def test_resolution_endpoint_accepts_receipt_that_matches_selector(kind: str) -> None:
    inputs = _INPUTS if kind == "external" else _REGISTRY_INPUTS
    receipt = _result(True).model_dump(mode="json")
    endpoint = _endpoint(httpx.MockTransport(lambda _request: httpx.Response(200, json=receipt)))
    assert await endpoint.resolve(inputs) == _result(True)


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ["idp.keycloak", "mail.stalwart"])
async def test_resolution_rejects_sources_without_directory_sync(
    monkeypatch: pytest.MonkeyPatch, kind: str
) -> None:
    source = SourceRecord(id=_SOURCE, name="unavailable", kind=kind)
    monkeypatch.setattr(
        AccessAccountResolutionEndpoint, "resolve", AsyncMock(return_value=_result())
    )
    monkeypatch.setattr(access_resolution, "list_sources", AsyncMock(return_value=[source]))
    snapshot = AsyncMock()
    monkeypatch.setattr(access_resolution, "read_directory_snapshot", snapshot)
    command = access_resolution.ProcessAccountResolution(
        _endpoint(), ActionContext(secret_resolver=AsyncMock())
    )
    with pytest.raises(ApplicationError) as refusal:
        await command(_INPUTS)
    assert refusal.value.type == "ResolutionSourceUnavailable"
    snapshot.assert_not_called()


@pytest.mark.asyncio
@pytest.mark.parametrize("present", [False, True])
@pytest.mark.parametrize("kind", ["directory.ldap", "idp.keycloak"])
async def test_preflight_precedes_source_read_and_rechecks_before_sole_ingest(
    monkeypatch: pytest.MonkeyPatch,
    present: bool,
    kind: str,
) -> None:
    order: list[str] = []
    config = {"sync_memberships": True} if kind == "idp.keycloak" else {"host": "pinned"}
    ctx = ActionContext(secret_resolver=AsyncMock())
    sequence = [_result(True)] if present else [_result(), _result(), _result(True)]

    async def resolve(
        _self: AccessAccountResolutionEndpoint, inputs: dict[str, Any]
    ) -> AccountResolutionResult:
        assert inputs == _INPUTS
        order.append("preflight")
        return sequence.pop(0)

    async def sources(**_kwargs: object) -> list[SourceRecord]:
        order.append("sources")
        # Name reuse must never select a different UUID's configuration.
        return [
            SourceRecord(id=_ACCOUNT, name="directory", kind="directory.ldap", config={}),
            SourceRecord(id=_SOURCE, name="renamed", kind=kind, config=config),
        ]

    async def snapshot(actual_ctx: ActionContext, source: SourceRecord) -> SyncBatch:
        assert actual_ctx is ctx
        assert source.id == _SOURCE
        assert source.kind == kind
        assert source.config == config
        order.append("snapshot")
        return SyncBatch.model_validate(
            {
                "source_id": source.id,
                "accounts": [
                    {
                        "external_id": _EXTERNAL,
                        "locator_dn": "uid=created,dc=example",
                        "attributes": {},
                    }
                ],
            }
        )

    async def ingest(batch: dict[str, Any], **_kwargs: object) -> dict[str, int]:
        assert batch["source_id"] == _SOURCE
        order.append("ingest")
        return {"accounts": 1}

    monkeypatch.setattr(AccessAccountResolutionEndpoint, "resolve", resolve)
    monkeypatch.setattr(access_resolution, "list_sources", sources)
    monkeypatch.setattr(access_resolution, "read_directory_snapshot", snapshot)
    monkeypatch.setattr(access_resolution, "sync_people", ingest)
    assert (
        await access_resolution.ProcessAccountResolution(_endpoint(), ctx)(_INPUTS)
        == _result(True).account
    )
    assert order == (
        ["preflight"]
        if present
        else ["preflight", "sources", "snapshot", "preflight", "ingest", "preflight"]
    )


@pytest.mark.asyncio
async def test_registry_selector_reads_existing_inventory_without_sync(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    resolve = AsyncMock(return_value=_result(True))
    monkeypatch.setattr(AccessAccountResolutionEndpoint, "resolve", resolve)
    sources = AsyncMock()
    snapshot = AsyncMock()
    ingest = AsyncMock()
    monkeypatch.setattr(access_resolution, "list_sources", sources)
    monkeypatch.setattr(access_resolution, "read_directory_snapshot", snapshot)
    monkeypatch.setattr(access_resolution, "sync_people", ingest)
    command = access_resolution.ProcessAccountResolution(
        _endpoint(), ActionContext(secret_resolver=AsyncMock())
    )
    assert await command(_REGISTRY_INPUTS) == _result(True).account
    called = resolve.await_args
    assert called is not None
    assert called.args[0] == _REGISTRY_INPUTS
    sources.assert_not_called()
    snapshot.assert_not_called()
    ingest.assert_not_called()


@pytest.mark.asyncio
async def test_registry_selector_without_account_refuses_without_sync(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(
        AccessAccountResolutionEndpoint, "resolve", AsyncMock(return_value=_result())
    )
    sources = AsyncMock()
    snapshot = AsyncMock()
    ingest = AsyncMock()
    monkeypatch.setattr(access_resolution, "list_sources", sources)
    monkeypatch.setattr(access_resolution, "read_directory_snapshot", snapshot)
    monkeypatch.setattr(access_resolution, "sync_people", ingest)
    command = access_resolution.ProcessAccountResolution(
        _endpoint(), ActionContext(secret_resolver=AsyncMock())
    )
    with pytest.raises(ApplicationError) as refusal:
        await command(_REGISTRY_INPUTS)
    assert refusal.value.type == "UnresolvedAccount"
    assert refusal.value.non_retryable
    sources.assert_not_called()
    snapshot.assert_not_called()
    ingest.assert_not_called()


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("inputs", "result"),
    [
        (_REGISTRY_INPUTS, _result(True, account_id=_OTHER_ACCOUNT)),
        (_REGISTRY_INPUTS, _result(True, person_id=_OTHER_PERSON)),
        (_REGISTRY_INPUTS, _result(True, source_id=_OTHER_ACCOUNT)),
        (_INPUTS, _result(True, external_id=_OTHER_EXTERNAL)),
        (_INPUTS, _result(True, source_id=_OTHER_ACCOUNT)),
    ],
)
async def test_resolution_refuses_receipt_that_disagrees_with_selector(
    monkeypatch: pytest.MonkeyPatch,
    inputs: dict[str, Any],
    result: AccountResolutionResult,
) -> None:
    monkeypatch.setattr(AccessAccountResolutionEndpoint, "resolve", AsyncMock(return_value=result))
    sources = AsyncMock()
    ingest = AsyncMock()
    monkeypatch.setattr(access_resolution, "list_sources", sources)
    monkeypatch.setattr(access_resolution, "sync_people", ingest)
    command = access_resolution.ProcessAccountResolution(
        _endpoint(), ActionContext(secret_resolver=AsyncMock())
    )
    with pytest.raises(ApplicationError) as refusal:
        await command(inputs)
    assert refusal.value.type == "ResolutionIdentityMismatch"
    assert refusal.value.non_retryable
    sources.assert_not_called()
    ingest.assert_not_called()


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "failure",
    [
        "denied",
        "recheck_denied",
        "source_changed",
        "missing_source",
        "read_error",
        "unresolved",
        "cancelled",
        "cancel_observed",
    ],
)
async def test_resolution_failure_never_invents_ids_or_ingests_after_denial_or_cancel(
    monkeypatch: pytest.MonkeyPatch,
    failure: str,
) -> None:
    preflight = AsyncMock(
        side_effect=[
            InternalApiError("denied") if failure == "denied" else _result(),
            InternalApiError("denied")
            if failure == "recheck_denied"
            else AccountResolutionResult(source_id=UUID(_ACCOUNT), account=None)
            if failure == "source_changed"
            else _result(),
            _result(),
        ]
    )
    monkeypatch.setattr(AccessAccountResolutionEndpoint, "resolve", preflight)
    sources = AsyncMock(
        return_value=[]
        if failure == "missing_source"
        else [SourceRecord(id=_SOURCE, name="directory", kind="directory.ldap", config={})]
    )
    monkeypatch.setattr(access_resolution, "list_sources", sources)
    cancelled = False

    async def snapshot(_ctx: ActionContext, _source: SourceRecord) -> SyncBatch:
        nonlocal cancelled
        if failure == "read_error":
            raise RuntimeError("read failed")
        if failure == "cancelled":
            raise asyncio.CancelledError
        cancelled = failure == "cancel_observed"
        return SyncBatch(source_id=_SOURCE)

    monkeypatch.setattr(access_resolution, "read_directory_snapshot", snapshot)
    monkeypatch.setattr(activity, "in_activity", lambda: True)
    monkeypatch.setattr(activity, "is_cancelled", lambda: cancelled)
    ingest = AsyncMock()
    monkeypatch.setattr(access_resolution, "sync_people", ingest)
    command = access_resolution.ProcessAccountResolution(
        _endpoint(), ActionContext(secret_resolver=AsyncMock())
    )
    expected = (
        asyncio.CancelledError
        if failure in {"cancelled", "cancel_observed"}
        else (
            InternalApiError
            if failure in {"denied", "recheck_denied"}
            else RuntimeError
            if failure == "read_error"
            else ApplicationError
        )
    )
    with pytest.raises(expected) as refusal:
        await command(_INPUTS)
    if failure == "unresolved":
        assert isinstance(refusal.value, ApplicationError)
        assert refusal.value.type == "UnresolvedAccount"
        assert refusal.value.non_retryable
        ingest.assert_awaited_once()
    else:
        ingest.assert_not_called()
    if failure == "denied":
        sources.assert_not_called()


@pytest.mark.asyncio
async def test_actual_activity_uses_opened_step_attempt_and_same_journal_context(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    observed: list[access_resolution.ProcessAccountResolution] = []

    async def resolve(
        self: access_resolution.ProcessAccountResolution, inputs: dict[str, Any]
    ) -> ResolvedAccount:
        assert inputs == _INPUTS
        assert self.ctx.tool_log_writer is not None
        assert self.ctx.account_resolution is self
        observed.append(self)
        account = _result(True).account
        assert account is not None
        return account

    monkeypatch.setattr(access_resolution.ProcessAccountResolution, "__call__", resolve)
    monkeypatch.setattr(
        template_activities,
        "open_journal_step",
        AsyncMock(
            return_value=JournalStepOpened(
                step_id=_PERSON,
                attempt_id=_ACCOUNT,
                next_seq=1,
                next_invocation=1,
                artifact_bytes=0,
            )
        ),
    )
    monkeypatch.setattr(template_activities, "close_journal_attempt", AsyncMock())
    monkeypatch.setattr(template_activities, "report_step_logs", AsyncMock())
    monkeypatch.setattr(template_activities, "report_step_tools", AsyncMock())
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "test")
    env = ActivityEnvironment()
    env.info = replace(env.info, workflow_run_id="run", attempt=2)
    activities = template_activities.TemplateActivities(WorkerConfig(health_listen="127.0.0.1:0"))
    result = await env.run(
        activities.execute_action,
        ExecuteActionInput(
            occurrence=1,
            node_id="resolve",
            action="access.resolve_account",
            inputs=_INPUTS,
            pin=_pin(),
            max_attempts=3,
            attempt_offset=1,
        ),
    )
    account = _result(True).account
    assert account is not None
    assert result.outputs == account.model_dump(mode="json")
    assert (
        observed[0].endpoint.temporal_run_id,
        observed[0].endpoint.step_id,
        observed[0].endpoint.attempt,
        observed[0].endpoint.pin,
    ) == ("run", _PERSON, 3, _pin())


class _Users(BaseModel):
    users: list[dict[str, Any]]


class _Groups(BaseModel):
    groups: list[dict[str, Any]]


@pytest.mark.asyncio
async def test_sync_activity_and_resolution_use_identical_whole_snapshot_builder(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    ctx = ActionContext(secret_resolver=AsyncMock())
    source = SourceRecord(
        id=_SOURCE, name="directory", kind="directory.ldap", config={"host": "qa"}
    )
    users = _Users(
        users=[{"dn": "uid=created,dc=example", "external_id": _EXTERNAL, "login": "created"}]
    )
    groups = _Groups(
        groups=[
            {
                "dn": "cn=group",
                "external_id": _ACCOUNT,
                "name": "group",
                "member_dns": ["uid=created,dc=example", "uid=absent"],
            }
        ]
    )
    calls: list[str] = []

    class ReadAction:
        def __init__(self, name: str) -> None:
            self.name = name

        async def invoke(self, actual_ctx: ActionContext, inputs: dict[str, Any]) -> BaseModel:
            assert actual_ctx is ctx
            assert inputs == {"source": source.config}
            calls.append(self.name)
            return users if self.name == sync.LIST_USERS_ACTION else groups

    monkeypatch.setattr(sync, "find_action", ReadAction)

    async def journal(
        _self: sync.SyncActivities,
        request: SourceReadInput,
        name: str,
        call: Callable[[ActionContext], Awaitable[SyncBatch]],
    ) -> SyncBatch:
        assert request.source is source
        assert name == READ_DIRECTORY_ACTIVITY
        return await call(ctx)

    monkeypatch.setattr(sync.SyncActivities, "_journal_read", journal)
    activities = sync.SyncActivities(WorkerConfig(health_listen="127.0.0.1:0"))
    batch = await activities.read_directory(
        SourceReadInput(source=source, node_id=READ_DIRECTORY_ACTIVITY, max_attempts=1)
    )
    resolution_reader = vars(access_resolution)["read_directory_snapshot"]
    assert resolution_reader is sync.read_directory_snapshot
    assert await resolution_reader(ctx, source) == batch
    assert batch == sync.build_batch(_SOURCE, users.users, groups.groups)
    assert [item.model_dump() for item in batch.memberships] == [
        {"account_external_id": _EXTERNAL, "group_external_id": _ACCOUNT}
    ]
    assert calls == [sync.LIST_USERS_ACTION, sync.LIST_GROUPS_ACTION] * 2


@pytest.mark.asyncio
async def test_resolve_grant_pipeline_uses_same_context_and_reuses_inventory(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    ctx = ActionContext(secret_resolver=AsyncMock())
    preflight = AsyncMock(side_effect=[_result(), _result(), _result(True), _result(True)])
    monkeypatch.setattr(AccessAccountResolutionEndpoint, "resolve", preflight)
    source = SourceRecord(id=_SOURCE, name="directory", kind="directory.ldap", config={})
    monkeypatch.setattr(access_resolution, "list_sources", AsyncMock(return_value=[source]))
    snapshot = AsyncMock(
        return_value=SyncBatch.model_validate(
            {
                "source_id": _SOURCE,
                "accounts": [
                    {
                        "external_id": _EXTERNAL,
                        "locator_dn": "uid=created,dc=example",
                        "attributes": {"login": "created"},
                    }
                ],
            }
        )
    )
    ingest = AsyncMock(return_value={"accounts": 1})
    monkeypatch.setattr(access_resolution, "read_directory_snapshot", snapshot)
    monkeypatch.setattr(access_resolution, "sync_people", ingest)
    ctx.account_resolution = access_resolution.ProcessAccountResolution(_endpoint(), ctx)
    resolver = loader.find_action("access.resolve_account", expected=_pin())
    resolved = await resolver.invoke(ctx, _INPUTS)
    assert isinstance(resolved, ResolvedAccount)
    grant_result = AccessActionResult.model_validate(
        {
            "command_id": _ACCOUNT,
            "action": "access.grant",
            "grant_ids": [_SOURCE],
            "command_state": "complete",
            "grants": [
                {
                    "id": _SOURCE,
                    "state": "active",
                    "apply_state": "applied",
                    "ownership": "urm",
                    "expires_at": None,
                    "applied_at": None,
                    "revoked_at": None,
                    "membership_removed_at": None,
                    "write_in_flight": False,
                    "required_write": None,
                    "effect_state": "complete",
                    "reason_code": None,
                }
            ],
        }
    )
    grant = AsyncMock(return_value=grant_result)
    ctx.access_action = grant
    await loader.find_action("access.grant").invoke(
        ctx,
        {
            "person_id": str(resolved.person_id),
            "account_id": str(resolved.account_id),
            "group_id": _SOURCE,
            "expires_at": None,
            "notice_policy": {"stages": []},
        },
    )
    # Retry only the resolution step: no second snapshot or ingest.
    assert await resolver.invoke(ctx, _INPUTS) == resolved
    snapshot.assert_awaited_once_with(ctx, source)
    ingest.assert_awaited_once()
    assert grant.call_args.args[0]["account_id"] == _ACCOUNT

"""Managed resource mutation: one lease-bound effect and honest unknown outcomes."""

from __future__ import annotations

import asyncio
import json
import shutil
import sys
from collections.abc import Awaitable, Callable
from dataclasses import replace
from importlib.metadata import entry_points
from pathlib import Path
from typing import Any
from unittest.mock import AsyncMock
from uuid import UUID

import httpx
import pytest
from pydantic import BaseModel
from temporalio.exceptions import ApplicationError
from temporalio.testing import ActivityEnvironment

from urm_worker import resource_operations, template_activities
from urm_worker.config import WorkerConfig
from urm_worker.internal_api import (
    InternalApiError,
    JournalOpenError,
    ResourceOperationEndpoint,
    ResourcePlanningEndpoint,
)
from urm_worker.plugins import (
    ActionContext,
    PluginManifest,
    Provider,
    Secret,
    SecretRef,
    SecretResolver,
    action,
    loader,
)
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceExecutionReceipt,
    ResourceGetRequest,
    ResourceObject,
    ResourceOperationIntent,
    ResourceOperationResult,
    ResourcePlanReceipt,
    ResourceProviderSpec,
    ResourceRef,
)
from urm_worker.resource_operations import (
    RESOURCE_EXECUTE_ACTION,
    ProcessResourceOperation,
    ProcessResourcePlanning,
)
from urm_worker.template_contract import (
    ActionExecutable,
    ActionPin,
    ExecuteActionInput,
    JournalStepOpen,
    JournalStepOpened,
)

SOURCE = UUID("00000000-0000-0000-0000-000000000001")
OTHER_SOURCE = UUID(int=2)
OPERATION = UUID(int=20)
LEASE = UUID(int=21)
STEP = "11111111-1111-4111-8111-111111111111"
ACTUAL_ATTEMPT = 2
PRIVATE = "fixture-private-value"
MOUNTED_PACKAGE = "mounted.resources"
SECRET_VALUE = "fixture-source-credential"


async def _no_secrets(_ref: SecretRef) -> Secret:
    raise AssertionError("the managed operation does not resolve credentials")


def _planning_intent() -> ResourceOperationIntent:
    return ResourceOperationIntent.model_validate(
        {
            "target": {
                "kind": "collection",
                "ref": {"source_id": str(SOURCE), "resource_type": "user"},
            },
            "operation": "create",
            "required_guarantee": "create",
            "values": {"name": {"kind": "string", "value": "Alice"}},
        }
    )


def _planning_endpoint(
    handler: Callable[[httpx.Request], httpx.Response],
) -> ResourcePlanningEndpoint:
    pin = ActionPin(
        name="resource.plan",
        package="fixture",
        content_digest="sha256:" + "0" * 64,
        inputs_schema={},
        outputs_schema={},
        form_check=False,
        undo=None,
    )
    return ResourcePlanningEndpoint(
        "run/opaque", STEP, 3, pin, "http://api.invalid", "test", httpx.MockTransport(handler)
    )


@pytest.mark.asyncio
@pytest.mark.parametrize("outcome", ["ready", "failed", "mismatch", "unavailable", "timeout"])
async def test_resource_planning_pending_response_is_bound_and_safe(
    monkeypatch: pytest.MonkeyPatch, outcome: str
) -> None:
    requests: list[dict[str, Any]] = []
    intent = _planning_intent()

    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.raw_path == b"/internal/runs/run%2Fopaque/resource-operations/plan"
        requests.append(json.loads(request.content))
        if outcome == "unavailable":
            return httpx.Response(503, text=PRIVATE)
        if len(requests) == 1 or outcome == "timeout":
            return httpx.Response(200, json={"state": "pending", "operation_id": str(OPERATION)})
        if outcome == "failed":
            return httpx.Response(
                200,
                json={
                    "state": "failed",
                    "operation_id": str(OPERATION),
                    "error": {"code": "conflict"},
                },
            )
        return httpx.Response(
            200,
            json={
                "state": "ready",
                "operation_id": str(UUID(int=99) if outcome == "mismatch" else OPERATION),
                "plan": {
                    "guarantee": "create",
                    "allowed_attributes": ["name"],
                    "preconditions": {},
                    "serialization": "none",
                    "limitations": [],
                    "changes": [],
                },
            },
        )

    async def immediate(_delay: float) -> None:
        if outcome == "timeout":
            raise TimeoutError

    monkeypatch.setattr(asyncio, "sleep", immediate)
    monkeypatch.setattr(resource_operations, "PLANNING_TIMEOUT_SECONDS", 0.01)
    endpoint = _planning_endpoint(handler)
    if outcome == "ready":
        result = await ProcessResourcePlanning(endpoint)(intent)
        assert result.operation_id == OPERATION
        assert result.plan.guarantee == "create"
    else:
        planning = ProcessResourcePlanning(endpoint)
        with pytest.raises(ApplicationError) as failure:
            await planning(intent)
        assert failure.value.non_retryable
        assert (
            failure.value.type
            == {
                "failed": "ResourcePlanningFailed",
                "mismatch": "ResourcePlanningConflict",
                "unavailable": "ResourcePlanningUnavailable",
                "timeout": "ResourcePlanningTimeout",
            }[outcome]
        )
        assert PRIVATE not in str(failure.value)
    assert all(
        item
        == {
            "step_id": STEP,
            "attempt": 3,
            "pin": endpoint.pin.model_dump(mode="json"),
            "intent": intent.model_dump(mode="json"),
        }
        for item in requests
    )


@pytest.mark.asyncio
async def test_resource_plan_plugin_passes_intent_without_resolving_secrets() -> None:
    from urm_resource_operations.plugin import (  # noqa: PLC0415 — avoid plugin imports at collection
        plan,
    )

    intent = _planning_intent().model_copy(
        update={"secret_refs": {"password": SecretRef("secret://fixture")}}
    )
    seen: list[ResourceOperationIntent] = []
    expected_plan = {
        "guarantee": "create",
        "allowed_attributes": ["name"],
        "preconditions": {},
        "serialization": "none",
        "limitations": [],
        "changes": [],
    }
    expected = ResourcePlanReceipt.model_validate(
        {"operation_id": str(OPERATION), "plan": expected_plan}
    )

    async def callback(value: ResourceOperationIntent) -> ResourcePlanReceipt:
        seen.append(value)
        return expected

    result = await plan(ActionContext(secret_resolver=_no_secrets, resource_plan=callback), intent)
    assert result == expected
    assert seen == [intent]


@pytest.mark.asyncio
async def test_completion_returns_authoritative_unknown() -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200,
            json={
                "operation_id": str(OPERATION),
                "lease_id": str(LEASE),
                "status": "unknown",
                "result": None,
                "ref": None,
                "error": {"code": "effect_unknown"},
            },
        )

    endpoint = ResourceOperationEndpoint(
        "run",
        STEP,
        1,
        ActionPin(
            name="resource.execute",
            package="fixture",
            content_digest="sha256:" + "0" * 64,
            inputs_schema={},
            outputs_schema={},
            form_check=False,
            undo=None,
        ),
        "http://api.invalid",
        "test",
        httpx.MockTransport(handler),
    )
    receipt = await endpoint.complete(
        OPERATION, lease_id=LEASE, result=ResourceOperationResult(status="applied"), error=None
    )
    assert receipt.status == "unknown"


@pytest.mark.asyncio
@pytest.mark.parametrize("defect", ["identity", "lease", "status", "result", "empty"])
async def test_completion_rejects_unproved_receipts(defect: str) -> None:
    body: dict[str, Any] = {
        "operation_id": str(OPERATION),
        "lease_id": str(LEASE),
        "status": "succeeded",
        "result": {"status": "applied"},
        "ref": {"source_id": str(SOURCE), "resource_type": "user", "external_id": "immutable-1"},
        "error": None,
    }
    if defect == "identity":
        body["operation_id"] = str(UUID(int=999))
    elif defect == "lease":
        body["lease_id"] = str(UUID(int=999))
    elif defect == "status":
        body["status"] = "pending"
    elif defect == "result":
        body["result"] = None

    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(204) if defect == "empty" else httpx.Response(200, json=body)

    pin = ActionPin(
        name="resource.execute",
        package="fixture",
        content_digest="sha256:" + "0" * 64,
        inputs_schema={},
        outputs_schema={},
        form_check=False,
        undo=None,
    )
    endpoint = ResourceOperationEndpoint(
        "run", STEP, 1, pin, "http://api.invalid", "test", httpx.MockTransport(handler)
    )
    completion = ResourceOperationResult(status="applied")
    with pytest.raises(InternalApiError):
        await endpoint.complete(OPERATION, lease_id=LEASE, result=completion, error=None)


@pytest.fixture
def mounted(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    discovered = tuple(entry_points(group=loader.PLUGIN_GROUP))
    wrapper = next(ep for ep in discovered if ep.name == "urm-resource-operations")
    loader._load_one(wrapper)
    monkeypatch.setattr(loader, "_IDENTITIES", loader._IDENTITIES.copy())
    monkeypatch.setattr(loader, "_ROOTS", loader._ROOTS.copy())
    monkeypatch.setattr(loader, "PLUGIN_DIRECTORY", tmp_path)
    monkeypatch.setattr(
        loader,
        "entry_points",
        lambda **_kwargs: tuple(ep for ep in discovered if ep.name == "urm-resource-operations"),
    )
    package = tmp_path / "resources"
    package.mkdir()
    shutil.copyfile(
        Path(__file__).parent / "fixtures/resource_plugin/__init__.py", package / "__init__.py"
    )
    return package


def _mounted() -> PluginManifest:
    return next(
        plugin for plugin in loader.load_manifest().plugins if plugin.package == MOUNTED_PACKAGE
    )


def _spec() -> ResourceProviderSpec:
    provider = next(
        provider
        for provider in loader.load_manifest().providers
        if provider.kind == "fixture.resources"
    )
    assert provider.resources is not None
    return provider.resources


def _pin(name: str) -> ActionPin:
    plugin = _mounted()
    spec = next(spec for spec in plugin.actions if spec.name == name)
    return ActionPin(
        name=spec.name,
        package=plugin.package,
        content_digest=plugin.content_digest,
        inputs_schema=spec.inputs.model_json_schema(),
        outputs_schema=spec.outputs.model_json_schema(),
        form_check=spec.form_check,
        undo=None,
    )


def _wrapper_pin() -> ActionPin:
    plugin = next(
        plugin
        for plugin in loader.load_manifest().plugins
        if plugin.package == "urm-resource-operations"
    )
    spec = next(spec for spec in plugin.actions if spec.name == RESOURCE_EXECUTE_ACTION)
    return ActionPin(
        name=spec.name,
        package=plugin.package,
        content_digest=plugin.content_digest,
        inputs_schema=spec.inputs.model_json_schema(),
        outputs_schema=spec.outputs.model_json_schema(),
        form_check=spec.form_check,
        undo=None,
    )


def _object_request(version: str | None = "revision-1") -> dict[str, Any]:
    return {
        "target": {
            "kind": "object",
            "ref": {
                "source_id": str(SOURCE),
                "resource_type": "user",
                "external_id": "immutable-1",
            },
        },
        "operation": "update",
        "required_guarantee": "backend_atomic",
        "values": {"name": "Bobby"},
        "preconditions": {"version": version},
    }


def _create_request() -> dict[str, Any]:
    return {
        "target": {
            "kind": "collection",
            "ref": {"source_id": str(SOURCE), "resource_type": "user"},
        },
        "operation": "create",
        "required_guarantee": "create",
        "values": {"name": "Alice"},
    }


def _claim(updates: dict[str, object] | None = None) -> dict[str, Any]:
    body: dict[str, Any] = {
        "state": "execute",
        "operation_id": str(OPERATION),
        "lease_id": str(LEASE),
        "source_id": str(SOURCE),
        "kind": "fixture.resources",
        "config": {"allow_writes": True},
        "content_digest": _mounted().content_digest,
        "resource_spec": _spec().model_dump(mode="json"),
        "request": _object_request(),
        "action": _pin("fixture.update").model_dump(mode="json"),
    }
    return body | (updates or {})


class _Api:
    """Claim, scoped secret and complete: three routes of one operation endpoint."""

    def __init__(
        self,
        claim: dict[str, Any],
        *,
        claim_status: int = 200,
        complete_error: Exception | None = None,
        completion_response: dict[str, Any] | None = None,
        secret_failure: httpx.Response | Exception | None = None,
    ) -> None:
        self.claim_body = claim
        self.claim_status = claim_status
        self.complete_error = complete_error
        self.completion_response = completion_response
        self.secret_failure = secret_failure
        self.claims: list[dict[str, Any]] = []
        self.completions: list[dict[str, Any]] = []
        self.secrets: list[dict[str, Any]] = []
        self.paths: list[bytes] = []

    def handler(self, request: httpx.Request) -> httpx.Response:
        self.paths.append(request.url.raw_path)
        if request.url.path.endswith("/resource-operations/claim"):
            self.claims.append(json.loads(request.content))
            return httpx.Response(self.claim_status, json=self.claim_body)
        if request.url.path.endswith("/secret"):
            return self._secret(request)
        if self.complete_error is not None:
            raise self.complete_error
        completion = json.loads(request.content)
        self.completions.append(completion)
        if self.completion_response is not None:
            return httpx.Response(200, json=self.completion_response)
        error = completion["error"]
        identity = None
        if error is None:
            target = self.claim_body["request"]["target"]
            identity = (
                target["ref"]
                if target["kind"] == "object"
                else completion["result"]["resource"]["ref"]
            )
        return httpx.Response(
            200,
            json={
                "operation_id": str(OPERATION),
                "lease_id": completion["lease_id"],
                "status": "succeeded"
                if error is None
                else ("unknown" if error["code"] == "effect_unknown" else "failed"),
                "result": completion["result"],
                "ref": identity,
                "error": error,
            },
        )

    def _secret(self, request: httpx.Request) -> httpx.Response:
        payload = json.loads(request.content)
        self.secrets.append(payload)
        if isinstance(self.secret_failure, Exception):
            raise self.secret_failure
        if isinstance(self.secret_failure, httpx.Response):
            return self.secret_failure
        return httpx.Response(200, json={"name": payload["name"], "value": SECRET_VALUE})

    @property
    def transport(self) -> httpx.MockTransport:
        return httpx.MockTransport(self.handler)


def _runtime(api: _Api, resolver: SecretResolver = _no_secrets) -> ProcessResourceOperation:
    return ProcessResourceOperation(
        ResourceOperationEndpoint(
            "run/opaque", STEP, 3, _wrapper_pin(), "http://api.invalid", "test", api.transport
        ),
        ActionContext(secret_resolver=resolver),
    )


def _scoped_secret_paths(api: _Api) -> list[bytes]:
    suffix = f"/resource-operations/{OPERATION}/secret".encode()
    return [path for path in api.paths if path.endswith(suffix)]


def _global_secret_paths(api: _Api) -> list[bytes]:
    return [path for path in api.paths if path.startswith(b"/internal/secrets/")]


def _publish(
    monkeypatch: pytest.MonkeyPatch,
    name: str,
    handler: Callable[[ActionContext, BaseModel], Awaitable[BaseModel]],
) -> None:
    """Опубликовать подменённый обработчик как собственное действие пакета.

    Загрузчик принимает только те функции, чей ``__module__`` — сам пакет,
    поэтому подмена честно объявляет себя его частью и сохраняет то же
    SDK-описание действия."""
    loaded = loader.find_action(name)
    module = sys.modules[loaded.handler.__module__]
    handler.__module__ = module.__name__
    action(name, inputs=loaded.inputs, outputs=loaded.outputs)(handler)
    monkeypatch.setattr(module, name.rsplit(".", 1)[-1], handler)


def _counting_handler(
    monkeypatch: pytest.MonkeyPatch,
    name: str,
    *,
    calls: list[ActionContext],
    result: BaseModel,
    failure: Exception | None = None,
) -> None:
    """Подменить обработчик провайдера, сохранив его SDK-описание."""

    async def counted(ctx: ActionContext, _inputs: BaseModel) -> BaseModel:
        calls.append(ctx)
        if failure is not None:
            raise failure
        return result

    _publish(monkeypatch, name, counted)


def _count_reads(monkeypatch: pytest.MonkeyPatch, calls: list[object]) -> None:
    provider = next(
        provider
        for provider in loader.load_manifest().providers
        if provider.kind == "fixture.resources"
    )
    original = provider().resource_get

    async def counted(
        _self: Provider, ctx: ActionContext, config: BaseModel, request: ResourceGetRequest
    ) -> ResourceObject:
        calls.append(request)
        return await original(ctx, config, request)

    monkeypatch.setattr(provider, "resource_get", counted)


@pytest.mark.asyncio
async def test_object_write_is_invoked_once_with_pinned_identity_and_lease(
    mounted: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert mounted.is_dir()
    api = _Api(_claim())
    invoked: list[ActionContext] = []
    reads: list[object] = []
    _counting_handler(
        monkeypatch,
        "fixture.update",
        calls=invoked,
        result=ResourceOperationResult(status="unchanged"),
    )
    _count_reads(monkeypatch, reads)

    result = await _runtime(api)(OPERATION)

    assert result.status == "unchanged"
    assert result.ref.external_id == "immutable-1"
    assert len(invoked) == 1
    assert invoked[0].idempotency_key == f"resource-operation:{OPERATION}"
    assert len(reads) == 1
    assert api.claims == [
        {
            "operation_id": str(OPERATION),
            "step_id": STEP,
            "attempt": 3,
            "pin": _wrapper_pin().model_dump(mode="json"),
        }
    ]
    assert api.paths[0] == b"/internal/runs/run%2Fopaque/resource-operations/claim"
    assert api.completions == [
        {
            "lease_id": str(LEASE),
            "result": {
                "status": "unchanged",
                "resource": None,
                "changed_attributes": [],
            },
            "error": None,
        }
    ]


@pytest.mark.asyncio
@pytest.mark.parametrize("defect", ["unknown", "identity", "missing", "wrong_ref", "missing_ref"])
async def test_callback_never_reports_success_for_unproved_completion(
    mounted: Path, monkeypatch: pytest.MonkeyPatch, defect: str
) -> None:
    assert mounted.is_dir()
    receipt: dict[str, Any] = {
        "operation_id": str(OPERATION),
        "lease_id": str(LEASE),
        "status": "unknown",
        "result": None,
        "ref": None,
        "error": {"code": "effect_unknown"},
    }
    if defect == "identity":
        receipt["operation_id"] = str(UUID(int=99))
    if defect == "missing":
        receipt = {}
    if defect in {"wrong_ref", "missing_ref"}:
        receipt.update(
            status="succeeded",
            result={"status": "applied", "changed_attributes": ["name"]},
            error=None,
        )
        if defect == "wrong_ref":
            receipt["ref"] = _object_request()["target"]["ref"] | {"external_id": "other"}
        else:
            receipt.pop("ref")
    api = _Api(_claim(), completion_response=receipt)
    invoked: list[ActionContext] = []
    _counting_handler(
        monkeypatch,
        "fixture.update",
        calls=invoked,
        result=ResourceOperationResult(status="applied", changed_attributes=("name",)),
    )
    runtime = _runtime(api)
    with pytest.raises(ApplicationError) as refusal:
        await runtime(OPERATION)
    assert refusal.value.type == "ResourceEffectUncertain"
    assert refusal.value.non_retryable
    assert len(invoked) == 1
    assert len(api.completions) == 1


@pytest.mark.asyncio
async def test_atomic_unsupported_is_not_downgraded_or_retried(
    mounted: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert mounted.is_dir()
    api = _Api(_claim())
    invoked: list[ActionContext] = []
    _counting_handler(
        monkeypatch,
        "fixture.update",
        calls=invoked,
        result=ResourceOperationResult(status="unchanged"),
        failure=ResourceError("unsupported"),
    )
    runtime = _runtime(api)
    with pytest.raises(ApplicationError) as refusal:
        await runtime(OPERATION)
    assert refusal.value.non_retryable
    assert len(invoked) == 1
    assert api.completions[0]["error"] == {"code": "unsupported"}


@pytest.mark.asyncio
async def test_duplicate_changed_attributes_never_complete_as_success(
    mounted: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert mounted.is_dir()
    api = _Api(_claim())
    invoked: list[ActionContext] = []
    _counting_handler(
        monkeypatch,
        "fixture.update",
        calls=invoked,
        result=ResourceOperationResult(status="applied", changed_attributes=("name", "name")),
    )
    runtime = _runtime(api)
    with pytest.raises(ApplicationError) as refusal:
        await runtime(OPERATION)
    assert refusal.value.type == "ResourceEffectUncertain"
    assert len(invoked) == 1
    assert api.completions[0]["error"] == {"code": "effect_unknown"}


@pytest.mark.asyncio
@pytest.mark.parametrize("outcome", ["success", "conflict", "mismatch", "unavailable"])
async def test_observed_write_precondition_and_readback(
    mounted: Path, monkeypatch: pytest.MonkeyPatch, outcome: str
) -> None:
    assert mounted.is_dir()
    provider = next(p for p in loader.load_manifest().providers if p.kind == "fixture.resources")
    raw = _spec().model_dump(mode="json")
    raw["types"][0]["operations"][0]["guarantee"] = "observed_precondition"
    monkeypatch.setattr(provider, "resources", ResourceProviderSpec.model_validate(raw))
    request = _object_request()
    request["required_guarantee"] = "observed_precondition"
    request["preconditions"]["expectations"] = {
        "name": {"kind": "present", "value": "wrong" if outcome == "conflict" else "Alice"}
    }
    api = _Api(_claim({"request": request}))
    invoked: list[ActionContext] = []
    _counting_handler(
        monkeypatch,
        "fixture.update",
        calls=invoked,
        result=ResourceOperationResult(status="applied", changed_attributes=("name",)),
    )
    original = provider().resource_get
    reads: list[int] = []

    async def read(
        _self: Provider, ctx: ActionContext, config: BaseModel, get: ResourceGetRequest
    ) -> ResourceObject:
        reads.append(1)
        if len(reads) == ACTUAL_ATTEMPT and outcome == "unavailable":
            raise RuntimeError("private provider failure")
        obj = await original(ctx, config, get)
        if len(reads) == ACTUAL_ATTEMPT and outcome == "success":
            return obj.model_copy(update={"attributes": obj.attributes | {"name": "Bobby"}})
        return obj

    monkeypatch.setattr(provider, "resource_get", read)
    if outcome == "success":
        result = await _runtime(api)(OPERATION)
        assert result.resource is not None
        assert result.resource.attributes["name"] == "Bobby"
    else:
        runtime = _runtime(api)
        with pytest.raises(ApplicationError) as refusal:
            await runtime(OPERATION)
        assert refusal.value.type == (
            "ResourceOperationFailed" if outcome == "conflict" else "ResourceEffectUncertain"
        )
    assert len(invoked) == (0 if outcome == "conflict" else 1)
    assert len(reads) == (1 if outcome == "conflict" else 2)


@pytest.mark.asyncio
async def test_completed_claim_replays_the_stored_result_without_a_provider_call(
    mounted: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert mounted.is_dir()
    stored: dict[str, Any] = {
        "status": "applied",
        "changed_attributes": [],
        "resource": {
            "ref": {
                "source_id": str(SOURCE),
                "resource_type": "user",
                "external_id": "immutable-1",
            },
            "attributes": {"id": "immutable-1", "name": "Alice"},
            "freshness": {"origin": "live", "observed_at": "2026-11-04T12:00:00Z"},
            "version": "revision-1",
            "supported_operations": ["update"],
        },
    }
    api = _Api({"state": "completed", "result": stored, "ref": stored["resource"]["ref"]})
    invoked: list[ActionContext] = []
    _counting_handler(
        monkeypatch,
        "fixture.update",
        calls=invoked,
        result=ResourceOperationResult(status="unchanged"),
    )

    result = await _runtime(api)(OPERATION)

    assert result.status == "applied"
    assert result.resource is not None
    assert result.resource.ref.external_id == "immutable-1"
    assert invoked == []
    assert api.completions == []


def _access_spec() -> ResourceProviderSpec:
    raw = _spec().model_dump(mode="json")
    raw["types"][0]["operations"][0]["managed_by"] = "access"
    raw["types"][0]["operations"][0]["effect"] = "access"
    raw["types"][0]["operations"][0]["action"] = "access.grant"
    raw["types"][0]["operations"][0]["permission"] = "access.manage"
    raw["types"][0]["operations"][0]["guarantee"] = "access_owner"
    raw["types"][0]["operations"][0]["attributes"] = []
    raw["types"][0]["operations"][0]["expectation_attributes"] = []
    return ResourceProviderSpec.model_validate(raw)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("defect", "code"),
    [
        ("allow_writes", "permission_denied"),
        ("source", "invalid_request"),
        ("package", "unsupported"),
        ("kind", "unsupported"),
        ("resource_facet", "unsupported"),
        ("digest", "identity_mismatch"),
        ("malformed_digest", "identity_mismatch"),
        ("descriptor", "identity_mismatch"),
        ("action_digest", "identity_mismatch"),
        ("action_schema", "identity_mismatch"),
        ("access", "unsupported"),
    ],
)
async def test_refusal_is_a_recorded_safe_failure_before_any_effect(
    mounted: Path, monkeypatch: pytest.MonkeyPatch, defect: str, code: str
) -> None:
    assert mounted.is_dir()
    claim = _claim()
    match defect:
        case "allow_writes":
            claim["config"] = {}
        case "source":
            claim["request"] = _object_request() | {
                "target": {
                    "kind": "object",
                    "ref": {
                        "source_id": str(OTHER_SOURCE),
                        "resource_type": "user",
                        "external_id": "immutable-1",
                    },
                }
            }
        case "package":
            claim["action"]["package"] = "uninstalled.package"
        case "kind":
            claim["kind"] = "uninstalled.provider"
        case "resource_facet":
            provider = next(
                item for item in loader.load_manifest().providers if item.kind == claim["kind"]
            )
            monkeypatch.setattr(provider, "resources", None)
        case "digest":
            claim["content_digest"] = "sha256:" + "0" * 64
        case "malformed_digest":
            claim["content_digest"] = "not-a-content-digest"
        case "descriptor":
            claim["resource_spec"]["types"][0]["title"] = "Unaccepted descriptor"
        case "action_digest":
            claim["action"]["content_digest"] = "sha256:" + "0" * 64
        case "action_schema":
            claim["action"]["inputs_schema"] = {}
        case "access":
            claim["resource_spec"] = _access_spec().model_dump(mode="json")
            claim["request"] = _object_request() | {
                "required_guarantee": "access_owner",
                "values": {},
                "preconditions": {},
            }
    api = _Api(claim)
    invoked: list[ActionContext] = []
    reads: list[object] = []
    resolved: list[SecretRef] = []

    async def forbidden_secret(ref: SecretRef) -> Secret:
        resolved.append(ref)
        raise AssertionError("a rejected pin must not resolve secrets")

    _counting_handler(
        monkeypatch,
        "fixture.update",
        calls=invoked,
        result=ResourceOperationResult(status="unchanged"),
    )
    _count_reads(monkeypatch, reads)

    runtime = _runtime(api, forbidden_secret)
    with pytest.raises(ApplicationError) as refusal:
        await runtime(OPERATION)

    assert refusal.value.type == "ResourceOperationFailed"
    assert refusal.value.non_retryable
    assert invoked == []
    assert reads == []
    assert resolved == []
    assert api.completions == [{"lease_id": str(LEASE), "result": None, "error": {"code": code}}]


@pytest.mark.asyncio
@pytest.mark.parametrize("version", [None, "revision-2"])
async def test_target_version_is_verified_before_the_write(
    mounted: Path, monkeypatch: pytest.MonkeyPatch, version: str | None
) -> None:
    assert mounted.is_dir()
    api = _Api(_claim({"request": _object_request(version)}))
    invoked: list[ActionContext] = []
    _counting_handler(
        monkeypatch,
        "fixture.update",
        calls=invoked,
        result=ResourceOperationResult(status="unchanged"),
    )

    runtime = _runtime(api)
    with pytest.raises(ApplicationError) as refusal:
        await runtime(OPERATION)

    assert refusal.value.type == "ResourceOperationFailed"
    assert invoked == []
    assert api.completions == [
        {"lease_id": str(LEASE), "result": None, "error": {"code": "conflict"}}
    ]


@pytest.mark.asyncio
async def test_collection_create_keeps_the_provider_assigned_identity(
    mounted: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert mounted.is_dir()
    api = _Api(
        _claim(
            {
                "request": _create_request(),
                "action": _pin("fixture.create").model_dump(mode="json"),
            }
        )
    )

    async def no_read(*_args: object, **_kwargs: object) -> object:
        raise AssertionError("collection create has no existing object to read")

    provider = next(
        provider
        for provider in loader.load_manifest().providers
        if provider.kind == "fixture.resources"
    )
    monkeypatch.setattr(provider, "resource_get", no_read)

    result = await _runtime(api)(OPERATION)

    assert result.status == "applied"
    assert result.resource is not None
    assert UUID(result.resource.ref.external_id)
    assert result.resource.ref.resource_type == "user"
    recorded = api.completions[0]["result"]
    assert recorded["status"] == "applied"
    assert api.completions[0]["error"] is None


@pytest.mark.asyncio
@pytest.mark.parametrize("defect", ["exception", "invalid_output", "deadline"])
async def test_unknown_outcome_is_recorded_unknown_and_never_repeated(
    mounted: Path, monkeypatch: pytest.MonkeyPatch, defect: str
) -> None:
    assert mounted.is_dir()
    api = _Api(_claim())
    invoked: list[ActionContext] = []
    failure: Exception | None = None
    result: BaseModel = ResourceOperationResult(status="unchanged")
    if defect == "exception":
        failure = RuntimeError(PRIVATE)
    elif defect == "invalid_output":
        result = ResourceOperationResult(status="applied", changed_attributes=("unadvertised",))
    else:
        monkeypatch.setattr(resource_operations, "INVOCATION_TIMEOUT_SECONDS", 0.001)

    @action(
        "fixture.update",
        inputs=loader.find_action("fixture.update").inputs,
        outputs=ResourceOperationResult,
    )
    async def counted(ctx: ActionContext, _inputs: BaseModel) -> BaseModel:
        invoked.append(ctx)
        if failure is not None:
            raise failure
        if defect == "deadline":
            await asyncio.Event().wait()
            raise AssertionError("unreachable")
        return result

    _publish(monkeypatch, "fixture.update", counted)

    runtime = _runtime(api)
    with pytest.raises(ApplicationError) as refusal:
        await runtime(OPERATION)

    assert refusal.value.type == "ResourceEffectUncertain"
    assert refusal.value.non_retryable
    assert len(invoked) == 1
    assert api.completions == [
        {"lease_id": str(LEASE), "result": None, "error": {"code": "effect_unknown"}}
    ]
    assert PRIVATE not in str(refusal.value)
    assert PRIVATE not in json.dumps(api.completions)


@pytest.mark.asyncio
async def test_provider_precondition_conflict_stays_a_definite_failure(
    mounted: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert mounted.is_dir()
    api = _Api(_claim())
    invoked: list[ActionContext] = []
    _counting_handler(
        monkeypatch,
        "fixture.update",
        calls=invoked,
        result=ResourceOperationResult(status="unchanged"),
        failure=ResourceError("conflict"),
    )

    runtime = _runtime(api)
    with pytest.raises(ApplicationError) as refusal:
        await runtime(OPERATION)

    assert refusal.value.type == "ResourceOperationFailed"
    assert refusal.value.non_retryable
    assert len(invoked) == 1
    assert api.completions == [
        {"lease_id": str(LEASE), "result": None, "error": {"code": "conflict"}}
    ]


@pytest.mark.asyncio
async def test_unresolvable_secret_is_a_safe_failure_before_any_effect(
    mounted: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert mounted.is_dir()
    api = _Api(_claim(), secret_failure=httpx.ConnectError("secret store unavailable"))

    provider = next(p for p in loader.load_manifest().providers if p.kind == "fixture.resources")
    invoked: list[ActionContext] = []
    _counting_handler(
        monkeypatch,
        "fixture.update",
        calls=invoked,
        result=ResourceOperationResult(status="unchanged"),
    )

    async def read_needing_secret(
        _self: Provider, ctx: ActionContext, _config: BaseModel, _request: ResourceGetRequest
    ) -> ResourceObject:
        await ctx.secret(SecretRef("missing"))
        raise AssertionError("unreachable")

    monkeypatch.setattr(provider, "resource_get", read_needing_secret)

    runtime = _runtime(api)
    with pytest.raises(ApplicationError) as refusal:
        await runtime(OPERATION)

    assert refusal.value.type == "ResourceOperationFailed"
    assert refusal.value.non_retryable
    assert invoked == []
    assert len(_scoped_secret_paths(api)) == 1
    assert _global_secret_paths(api) == []
    assert api.secrets == [{"lease_id": str(LEASE), "name": "missing"}]
    assert api.completions == [
        {"lease_id": str(LEASE), "result": None, "error": {"code": "invalid_secret"}}
    ]
    assert "secret store unavailable" not in str(refusal.value)


@pytest.mark.asyncio
async def test_scoped_secret_not_found_is_invalid_secret_without_a_second_request(
    mounted: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert mounted.is_dir()
    api = _Api(_claim(), secret_failure=httpx.Response(404, json={"error": PRIVATE}))
    provider = next(p for p in loader.load_manifest().providers if p.kind == "fixture.resources")
    invoked: list[ActionContext] = []
    _counting_handler(
        monkeypatch,
        "fixture.update",
        calls=invoked,
        result=ResourceOperationResult(status="unchanged"),
    )

    async def read_needing_secret(
        _self: Provider, ctx: ActionContext, _config: BaseModel, _request: ResourceGetRequest
    ) -> ResourceObject:
        await ctx.secret(SecretRef("foreign-owned"))
        raise AssertionError("unreachable")

    monkeypatch.setattr(provider, "resource_get", read_needing_secret)

    runtime = _runtime(api)
    with pytest.raises(ApplicationError) as refusal:
        await runtime(OPERATION)

    assert refusal.value.type == "ResourceOperationFailed"
    assert invoked == []
    assert _scoped_secret_paths(api) == [
        f"/internal/runs/run%2Fopaque/resource-operations/{OPERATION}/secret".encode()
    ]
    assert _global_secret_paths(api) == []
    assert api.completions == [
        {"lease_id": str(LEASE), "result": None, "error": {"code": "invalid_secret"}}
    ]
    assert PRIVATE not in str(refusal.value)


@pytest.mark.asyncio
async def test_operation_secret_value_comes_from_the_scoped_route_only(
    mounted: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert mounted.is_dir()
    api = _Api(_claim())
    revealed: list[str] = []

    async def needs_source_credential(ctx: ActionContext, _inputs: BaseModel) -> BaseModel:
        secret = await ctx.secret(SecretRef("source-credential"))
        revealed.append(secret.get_secret_value())
        return ResourceOperationResult(status="unchanged")

    _publish(monkeypatch, "fixture.update", needs_source_credential)

    result = await _runtime(api)(OPERATION)

    assert result.status == "unchanged"
    assert revealed == [SECRET_VALUE]
    assert len(_scoped_secret_paths(api)) == 1
    assert _global_secret_paths(api) == []
    assert api.secrets == [{"lease_id": str(LEASE), "name": "source-credential"}]


@pytest.mark.asyncio
async def test_live_target_read_resolves_its_secret_through_the_scoped_route(
    mounted: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert mounted.is_dir()
    api = _Api(_claim())
    provider = next(p for p in loader.load_manifest().providers if p.kind == "fixture.resources")
    original = provider().resource_get
    revealed: list[str] = []

    async def read_with_credential(
        _self: Provider, ctx: ActionContext, config: BaseModel, request: ResourceGetRequest
    ) -> ResourceObject:
        secret = await ctx.secret(SecretRef("target-credential"))
        revealed.append(secret.get_secret_value())
        return await original(ctx, config, request)

    monkeypatch.setattr(provider, "resource_get", read_with_credential)

    result = await _runtime(api)(OPERATION)

    assert result.ref.external_id == "immutable-1"
    assert revealed == [SECRET_VALUE]
    assert len(_scoped_secret_paths(api)) == 1
    assert _global_secret_paths(api) == []
    assert api.secrets == [{"lease_id": str(LEASE), "name": "target-credential"}]


@pytest.mark.asyncio
async def test_person_operation_resolves_through_the_same_scoped_route(
    mounted: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert mounted.is_dir()
    api = _Api(_claim())
    revealed: list[str] = []

    async def needs_person_secret(ctx: ActionContext, _inputs: BaseModel) -> BaseModel:
        secret = await ctx.secret(SecretRef("person-password"))
        revealed.append(secret.get_secret_value())
        return ResourceOperationResult(status="unchanged")

    _publish(monkeypatch, "fixture.update", needs_person_secret)

    result = await _runtime(api)(OPERATION)

    assert result.status == "unchanged"
    assert revealed == [SECRET_VALUE]
    assert len(_scoped_secret_paths(api)) == 1
    assert _global_secret_paths(api) == []
    assert api.secrets == [{"lease_id": str(LEASE), "name": "person-password"}]


@pytest.mark.asyncio
async def test_secret_failure_after_provider_invocation_is_unknown(
    mounted: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert mounted.is_dir()
    api = _Api(_claim(), secret_failure=httpx.ConnectError("secret store unavailable"))

    async def needs_secret(ctx: ActionContext, _inputs: BaseModel) -> BaseModel:
        await ctx.secret(SecretRef("missing"))
        raise AssertionError("unreachable")

    _publish(monkeypatch, "fixture.update", needs_secret)
    runtime = _runtime(api)
    with pytest.raises(ApplicationError) as refusal:
        await runtime(OPERATION)
    assert refusal.value.type == "ResourceEffectUncertain"
    assert len(_scoped_secret_paths(api)) == 1
    assert _global_secret_paths(api) == []
    assert api.completions == [
        {"lease_id": str(LEASE), "result": None, "error": {"code": "effect_unknown"}}
    ]


@pytest.mark.asyncio
async def test_target_read_deadline_obeys_persisted_unknown_before_the_write(
    mounted: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert mounted.is_dir()
    api = _Api(
        _claim(),
        completion_response={
            "operation_id": str(OPERATION),
            "lease_id": str(LEASE),
            "status": "unknown",
            "result": None,
            "ref": None,
            "error": {"code": "effect_unknown"},
        },
    )
    invoked: list[ActionContext] = []
    _counting_handler(
        monkeypatch,
        "fixture.update",
        calls=invoked,
        result=ResourceOperationResult(status="unchanged"),
    )
    provider = next(
        provider
        for provider in loader.load_manifest().providers
        if provider.kind == "fixture.resources"
    )
    started = asyncio.Event()
    cancelled: list[bool] = []

    async def blocked(_self: Provider, *_args: object) -> ResourceObject:
        started.set()
        try:
            await asyncio.Event().wait()
        except asyncio.CancelledError:
            cancelled.append(True)
            raise
        raise AssertionError("unreachable")

    monkeypatch.setattr(provider, "resource_get", blocked)
    monkeypatch.setattr(resource_operations, "TARGET_READ_TIMEOUT_SECONDS", 0.001)

    runtime = _runtime(api)
    with pytest.raises(ApplicationError) as refusal:
        await runtime(OPERATION)

    assert refusal.value.type == "ResourceEffectUncertain"
    assert refusal.value.non_retryable
    assert started.is_set()
    assert cancelled == [True]
    assert invoked == []
    assert api.completions == [
        {"lease_id": str(LEASE), "result": None, "error": {"code": "timeout"}}
    ]


@pytest.mark.asyncio
@pytest.mark.parametrize("receipt", ["failed", "wrong_lease", "malformed", "lost", "succeeded"])
async def test_precheck_failure_requires_authoritative_receipt(
    mounted: Path, monkeypatch: pytest.MonkeyPatch, receipt: str
) -> None:
    assert mounted.is_dir()
    body: dict[str, Any] = {
        "operation_id": str(OPERATION),
        "lease_id": str(LEASE),
        "status": "failed",
        "result": None,
        "ref": None,
        "error": {"code": "permission_denied"},
    }
    if receipt == "wrong_lease":
        body["lease_id"] = str(UUID(int=999))
    elif receipt == "malformed":
        body["error"] = None
    elif receipt == "succeeded":
        body.update(status="succeeded", result={"status": "applied"}, error=None)
    api = _Api(
        _claim(),
        completion_response=body,
        complete_error=httpx.ReadTimeout("private timeout") if receipt == "lost" else None,
    )
    invoked: list[ActionContext] = []
    _counting_handler(
        monkeypatch,
        "fixture.update",
        calls=invoked,
        result=ResourceOperationResult(status="unchanged"),
    )

    async def failed_read(**_kwargs: object) -> ResourceObject:
        raise ResourceError("timeout")

    monkeypatch.setattr(resource_operations, "dispatch_resource_read", failed_read)
    runtime = _runtime(api)
    with pytest.raises(ApplicationError) as refusal:
        await runtime(OPERATION)
    assert refusal.value.non_retryable
    assert refusal.value.type == (
        "ResourceOperationFailed" if receipt == "failed" else "ResourceEffectUncertain"
    )
    if receipt == "failed":
        assert "permission_denied" in str(refusal.value)
    assert "private timeout" not in str(refusal.value)
    assert invoked == []


@pytest.mark.asyncio
@pytest.mark.parametrize("status", ["unknown", "failed"])
async def test_provider_exception_obeys_persisted_outcome(
    mounted: Path, monkeypatch: pytest.MonkeyPatch, status: str
) -> None:
    assert mounted.is_dir()
    api = _Api(
        _claim(),
        completion_response={
            "operation_id": str(OPERATION),
            "lease_id": str(LEASE),
            "status": status,
            "result": None,
            "ref": None,
            "error": {"code": "effect_unknown" if status == "unknown" else "conflict"},
        },
    )
    invoked: list[ActionContext] = []
    _counting_handler(
        monkeypatch,
        "fixture.update",
        calls=invoked,
        result=ResourceOperationResult(status="unchanged"),
        failure=RuntimeError("private provider detail"),
    )
    runtime = _runtime(api)
    with pytest.raises(ApplicationError) as refusal:
        await runtime(OPERATION)
    assert refusal.value.type == (
        "ResourceEffectUncertain" if status == "unknown" else "ResourceOperationFailed"
    )
    assert refusal.value.non_retryable
    assert "private provider detail" not in str(refusal.value)
    assert len(invoked) == 1
    assert api.completions[0]["error"] == {"code": "effect_unknown"}


@pytest.mark.asyncio
async def test_lost_completion_acknowledgement_is_unknown_and_not_repeated(
    mounted: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert mounted.is_dir()
    api = _Api(_claim(), complete_error=httpx.ReadTimeout("lost response"))
    invoked: list[ActionContext] = []
    _counting_handler(
        monkeypatch,
        "fixture.update",
        calls=invoked,
        result=ResourceOperationResult(status="unchanged"),
    )

    runtime = _runtime(api)
    with pytest.raises(ApplicationError) as refusal:
        await runtime(OPERATION)

    assert refusal.value.type == "ResourceEffectUncertain"
    assert refusal.value.non_retryable
    assert len(invoked) == 1
    assert api.completions == []


@pytest.mark.asyncio
@pytest.mark.parametrize("defect", ["status", "identity"])
async def test_unproved_claim_is_retryable_and_completes_nothing(
    mounted: Path, monkeypatch: pytest.MonkeyPatch, defect: str
) -> None:
    assert mounted.is_dir()
    claim = _claim() | ({"operation_id": str(UUID(int=99))} if defect == "identity" else {})
    api = _Api(claim, claim_status=503 if defect == "status" else 200)
    invoked: list[ActionContext] = []
    _counting_handler(
        monkeypatch,
        "fixture.update",
        calls=invoked,
        result=ResourceOperationResult(status="unchanged"),
    )

    runtime = _runtime(api)
    with pytest.raises(ApplicationError) as refusal:
        await runtime(OPERATION)

    assert refusal.value.type == "ResourceOperationClaimFailed"
    assert not refusal.value.non_retryable
    assert invoked == []
    assert api.completions == []


def _patched_activity(
    monkeypatch: pytest.MonkeyPatch,
) -> tuple[ActivityEnvironment, template_activities.TemplateActivities]:
    """Activity-окружение шага: журнал и доставка подменены, токен задан."""
    monkeypatch.setattr(template_activities, "report_step_logs", AsyncMock())
    monkeypatch.setattr(template_activities, "report_step_tools", AsyncMock())
    monkeypatch.setattr(
        template_activities,
        "open_journal_step",
        AsyncMock(
            return_value=JournalStepOpened(
                step_id=STEP,
                attempt_id=str(UUID(int=5)),
                next_seq=1,
                next_invocation=1,
                artifact_bytes=0,
            )
        ),
    )
    monkeypatch.setattr(template_activities, "close_journal_attempt", AsyncMock())
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "test")
    env = ActivityEnvironment()
    env.info = replace(env.info, workflow_run_id="run", attempt=2)
    return env, template_activities.TemplateActivities(WorkerConfig(health_listen="127.0.0.1:0"))


def _recording_open(
    monkeypatch: pytest.MonkeyPatch, payloads: list[JournalStepOpen], events: list[str]
) -> None:
    async def opened(
        _run_id: str, payload: JournalStepOpen, **_kwargs: object
    ) -> JournalStepOpened:
        events.append("open")
        payloads.append(payload)
        return JournalStepOpened(
            step_id=STEP,
            attempt_id=str(UUID(int=5)),
            next_seq=1,
            next_invocation=1,
            artifact_bytes=0,
        )

    monkeypatch.setattr(template_activities, "open_journal_step", opened)


def _recording_callback(monkeypatch: pytest.MonkeyPatch, events: list[str]) -> list[UUID]:
    seen: list[UUID] = []

    async def execute(
        _self: ProcessResourceOperation, operation_id: UUID
    ) -> ResourceExecutionReceipt:
        events.append("callback")
        seen.append(operation_id)
        return ResourceExecutionReceipt(
            status="unchanged", ref=ResourceRef.model_validate(_object_request()["target"]["ref"])
        )

    monkeypatch.setattr(ProcessResourceOperation, "__call__", execute)
    return seen


@pytest.mark.asyncio
async def test_open_records_only_the_rendered_operation_id_before_the_callback(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    env, activities = _patched_activity(monkeypatch)
    events: list[str] = []
    payloads: list[JournalStepOpen] = []
    _recording_open(monkeypatch, payloads, events)
    callback = _recording_callback(monkeypatch, events)

    await env.run(
        activities.execute_action,
        ExecuteActionInput(
            node_id="mutate",
            occurrence=1,
            action=RESOURCE_EXECUTE_ACTION,
            inputs={"operation_id": str(OPERATION)},
            pin=_wrapper_pin(),
            max_attempts=ACTUAL_ATTEMPT,
        ),
    )

    assert events == ["open", "callback"]
    assert payloads[0].inputs == {"operation_id": str(OPERATION)}
    assert set(payloads[0].inputs or {}) == {"operation_id"}
    recorded = json.dumps(payloads[0].model_dump(mode="json"))
    assert str(OPERATION) in recorded
    assert '"values"' not in recorded
    assert '"config"' not in recorded
    assert callback == [OPERATION]


@pytest.mark.asyncio
async def test_open_failure_refuses_before_the_callback(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    env, activities = _patched_activity(monkeypatch)
    events: list[str] = []
    callback = _recording_callback(monkeypatch, events)

    async def rejected(*_args: object, **_kwargs: object) -> JournalStepOpened:
        raise JournalOpenError("journal step open rejected")

    monkeypatch.setattr(template_activities, "open_journal_step", rejected)

    mutate_input = ExecuteActionInput(
        node_id="mutate",
        occurrence=1,
        action=RESOURCE_EXECUTE_ACTION,
        inputs={"operation_id": str(OPERATION)},
        pin=_wrapper_pin(),
        max_attempts=ACTUAL_ATTEMPT,
    )
    with pytest.raises(JournalOpenError):
        await env.run(activities.execute_action, mutate_input)

    assert events == []
    assert callback == []


@pytest.mark.asyncio
async def test_compensation_phase_records_no_journal_inputs(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    env, activities = _patched_activity(monkeypatch)
    events: list[str] = []
    payloads: list[JournalStepOpen] = []
    _recording_open(monkeypatch, payloads, events)
    callback = _recording_callback(monkeypatch, events)

    compensation_input = ExecuteActionInput(
        node_id="mutate",
        occurrence=1,
        action=RESOURCE_EXECUTE_ACTION,
        inputs={"operation_id": str(OPERATION)},
        pin=_wrapper_pin(),
        max_attempts=ACTUAL_ATTEMPT,
    )
    with pytest.raises(ApplicationError) as refusal:
        await env.run(activities.compensate_action, compensation_input)

    assert refusal.value.type == "CompensationUnavailable"
    assert payloads[0].phase == "compensation"
    assert payloads[0].inputs is None
    assert events == ["open"]
    assert callback == []


@pytest.mark.asyncio
async def test_activity_binds_the_callback_with_the_opened_step_identity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    env, activities = _patched_activity(monkeypatch)
    observed: list[tuple[ResourceOperationEndpoint, UUID]] = []

    async def execute(
        self: ProcessResourceOperation, operation_id: UUID
    ) -> ResourceExecutionReceipt:
        observed.append((self.endpoint, operation_id))
        return ResourceExecutionReceipt(
            status="unchanged", ref=ResourceRef.model_validate(_object_request()["target"]["ref"])
        )

    monkeypatch.setattr(ProcessResourceOperation, "__call__", execute)

    result = await env.run(
        activities.execute_action,
        ExecuteActionInput(
            node_id="mutate",
            occurrence=1,
            action=RESOURCE_EXECUTE_ACTION,
            inputs={"operation_id": str(OPERATION)},
            pin=_wrapper_pin(),
            max_attempts=ACTUAL_ATTEMPT,
        ),
    )

    assert result.outputs["status"] == "unchanged"
    assert len(observed) == 1
    endpoint, operation_id = observed[0]
    assert operation_id == OPERATION
    assert endpoint.temporal_run_id == "run"
    assert endpoint.step_id == STEP
    assert endpoint.attempt == ACTUAL_ATTEMPT
    assert endpoint.pin == _wrapper_pin()


@pytest.mark.asyncio
async def test_action_without_an_opened_step_cannot_reach_a_resource_operation() -> None:
    action_input = ExecuteActionInput(
        node_id="mutate",
        occurrence=1,
        action=RESOURCE_EXECUTE_ACTION,
        inputs={"operation_id": str(OPERATION)},
        pin=_wrapper_pin(),
        max_attempts=1,
    )
    with pytest.raises(ApplicationError) as refusal:
        await template_activities.run_action(
            action_input,
            api_url="http://unused.invalid",
            internal_token="test",
            token="test",
        )
    assert refusal.value.type == "ResourceActivityRequired"
    assert refusal.value.non_retryable


@pytest.mark.asyncio
@pytest.mark.parametrize("compensate", [False, True])
async def test_raw_provider_resource_action_is_refused_before_resolution(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, compensate: bool
) -> None:
    package = tmp_path / "raw"
    package.mkdir()
    (package / "__init__.py").write_text(
        "from pydantic import BaseModel\n"
        "from urm_worker.plugins import action\n"
        "from urm_worker.plugins.resources import ResourceActionInput, ResourceOperationResult\n"
        "CALLS = []\n"
        "class Config(BaseModel):\n"
        "    pass\n"
        "class Inputs(ResourceActionInput):\n"
        "    config: Config\n"
        '@action("raw.write", inputs=Inputs, outputs=ResourceOperationResult)\n'
        "async def write(ctx, inputs):\n"
        "    CALLS.append(1)\n"
        '    return ResourceOperationResult(status="unchanged")\n'
        '@action("process.forward", inputs=Inputs, outputs=ResourceOperationResult, '
        'undo="raw.write")\n'
        "async def forward(ctx, inputs):\n"
        '    return ResourceOperationResult(status="unchanged")\n',
        encoding="utf-8",
    )
    monkeypatch.setattr(loader, "_IDENTITIES", loader._IDENTITIES.copy())
    monkeypatch.setattr(loader, "_ROOTS", loader._ROOTS.copy())
    monkeypatch.setattr(loader, "PLUGIN_DIRECTORY", tmp_path)
    monkeypatch.setattr(loader, "entry_points", lambda **_kwargs: ())
    manifest = loader.load_manifest().plugins[0]
    specs = {spec.name: spec for spec in manifest.actions}

    def executable(name: str) -> ActionExecutable:
        spec = specs[name]
        return ActionExecutable(
            name=name,
            package=manifest.package,
            content_digest=manifest.content_digest,
            inputs_schema=spec.inputs.model_json_schema(),
            outputs_schema=spec.outputs.model_json_schema(),
            form_check=spec.form_check,
        )

    name = "process.forward" if compensate else "raw.write"
    pin = ActionPin(
        **executable(name).model_dump(), undo=executable("raw.write") if compensate else None
    )
    resolver = AsyncMock(return_value={"request": {}, "config": {}})
    monkeypatch.setattr(template_activities, "resolve_action_inputs", resolver)
    runner = template_activities.run_compensation if compensate else template_activities.run_action
    action_input = ExecuteActionInput(
        node_id="write",
        occurrence=1,
        action=name,
        inputs={"request": {}},
        pin=pin,
        max_attempts=1,
    )

    with pytest.raises(ApplicationError) as refusal:
        await runner(
            action_input,
            api_url="http://unused.invalid",
            internal_token="test",
            token="test",
        )

    assert refusal.value.type == "ManagedResourceOperationRequired"
    assert refusal.value.non_retryable
    resolver.assert_not_called()
    module = sys.modules[specs["raw.write"].handler.__module__]
    assert module.CALLS == []

"""Protocol tests, not a substitute for acceptance against a real Keycloak realm."""

from __future__ import annotations

import json
from collections.abc import Callable
from http import HTTPStatus
from typing import Any
from unittest.mock import AsyncMock
from urllib.parse import parse_qs
from uuid import uuid4

import httpx
import pytest
from pydantic import JsonValue, SecretStr, ValidationError
from temporalio.exceptions import ApplicationError
from urm_idp_keycloak import plugin

from urm_worker import template_activities
from urm_worker.internal_api import ResourceOperationEndpoint
from urm_worker.plugins import ActionContext, SecretRef, find_action, load_manifest
from urm_worker.plugins.capabilities import MembershipWriteRequest
from urm_worker.plugins.context import secret_ref_name
from urm_worker.plugins.resources import (
    ResourceActionInput,
    ResourceAttributeExpectation,
    ResourceCollectionRef,
    ResourceCollectionTarget,
    ResourceError,
    ResourceExpectationPresent,
    ResourceGetRequest,
    ResourceListRequest,
    ResourceObjectTarget,
    ResourceOperationRequest,
    ResourcePreconditions,
    ResourceProbeRequest,
    ResourceRef,
)
from urm_worker.resource_operations import ProcessResourceOperation, require_managed_resource_action
from urm_worker.template_activities import resolve_action_inputs
from urm_worker.template_contract import ActionExecutable, ActionPin, ExecuteActionInput

_CLIENT_SECRET = "client-canary-private-value"
_TOKEN = "token-canary-private-value"
_PASSWORD = "password-canary-private-value"
_REAL_CLIENT = httpx.AsyncClient
_AUTH_AND_ACTION_REQUESTS = 2
_PAGINATED_USERS = 101
_OTP_COUNT = 2
_SOURCE: dict[str, object] = {
    "base_url": "https://keycloak.test/auth",
    "realm": "team realm",
    "client_id": "urm-admin",
    "client_secret_ref": "secret://kc-client",
    "allow_writes": True,
}
_USER: dict[str, Any] = {
    "id": "u 1",
    "username": "alice",
    "email": "alice@example.test",
    "firstName": "Alice",
    "lastName": "Example",
    "enabled": True,
    "requiredActions": ["VERIFY_EMAIL"],
    "attributes": {"department": ["engineering"]},
    "federationLink": "ldap-id",
}


def _ctx(refs: list[str] | None = None) -> ActionContext:
    async def resolve(ref: SecretRef) -> SecretStr:
        if refs is not None:
            refs.append(str(ref))
        assert ref == "secret://kc-client"
        return SecretStr(_CLIENT_SECRET)

    return ActionContext(secret_resolver=resolve)


def _scoped_secret(req: httpx.Request, operation_id: object, lease_id: object) -> httpx.Response:
    assert req.url.path.endswith(f"/resource-operations/{operation_id}/secret")
    name = secret_ref_name(str(_SOURCE["client_secret_ref"]))
    assert json.loads(req.content) == {"lease_id": str(lease_id), "name": name}
    return httpx.Response(200, json={"name": name, "value": _CLIENT_SECRET})


def _transport(
    monkeypatch: pytest.MonkeyPatch,
    respond: Callable[[httpx.Request], httpx.Response],
) -> list[httpx.Request]:
    requests: list[httpx.Request] = []
    client = _REAL_CLIENT

    def handle(request: httpx.Request) -> httpx.Response:
        requests.append(request)
        assert request.url.raw_path.startswith(b"/auth/")
        if request.url.path.endswith("/token"):
            assert (
                request.url.raw_path == b"/auth/realms/team%20realm/protocol/openid-connect/token"
            )
            assert parse_qs(request.content.decode()) == {
                "grant_type": ["client_credentials"],
                "client_id": ["urm-admin"],
                "client_secret": [_CLIENT_SECRET],
            }
            return httpx.Response(200, json={"access_token": _TOKEN, "token_type": "Bearer"})
        assert request.headers["Authorization"] == f"Bearer {_TOKEN}"
        return respond(request)

    def factory(**kwargs: Any) -> httpx.AsyncClient:  # noqa: ANN401 — httpx constructor kwargs
        if kwargs.get("transport") is not None:
            return client(**kwargs)
        assert kwargs["follow_redirects"] is False
        assert kwargs["trust_env"] is False
        return client(**kwargs, transport=httpx.MockTransport(handle))

    monkeypatch.setattr(httpx, "AsyncClient", factory)
    return requests


async def _invoke(
    name: str,
    *,
    source: dict[str, object] | None = None,
    ctx: ActionContext | None = None,
    dry_run: bool = False,
    **inputs: object,
) -> dict[str, Any]:
    spec = next(item for item in load_manifest().actions if item.name == f"keycloak.{name}")
    result = await spec.invoke(
        ctx or _ctx(), {"source": source or _SOURCE, **inputs}, dry_run=dry_run
    )
    return result.model_dump(mode="json")


@pytest.mark.asyncio
async def test_registration_get_and_encoded_identity(monkeypatch: pytest.MonkeyPatch) -> None:
    def respond(request: httpx.Request) -> httpx.Response:
        assert request.url.raw_path == b"/auth/admin/realms/team%20realm/users/u%201"
        return httpx.Response(200, json=_USER)

    _transport(monkeypatch, respond)
    refs: list[str] = []
    result = await _invoke("get_user", user_id="u 1", ctx=_ctx(refs))
    assert result == {
        "user_id": "u 1",
        "username": "alice",
        "email": "alice@example.test",
        "first_name": "Alice",
        "last_name": "Example",
        "enabled": True,
        "required_actions": ["VERIFY_EMAIL"],
    }
    assert refs == ["secret://kc-client"]
    provider = next(item for item in load_manifest().providers if item.kind == "idp.keycloak")
    assert set(provider().capabilities().actions) == {
        f"keycloak.{name}" for name in plugin._ACTIONS
    }


def _resource_create_request() -> ResourceOperationRequest:
    return ResourceOperationRequest(
        target=ResourceCollectionTarget(
            kind="collection", ref=ResourceCollectionRef(source_id=uuid4(), resource_type="user")
        ),
        operation="create",
        required_guarantee="create",
        values={
            "username": "alice",
            "email": "alice@example.test",
            "first_name": "Alice",
            "last_name": "Example",
            "enabled": True,
        },
    )


def _resource_group_create_request() -> ResourceOperationRequest:
    return ResourceOperationRequest(
        target=ResourceCollectionTarget(
            kind="collection", ref=ResourceCollectionRef(source_id=uuid4(), resource_type="group")
        ),
        operation="create",
        required_guarantee="create",
        values={"name": "new-group"},
    )


@pytest.mark.asyncio
async def test_resource_group_create_managed(monkeypatch: pytest.MonkeyPatch) -> None:
    def keycloak(request: httpx.Request) -> httpx.Response:
        if request.method == "POST":
            assert json.loads(request.content) == {"name": "new-group"}
            return httpx.Response(201, headers={"Location": "https://keycloak.test/groups/g1"})
        assert request.url.path.endswith("/groups/g1")
        return httpx.Response(
            200,
            json={
                "id": "g1",
                "name": "new-group",
                "path": "/new-group",
                "attributes": {"hidden": ["value"]},
            },
        )

    calls = _transport(monkeypatch, keycloak)
    request = _resource_group_create_request()
    operation_id, lease_id = uuid4(), uuid4()
    pin = _action_pin("keycloak.resource_create_group")
    wrapper = _action_pin("resource.execute")
    claim = {
        "state": "execute",
        "operation_id": str(operation_id),
        "lease_id": str(lease_id),
        "source_id": str(request.target.ref.source_id),
        "kind": "idp.keycloak",
        "config": _SOURCE,
        "content_digest": pin.content_digest,
        "resource_spec": plugin.KeycloakProvider.resources.model_dump(mode="json"),
        "request": request.model_dump(mode="json"),
        "action": pin.model_dump(mode="json"),
    }
    completed: list[dict[str, Any]] = []

    def internal(req: httpx.Request) -> httpx.Response:
        if req.url.path.endswith("/resource-operations/claim"):
            return httpx.Response(200, json=claim)
        if req.url.path.endswith("/secret"):
            return _scoped_secret(req, operation_id, lease_id)
        completed.append(json.loads(req.content))
        return httpx.Response(
            200,
            json={
                "operation_id": str(operation_id),
                "lease_id": str(lease_id),
                "status": "succeeded",
                "result": completed[-1]["result"],
                "ref": completed[-1]["result"]["resource"]["ref"],
                "error": None,
            },
        )

    endpoint = ResourceOperationEndpoint(
        "run/opaque",
        "11111111-1111-4111-8111-111111111111",
        3,
        wrapper,
        "http://api.invalid",
        "test",
        httpx.MockTransport(internal),
    )
    result = await ProcessResourceOperation(endpoint, _ctx())(operation_id)
    assert result.resource is not None
    assert result.resource.ref.external_id == "g1"
    assert result.resource.ref.source_id == request.target.ref.source_id
    assert result.resource.attributes == {
        "id": "g1",
        "name": "new-group",
        "path": "/new-group",
        "membership_support": "unsupported",
    }
    assert result.resource.supported_operations == ()
    assert result.changed_attributes == ("name",)
    assert len(completed) == 1
    assert sum(req.method == "POST" and req.url.path.endswith("/groups") for req in calls) == 1


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "case", ["readonly", "missing", "invalid", "extra", "version", "object", "user"]
)
async def test_resource_group_create_rejects_before_network(
    monkeypatch: pytest.MonkeyPatch, case: str
) -> None:
    def forbidden(**_kwargs: Any) -> httpx.AsyncClient:  # noqa: ANN401 — arbitrary client kwargs
        pytest.fail("invalid resource intent must not connect")

    monkeypatch.setattr(httpx, "AsyncClient", forbidden)
    request = _resource_group_create_request()
    values = dict(request.values)
    if case == "missing":
        values.clear()
    if case == "invalid":
        values["name"] = ""
    if case == "extra":
        values["parent"] = "another-group"
    target = request.target
    if case == "object":
        target = ResourceObjectTarget(
            kind="object",
            ref=ResourceRef(
                source_id=target.ref.source_id, resource_type="group", external_id="g1"
            ),
        )
    if case == "user":
        target = ResourceCollectionTarget(
            kind="collection",
            ref=ResourceCollectionRef(source_id=target.ref.source_id, resource_type="user"),
        )
    request = request.model_copy(
        update={
            "target": target,
            "values": values,
            "preconditions": ResourcePreconditions(version="v")
            if case == "version"
            else request.preconditions,
        }
    )
    refs: list[str] = []
    context = _ctx(refs)
    plugin_value = plugin.ResourceCreateGroupIn(
        config=plugin.KeycloakConfig.model_validate(
            {**_SOURCE, "allow_writes": case != "readonly"}
        ),
        request=request,
    )
    with pytest.raises(ResourceError):
        await plugin.resource_create_group(
            context,
            plugin_value,
        )
    assert refs == []


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("case", "code"),
    [
        ("conflict", "conflict"),
        ("lost", "effect_unknown"),
        ("missing_location", "effect_unknown"),
        ("wrong_status", "effect_unknown"),
        ("wrong_id", "effect_unknown"),
        ("wrong_name", "effect_unknown"),
        ("read_denied", "effect_unknown"),
    ],
)
async def test_resource_group_create_effect_errors(
    monkeypatch: pytest.MonkeyPatch, case: str, code: str
) -> None:
    def respond(request: httpx.Request) -> httpx.Response:
        if request.method == "POST":
            if case == "lost":
                raise httpx.ReadTimeout("private", request=request)
            if case == "conflict":
                return httpx.Response(409)
            return httpx.Response(
                200 if case == "wrong_status" else 201,
                headers={}
                if case == "missing_location"
                else {"Location": "https://keycloak.test/groups/g1"},
            )
        if case == "read_denied":
            return httpx.Response(403)
        return httpx.Response(
            200,
            json={
                "id": "wrong" if case == "wrong_id" else "g1",
                "name": "wrong" if case == "wrong_name" else "new-group",
            },
        )

    _transport(monkeypatch, respond)
    context = _ctx()
    plugin_value = plugin.ResourceCreateGroupIn(
        config=plugin.KeycloakConfig.model_validate(_SOURCE),
        request=_resource_group_create_request(),
    )
    with pytest.raises(ResourceError) as failure:
        await plugin.resource_create_group(
            context,
            plugin_value,
        )
    assert failure.value.code == code


def _action_pin(name: str) -> ActionPin:
    package = next(p for p in load_manifest().plugins if any(a.name == name for a in p.actions))
    spec = next(a for a in package.actions if a.name == name)
    return ActionPin(
        name=name,
        package=package.package,
        content_digest=package.content_digest,
        inputs_schema=spec.inputs.model_json_schema(),
        outputs_schema=spec.outputs.model_json_schema(),
        form_check=spec.form_check,
        undo=None,
    )


@pytest.mark.asyncio
@pytest.mark.parametrize("old_action", ["keycloak.create_user", "keycloak.update_user"])
async def test_ordinary_create_user_is_unavailable_and_historical_pin_refused(
    monkeypatch: pytest.MonkeyPatch,
    old_action: str,
) -> None:
    with pytest.raises(LookupError):
        find_action(old_action)
    pin = _action_pin("keycloak.get_user").model_copy(
        update={
            "name": old_action,
            "inputs_schema": plugin.CreateUserIn.model_json_schema(),
            "outputs_schema": plugin.UserOut.model_json_schema(),
        }
    )
    resolver = AsyncMock()
    monkeypatch.setattr(template_activities, "resolve_action_inputs", resolver)

    def forbidden(**_kwargs: Any) -> httpx.AsyncClient:  # noqa: ANN401 — arbitrary client kwargs
        pytest.fail("a historical action pin must not reach HTTP")

    monkeypatch.setattr(httpx, "AsyncClient", forbidden)
    execute_action_input = ExecuteActionInput(
        occurrence=1,
        node_id="create",
        action=old_action,
        inputs={},
        pin=pin,
        max_attempts=1,
    )
    with pytest.raises(ApplicationError) as failure:
        await template_activities.run_action(
            execute_action_input,
            api_url="http://unused.invalid",
            internal_token="test",
            token="test",
        )
    assert failure.value.type == "ExecutableIdentityMismatch"
    resolver.assert_not_called()


@pytest.mark.asyncio
@pytest.mark.parametrize("status", [403, 409])
async def test_denied_resource_claim_never_reaches_keycloak(
    monkeypatch: pytest.MonkeyPatch, status: int
) -> None:
    def forbidden(_request: httpx.Request) -> httpx.Response:
        pytest.fail("a refused claim must not reach Keycloak")

    calls = _transport(monkeypatch, forbidden)
    endpoint = ResourceOperationEndpoint(
        "run/opaque",
        "11111111-1111-4111-8111-111111111111",
        3,
        _action_pin("resource.execute"),
        "http://api.invalid",
        "test",
        httpx.MockTransport(lambda _req: httpx.Response(status)),
    )
    refs: list[str] = []
    uuid4_value = uuid4()
    process_resource_operation = ProcessResourceOperation(endpoint, _ctx(refs))
    with pytest.raises(ApplicationError) as failure:
        await process_resource_operation(uuid4_value)
    assert failure.value.type == "ResourceOperationClaimFailed"
    assert not calls
    assert not refs


@pytest.mark.asyncio
async def test_resource_create_managed_actual_id(monkeypatch: pytest.MonkeyPatch) -> None:
    def keycloak(request: httpx.Request) -> httpx.Response:
        if request.method == "POST":
            return httpx.Response(
                201,
                headers={
                    "Location": "https://keycloak.test/auth/admin/realms/team%20realm/users/u1"
                },
            )
        return httpx.Response(200, json={**_USER, "id": "u1"})

    calls = _transport(monkeypatch, keycloak)
    request = _resource_create_request()
    operation_id, lease_id = uuid4(), uuid4()
    pin = _action_pin("keycloak.resource_create_user")
    wrapper = _action_pin("resource.execute")
    spec = next(a for a in load_manifest().actions if a.name == pin.name)
    assert issubclass(spec.inputs, ResourceActionInput)
    assert spec.inputs.model_json_schema()["x-urm-resource-action"] is True
    with pytest.raises(ApplicationError) as denied:
        require_managed_resource_action(spec)
    assert denied.value.type == "ManagedResourceOperationRequired"
    claim = {
        "state": "execute",
        "operation_id": str(operation_id),
        "lease_id": str(lease_id),
        "source_id": str(request.target.ref.source_id),
        "kind": "idp.keycloak",
        "config": _SOURCE,
        "content_digest": pin.content_digest,
        "resource_spec": plugin.KeycloakProvider.resources.model_dump(mode="json"),
        "request": request.model_dump(mode="json"),
        "action": pin.model_dump(mode="json"),
    }
    completed: list[dict[str, Any]] = []

    def internal(req: httpx.Request) -> httpx.Response:
        if req.url.path.endswith("/resource-operations/claim"):
            return httpx.Response(200, json=claim)
        if req.url.path.endswith("/secret"):
            return _scoped_secret(req, operation_id, lease_id)
        completed.append(json.loads(req.content))
        return httpx.Response(
            200,
            json={
                "operation_id": str(operation_id),
                "lease_id": str(lease_id),
                "status": "succeeded",
                "result": completed[-1]["result"],
                "ref": completed[-1]["result"]["resource"]["ref"],
                "error": None,
            },
        )

    endpoint = ResourceOperationEndpoint(
        "run/opaque",
        "11111111-1111-4111-8111-111111111111",
        3,
        wrapper,
        "http://api.invalid",
        "test",
        httpx.MockTransport(internal),
    )
    result = await ProcessResourceOperation(endpoint, _ctx())(operation_id)
    assert result.resource is not None
    assert result.resource.ref.external_id == "u1"
    assert result.resource.ref.source_id == request.target.ref.source_id
    assert result.resource.supported_operations == ("update_profile",)
    assert len(completed) == 1
    assert sum(req.method == "POST" and req.url.path.endswith("/users") for req in calls) == 1


@pytest.mark.asyncio
@pytest.mark.parametrize("case", ["match", "mismatch", "guarantee", "protected"])
async def test_resource_profile_managed_precondition(
    monkeypatch: pytest.MonkeyPatch, case: str
) -> None:
    state = {**_USER, "id": "u1"}

    def keycloak(request: httpx.Request) -> httpx.Response:
        if request.method == "PUT":
            data = json.loads(request.content)
            assert data == {"firstName": "Changed"}
            state.update(data)
            return httpx.Response(204)
        return httpx.Response(200, json=state)

    calls = _transport(monkeypatch, keycloak)
    source, operation_id, lease_id = uuid4(), uuid4(), uuid4()
    values: dict[str, JsonValue] = (
        {"email": "new@example.test"} if case == "protected" else {"first_name": "Changed"}
    )
    expectations: dict[str, ResourceAttributeExpectation] = {
        key: ResourceExpectationPresent(
            kind="present",
            value="wrong"
            if case == "mismatch"
            else ("alice@example.test" if key == "email" else "Alice"),
        )
        for key in values
    }
    request = ResourceOperationRequest(
        target=ResourceObjectTarget(
            kind="object", ref=ResourceRef(source_id=source, resource_type="user", external_id="u1")
        ),
        operation="update_profile",
        required_guarantee="backend_atomic" if case == "guarantee" else "observed_precondition",
        values=values,
        preconditions=ResourcePreconditions(expectations=expectations),
    )
    pin = _action_pin("keycloak.resource_update_profile")
    claim = {
        "state": "execute",
        "operation_id": str(operation_id),
        "lease_id": str(lease_id),
        "source_id": str(source),
        "kind": "idp.keycloak",
        "config": _SOURCE,
        "content_digest": pin.content_digest,
        "resource_spec": plugin.KeycloakProvider.resources.model_dump(mode="json"),
        "request": request.model_dump(mode="json"),
        "action": pin.model_dump(mode="json"),
    }

    def internal(req: httpx.Request) -> httpx.Response:
        if req.url.path.endswith("/resource-operations/claim"):
            return httpx.Response(200, json=claim)
        if req.url.path.endswith("/secret"):
            return _scoped_secret(req, operation_id, lease_id)
        payload = json.loads(req.content)
        if payload["result"] is None:
            return httpx.Response(
                200,
                json={
                    "operation_id": str(operation_id),
                    "lease_id": str(lease_id),
                    "status": "failed",
                    "result": None,
                    "ref": None,
                    "error": payload["error"],
                },
            )
        return httpx.Response(
            200,
            json={
                "operation_id": str(operation_id),
                "lease_id": str(lease_id),
                "status": "succeeded",
                "result": payload["result"],
                "ref": payload["result"]["resource"]["ref"],
                "error": None,
            },
        )

    endpoint = ResourceOperationEndpoint(
        "run/opaque",
        "11111111-1111-4111-8111-111111111111",
        3,
        _action_pin("resource.execute"),
        "http://api.invalid",
        "test",
        httpx.MockTransport(internal),
    )
    refs: list[str] = []
    runtime = ProcessResourceOperation(endpoint, _ctx(refs))
    if case == "match":
        result = await runtime(operation_id)
        assert result.resource is not None
        assert result.resource.attributes["first_name"] == "Changed"
        assert result.resource.ref.external_id == "u1"
        assert sum(call.method == "PUT" for call in calls) == 1
    else:
        with pytest.raises(ApplicationError):
            await runtime(operation_id)
        assert not any(call.method == "PUT" for call in calls)
        if case in {"guarantee", "protected"}:
            assert not refs
            assert not calls


@pytest.mark.asyncio
@pytest.mark.parametrize("compensate", [False, True])
async def test_resource_create_refused_in_graph_and_undo(
    monkeypatch: pytest.MonkeyPatch, compensate: bool
) -> None:
    resource = _action_pin("keycloak.resource_create_user")
    forward = _action_pin("keycloak.get_user") if compensate else resource
    pin = forward.model_copy(
        update={
            "undo": ActionExecutable.model_validate(resource.model_dump(exclude={"undo"}))
            if compensate
            else None
        }
    )
    resolver = AsyncMock()
    monkeypatch.setattr(template_activities, "resolve_action_inputs", resolver)
    runner = template_activities.run_compensation if compensate else template_activities.run_action
    execute_action_input = ExecuteActionInput(
        occurrence=1,
        node_id="write",
        action=forward.name,
        inputs={},
        pin=pin,
        max_attempts=1,
    )
    with pytest.raises(ApplicationError) as failure:
        await runner(
            execute_action_input,
            api_url="http://unused.invalid",
            internal_token="test",
            token="test",
        )
    assert failure.value.type == "ManagedResourceOperationRequired"
    resolver.assert_not_called()


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "case", ["readonly", "missing", "invalid", "version", "unsupported", "object", "group", "extra"]
)
async def test_resource_create_rejects_before_network(
    monkeypatch: pytest.MonkeyPatch, case: str
) -> None:
    def forbidden(**_kwargs: Any) -> httpx.AsyncClient:  # noqa: ANN401 — arbitrary client kwargs
        pytest.fail("invalid resource intent must not connect")

    monkeypatch.setattr(httpx, "AsyncClient", forbidden)
    request = _resource_create_request()
    values = dict(request.values)
    if case == "missing":
        values.pop("enabled")
    if case == "invalid":
        values["enabled"] = "true"
    if case == "extra":
        values["other"] = "value"
    target = request.target
    if case == "object":
        target = ResourceObjectTarget(
            kind="object",
            ref=ResourceRef(source_id=target.ref.source_id, resource_type="user", external_id="u1"),
        )
    if case == "group":
        target = ResourceCollectionTarget(
            kind="collection",
            ref=ResourceCollectionRef(source_id=target.ref.source_id, resource_type="group"),
        )
    request = request.model_copy(
        update={
            "values": values,
            "target": target,
            "preconditions": ResourcePreconditions(version="v")
            if case == "version"
            else request.preconditions,
            "operation": "delete" if case == "unsupported" else "create",
        }
    )
    source = {**_SOURCE, "allow_writes": case != "readonly"}
    refs: list[str] = []
    context = _ctx(refs)
    plugin_value = plugin.ResourceCreateUserIn(
        config=plugin.KeycloakConfig.model_validate(source), request=request
    )
    with pytest.raises(ResourceError):
        await plugin.resource_create_user(
            context,
            plugin_value,
        )
    assert refs == []


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("case", "code"),
    [
        ("conflict", "conflict"),
        ("lost", "effect_unknown"),
        ("missing_location", "effect_unknown"),
        ("bad_verification", "effect_unknown"),
        ("wrong_status", "effect_unknown"),
    ],
)
async def test_resource_create_effect_errors(
    monkeypatch: pytest.MonkeyPatch, case: str, code: str
) -> None:
    def respond(request: httpx.Request) -> httpx.Response:
        if request.method == "POST":
            if case == "lost":
                raise httpx.ReadTimeout("private", request=request)
            if case == "conflict":
                return httpx.Response(409)
            if case == "wrong_status":
                return httpx.Response(200, headers={"Location": "https://keycloak.test/users/u1"})
            return httpx.Response(
                201,
                headers={}
                if case == "missing_location"
                else {"Location": "https://keycloak.test/users/u1"},
            )
        return httpx.Response(200, json={"id": "wrong"})

    _transport(monkeypatch, respond)
    context = _ctx()
    plugin_value = plugin.ResourceCreateUserIn(
        config=plugin.KeycloakConfig.model_validate(_SOURCE),
        request=_resource_create_request(),
    )
    with pytest.raises(ResourceError) as failure:
        await plugin.resource_create_user(
            context,
            plugin_value,
        )
    assert failure.value.code == code


@pytest.mark.asyncio
async def test_resources_literal_pagination_nested_groups_and_rename(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    groups = {
        "groups": [{"id": "g1", "name": "root", "path": "/root"}],
        "groups/g1/children": [{"id": "g2", "name": "a*b", "path": "/root/a*b"}],
        "groups/g2/children": [],
    }
    username = ["alice"]

    def respond(request: httpx.Request) -> httpx.Response:
        path = request.url.path.split("/admin/realms/team realm/")[1]
        if path == "users/u1":
            return httpx.Response(
                200, json={"id": "u1", "username": username[0], "credentials": ["private"]}
            )
        if path == "groups/count":
            return httpx.Response(200, json={"count": 1})
        values = groups[path]
        offset = int(request.url.params["first"])
        assert "search" not in request.url.params
        if path == "groups":
            assert request.url.params["populateHierarchy"] == "false"
        return httpx.Response(200, json=values[offset : offset + 1])

    calls = _transport(monkeypatch, respond)
    provider = plugin.KeycloakProvider()
    config = plugin.KeycloakConfig.model_validate(_SOURCE)
    source = uuid4()
    first = await provider.resource_list(
        _ctx(),
        config,
        ResourceListRequest(source_id=source, resource_type="group", query="*", limit=1),
    )
    assert [item.ref.external_id for item in first.items] == ["g2"]
    assert first.next_cursor
    last = await provider.resource_list(
        _ctx(),
        config,
        ResourceListRequest(
            source_id=source, resource_type="group", query="*", limit=1, cursor=first.next_cursor
        ),
    )
    assert last.items == ()
    assert last.next_cursor is None
    context = _ctx()
    changed = config.model_copy(update={"managed_group_ids": [str(uuid4())]})
    continuation = ResourceListRequest(
        source_id=source, resource_type="group", query="*", limit=1, cursor=first.next_cursor
    )
    with pytest.raises(ResourceError) as changed_scope:
        await provider.resource_list(context, changed, continuation)
    assert changed_scope.value.code == "invalid_cursor"
    resource_list_request = ResourceListRequest(
        source_id=source, resource_type="group", query="other", cursor=first.next_cursor
    )
    with pytest.raises(ResourceError) as exc:
        await provider.resource_list(
            context,
            config,
            resource_list_request,
        )
    assert exc.value.code == "invalid_cursor"
    request = ResourceGetRequest(
        ref=ResourceRef(source_id=source, resource_type="user", external_id="u1")
    )
    before = await provider.resource_get(_ctx(), config, request)
    username[0] = "renamed"
    after = await provider.resource_get(_ctx(), config, request)
    assert before.ref == after.ref
    assert after.attributes["username"] == "renamed"
    assert "credentials" not in after.attributes
    assert "email" in after.unavailable_fields
    assert all(
        op.target == "collection" or op.name == "update_profile" or op.managed_by == "access"
        for item in provider.resources.types
        for op in item.operations
    )
    assert all(req.method == "GET" or req.url.path.endswith("/token") for req in calls)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("status", "code"), [(403, "permission_denied"), (404, "not_found"), (503, "unavailable")]
)
async def test_resource_safe_http_errors(
    monkeypatch: pytest.MonkeyPatch, status: int, code: str
) -> None:
    _transport(monkeypatch, lambda _request: httpx.Response(status, text="secret backend detail"))
    context = _ctx()
    plugin_value = plugin.KeycloakConfig.model_validate(_SOURCE)
    resource_probe_request = ResourceProbeRequest(source_id=uuid4())
    plugin_value_2 = plugin.KeycloakProvider()
    with pytest.raises(ResourceError) as exc:
        await plugin_value_2.resource_probe(
            context,
            plugin_value,
            resource_probe_request,
        )
    assert exc.value.code == code
    assert "secret backend detail" not in str(exc.value)


@pytest.mark.asyncio
async def test_resource_invalid_payload_cursor_and_timeout(monkeypatch: pytest.MonkeyPatch) -> None:
    def respond(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/users/count"):
            return httpx.Response(200, json=1)
        return httpx.Response(200, json=[{"username": "missing-id"}])

    _transport(monkeypatch, respond)
    provider = plugin.KeycloakProvider()
    config = plugin.KeycloakConfig.model_validate(_SOURCE)
    source = uuid4()
    context = _ctx()
    resource_list_request = ResourceListRequest(source_id=source, resource_type="user")
    with pytest.raises(ResourceError) as exc:
        await provider.resource_list(context, config, resource_list_request)
    assert exc.value.code == "invalid_provider_response"
    context = _ctx()
    resource_list_request = ResourceListRequest(
        source_id=source, resource_type="user", cursor="not-a-cursor"
    )
    with pytest.raises(ResourceError) as exc:
        await provider.resource_list(
            context,
            config,
            resource_list_request,
        )
    assert exc.value.code == "invalid_cursor"


@pytest.mark.asyncio
async def test_resource_timeout(monkeypatch: pytest.MonkeyPatch) -> None:
    def timeout(request: httpx.Request) -> httpx.Response:
        raise httpx.ReadTimeout("private backend detail", request=request)

    _transport(monkeypatch, timeout)
    context = _ctx()
    plugin_value = plugin.KeycloakConfig.model_validate(_SOURCE)
    resource_probe_request = ResourceProbeRequest(source_id=uuid4())
    plugin_value_2 = plugin.KeycloakProvider()
    with pytest.raises(ResourceError) as exc:
        await plugin_value_2.resource_probe(
            context,
            plugin_value,
            resource_probe_request,
        )
    assert exc.value.code == "timeout"
    assert exc.value.retryable


@pytest.mark.asyncio
async def test_resource_group_root_acl_hole(monkeypatch: pytest.MonkeyPatch) -> None:
    def respond(request: httpx.Request) -> httpx.Response:
        path = request.url.path.split("/admin/realms/team realm/")[1]
        if path == "groups/count":
            assert request.url.params["top"] == "true"
            return httpx.Response(200, json={"count": 2})
        if path == "groups":
            first = int(request.url.params["first"])
            return httpx.Response(
                200, json=[] if first == 0 else [{"id": "visible", "name": "visible"}]
            )
        assert path == "groups/visible/children"
        assert request.url.params["subGroupsCount"] == "false"
        return httpx.Response(200, json=[])

    _transport(monkeypatch, respond)
    page = await plugin.KeycloakProvider().resource_list(
        _ctx(),
        plugin.KeycloakConfig.model_validate(_SOURCE),
        ResourceListRequest(source_id=uuid4(), resource_type="group"),
    )
    assert [item.ref.external_id for item in page.items] == ["visible"]
    assert page.next_cursor is None


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("status", "payload", "code"),
    [
        (200, {"count": True}, "invalid_provider_response"),
        (200, {"count": -1}, "invalid_provider_response"),
        (200, {}, "invalid_provider_response"),
        (200, [], "invalid_provider_response"),
        (403, {}, "permission_denied"),
    ],
)
async def test_resource_group_count_errors(
    monkeypatch: pytest.MonkeyPatch, status: int, payload: object, code: str
) -> None:
    def respond(request: httpx.Request) -> httpx.Response:
        assert request.url.path.endswith("/groups/count")
        return httpx.Response(status, json=payload)

    _transport(monkeypatch, respond)
    context = _ctx()
    plugin_value = plugin.KeycloakConfig.model_validate(_SOURCE)
    resource_list_request = ResourceListRequest(source_id=uuid4(), resource_type="group")
    plugin_value_2 = plugin.KeycloakProvider()
    with pytest.raises(ResourceError) as exc:
        await plugin_value_2.resource_list(
            context,
            plugin_value,
            resource_list_request,
        )
    assert exc.value.code == code


@pytest.mark.asyncio
async def test_resource_group_holes_respect_budget(monkeypatch: pytest.MonkeyPatch) -> None:
    def respond(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/groups/count"):
            return httpx.Response(200, json={"count": 201})
        assert request.url.path.endswith("/groups")
        return httpx.Response(200, json=[])

    calls = _transport(monkeypatch, respond)
    page = await plugin.KeycloakProvider().resource_list(
        _ctx(),
        plugin.KeycloakConfig.model_validate(_SOURCE),
        ResourceListRequest(source_id=uuid4(), resource_type="group"),
    )
    assert page.items == ()
    assert page.next_cursor is not None
    assert len(calls) == 1 + 200  # token plus the Admin API budget


@pytest.mark.asyncio
async def test_resource_user_acl_hole(monkeypatch: pytest.MonkeyPatch) -> None:
    def respond(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/users/count"):
            assert not request.url.params
            return httpx.Response(200, json=2)
        assert request.url.path.endswith("/users")
        first = int(request.url.params["first"])
        return httpx.Response(200, json=[] if first == 0 else [{"id": "visible"}])

    _transport(monkeypatch, respond)
    page = await plugin.KeycloakProvider().resource_list(
        _ctx(),
        plugin.KeycloakConfig.model_validate(_SOURCE),
        ResourceListRequest(source_id=uuid4(), resource_type="user"),
    )
    assert [item.ref.external_id for item in page.items] == ["visible"]
    assert page.next_cursor is None


@pytest.mark.asyncio
async def test_resource_user_holes_respect_budget(monkeypatch: pytest.MonkeyPatch) -> None:
    def respond(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/users/count"):
            return httpx.Response(200, json=201)
        assert request.url.path.endswith("/users")
        return httpx.Response(200, json=[])

    calls = _transport(monkeypatch, respond)
    page = await plugin.KeycloakProvider().resource_list(
        _ctx(),
        plugin.KeycloakConfig.model_validate(_SOURCE),
        ResourceListRequest(source_id=uuid4(), resource_type="user"),
    )
    assert page.items == ()
    assert page.next_cursor is not None
    assert len(calls) == 1 + 200


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("status", "payload", "code"),
    [
        (200, True, "invalid_provider_response"),
        (200, -1, "invalid_provider_response"),
        (200, {"count": 2}, "invalid_provider_response"),
        (403, {}, "permission_denied"),
    ],
)
async def test_resource_user_count_errors(
    monkeypatch: pytest.MonkeyPatch, status: int, payload: object, code: str
) -> None:
    def respond(request: httpx.Request) -> httpx.Response:
        assert request.url.path.endswith("/users/count")
        return httpx.Response(status, json=payload)

    _transport(monkeypatch, respond)
    context = _ctx()
    plugin_value = plugin.KeycloakConfig.model_validate(_SOURCE)
    resource_list_request = ResourceListRequest(source_id=uuid4(), resource_type="user")
    plugin_value_2 = plugin.KeycloakProvider()
    with pytest.raises(ResourceError) as exc:
        await plugin_value_2.resource_list(
            context,
            plugin_value,
            resource_list_request,
        )
    assert exc.value.code == code


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("name", "inputs"),
    [
        ("set_user_enabled", {"user_id": "u 1", "enabled": False}),
        ("reset_password", {"user_id": "u 1", "password": _PASSWORD}),
        ("reset_otp", {"user_id": "u 1"}),
        ("logout_sessions", {"user_id": "u 1"}),
        ("unlock_user", {"user_id": "u 1"}),
        ("join_group", {"user_id": "u 1", "group_id": "g"}),
        ("leave_group", {"user_id": "u 1", "group_id": "g"}),
        ("grant_realm_role", {"user_id": "u 1", "role_name": "r"}),
        ("revoke_realm_role", {"user_id": "u 1", "role_name": "r"}),
    ],
)
async def test_read_only_and_dry_run_never_resolve_or_connect(
    monkeypatch: pytest.MonkeyPatch,
    name: str,
    inputs: dict[str, Any],
) -> None:
    def forbidden(**_kwargs: object) -> None:
        pytest.fail("network must not be constructed")

    monkeypatch.setattr(httpx, "AsyncClient", forbidden)
    refs: list[str] = []
    context = _ctx(refs)
    with pytest.raises(ApplicationError) as failure:
        await _invoke(name, ctx=context, source={**_SOURCE, "allow_writes": False}, **inputs)
    assert failure.value.type == "KeycloakReadOnly"
    result = await _invoke(name, ctx=_ctx(refs), dry_run=True, **inputs)
    assert refs == []
    assert all(secret not in json.dumps(result) for secret in (_CLIENT_SECRET, _TOKEN, _PASSWORD))


@pytest.mark.parametrize(
    "changes",
    [
        {"base_url": "http://kc.test"},
        {"base_url": "https://user:pass@kc.test"},
        {"base_url": "https://kc.test?query"},
        {"base_url": "https://kc.test#fragment"},
        {"unknown": True},
        {"allow_writes": "true"},
    ],
)
def test_reject_untrusted_config(changes: dict[str, object]) -> None:
    with pytest.raises(ValidationError):
        plugin.KeycloakConfig.model_validate({**_SOURCE, **changes})


def test_secret_schema_and_unknown_inputs() -> None:
    assert plugin.PasswordIn.model_json_schema()["properties"]["password"]["format"] == "password"
    assert plugin.PasswordIn.model_json_schema()["properties"]["password"]["writeOnly"] is True
    with pytest.raises(ValidationError):
        plugin.UserIn.model_validate({"source": _SOURCE, "user_id": "u", "extra": "value"})


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("status", "kind"),
    [
        (401, "AccessDenied"),
        (403, "AccessDenied"),
        (404, "NotFound"),
        (409, "Conflict"),
        (429, "RateLimited"),
        (302, "InvalidResponse"),
    ],
)
async def test_safe_typed_errors_no_redirect(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    status: int,
    kind: str,
) -> None:
    requests = _transport(
        monkeypatch,
        lambda _: httpx.Response(
            status,
            text=f"{_TOKEN} {_CLIENT_SECRET} {_PASSWORD}",
            headers={"Location": "https://other.test/steal"},
        ),
    )
    with pytest.raises(ApplicationError) as failure:
        await _invoke("get_user", user_id="u 1")
    assert failure.value.type == f"Keycloak{kind}"
    assert failure.value.non_retryable
    assert failure.value.__cause__ is None
    assert len(requests) == _AUTH_AND_ACTION_REQUESTS
    assert all(
        secret not in str(failure.value) + caplog.text
        for secret in (_TOKEN, _CLIENT_SECRET, _PASSWORD)
    )


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "payload", [{}, [], {**_USER, "enabled": "true"}, {**_USER, "email": _TOKEN}]
)
async def test_malformed_and_credential_echo_rejected(
    monkeypatch: pytest.MonkeyPatch, payload: object
) -> None:
    _transport(monkeypatch, lambda _: httpx.Response(200, json=payload))
    with pytest.raises(ApplicationError) as failure:
        await _invoke("get_user", user_id="u 1")
    assert failure.value.type == "KeycloakInvalidResponse"
    assert _TOKEN not in str(failure.value)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("users", "kind"),
    [
        ([], "NotFound"),
        ([{**_USER, "username": "ALICE"}], "NotFound"),
        ([_USER, {**_USER, "id": "u2"}], "Conflict"),
        ([_USER], None),
    ],
)
async def test_exact_lookup(
    monkeypatch: pytest.MonkeyPatch, users: list[object], kind: str | None
) -> None:
    def respond(request: httpx.Request) -> httpx.Response:
        assert request.url.params["exact"] == "true"
        assert request.url.params["username"] == "alice"
        return httpx.Response(200, json=users)

    _transport(monkeypatch, respond)
    if kind:
        with pytest.raises(ApplicationError) as failure:
            await _invoke("find_user", username="alice")
        assert failure.value.type == f"Keycloak{kind}"
    else:
        assert (await _invoke("find_user", username="alice"))["user_id"] == "u 1"


@pytest.mark.asyncio
async def test_list_pagination_and_repeated_page_rejected(monkeypatch: pytest.MonkeyPatch) -> None:
    pages: list[int] = []

    def respond(request: httpx.Request) -> httpx.Response:
        offset = int(request.url.params["first"])
        pages.append(offset)
        assert request.url.params["search"] == "alice"
        return httpx.Response(
            200, json=[{**_USER, "id": str(i)} for i in range(offset, min(offset + 100, 101))]
        )

    _transport(monkeypatch, respond)
    assert len((await _invoke("list_users", search="alice"))["users"]) == _PAGINATED_USERS
    assert pages == [0, 100]
    _transport(
        monkeypatch,
        lambda _: httpx.Response(200, json=[{**_USER, "id": str(i)} for i in range(100)]),
    )
    with pytest.raises(ApplicationError, match="InvalidResponse"):
        await _invoke("list_users")


@pytest.mark.asyncio
async def test_update_and_enable_preserve_user(monkeypatch: pytest.MonkeyPatch) -> None:
    state = dict(_USER)

    def respond(request: httpx.Request) -> httpx.Response:
        nonlocal state
        if request.method == "PUT":
            supplied = json.loads(request.content)
            assert supplied["attributes"] == _USER["attributes"]
            assert supplied["federationLink"] == "ldap-id"
            assert supplied["requiredActions"] == ["VERIFY_EMAIL"]
            assert supplied["username"] == "alice"
            state = supplied
            return httpx.Response(204)
        return httpx.Response(200, json=state)

    _transport(monkeypatch, respond)
    assert (await _invoke("set_user_enabled", user_id="u 1", enabled=False))["enabled"] is False
    assert state["firstName"] == "Alice"


@pytest.mark.asyncio
async def test_create_observes_location_and_conflict_does_not_adopt(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conflict = False

    def respond(request: httpx.Request) -> httpx.Response:
        if request.method == "POST":
            assert json.loads(request.content)["username"] == "alice"
            return httpx.Response(
                409 if conflict else 201, headers={"Location": "https://evil.test/users/u-id"}
            )
        assert request.url.host == "keycloak.test"
        return httpx.Response(200, json={**_USER, "id": "u-id"})

    requests = _transport(monkeypatch, respond)
    inputs: dict[str, Any] = {
        "username": "alice",
        "email": "alice@example.test",
        "first_name": "Alice",
        "last_name": "Example",
    }
    native = plugin.CreateUserIn.model_validate({"source": _SOURCE, **inputs})
    assert (await plugin._create_user(_ctx(), native)).user_id == "u-id"
    conflict = True
    before = len(requests)
    context = _ctx()
    with pytest.raises(ApplicationError, match="Conflict"):
        await plugin._create_user(context, native)
    assert len(requests) - before == _AUTH_AND_ACTION_REQUESTS


@pytest.mark.asyncio
async def test_password_value_and_no_echo(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    def respond(request: httpx.Request) -> httpx.Response:
        assert request.method == "PUT"
        assert json.loads(request.content) == {
            "type": "password",
            "value": _PASSWORD,
            "temporary": True,
        }
        return httpx.Response(204)

    _transport(monkeypatch, respond)
    refs: list[str] = []
    result = await _invoke("reset_password", user_id="u 1", password=_PASSWORD, ctx=_ctx(refs))
    assert refs == ["secret://kc-client"]
    assert result == {"user_id": "u 1"}
    assert all(
        secret not in json.dumps(result) + caplog.text
        for secret in (_TOKEN, _CLIENT_SECRET, _PASSWORD)
    )


@pytest.mark.asyncio
@pytest.mark.parametrize("status", [204, 403])
async def test_form_password_transport_resolves_once_before_action(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    status: int,
) -> None:
    transport_refs: list[str] = []
    provider_refs: list[str] = []
    # run_forms.rs mints run-form-{UUID}-{field}; only its opaque reference reaches the worker.
    sealed_name = "run-form-1b3ff533-cba3-402b-8fc8-4d6cbd6abfb7-new_password"

    async def resolve_transport(ref: SecretRef) -> SecretStr:
        transport_refs.append(str(ref))
        assert ref == sealed_name
        return SecretStr(_PASSWORD)

    async def resolve_source(name: str) -> dict[str, object]:
        assert name == "configured-keycloak"
        return dict(_SOURCE)

    def respond(request: httpx.Request) -> httpx.Response:
        assert request.method == "PUT"
        assert json.loads(request.content) == {
            "type": "password",
            "value": _PASSWORD,
            "temporary": True,
        }
        return httpx.Response(status, text=_PASSWORD if status != HTTPStatus.NO_CONTENT else "")

    requests = _transport(monkeypatch, respond)
    resolved = await resolve_action_inputs(
        {"source": "configured-keycloak", "user_id": "u 1", "password": f"secret://{sealed_name}"},
        resolve_source=resolve_source,
        secret_resolver=resolve_transport,
    )
    parsed = plugin.PasswordIn.model_validate(resolved)
    assert _PASSWORD not in repr(parsed) + parsed.model_dump_json()
    spec = next(item for item in load_manifest().actions if item.name == "keycloak.reset_password")
    if status == HTTPStatus.NO_CONTENT:
        result = await spec.invoke(_ctx(provider_refs), resolved)
        assert result.model_dump() == {"user_id": "u 1"}
        rendered = result.model_dump_json()
    else:
        context = _ctx(provider_refs)
        with pytest.raises(ApplicationError) as failure:
            await spec.invoke(context, resolved)
        assert failure.value.type == "KeycloakAccessDenied"
        rendered = str(failure.value)
    assert transport_refs == [sealed_name]
    assert provider_refs == ["secret://kc-client"]
    assert [request.method for request in requests] == ["POST", "PUT"]
    assert all(
        secret not in rendered + caplog.text for secret in (_PASSWORD, _TOKEN, _CLIENT_SECRET)
    )

    # The actual dry-run boundary keeps transport references opaque and skips the handler.
    dry_inputs = await resolve_action_inputs(
        {"source": "configured-keycloak", "user_id": "u 1", "password": f"secret://{sealed_name}"},
        resolve_source=resolve_source,
        secret_resolver=None,
    )
    dry_result = await spec.invoke(_ctx(provider_refs), dry_inputs, dry_run=True)
    assert dry_result.model_dump() == {"user_id": "example-id"}
    assert _PASSWORD not in dry_result.model_dump_json()
    assert transport_refs == [sealed_name]
    assert provider_refs == ["secret://kc-client"]
    assert [request.method for request in requests] == ["POST", "PUT"]


@pytest.mark.asyncio
@pytest.mark.parametrize("partial", [False, True])
async def test_otp_preserves_other_credentials_and_actions_repeat_and_partial(
    monkeypatch: pytest.MonkeyPatch,
    partial: bool,
) -> None:
    state = dict(_USER)
    credentials = [
        {"id": "p", "type": "password"},
        {"id": "w", "type": "webauthn"},
        {"id": "o1", "type": "otp"},
        {"id": "o2", "type": "otp"},
    ]
    deleted: list[str] = []

    def respond(request: httpx.Request) -> httpx.Response:
        nonlocal state
        if request.method == "PUT":
            state = json.loads(request.content)
            assert state["requiredActions"] == ["VERIFY_EMAIL", "CONFIGURE_TOTP"]
            return httpx.Response(204)
        if request.method == "DELETE":
            assert "CONFIGURE_TOTP" in state["requiredActions"]
            identity = request.url.path.rsplit("/", 1)[-1]
            assert identity in {"o1", "o2"}
            if partial and identity == "o2":
                return httpx.Response(403)
            deleted.append(identity)
            credentials[:] = [item for item in credentials if item["id"] != identity]
            return httpx.Response(204)
        return httpx.Response(
            200, json=credentials if request.url.path.endswith("/credentials") else state
        )

    _transport(monkeypatch, respond)
    if partial:
        with pytest.raises(ApplicationError) as failure:
            await _invoke("reset_otp", user_id="u 1")
        assert failure.value.type == "KeycloakUncertainEffect"
        assert deleted == ["o1"]
    else:
        assert (await _invoke("reset_otp", user_id="u 1"))["removed_count"] == _OTP_COUNT
        assert (await _invoke("reset_otp", user_id="u 1"))["removed_count"] == 0
        assert credentials == [{"id": "p", "type": "password"}, {"id": "w", "type": "webauthn"}]


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "observed_actions",
    [
        ["CONFIGURE_TOTP", "UPDATE_PASSWORD"],
        ["CONFIGURE_TOTP"],
        ["CONFIGURE_TOTP", "UPDATE_PASSWORD", "VERIFY_EMAIL"],
    ],
    ids=["reordered", "dropped", "extra"],
)
async def test_otp_observes_exact_action_membership_before_deleting_credentials(
    monkeypatch: pytest.MonkeyPatch,
    observed_actions: list[str],
) -> None:
    state = {**_USER, "requiredActions": ["UPDATE_PASSWORD"]}
    credentials = [{"id": "otp-id", "type": "otp"}]
    deleted: list[str] = []

    def respond(request: httpx.Request) -> httpx.Response:
        nonlocal state
        if request.method == "PUT":
            state = json.loads(request.content)
            assert state["requiredActions"] == ["UPDATE_PASSWORD", "CONFIGURE_TOTP"]
            state["requiredActions"] = observed_actions
            return httpx.Response(204)
        if request.method == "DELETE":
            assert set(state["requiredActions"]) == {"UPDATE_PASSWORD", "CONFIGURE_TOTP"}
            deleted.append(request.url.path.rsplit("/", 1)[-1])
            credentials.clear()
            return httpx.Response(204)
        return httpx.Response(
            200, json=credentials if request.url.path.endswith("/credentials") else state
        )

    _transport(monkeypatch, respond)
    if set(observed_actions) == {"UPDATE_PASSWORD", "CONFIGURE_TOTP"}:
        result = await _invoke("reset_otp", user_id="u 1")
        assert result == {"user_id": "u 1", "removed_count": 1, "reconfigure_required": True}
        assert deleted == ["otp-id"]
        assert state["requiredActions"] == ["CONFIGURE_TOTP", "UPDATE_PASSWORD"]
        assert credentials == []
    else:
        with pytest.raises(ApplicationError) as failure:
            await _invoke("reset_otp", user_id="u 1")
        assert failure.value.type == "KeycloakUncertainEffect"
        assert deleted == []


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("name", "observed"),
    [("logout_sessions", []), ("unlock_user", {"disabled": False, "numFailures": 0})],
)
async def test_logout_unlock_observation(
    monkeypatch: pytest.MonkeyPatch, name: str, observed: object
) -> None:
    methods: list[str] = []

    def respond(request: httpx.Request) -> httpx.Response:
        methods.append(request.method)
        return (
            httpx.Response(200, json=observed) if request.method == "GET" else httpx.Response(204)
        )

    _transport(monkeypatch, respond)
    assert (await _invoke(name, user_id="u 1"))["user_id"] == "u 1"
    assert methods == ["POST" if name == "logout_sessions" else "DELETE", "GET"]


@pytest.mark.asyncio
@pytest.mark.parametrize("domain", ["group", "role"])
async def test_membership_repeated_grants_revokes_observed(
    monkeypatch: pytest.MonkeyPatch, domain: str
) -> None:
    members = {"other"}

    def respond(request: httpx.Request) -> httpx.Response:
        if "/roles/" in request.url.path:
            return httpx.Response(200, json={"id": "target", "name": "role name"})
        if request.method != "GET":
            if domain == "role":
                assert json.loads(request.content) == [{"id": "target", "name": "role name"}]
            if request.method in {"POST", "PUT"}:
                members.add("target")
            else:
                members.discard("target")
            return httpx.Response(204)
        return httpx.Response(200, json=[{"id": identity} for identity in sorted(members)])

    _transport(monkeypatch, respond)
    inputs: dict[str, Any] = (
        {"group_id": "target"} if domain == "group" else {"role_name": "role name"}
    )
    grant = "join_group" if domain == "group" else "grant_realm_role"
    revoke = "leave_group" if domain == "group" else "revoke_realm_role"
    for _ in range(2):
        assert (await _invoke(grant, user_id="u 1", **inputs))["present"] is True
    for _ in range(2):
        assert (await _invoke(revoke, user_id="u 1", **inputs))["present"] is False
    assert members == {"other"}


@pytest.mark.asyncio
@pytest.mark.parametrize("failure_mode", ["transport", "server", "observation"])
async def test_uncertain_mutation_never_retries(
    monkeypatch: pytest.MonkeyPatch, failure_mode: str
) -> None:
    calls: list[str] = []

    def respond(request: httpx.Request) -> httpx.Response:
        calls.append(request.method)
        if request.method == "POST":
            if failure_mode == "transport":
                raise httpx.ReadTimeout(f"unsafe {_TOKEN}")
            return httpx.Response(500 if failure_mode == "server" else 204)
        return httpx.Response(200, json=[{"id": "session-still-live"}])

    _transport(monkeypatch, respond)
    with pytest.raises(ApplicationError) as failure:
        await _invoke("logout_sessions", user_id="u 1")
    assert failure.value.type == "KeycloakUncertainEffect"
    assert calls.count("POST") == 1
    assert failure.value.non_retryable
    assert _TOKEN not in str(failure.value)


@pytest.mark.asyncio
@pytest.mark.parametrize("identity", [".", "..", "../other", "x%2Fy", "x\\y"])
async def test_path_segments_cannot_escape(monkeypatch: pytest.MonkeyPatch, identity: str) -> None:
    requests = _transport(monkeypatch, lambda _: pytest.fail("invalid identity reached the API"))
    with pytest.raises(ApplicationError, match="InvalidIdentity"):
        await _invoke("get_user", user_id=identity)
    assert len(requests) == 1  # Only the realm-scoped OAuth request is permitted.


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "response",
    [
        httpx.Response(302, headers={"Location": "https://evil.test/token"}),
        httpx.Response(401, text=_CLIENT_SECRET),
        httpx.Response(200, json={}),
        httpx.Response(200, json={"access_token": _TOKEN, "token_type": "other"}),
        httpx.Response(200, text="not-json"),
    ],
)
async def test_auth_boundary_no_redirect_or_raw_errors(
    monkeypatch: pytest.MonkeyPatch,
    response: httpx.Response,
) -> None:
    requests: list[httpx.Request] = []

    def respond(request: httpx.Request) -> httpx.Response:
        requests.append(request)
        return response

    def factory(**kwargs: Any) -> httpx.AsyncClient:  # noqa: ANN401 — httpx constructor kwargs
        return _REAL_CLIENT(**kwargs, transport=httpx.MockTransport(respond))

    monkeypatch.setattr(httpx, "AsyncClient", factory)
    with pytest.raises(ApplicationError) as failure:
        await _invoke("get_user", user_id="u 1")
    assert len(requests) == 1
    assert all(secret not in str(failure.value) for secret in (_TOKEN, _CLIENT_SECRET))


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("name", "inputs", "response"),
    [
        ("join_group", {"group_id": "target"}, []),
        ("grant_realm_role", {"role_name": "role name"}, []),
        ("unlock_user", {}, {"disabled": True, "numFailures": 2}),
        ("set_user_enabled", {"enabled": False}, _USER),
    ],
)
async def test_mutations_cannot_claim_unobserved_effect(
    monkeypatch: pytest.MonkeyPatch,
    name: str,
    inputs: dict[str, Any],
    response: object,
) -> None:
    def respond(request: httpx.Request) -> httpx.Response:
        if "/roles/" in request.url.path:
            return httpx.Response(200, json={"id": "target", "name": "role name"})
        if request.method != "GET":
            return httpx.Response(204)
        return httpx.Response(200, json=response)

    _transport(monkeypatch, respond)
    with pytest.raises(ApplicationError) as failure:
        await _invoke(name, user_id="u 1", **inputs)
    assert failure.value.type == "KeycloakUncertainEffect"


@pytest.mark.asyncio
@pytest.mark.parametrize("concurrent", [False, True])
async def test_keycloak_membership_write_and_preexisting(
    monkeypatch: pytest.MonkeyPatch, concurrent: bool
) -> None:
    user, group, other, source = (str(uuid4()) for _ in range(4))
    sibling_group, sibling_user = str(uuid4()), str(uuid4())
    present = {other}
    divergent = False

    def respond(request: httpx.Request) -> httpx.Response:
        path = request.url.path.split("/admin/realms/team realm/")[1]
        if path == f"users/{user}":
            return httpx.Response(200, json={"id": user, "username": "alice"})
        if path == f"groups/{group}":
            return httpx.Response(200, json={"id": group})
        if path == f"groups/{group}/members":
            members = [{"id": user}] if (group in present) != divergent else []
            if sibling_group in present:
                members.append({"id": sibling_user})
            return httpx.Response(200, json=members)
        if request.method == "GET":
            assert path == f"users/{user}/groups"
            return httpx.Response(200, json=[{"id": item} for item in sorted(present)])
        assert path == f"users/{user}/groups/{group}"
        if request.method == "PUT":
            present.add(group)
            if concurrent:
                present.add(sibling_group)
        else:
            present.remove(group)
            if concurrent:
                present.remove(sibling_group)
        return httpx.Response(204)

    calls = _transport(monkeypatch, respond)
    provider = plugin.KeycloakProvider()
    config = plugin.KeycloakConfig.model_validate(
        {**_SOURCE, "sync_memberships": True, "managed_group_ids": [group]}
    )
    request = MembershipWriteRequest(
        member_ref=ResourceRef(source_id=source, resource_type="user", external_id=user),
        group_ref=ResourceRef(source_id=source, resource_type="group", external_id=group),
        kind="apply",
    )
    ctx = _ctx()
    for changes in (
        {"sync_memberships": False},
        {"allow_writes": False},
        {"managed_group_ids": []},
    ):
        updated = config.model_copy(update=changes)
        with pytest.raises(ResourceError):
            await provider.membership_write(ctx, updated, request)
    assert not calls
    assert (await provider.membership_write(ctx, config, request)).changed
    assert not (await provider.membership_write(ctx, config, request)).changed
    divergent = True
    removal = request.model_copy(update={"kind": "remove"})
    with pytest.raises(ResourceError):
        await provider.membership_write(ctx, config, removal)
    divergent = False
    assert (
        await provider.membership_write(
            _ctx(), config, request.model_copy(update={"kind": "remove"})
        )
    ).changed
    assert present == {other}
    assert sum(call.method == "PUT" for call in calls) == 1
    assert sum(call.method == "DELETE" for call in calls) == 1


@pytest.mark.asyncio
async def test_keycloak_snapshot_nested_and_incomplete(monkeypatch: pytest.MonkeyPatch) -> None:
    user, root, child = (str(uuid4()) for _ in range(3))
    incomplete = False
    divergent = False

    def respond(request: httpx.Request) -> httpx.Response:
        path = request.url.path.split("/admin/realms/team realm/")[1]
        values = {
            "users/count": 1,
            "groups/count": {"count": 1},
            "users": [{**_USER, "id": user}],
            "groups": [{"id": root, "name": "root", "subGroupCount": 1}],
            f"groups/{root}/children": []
            if incomplete
            else [{"id": child, "name": "child", "subGroupCount": 0}],
            f"groups/{child}/children": [],
            f"users/{user}/groups": [{"id": child}],
            f"groups/{child}/members": [] if divergent else [{"id": user}],
        }
        return httpx.Response(200, json=values[path])

    _transport(monkeypatch, respond)
    config = plugin.KeycloakConfig.model_validate(
        {**_SOURCE, "sync_memberships": True, "managed_group_ids": [child]}
    )
    provider = plugin.KeycloakProvider()
    ctx = _ctx()
    users, groups, pairs = await provider.membership_snapshot(ctx, config)
    assert users[0]["attributes"] == {
        "login": "alice",
        "mail": "alice@example.test",
        "display_name": "Alice Example",
        "disabled": False,
    }
    assert {group["external_id"] for group in groups} == {root, child}
    assert {
        group["external_id"]: group["attributes"]["membership_support"] for group in groups
    } == {
        root: "unsupported",
        child: "keycloak_direct",
    }
    assert pairs == [(user, child)]
    divergent = True
    with pytest.raises(ResourceError):
        await provider.membership_snapshot(ctx, config)
    divergent = False
    incomplete = True
    with pytest.raises(ResourceError):
        await provider.membership_snapshot(ctx, config)


@pytest.mark.asyncio
@pytest.mark.parametrize("action_name", ["join_group", "leave_group"])
async def test_keycloak_direct_actions_reject_managed_group(
    monkeypatch: pytest.MonkeyPatch, action_name: str
) -> None:
    group = str(uuid4())
    calls = _transport(monkeypatch, lambda _: httpx.Response(204))
    group_id = group.upper()
    with pytest.raises(ApplicationError, match="Unsupported"):
        await _invoke(
            action_name,
            source={**_SOURCE, "managed_group_ids": [group]},
            user_id="u",
            group_id=group_id,
        )
    assert calls == []


@pytest.mark.parametrize("value", [["invalid"], [str(uuid4()).upper()], [str(uuid4())] * 2])
def test_keycloak_managed_group_ids_canonical(value: list[str]) -> None:
    with pytest.raises(ValidationError):
        plugin.KeycloakConfig.model_validate({**_SOURCE, "managed_group_ids": value})

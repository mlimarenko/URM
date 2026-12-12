from __future__ import annotations

import json
import sys
from collections.abc import Callable
from importlib.metadata import distribution, entry_points
from types import SimpleNamespace
from uuid import UUID

import httpx
import pytest
from temporalio.exceptions import ApplicationError

from urm_worker.internal_api import ResourceOperationEndpoint, secret_resolver
from urm_worker.plugins import ActionContext, ActionSpec, Secret, SecretRef, loader
from urm_worker.plugins.loader import ResourceProviderPin
from urm_worker.plugins.manifest import PluginManifest
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceGetRequest,
    ResourceListRequest,
    ResourceObject,
    ResourceOperationIntent,
    ResourceOperationRequest,
    ResourceOperationResult,
    ResourcePage,
    ResourceProbeRequest,
    ResourceProbeResult,
    ResourceProviderSpec,
    ResourceRef,
    dispatch_resource_read,
    materialize_resource_intent,
    sanitize_operation_result,
)
from urm_worker.resource_operations import (
    ProcessResourceOperation,
    require_managed_resource_action,
)
from urm_worker.template_contract import ActionPin

SOURCE = UUID("00000000-0000-0000-0000-000000000001")


def _installed_plugin() -> PluginManifest:
    return next(p for p in loader.load_manifest().plugins if p.package == "inventory-netbox")


def _read_pin() -> ResourceProviderPin:
    plugin = _installed_plugin()
    return ResourceProviderPin(
        package=plugin.package, kind="inventory.netbox", content_digest=plugin.content_digest
    )


CONFIG = {"endpoint": "https://netbox.example", "token_ref": "netbox-api-token"}
TOKEN = "synthetic-token"


async def secret(_ref: SecretRef) -> Secret:
    return Secret(TOKEN)


def test_example_is_discovered_as_an_installed_distribution() -> None:
    """Пример ставится обычным дистрибутивом и находится через `urm.plugins`.

    Копии исходников в `/opt/urm/plugins` здесь нет: тесты идут тем же
    discovery, что и у частного провайдера в рантайме worker.
    """
    [entry] = [
        ep for ep in entry_points(group=loader.PLUGIN_GROUP) if ep.name == "inventory-netbox"
    ]
    assert entry.value == "urm_inventory_netbox"
    assert entry.dist is not None
    assert entry.dist.metadata["Name"] == "urm-inventory-netbox"

    plugin = _installed_plugin()
    assert plugin.distribution_version == distribution("urm-inventory-netbox").version
    [provider] = plugin.providers
    assert provider.kind == "inventory.netbox"
    assert provider.resources is not None
    assert provider.resources.version == 1
    [device] = provider.resources.types
    assert device.name == "device"
    assert device.identity_attribute == "id"
    assert [operation.action for operation in device.operations] == ["netbox.create_device"]
    assert [action_spec.name for action_spec in plugin.actions] == ["netbox.create_device"]


def client(
    monkeypatch: pytest.MonkeyPatch, handler: Callable[[httpx.Request], httpx.Response]
) -> None:
    original = httpx.AsyncClient

    def create(
        *, base_url: str, follow_redirects: bool, trust_env: bool, timeout: int
    ) -> httpx.AsyncClient:
        assert not follow_redirects
        assert not trust_env
        return original(
            base_url=base_url,
            follow_redirects=follow_redirects,
            trust_env=trust_env,
            timeout=timeout,
            transport=httpx.MockTransport(handler),
        )

    monkeypatch.setattr(httpx, "AsyncClient", create)


@pytest.mark.asyncio
async def test_list_get_probe_and_digest(monkeypatch: pytest.MonkeyPatch) -> None:
    requests = []

    def handler(request: httpx.Request) -> httpx.Response:
        requests.append(request)
        assert request.headers["authorization"] == f"Bearer {TOKEN}"
        if request.url.path.endswith("/7/"):
            return httpx.Response(200, json={"id": 7, "name": "renamed"})
        offset = int(request.url.params["offset"])
        return httpx.Response(
            200,
            json={
                "count": 2,
                "next": "https://evil.invalid/" if offset == 0 else None,
                "results": [
                    {
                        "id": 7 + offset,
                        "name": None,
                        "serial": "s",
                        "status": {"value": "active"},
                        "custom_fields": {"private": TOKEN},
                    }
                ],
            },
        )

    client(monkeypatch, handler)
    manifest = loader.load_manifest()
    plugin = next(
        p for p in manifest.plugins if any(x.kind == "inventory.netbox" for x in p.providers)
    )
    provider = next(p for p in plugin.providers if p.kind == "inventory.netbox")
    assert provider.resources is not None
    assert provider.resources.version == 1
    assert provider().capabilities().actions == ("netbox.create_device",)
    ctx = ActionContext(secret_resolver=secret)
    request = ResourceListRequest(source_id=SOURCE, resource_type="device", limit=1)
    page = await dispatch_resource_read(
        pin=ResourceProviderPin(
            package=plugin.package, kind="inventory.netbox", content_digest=plugin.content_digest
        ),
        ctx=ctx,
        config=CONFIG,
        request=request,
    )
    assert isinstance(page, ResourcePage)
    assert page.next_cursor
    assert page.items[0].ref.external_id == "7"
    assert page.items[0].unavailable_fields == ("asset_tag", "device_type_id", "role_id", "site_id")
    assert TOKEN not in page.model_dump_json()
    read_pin = _read_pin()
    request_value = request.model_copy(update={"cursor": page.next_cursor})
    with pytest.raises(ResourceError, match="invalid_cursor"):
        await dispatch_resource_read(
            pin=read_pin,
            ctx=ctx,
            config={**CONFIG, "endpoint": "https://other.example"},
            request=request_value,
        )
    read_pin = _read_pin()
    request_value = request.model_copy(
        update={"cursor": page.next_cursor, "source_id": UUID(int=2)}
    )
    with pytest.raises(ResourceError, match="invalid_cursor"):
        await dispatch_resource_read(
            pin=read_pin,
            ctx=ctx,
            config=CONFIG,
            request=request_value,
        )
    last = await dispatch_resource_read(
        pin=_read_pin(),
        ctx=ctx,
        config=CONFIG,
        request=request.model_copy(update={"cursor": page.next_cursor}),
    )
    assert isinstance(last, ResourcePage)
    assert last.next_cursor is None
    assert requests[-1].url.host == "netbox.example"
    assert requests[-1].url.params["offset"] == "1"
    ref = ResourceRef(source_id=SOURCE, resource_type="device", external_id="7")
    item = await dispatch_resource_read(
        pin=_read_pin(),
        ctx=ctx,
        config=CONFIG,
        request=ResourceGetRequest(ref=ref),
    )
    assert isinstance(item, ResourceObject)
    assert item.ref == ref
    assert item.attributes["name"] == "renamed"
    probe = await dispatch_resource_read(
        pin=_read_pin(),
        ctx=ctx,
        config=CONFIG,
        request=ResourceProbeRequest(source_id=SOURCE),
    )
    assert isinstance(probe, ResourceProbeResult)
    assert probe.freshness.origin == "live"
    resource_provider_pin = ResourceProviderPin(
        package="inventory-netbox", kind="inventory.netbox", content_digest="bad"
    )
    with pytest.raises(ResourceError, match="identity_mismatch"):
        await dispatch_resource_read(
            pin=resource_provider_pin,
            ctx=ctx,
            config=CONFIG,
            request=request,
        )


@pytest.mark.asyncio
async def test_source_secret_name_resolves_through_internal_api(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    manifest = loader.load_manifest()
    plugin = next(
        p for p in manifest.plugins if any(x.kind == "inventory.netbox" for x in p.providers)
    )
    action = next(a for a in plugin.actions if a.name == "netbox.create_device")
    module = sys.modules[action.handler.__module__]
    calls: list[str] = []

    def internal(request: httpx.Request) -> httpx.Response:
        calls.append(request.url.path)
        assert request.url.path == "/internal/secrets/netbox-api-token"
        return httpx.Response(200, json={"value": TOKEN})

    def backend(request: httpx.Request) -> httpx.Response:
        calls.append(request.url.path)
        assert request.headers["authorization"] == f"Bearer {TOKEN}"
        return httpx.Response(200, json={"id": 7, "name": "device", "private": TOKEN})

    def provider_client(
        *, base_url: str, follow_redirects: bool, trust_env: bool, timeout: int
    ) -> httpx.AsyncClient:
        return httpx.AsyncClient(
            base_url=base_url,
            follow_redirects=follow_redirects,
            trust_env=trust_env,
            timeout=timeout,
            transport=httpx.MockTransport(backend),
        )

    monkeypatch.setattr(
        module,
        "httpx",
        SimpleNamespace(
            AsyncClient=provider_client,
            HTTPError=httpx.HTTPError,
            TimeoutException=httpx.TimeoutException,
        ),
    )
    ctx = ActionContext(
        secret_resolver=secret_resolver(
            api_url="http://api.example",
            internal_token="fixture",
            transport=httpx.MockTransport(internal),
        )
    )
    result = await dispatch_resource_read(
        pin=_read_pin(),
        ctx=ctx,
        config=CONFIG,
        request=ResourceGetRequest(
            ref=ResourceRef(source_id=SOURCE, resource_type="device", external_id="7")
        ),
    )
    assert isinstance(result, ResourceObject)
    assert result.ref.external_id == "7"
    assert TOKEN not in result.model_dump_json()
    assert calls == ["/internal/secrets/netbox-api-token", "/api/dcim/devices/7/"]


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("status", "code"),
    [
        (401, "permission_denied"),
        (403, "permission_denied"),
        (404, "not_found"),
        (500, "unavailable"),
    ],
)
async def test_http_errors(monkeypatch: pytest.MonkeyPatch, status: int, code: str) -> None:
    client(monkeypatch, lambda _request: httpx.Response(status, text=TOKEN))
    read_pin = _read_pin()
    action_context = ActionContext(secret_resolver=secret)
    resource_probe_request = ResourceProbeRequest(source_id=SOURCE)
    with pytest.raises(ResourceError, match=code) as error:
        await dispatch_resource_read(
            pin=read_pin,
            ctx=action_context,
            config=CONFIG,
            request=resource_probe_request,
        )
    assert TOKEN not in str(error.value)


@pytest.mark.asyncio
async def test_reject_invalid_input_before_network() -> None:
    provider = next(p for p in loader.load_manifest().providers if p.kind == "inventory.netbox")
    ctx = ActionContext(secret_resolver=secret)
    config = provider.config_schema.model_validate(CONFIG)
    base = ResourceListRequest(source_id=SOURCE, resource_type="device")
    for request, code in (
        (base.model_copy(update={"cursor": "garbage"}), "invalid_cursor"),
        (base.model_copy(update={"query": "device"}), "unsupported"),
    ):
        provider_value = provider()
        with pytest.raises(ResourceError, match=code):
            await provider_value.resource_list(ctx, config, request)
    ref = ResourceRef(source_id=SOURCE, resource_type="device", external_id="../7")
    resource_get_request = ResourceGetRequest(ref=ref)
    provider_value = provider()
    with pytest.raises(ResourceError, match="invalid_request"):
        await provider_value.resource_get(ctx, config, resource_get_request)


@pytest.mark.asyncio
async def test_invalid_backend_response(monkeypatch: pytest.MonkeyPatch) -> None:
    client(
        monkeypatch,
        lambda _request: httpx.Response(
            200, json={"count": 1, "next": None, "results": [{"id": "7"}]}
        ),
    )
    read_pin = _read_pin()
    action_context = ActionContext(secret_resolver=secret)
    resource_probe_request = ResourceProbeRequest(source_id=SOURCE)
    with pytest.raises(ResourceError, match="invalid_provider_response"):
        await dispatch_resource_read(
            pin=read_pin,
            ctx=action_context,
            config=CONFIG,
            request=resource_probe_request,
        )


@pytest.mark.asyncio
async def test_timeout_and_secret_failure(monkeypatch: pytest.MonkeyPatch) -> None:
    def timeout(request: httpx.Request) -> httpx.Response:
        raise httpx.ReadTimeout(TOKEN, request=request)

    client(monkeypatch, timeout)
    ctx = ActionContext(secret_resolver=secret)
    ref = ResourceRef(source_id=SOURCE, resource_type="device", external_id="7")
    read_pin = _read_pin()
    resource_get_request = ResourceGetRequest(ref=ref)
    with pytest.raises(ResourceError, match="timeout") as error:
        await dispatch_resource_read(
            pin=read_pin,
            ctx=ctx,
            config=CONFIG,
            request=resource_get_request,
        )
    assert TOKEN not in str(error.value)

    async def broken_secret(_ref: SecretRef) -> Secret:
        raise ValueError(TOKEN)

    read_pin = _read_pin()
    action_context = ActionContext(secret_resolver=broken_secret)
    resource_get_request = ResourceGetRequest(ref=ref)
    with pytest.raises(ResourceError, match="invalid_secret") as error:
        await dispatch_resource_read(
            pin=read_pin,
            ctx=action_context,
            config=CONFIG,
            request=resource_get_request,
        )
    assert TOKEN not in str(error.value)


@pytest.mark.asyncio
async def test_get_rejects_mismatched_identity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    client(monkeypatch, lambda _request: httpx.Response(200, json={"id": 8, "name": "wrong"}))
    ref = ResourceRef(source_id=SOURCE, resource_type="device", external_id="7")
    read_pin = _read_pin()
    action_context = ActionContext(secret_resolver=secret)
    resource_get_request = ResourceGetRequest(ref=ref)
    with pytest.raises(ResourceError, match="invalid_provider_response"):
        await dispatch_resource_read(
            pin=read_pin,
            ctx=action_context,
            config=CONFIG,
            request=resource_get_request,
        )


def create_request() -> dict[str, object]:
    return {
        "target": {
            "kind": "collection",
            "ref": {"source_id": str(SOURCE), "resource_type": "device"},
        },
        "operation": "create",
        "required_guarantee": "create",
        "values": {"device_type_id": 11, "role_id": 12, "site_id": 13},
    }


def create_action() -> tuple[ResourceProviderSpec, ActionSpec]:
    manifest = loader.load_manifest()
    plugin = next(
        p for p in manifest.plugins if any(x.kind == "inventory.netbox" for x in p.providers)
    )
    provider = next(p for p in plugin.providers if p.kind == "inventory.netbox")
    spec = provider.resources
    assert spec is not None
    action_spec = loader.find_action("netbox.create_device")
    operation = spec.types[0].operations[0]
    assert operation.action == action_spec.name
    assert operation.target == "collection"
    assert operation.effect == "create"
    assert operation.guarantee == "create"
    assert operation.idempotency == "unsafe"
    assert spec.types[0].attributes[0].mutation_class == "protected"
    assert all(a.mutation_class == "ordinary" for a in spec.types[0].attributes[1:])
    assert len(spec.types[0].operations) == 1
    assert action_spec.undo is None
    with pytest.raises(ApplicationError, match="управляемой"):
        require_managed_resource_action(action_spec)
    return spec, action_spec


def test_create_intent_materializes_for_managed_plan() -> None:
    spec, _ = create_action()
    intent = ResourceOperationIntent.model_validate(
        {
            "target": {
                "kind": "collection",
                "ref": {"source_id": str(SOURCE), "resource_type": "device"},
            },
            "operation": "create",
            "required_guarantee": "create",
            "values": {
                "device_type_id": {"kind": "integer", "value": 11},
                "role_id": {"kind": "integer", "value": 12},
                "site_id": {"kind": "integer", "value": 13},
            },
            "secret_refs": {},
            "version": None,
        }
    )
    request = materialize_resource_intent(spec, intent, SOURCE)
    assert request == ResourceOperationRequest.model_validate(create_request())
    assert request.preconditions.version is None
    assert request.preconditions.expectations == {}


@pytest.mark.asyncio
async def test_create_operation_returns_backend_identity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    seen: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        seen.append(request)
        assert request.method == "POST"
        assert request.url.path == "/api/dcim/devices/"
        assert json.loads(request.content) == {"device_type": 11, "role": 12, "site": 13}
        assert request.headers["authorization"] == f"Bearer {TOKEN}"
        return httpx.Response(
            201,
            json={
                "id": 88,
                "device_type": {"id": 11},
                "role": {"id": 12},
                "site": {"id": 13},
                "custom_fields": {"secret": TOKEN},
            },
        )

    client(monkeypatch, handler)
    spec, action_spec = create_action()
    result = await action_spec.invoke(
        ActionContext(secret_resolver=secret),
        {"config": {**CONFIG, "allow_writes": True}, "request": create_request()},
    )
    assert isinstance(result, ResourceOperationResult)
    checked = sanitize_operation_result(
        spec, ResourceOperationRequest.model_validate(create_request()), result
    )
    assert checked.resource is not None
    assert checked.resource.ref.external_id == "88"
    assert checked.resource.attributes == {
        "id": "88",
        "device_type_id": 11,
        "role_id": 12,
        "site_id": 13,
    }
    assert TOKEN not in checked.model_dump_json()
    assert len(seen) == 1


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("change", "code"),
    [
        ("disabled", "permission_denied"),
        ("missing", "invalid_request"),
        ("negative", "invalid_request"),
        ("object", "invalid_request"),
        ("update", "unsupported"),
        ("precondition", "invalid_request"),
        ("expectations", "invalid_request"),
        ("guarantee", "invalid_request"),
    ],
)
async def test_create_operation_preflight(change: str, code: str) -> None:
    _, spec = create_action()
    request = create_request()
    config = {**CONFIG, "allow_writes": True}
    if change == "disabled":
        config["allow_writes"] = False
    elif change == "missing":
        request["values"] = {"site_id": 13}
    elif change == "negative":
        request["values"] = {"site_id": -1, "role_id": 12, "device_type_id": 11}
    elif change in ("object", "update"):
        request["target"] = {
            "kind": "object",
            "ref": {"source_id": str(SOURCE), "resource_type": "device", "external_id": "7"},
        }
        if change == "update":
            request["operation"] = "update"
    elif change == "precondition":
        request["preconditions"] = {"version": "stale"}
    elif change == "expectations":
        request["preconditions"] = {"expectations": {"site_id": {"kind": "present", "value": 13}}}
    else:
        request["required_guarantee"] = "backend_atomic"

    async def no_secret(_ref: SecretRef) -> Secret:
        raise AssertionError("must reject before secret or network")

    action_context = ActionContext(secret_resolver=no_secret)
    with pytest.raises(ResourceError, match=code):
        await spec.invoke(action_context, {"config": config, "request": request})


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("mode", "code"),
    [
        ("conflict", "conflict"),
        ("timeout", "effect_unknown"),
        ("malformed", "effect_unknown"),
        ("server", "effect_unknown"),
    ],
)
async def test_create_operation_uncertain_and_conflict(
    monkeypatch: pytest.MonkeyPatch, mode: str, code: str
) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        if mode == "timeout":
            raise httpx.ReadTimeout(TOKEN, request=request)
        if mode == "malformed":
            return httpx.Response(201, json={"id": 88})
        return httpx.Response(409 if mode == "conflict" else 500, text=TOKEN)

    client(monkeypatch, handler)
    _, spec = create_action()
    action_context = ActionContext(secret_resolver=secret)
    create_request_value = create_request()
    with pytest.raises(ResourceError, match=code) as error:
        await spec.invoke(
            action_context,
            {"config": {**CONFIG, "allow_writes": True}, "request": create_request_value},
        )
    assert error.value.effect == ("unknown" if code == "effect_unknown" else "not_applied")
    assert TOKEN not in str(error.value)


@pytest.mark.asyncio
async def test_create_operation_secret_error_before_post() -> None:
    _, action_spec = create_action()

    async def broken_secret(_ref: SecretRef) -> Secret:
        raise ValueError(TOKEN)

    action_context = ActionContext(secret_resolver=broken_secret)
    create_request_value = create_request()
    with pytest.raises(ResourceError, match="invalid_secret") as error:
        await action_spec.invoke(
            action_context,
            {"config": {**CONFIG, "allow_writes": True}, "request": create_request_value},
        )
    assert error.value.effect == "not_applied"
    assert TOKEN not in str(error.value)


@pytest.mark.asyncio
async def test_create_operation_managed_owner(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    manifest = loader.load_manifest()
    plugin = next(p for p in manifest.plugins if p.package == "inventory-netbox")
    wrapper = next(p for p in manifest.plugins if p.package == "urm-resource-operations")
    action_spec = next(a for a in plugin.actions if a.name == "netbox.create_device")
    wrapper_spec = next(a for a in wrapper.actions if a.name == "resource.execute")
    provider = next(p for p in plugin.providers if p.kind == "inventory.netbox")
    assert provider.resources is not None

    def pin(package: str, digest: str, spec: ActionSpec) -> ActionPin:
        return ActionPin(
            name=spec.name,
            package=package,
            content_digest=digest,
            inputs_schema=spec.inputs.model_json_schema(),
            outputs_schema=spec.outputs.model_json_schema(),
            form_check=spec.form_check,
            undo=None,
        )

    operation = UUID(int=20)
    lease = UUID(int=21)
    claim = {
        "state": "execute",
        "operation_id": str(operation),
        "lease_id": str(lease),
        "source_id": str(SOURCE),
        "kind": "inventory.netbox",
        "config": {**CONFIG, "allow_writes": True},
        "content_digest": plugin.content_digest,
        "resource_spec": provider.resources.model_dump(mode="json"),
        "request": create_request(),
        "action": pin(plugin.package, plugin.content_digest, action_spec).model_dump(mode="json"),
    }
    completions: list[dict[str, object]] = []

    def api(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/resource-operations/claim"):
            return httpx.Response(200, json=claim)
        if request.url.path.endswith(f"/resource-operations/{operation}/secret"):
            # Аренда и имя секрета приходят от владельца операции, а не от
            # ActionContext: провайдер получает токен только через этот канал.
            body = json.loads(request.content)
            assert body == {"lease_id": str(lease), "name": "netbox-api-token"}
            return httpx.Response(200, json={"name": body["name"], "value": TOKEN})
        completion = json.loads(request.content)
        completions.append(completion)
        return httpx.Response(
            200,
            json={
                "operation_id": str(operation),
                "lease_id": completion["lease_id"],
                "status": "succeeded",
                "result": completion["result"],
                # Владелец операции возвращает authoritatively сохранённую
                # ссылку; успешный completion без неё невалиден.
                "ref": completion["result"]["resource"]["ref"],
                "error": None,
            },
        )

    def backend(request: httpx.Request) -> httpx.Response:
        assert request.method == "POST"
        return httpx.Response(
            201, json={"id": 88, "device_type": {"id": 11}, "role": {"id": 12}, "site": {"id": 13}}
        )

    def provider_client(
        *, base_url: str, follow_redirects: bool, trust_env: bool, timeout: int
    ) -> httpx.AsyncClient:
        return httpx.AsyncClient(
            base_url=base_url,
            follow_redirects=follow_redirects,
            trust_env=trust_env,
            timeout=timeout,
            transport=httpx.MockTransport(backend),
        )

    module = sys.modules[action_spec.handler.__module__]
    monkeypatch.setattr(
        module, "httpx", SimpleNamespace(AsyncClient=provider_client, HTTPError=httpx.HTTPError)
    )
    endpoint = ResourceOperationEndpoint(
        "run/opaque",
        "11111111-1111-4111-8111-111111111111",
        3,
        pin(wrapper.package, wrapper.content_digest, wrapper_spec),
        "http://api.invalid",
        "test",
        httpx.MockTransport(api),
    )
    result = await ProcessResourceOperation(endpoint, ActionContext(secret_resolver=secret))(
        operation
    )
    assert result.resource is not None
    assert result.resource.ref.external_id == "88"
    assert len(completions) == 1
    assert completions[0]["error"] is None

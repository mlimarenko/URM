"""Trusted NetBox device adapter with an explicitly enabled create operation."""

from __future__ import annotations

import base64
import hashlib
import json
import re
from datetime import UTC, datetime
from http import HTTPStatus
from typing import ClassVar
from urllib.parse import urlsplit
from uuid import UUID

import httpx
from pydantic import BaseModel, ConfigDict, JsonValue, field_validator

from urm_worker.plugins import ActionContext, Capabilities, Provider, SecretRef, action
from urm_worker.plugins.resources import (
    ResourceActionInput,
    ResourceAttributeSpec,
    ResourceError,
    ResourceFreshness,
    ResourceGetRequest,
    ResourceListRequest,
    ResourceObject,
    ResourceOperationResult,
    ResourceOperationSpec,
    ResourcePage,
    ResourceProbeRequest,
    ResourceProbeResult,
    ResourceProviderSpec,
    ResourceReadCapabilities,
    ResourceRef,
    ResourceTypeSpec,
    validate_operation,
)


class NetBoxConfig(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    endpoint: str
    token_ref: SecretRef
    allow_writes: bool = False

    @field_validator("endpoint")
    @classmethod
    def valid_endpoint(cls, value: str) -> str:
        url = urlsplit(value)
        if (
            url.scheme != "https"
            or not url.hostname
            or url.username is not None
            or url.password is not None
            or url.query
            or url.fragment
            or url.path not in ("", "/")
        ):
            raise ValueError("endpoint must be an HTTPS origin")
        try:
            _ = url.port
        except ValueError:
            raise ValueError("invalid endpoint port") from None
        return value.rstrip("/")


_FIELDS = ("name", "serial", "asset_tag", "status")
_RELATED = {"device_type_id": "device_type", "role_id": "role", "site_id": "site"}
_CURSOR_PARTS = 2
_MAX_OFFSET = 2_147_483_647
_MAX_BACKEND_ID = 2_147_483_647
_MAX_NEXT_LENGTH = 4096


def _freshness() -> ResourceFreshness:
    return ResourceFreshness(origin="live", observed_at=datetime.now(UTC))


def _binding(config: NetBoxConfig, source: str, kind: str) -> str:
    return hashlib.sha256(json.dumps([config.endpoint, source, kind]).encode()).hexdigest()


def _cursor(config: NetBoxConfig, source: str, kind: str, offset: int) -> str:
    payload = json.dumps([_binding(config, source, kind), offset], separators=(",", ":"))
    return base64.urlsafe_b64encode(payload.encode()).decode().rstrip("=")


def _offset(config: NetBoxConfig, request: ResourceListRequest) -> int:
    if request.cursor is None:
        return 0
    try:
        raw = request.cursor
        if not re.fullmatch(r"[A-Za-z0-9_-]+", raw):
            raise ValueError
        payload = json.loads(
            base64.b64decode(raw + "=" * (-len(raw) % 4), altchars=b"-_", validate=True)
        )
        if (
            not isinstance(payload, list)
            or len(payload) != _CURSOR_PARTS
            or payload[0] != _binding(config, str(request.source_id), request.resource_type)
            or type(payload[1]) is not int
            or not 0 < payload[1] <= _MAX_OFFSET
        ):
            raise ValueError
        return payload[1]
    except (ValueError, TypeError):
        raise ResourceError("invalid_cursor") from None


def _object(data: object, source: UUID, freshness: ResourceFreshness, token: str) -> ResourceObject:
    if not isinstance(data, dict) or type(data.get("id")) is not int or data["id"] <= 0:
        raise ResourceError("invalid_provider_response")
    identity = str(data["id"])
    if token in identity:
        raise ResourceError("invalid_provider_response")
    attrs: dict[str, JsonValue] = {"id": identity}
    missing = []
    for field in _FIELDS:
        if field not in data:
            missing.append(field)
            continue
        attrs[field] = _field_value(field, data[field], token)
    _related_attributes(data, attrs, missing, token)
    return ResourceObject(
        ref=ResourceRef(source_id=source, resource_type="device", external_id=identity),
        attributes=attrs,
        unavailable_fields=tuple(missing),
        freshness=freshness,
    )


def _field_value(field: str, value: object, token: str) -> str | None:
    if field == "status":
        if not isinstance(value, dict) or not isinstance(value.get("value"), str):
            raise ResourceError("invalid_provider_response")
        value = value["value"]
    if value is not None and not isinstance(value, str):
        raise ResourceError("invalid_provider_response")
    if value is None and field in ("serial", "status"):
        raise ResourceError("invalid_provider_response")
    if isinstance(value, str) and token in value:
        raise ResourceError("invalid_provider_response")
    return value


def _related_attributes(
    data: dict[str, object], attrs: dict[str, JsonValue], missing: list[str], token: str
) -> None:
    for field, backend_field in _RELATED.items():
        if backend_field not in data:
            missing.append(field)
            continue
        related = data[backend_field]
        if (
            not isinstance(related, dict)
            or type(related.get("id")) is not int
            or related["id"] <= 0
        ):
            raise ResourceError("invalid_provider_response")
        if token in str(related["id"]):
            raise ResourceError("invalid_provider_response")
        attrs[field] = related["id"]


async def _token(ctx: ActionContext, config: NetBoxConfig) -> str:
    try:
        token = (await ctx.secret(config.token_ref)).get_secret_value()
    except Exception:
        raise ResourceError("invalid_secret") from None
    if not token or not token.isascii() or not token.isprintable() or " " in token:
        raise ResourceError("invalid_secret")
    return token


async def _read(
    ctx: ActionContext, config: NetBoxConfig, path: str, params: dict[str, int | str]
) -> tuple[object, str]:
    token = await _token(ctx, config)
    try:
        async with httpx.AsyncClient(
            base_url=config.endpoint, follow_redirects=False, trust_env=False, timeout=30
        ) as client:
            response = await client.get(
                path,
                params=params,
                headers={"Authorization": f"Bearer {token}", "Accept": "application/json"},
            )
    except httpx.TimeoutException:
        raise ResourceError("timeout") from None
    except httpx.HTTPError:
        raise ResourceError("unavailable") from None
    if response.status_code in (HTTPStatus.UNAUTHORIZED, HTTPStatus.FORBIDDEN):
        raise ResourceError("permission_denied")
    if response.status_code == HTTPStatus.NOT_FOUND:
        raise ResourceError("not_found")
    if response.status_code != HTTPStatus.OK:
        raise ResourceError("unavailable")
    try:
        return response.json(), token
    except ValueError:
        raise ResourceError("invalid_provider_response") from None


def _config(config: BaseModel) -> NetBoxConfig:
    if not isinstance(config, NetBoxConfig):
        raise ResourceError("invalid_request")
    return config


class NetBoxInventory(Provider):
    kind = "inventory.netbox"
    config_schema = NetBoxConfig
    resources: ClassVar[ResourceProviderSpec | None] = ResourceProviderSpec(
        version=1,
        probe=True,
        types=(
            ResourceTypeSpec(
                name="device",
                title="Device",
                identity_attribute="id",
                read=ResourceReadCapabilities(list=True, get=True),
                attributes=(
                    ResourceAttributeSpec(
                        name="id", title="ID", value_type="string", mutation_class="protected"
                    ),
                    ResourceAttributeSpec(
                        name="name",
                        title="Name",
                        value_type="string",
                        mutation_class="ordinary",
                        nullable=True,
                    ),
                    ResourceAttributeSpec(
                        name="serial",
                        title="Serial",
                        value_type="string",
                        mutation_class="ordinary",
                    ),
                    ResourceAttributeSpec(
                        name="asset_tag",
                        title="Asset tag",
                        value_type="string",
                        mutation_class="ordinary",
                        nullable=True,
                    ),
                    ResourceAttributeSpec(
                        name="status",
                        title="Status",
                        value_type="string",
                        mutation_class="ordinary",
                    ),
                    ResourceAttributeSpec(
                        name="device_type_id",
                        title="Device type ID",
                        value_type="integer",
                        mutation_class="ordinary",
                        mutable=True,
                    ),
                    ResourceAttributeSpec(
                        name="role_id",
                        title="Role ID",
                        value_type="integer",
                        mutation_class="ordinary",
                        mutable=True,
                    ),
                    ResourceAttributeSpec(
                        name="site_id",
                        title="Site ID",
                        value_type="integer",
                        mutation_class="ordinary",
                        mutable=True,
                    ),
                ),
                operations=(
                    ResourceOperationSpec(
                        name="create",
                        action="netbox.create_device",
                        permission="sources.manage",
                        target="collection",
                        effect="create",
                        idempotency="unsafe",
                        guarantee="create",
                        attributes=tuple(_RELATED),
                    ),
                ),
            ),
        ),
    )

    def capabilities(self) -> Capabilities:
        return Capabilities(actions=("netbox.create_device",))

    async def resource_list(
        self, ctx: ActionContext, config: BaseModel, request: ResourceListRequest
    ) -> ResourcePage:
        if request.query is not None or request.resource_type != "device":
            raise ResourceError("unsupported")
        cfg = _config(config)
        offset = _offset(cfg, request)
        data, token = await _read(
            ctx,
            cfg,
            "/api/dcim/devices/",
            {"limit": request.limit, "offset": offset, "ordering": "id"},
        )
        if (
            not isinstance(data, dict)
            or type(data.get("count")) is not int
            or data["count"] < 0
            or not isinstance(data.get("results"), list)
            or len(data["results"]) > request.limit
            or "next" not in data
            or not (data["next"] is None or isinstance(data["next"], str))
            or (isinstance(data["next"], str) and not 0 < len(data["next"]) <= _MAX_NEXT_LENGTH)
        ):
            raise ResourceError("invalid_provider_response")
        results = data["results"]
        next_offset = offset + len(results)
        if (
            next_offset > data["count"]
            or (data["next"] is not None and next_offset > _MAX_OFFSET)
            or (data["next"] is not None and (not results or next_offset >= data["count"]))
            or (data["next"] is None and next_offset < data["count"])
        ):
            raise ResourceError("invalid_provider_response")
        freshness = _freshness()
        items = tuple(_object(item, request.source_id, freshness, token) for item in results)
        ids = [int(item.ref.external_id) for item in items]
        if ids != sorted(set(ids)):
            raise ResourceError("invalid_provider_response")
        next_cursor = (
            _cursor(cfg, str(request.source_id), request.resource_type, next_offset)
            if data["next"] is not None
            else None
        )
        return ResourcePage(items=items, next_cursor=next_cursor, freshness=freshness)

    async def resource_get(
        self, ctx: ActionContext, config: BaseModel, request: ResourceGetRequest
    ) -> ResourceObject:
        ref = request.ref
        if ref.resource_type != "device":
            raise ResourceError("unsupported")
        if not re.fullmatch(r"[1-9]\d{0,18}", ref.external_id, re.ASCII):
            raise ResourceError("invalid_request")
        data, token = await _read(ctx, _config(config), f"/api/dcim/devices/{ref.external_id}/", {})
        result = _object(data, ref.source_id, _freshness(), token)
        if result.ref != ref:
            raise ResourceError("invalid_provider_response")
        return result

    async def resource_probe(
        self, ctx: ActionContext, config: BaseModel, request: ResourceProbeRequest
    ) -> ResourceProbeResult:
        page = await self.resource_list(
            ctx,
            config,
            ResourceListRequest(source_id=request.source_id, resource_type="device", limit=1),
        )
        return ResourceProbeResult(freshness=page.freshness)


class CreateDeviceInput(ResourceActionInput):
    config: NetBoxConfig


@action("netbox.create_device", inputs=CreateDeviceInput, outputs=ResourceOperationResult)
async def create_device(ctx: ActionContext, inputs: CreateDeviceInput) -> ResourceOperationResult:
    request = inputs.request
    spec = NetBoxInventory.resources
    assert spec is not None
    validate_operation(spec, request)
    if not inputs.config.allow_writes:
        raise ResourceError("permission_denied")
    if set(request.values) != set(_RELATED) or any(
        type(value) is not int or not 0 < value <= _MAX_BACKEND_ID
        for value in request.values.values()
    ):
        raise ResourceError("invalid_request")
    token = await _token(ctx, inputs.config)
    payload = {backend: request.values[field] for field, backend in _RELATED.items()}
    try:
        async with httpx.AsyncClient(
            base_url=inputs.config.endpoint, follow_redirects=False, trust_env=False, timeout=30
        ) as client:
            response = await client.post(
                "/api/dcim/devices/",
                json=payload,
                headers={"Authorization": f"Bearer {token}", "Accept": "application/json"},
            )
    except httpx.HTTPError:
        raise ResourceError("effect_unknown") from None
    if response.status_code == HTTPStatus.BAD_REQUEST:
        raise ResourceError("invalid_request")
    if response.status_code in (HTTPStatus.UNAUTHORIZED, HTTPStatus.FORBIDDEN):
        raise ResourceError("permission_denied")
    if response.status_code == HTTPStatus.CONFLICT:
        raise ResourceError("conflict")
    if response.status_code != HTTPStatus.CREATED:
        raise ResourceError("effect_unknown")
    try:
        resource = _object(response.json(), request.target.ref.source_id, _freshness(), token)
        if any(resource.attributes.get(field) != value for field, value in request.values.items()):
            raise ValueError("created device does not match request")
    except (ValueError, ResourceError):
        raise ResourceError("effect_unknown") from None
    return ResourceOperationResult(
        status="applied", resource=resource, changed_attributes=tuple(_RELATED)
    )

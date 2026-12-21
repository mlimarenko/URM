"""Realm-scoped client-credentials administration with observed mutation effects."""

from __future__ import annotations

import base64
import hashlib
import json
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from datetime import UTC, datetime
from http import HTTPStatus
from typing import Annotated, Any, Literal, Self
from urllib.parse import quote
from uuid import UUID

import httpx
from pydantic import (
    BaseModel,
    ConfigDict,
    Field,
    HttpUrl,
    SecretStr,
    ValidationError,
    model_validator,
)
from temporalio.exceptions import ApplicationError

from urm_worker.plugins import ActionContext, Capabilities, DirectoryProvider, SecretRef, action
from urm_worker.plugins.capabilities import MembershipWriteOutcome, MembershipWriteRequest
from urm_worker.plugins.resources import (
    ResourceActionInput,
    ResourceAttributeSpec,
    ResourceCollectionTarget,
    ResourceError,
    ResourceFreshness,
    ResourceGetRequest,
    ResourceListRequest,
    ResourceObject,
    ResourceObjectTarget,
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

type Identity = Annotated[str, Field(min_length=1, max_length=1024, pattern=r"^[^\x00-\x1f]+$")]
_PAGE_SIZE = 100
_MAX_PAGES = 1000
_RESOURCE_MAX_ID = 2048
_RESOURCE_MAX_CURSOR = 4096
_RESOURCE_MAX_DEPTH = 32
_RESOURCE_MAX_OFFSET = 1_000_000
_RESOURCE_FRAME_SIZE = 2
_SOURCES_MANAGE = "sources.manage"


def _fail(kind: str) -> ApplicationError:
    return ApplicationError(f"Keycloak {kind}", type=f"Keycloak{kind}", non_retryable=True)


class Model(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True, hide_input_in_errors=True)


class KeycloakConfig(Model):
    """Учётки, пароли, OTP, сессии, группы и роли выбранного realm."""

    model_config = ConfigDict(title="Keycloak")
    base_url: HttpUrl = Field(
        title="Адрес Keycloak", description="С префиксом /auth, если он настроен на сервере."
    )
    realm: Identity = Field(title="Realm")
    client_id: Identity = Field(title="Client ID сервисной учётки")
    client_secret_ref: SecretRef = Field(title="Секрет клиента")
    allow_writes: bool = Field(default=False, title="Разрешить изменения")
    sync_memberships: bool = Field(default=False, title="Синхронизировать членства")
    managed_group_ids: list[str] = Field(
        default_factory=list,
        title="Группы, исключительно управляемые URM",
        description="Требуются полная видимость членств и отсутствие внешних изменений членств.",
    )
    allow_insecure_http: bool = Field(
        default=False,
        title="Разрешить HTTP без TLS",
        description="Только для изолированного тестового стенда.",
    )
    timeout_seconds: float = Field(default=30.0, gt=0, le=120, title="Таймаут, секунд")

    @model_validator(mode="after")
    def endpoint(self) -> Self:
        try:
            if len(set(self.managed_group_ids)) != len(self.managed_group_ids) or any(
                str(UUID(value)) != value for value in self.managed_group_ids
            ):
                raise ValueError
        except ValueError:
            raise ValueError("managed_group_ids requires unique canonical UUIDs") from None
        url = self.base_url
        if (
            (url.scheme != "https" and not self.allow_insecure_http)
            or url.username
            or url.password
            or url.query is not None
            or url.fragment is not None
        ):
            raise ValueError("base_url requires HTTPS without credentials, query or fragment")
        _segment(self.realm)
        return self


def _segment(value: str) -> str:
    # Even encoded dot segments are normalized by HTTP clients/proxies.
    if value in {".", ".."} or any(char in value for char in ("%", "\\", "/")):
        raise _fail("InvalidIdentity")
    return quote(value, safe="")


class SourceIn(Model):
    source: KeycloakConfig = Field(title="Источник Keycloak")


class UserIn(SourceIn):
    user_id: Identity = Field(title="ID пользователя")


class FindUserIn(SourceIn):
    username: Identity = Field(title="Логин")


class ListUsersIn(SourceIn):
    search: str | None = Field(default=None, max_length=1024, title="Поиск")


class CreateUserIn(FindUserIn):
    email: str = Field(title="Почта")
    first_name: str = Field(title="Имя")
    last_name: str = Field(title="Фамилия")
    enabled: bool = Field(default=True, title="Учётная запись включена")


class ResourceCreateUserIn(ResourceActionInput):
    config: KeycloakConfig


class ResourceCreateGroupIn(ResourceActionInput):
    config: KeycloakConfig


class RootGroupValues(Model):
    name: Identity


class ResourceUpdateProfileIn(ResourceActionInput):
    config: KeycloakConfig


class EnabledIn(UserIn):
    enabled: bool = Field(title="Учётная запись включена")


class PasswordIn(UserIn):
    password: SecretStr = Field(title="Новый пароль")
    temporary: bool = Field(default=True, title="Потребовать смену при входе")


class GroupIn(UserIn):
    group_id: Identity = Field(title="ID группы Keycloak")


class RoleIn(UserIn):
    role_name: Identity = Field(title="Realm-роль")


class UserOut(Model):
    user_id: str
    username: str
    email: str | None
    first_name: str | None
    last_name: str | None
    enabled: bool
    required_actions: list[str]


class UsersOut(Model):
    users: list[UserOut]


class MutationOut(Model):
    user_id: str


class OtpOut(MutationOut):
    removed_count: int
    reconfigure_required: bool


class LogoutOut(MutationOut):
    remaining_sessions: int


class GroupOut(MutationOut):
    group_id: str
    present: bool


class RoleOut(MutationOut):
    role_name: str
    present: bool


_USER_EXAMPLE: dict[str, Any] = {
    "user_id": "example-id",
    "username": "example-user",
    "email": None,
    "first_name": None,
    "last_name": None,
    "enabled": True,
    "required_actions": [],
}
_MUTATION_EXAMPLE = {"user_id": "example-id"}
_ACTIONS = (
    "find_user",
    "get_user",
    "list_users",
    "resource_create_user",
    "resource_create_group",
    "resource_update_profile",
    "set_user_enabled",
    "reset_password",
    "reset_otp",
    "logout_sessions",
    "unlock_user",
    "join_group",
    "leave_group",
    "grant_realm_role",
    "revoke_realm_role",
)

_RESOURCE_FIELDS: dict[str, dict[str, Literal["string", "boolean"]]] = {
    "user": {
        "id": "string",
        "username": "string",
        "email": "string",
        "first_name": "string",
        "last_name": "string",
        "enabled": "boolean",
    },
    "group": {"id": "string", "name": "string", "path": "string", "membership_support": "string"},
}


class KeycloakProvider(DirectoryProvider):
    kind = "idp.keycloak"
    config_schema = KeycloakConfig

    resources = ResourceProviderSpec(
        version=1,
        probe=True,
        types=tuple(
            ResourceTypeSpec(
                name=kind,
                title=kind.title(),
                identity_attribute="id",
                read=ResourceReadCapabilities(list=True, get=True, search=True),
                attributes=tuple(
                    ResourceAttributeSpec(
                        name=name,
                        title=name,
                        value_type=typ,
                        mutation_class="ordinary"
                        if name in {"first_name", "last_name", "name"}
                        else "protected",
                        mutable=(kind == "user" and name != "id")
                        or (kind == "group" and name == "name"),
                    )
                    for name, typ in fields.items()
                ),
                operations=(
                    (
                        ResourceOperationSpec(
                            name="create",
                            action="keycloak.resource_create_user",
                            permission=_SOURCES_MANAGE,
                            target="collection",
                            effect="create",
                            idempotency="unsafe",
                            guarantee="create",
                            attributes=("username", "email", "first_name", "last_name", "enabled"),
                        ),
                        ResourceOperationSpec(
                            name="update_profile",
                            action="keycloak.resource_update_profile",
                            permission=_SOURCES_MANAGE,
                            target="object",
                            effect="write",
                            idempotency="unsafe",
                            guarantee="observed_precondition",
                            attributes=("first_name", "last_name"),
                        ),
                    )
                    if kind == "user"
                    else (
                        *(
                            ResourceOperationSpec(
                                name=name,
                                action=f"access.{name}",
                                permission="access.manage",
                                target="object",
                                effect="access",
                                idempotency="unsafe",
                                guarantee="access_owner",
                                managed_by="access",
                            )
                            for name in ("grant", "adopt", "renew", "revoke")
                        ),
                        ResourceOperationSpec(
                            name="create",
                            action="keycloak.resource_create_group",
                            permission=_SOURCES_MANAGE,
                            target="collection",
                            effect="create",
                            idempotency="unsafe",
                            guarantee="create",
                            attributes=("name",),
                        ),
                    )
                ),
            )
            for kind, fields in _RESOURCE_FIELDS.items()
        ),
    )

    async def resource_list(
        self, ctx: ActionContext, config: BaseModel, request: ResourceListRequest
    ) -> ResourcePage:
        return await _resource_list(ctx, _resource_config(config), request)

    async def resource_get(
        self, ctx: ActionContext, config: BaseModel, request: ResourceGetRequest
    ) -> ResourceObject:
        return await _resource_get(ctx, _resource_config(config), request)

    async def resource_probe(
        self, ctx: ActionContext, config: BaseModel, request: ResourceProbeRequest
    ) -> ResourceProbeResult:
        if not request.source_id:
            raise ResourceError("invalid_request")
        async with _resource_api(ctx, _resource_config(config)) as api:
            await api.obj("")
            return ResourceProbeResult(freshness=_freshness())

    def capabilities(self) -> Capabilities:
        return Capabilities(actions=tuple(f"keycloak.{name}" for name in _ACTIONS))

    async def membership_write(
        self, ctx: ActionContext, config: BaseModel, request: MembershipWriteRequest
    ) -> MembershipWriteOutcome:
        if not isinstance(config, KeycloakConfig):
            raise ResourceError("invalid_request")
        try:
            request = MembershipWriteRequest.model_validate(request.model_dump())
        except (ValidationError, AttributeError):
            raise ResourceError("invalid_request") from None
        if (
            not config.allow_writes
            or not config.sync_memberships
            or request.group_ref.external_id not in config.managed_group_ids
        ):
            raise ResourceError("permission_denied")
        user_id, group_id = request.member_ref.external_id, request.group_ref.external_id
        try:
            async with _api(ctx, config, write=True) as api:
                user = await api.obj(f"users/{user_id}")
                if user.get("id") != user_id:
                    raise _fail("InvalidResponse")
                if user.get("serviceAccountClientId") is not None:
                    raise _fail("Unsupported")
                if not isinstance(user.get("username"), str) or user["username"].startswith(
                    "service-account-"
                ):
                    raise _fail("Unsupported")
                group = await api.obj(f"groups/{group_id}")
                if group.get("id") != group_id:
                    raise _fail("InvalidResponse")
                path = f"users/{user_id}/groups"
                desired = request.kind == "apply"
                if await _direct_membership(api, user_id, group_id) == desired:
                    return MembershipWriteOutcome(changed=False)
                await api.request("PUT" if desired else "DELETE", f"{path}/{group_id}")
                if await _direct_membership(api, user_id, group_id) != desired:
                    raise _fail("EffectMismatch")
                return MembershipWriteOutcome(changed=True)
        except ApplicationError as error:
            if error.type == "KeycloakUnsupported":
                raise ResourceError("unsupported") from None
            raise _resource_write_failure(error) from None

    async def membership_snapshot(
        self, ctx: ActionContext, config: BaseModel
    ) -> tuple[list[dict[str, Any]], list[dict[str, Any]], list[tuple[str, str]]]:
        if not isinstance(config, KeycloakConfig) or not config.sync_memberships:
            raise ResourceError("permission_denied")
        async with _resource_api(ctx, config) as api:
            return await _membership_snapshot(api, config)


class _API:
    def __init__(self, client: httpx.AsyncClient, realm: str, sensitive: list[str]) -> None:
        self.client = client
        self.root = f"admin/realms/{_segment(realm)}/"
        self.sensitive = sensitive
        self.changed = False
        self.resource_reads = False

    async def request(
        self,
        method: str,
        path: str,
        *,
        body: object = None,
        params: dict[str, str | int] | None = None,
    ) -> httpx.Response:
        mutation = method != "GET"
        try:
            response = await self.client.request(method, self.root + path, json=body, params=params)
        except httpx.TimeoutException:
            if self.resource_reads:
                raise ResourceError("timeout") from None
            raise _fail("UncertainEffect" if mutation or self.changed else "Unavailable") from None
        except httpx.HTTPError:
            raise _fail("UncertainEffect" if mutation or self.changed else "Unavailable") from None
        self._check_status(response.status_code, mutation)
        self.changed |= mutation
        return response

    def _check_status(self, status: int, mutation: bool) -> None:
        if status not in {200, 201, 204}:
            if self.resource_reads and (
                status >= HTTPStatus.INTERNAL_SERVER_ERROR or status == HTTPStatus.TOO_MANY_REQUESTS
            ):
                raise ResourceError("unavailable")
            kind = {
                401: "AccessDenied",
                403: "AccessDenied",
                404: "NotFound",
                409: "Conflict",
                429: "RateLimited",
            }.get(status, "InvalidResponse")
            # A 5xx can follow an applied write. Never invite blind replay.
            if self.changed or (mutation and status >= HTTPStatus.INTERNAL_SERVER_ERROR):
                kind = "UncertainEffect"
            raise _fail(kind)

    def parsed(self, response: httpx.Response) -> Any:  # noqa: ANN401 — JSON boundary
        try:
            value = response.json()
            serialized = json.dumps(value, ensure_ascii=False)
            if any(secret and secret in serialized for secret in self.sensitive):
                raise ValueError
            return value
        except ValueError:
            raise _fail("InvalidResponse") from None

    async def obj(self, path: str) -> dict[str, Any]:
        value = self.parsed(await self.request("GET", path))
        if not isinstance(value, dict):
            raise _fail("InvalidResponse")
        return value

    async def pages(
        self,
        path: str,
        params: dict[str, str | int] | None = None,
    ) -> list[dict[str, Any]]:
        result: list[dict[str, Any]] = []
        seen: set[str] = set()
        for page in range(_MAX_PAGES):
            value = self.parsed(
                await self.request(
                    "GET",
                    path,
                    params={**(params or {}), "first": page * _PAGE_SIZE, "max": _PAGE_SIZE},
                )
            )
            if (
                not isinstance(value, list)
                or len(value) > _PAGE_SIZE
                or any(not isinstance(item, dict) for item in value)
            ):
                raise _fail("InvalidResponse")
            for item in value:
                identity = item.get("id")
                if not isinstance(identity, str) or identity in seen:
                    raise _fail("InvalidResponse")
                seen.add(identity)
            result.extend(value)
            if len(value) < _PAGE_SIZE:
                return result
        raise _fail("PaginationLimit")


@asynccontextmanager
async def _api(
    ctx: ActionContext, source: KeycloakConfig, *, write: bool = False, resource: bool = False
) -> AsyncIterator[_API]:
    if write and not source.allow_writes:
        raise _fail("ReadOnly")
    try:
        secret = (await ctx.secret(source.client_secret_ref)).get_secret_value()
    except Exception:
        raise _fail("SecretUnavailable") from None
    async with httpx.AsyncClient(
        base_url=str(source.base_url).rstrip("/") + "/",
        timeout=source.timeout_seconds,
        follow_redirects=False,
        trust_env=False,
    ) as client:
        token = await _authenticate(client, source, secret, resource)
        api = _API(client, source.realm, [secret, token])
        api.resource_reads = resource
        try:
            yield api
        except ApplicationError as error:
            if api.changed and error.type != "KeycloakUncertainEffect":
                raise _fail("UncertainEffect") from None
            raise


async def _authenticate(
    client: httpx.AsyncClient, source: KeycloakConfig, secret: str, resource: bool
) -> str:
    try:
        response = await client.post(
            f"realms/{_segment(source.realm)}/protocol/openid-connect/token",
            data={
                "grant_type": "client_credentials",
                "client_id": source.client_id,
                "client_secret": secret,
            },
        )
    except httpx.TimeoutException:
        if resource:
            raise ResourceError("timeout") from None
        raise _fail("Unavailable") from None
    except httpx.HTTPError:
        raise _fail("Unavailable") from None
    _check_auth_status(response.status_code, resource)
    try:
        payload = response.json()
        token = payload["access_token"]
        if (
            not isinstance(token, str)
            or not token
            or payload.get("token_type", "").lower() != "bearer"
        ):
            raise ValueError
        client.headers["Authorization"] = f"Bearer {token}"
    except (ValueError, KeyError, TypeError, AttributeError):
        raise _fail("InvalidResponse") from None
    return token


def _canonical_id(value: object) -> str:
    try:
        if not isinstance(value, str) or str(UUID(value)) != value:
            raise ValueError
    except ValueError:
        raise _fail("InvalidResponse") from None
    return value


async def _membership_snapshot(
    api: _API,
    config: KeycloakConfig,
) -> tuple[list[dict[str, Any]], list[dict[str, Any]], list[tuple[str, str]]]:
    user_count = await _resource_root_count(api, "user")
    root_count = await _resource_root_count(api, "group")
    raw_users = await api.pages("users", {"briefRepresentation": "false"})
    roots = await api.pages("groups", {"populateHierarchy": "false", "subGroupsCount": "true"})
    if len(raw_users) != user_count or len(roots) != root_count:
        raise _fail("InvalidResponse")
    groups: list[dict[str, Any]] = []
    group_ids: set[str] = set()
    pending = [(group, 0) for group in roots]
    while pending:
        group, depth = pending.pop()
        group_id = _canonical_id(group.get("id"))
        name, count = group.get("name"), group.get("subGroupCount")
        if (
            group_id in group_ids
            or not isinstance(name, str)
            or not name
            or type(count) is not int
            or count < 0
            or depth > _RESOURCE_MAX_DEPTH
        ):
            raise _fail("InvalidResponse")
        group_ids.add(group_id)
        groups.append(
            {
                "external_id": group_id,
                "name": name,
                "attributes": {
                    "membership_support": (
                        "keycloak_direct" if group_id in config.managed_group_ids else "unsupported"
                    )
                },
            }
        )
        children = await api.pages(f"groups/{group_id}/children", {"subGroupsCount": "true"})
        if len(children) != count:
            raise _fail("InvalidResponse")
        pending.extend((child, depth + 1) for child in children)
    if not set(config.managed_group_ids) <= group_ids:
        raise _fail("InvalidResponse")
    users: list[dict[str, Any]] = []
    pairs: list[tuple[str, str]] = []
    all_pairs: set[tuple[str, str]] = set()
    for raw in raw_users:
        user_id = _canonical_id(raw.get("id"))
        user = _user(raw)
        service = raw.get("serviceAccountClientId") is not None or user.username.startswith(
            "service-account-"
        )
        name = " ".join(part for part in (user.first_name, user.last_name) if part) or user.username
        if not service:
            users.append(
                {
                    "external_id": user_id,
                    "name": user.username,
                    "attributes": {
                        "login": user.username,
                        "mail": user.email,
                        "display_name": name,
                        "disabled": not user.enabled,
                    },
                }
            )
        memberships = await api.pages(f"users/{user_id}/groups")
        for membership in memberships:
            group_id = _canonical_id(membership.get("id"))
            if group_id not in group_ids:
                raise _fail("InvalidResponse")
            all_pairs.add((user_id, group_id))
            if not service:
                pairs.append((user_id, group_id))
    for group_id in config.managed_group_ids:
        members = {
            _canonical_id(item.get("id"))
            for item in await api.pages(
                f"groups/{group_id}/members", {"briefRepresentation": "false"}
            )
        }
        if members != {user_id for user_id, gid in all_pairs if gid == group_id}:
            raise _fail("InvalidResponse")
    return users, groups, pairs


async def _direct_membership(api: _API, user_id: str, group_id: str) -> bool:
    """Verify only the claimed pair: sibling grants may change either collection."""
    groups = {_canonical_id(item.get("id")) for item in await api.pages(f"users/{user_id}/groups")}
    members = {
        _canonical_id(item.get("id"))
        for item in await api.pages(f"groups/{group_id}/members", {"briefRepresentation": "false"})
    }
    if (group_id in groups) != (user_id in members):
        raise _fail("InvalidResponse")
    return group_id in groups


def _check_auth_status(status: int, resource: bool) -> None:
    if status == HTTPStatus.OK:
        return
    if resource and (
        status >= HTTPStatus.INTERNAL_SERVER_ERROR or status == HTTPStatus.TOO_MANY_REQUESTS
    ):
        raise ResourceError("unavailable")
    kind = {401: "AccessDenied", 403: "AccessDenied", 429: "RateLimited"}.get(
        status, "AuthenticationFailed"
    )
    raise _fail(kind)


def _resource_config(config: BaseModel) -> KeycloakConfig:
    if not isinstance(config, KeycloakConfig):
        raise ResourceError("invalid_request")
    return config


@asynccontextmanager
async def _resource_api(ctx: ActionContext, config: KeycloakConfig) -> AsyncIterator[_API]:
    try:
        async with _api(ctx, config, resource=True) as api:
            yield api
    except ApplicationError as error:
        code = {
            "KeycloakAccessDenied": "permission_denied",
            "KeycloakAuthenticationFailed": "permission_denied",
            "KeycloakNotFound": "not_found",
            "KeycloakUnavailable": "unavailable",
            "KeycloakRateLimited": "unavailable",
            "KeycloakSecretUnavailable": "invalid_secret",
            "KeycloakInvalidIdentity": "invalid_request",
        }.get(error.type or "")
        if code == "permission_denied":
            raise ResourceError("permission_denied") from None
        if code == "not_found":
            raise ResourceError("not_found") from None
        if code == "unavailable":
            raise ResourceError("unavailable") from None
        if code == "invalid_secret":
            raise ResourceError("invalid_secret") from None
        if code == "invalid_request":
            raise ResourceError("invalid_request") from None
        raise ResourceError("invalid_provider_response") from None


def _freshness() -> ResourceFreshness:
    return ResourceFreshness(origin="live", observed_at=datetime.now(UTC))


def _resource_object(
    source_id: UUID, kind: str, value: dict[str, Any], config: KeycloakConfig
) -> ResourceObject:
    fields = _RESOURCE_FIELDS[kind]
    identity = value.get("id")
    if not isinstance(identity, str) or not identity or len(identity) > _RESOURCE_MAX_ID:
        raise ResourceError("invalid_provider_response")
    attributes: dict[str, Any] = {}
    unavailable: list[str] = []
    for name, typ in fields.items():
        item = (
            ("keycloak_direct" if identity in config.managed_group_ids else "unsupported")
            if kind == "group" and name == "membership_support"
            else value.get({"first_name": "firstName", "last_name": "lastName"}.get(name, name))
        )
        if item is None and name != "id":
            unavailable.append(name)
        elif (typ == "string" and isinstance(item, str)) or (
            typ == "boolean" and type(item) is bool
        ):
            attributes[name] = item
        else:
            raise ResourceError("invalid_provider_response")
    return ResourceObject(
        ref=ResourceRef(source_id=source_id, resource_type=kind, external_id=identity),
        attributes=attributes,
        unavailable_fields=tuple(unavailable),
        freshness=_freshness(),
        supported_operations=("update_profile",) if kind == "user" else (),
    )


def _cursor_binding(config: KeycloakConfig, request: ResourceListRequest) -> str:
    raw = json.dumps(
        [
            str(request.source_id),
            request.resource_type,
            request.query,
            str(config.base_url),
            config.realm,
            sorted(config.managed_group_ids) if request.resource_type == "group" else None,
        ],
        ensure_ascii=True,
        separators=(",", ":"),
    )
    return hashlib.sha256(raw.encode()).hexdigest()


def _cursor_encode(binding: str, stack: list[list[Any]]) -> str:
    value = base64.urlsafe_b64encode(
        json.dumps([binding, stack], separators=(",", ":")).encode()
    ).decode()
    if len(value) > _RESOURCE_MAX_CURSOR:
        raise ResourceError("invalid_provider_response")
    return value


def _cursor_decode(cursor: str, binding: str) -> list[list[Any]]:
    try:
        data = json.loads(base64.b64decode(cursor, altchars=b"-_", validate=True))
        if not isinstance(data, list) or len(data) != _RESOURCE_FRAME_SIZE or data[0] != binding:
            raise ValueError
        stack = data[1]
        if not isinstance(stack, list) or not 1 <= len(stack) <= _RESOURCE_MAX_DEPTH + 1:
            raise ValueError
        for index, frame in enumerate(stack):
            if (
                not isinstance(frame, list)
                or len(frame) != _RESOURCE_FRAME_SIZE
                or (
                    frame[0] is not None
                    and (
                        not isinstance(frame[0], str)
                        or not frame[0]
                        or len(frame[0]) > _RESOURCE_MAX_ID
                    )
                )
                or type(frame[1]) is not int
                or not 0 <= frame[1] <= _RESOURCE_MAX_OFFSET
                or (index == 0) != (frame[0] is None)
            ):
                raise ValueError
            if frame[0] is not None:
                _segment(frame[0])
        return stack
    except (ValueError, TypeError, RecursionError, ApplicationError):
        raise ResourceError("invalid_cursor") from None


async def _resource_root_count(api: _API, kind: str) -> int:
    path = "groups/count" if kind == "group" else "users/count"
    params: dict[str, str | int] | None = {"top": "true"} if kind == "group" else None
    count = api.parsed(await api.request("GET", path, params=params))
    if kind == "group":
        if not isinstance(count, dict):
            raise ResourceError("invalid_provider_response")
        count = count.get("count")
    if type(count) is not int or count < 0:
        raise ResourceError("invalid_provider_response")
    return count


async def _resource_list_entry(
    api: _API, kind: str, parent: str | None, offset: int
) -> list[dict[str, Any]]:
    if kind == "user":
        path = "users"
    elif parent is None:
        path = "groups"
    else:
        path = f"groups/{_segment(parent)}/children"
    params: dict[str, str | int] = {"first": offset, "max": 1, "briefRepresentation": "true"}
    if kind == "group" and parent is None:
        params["populateHierarchy"] = "false"
    elif kind == "group":
        params["subGroupsCount"] = "false"
    value = api.parsed(await api.request("GET", path, params=params))
    if (
        not isinstance(value, list)
        or len(value) > 1
        or any(not isinstance(item, dict) for item in value)
    ):
        raise ResourceError("invalid_provider_response")
    return value


def _resource_advance(stack: list[list[Any]]) -> None:
    if stack[-1][1] >= _RESOURCE_MAX_OFFSET:
        raise ResourceError("invalid_provider_response")
    stack[-1][1] += 1


async def _resource_list(
    ctx: ActionContext, config: KeycloakConfig, request: ResourceListRequest
) -> ResourcePage:
    kind = request.resource_type
    if kind not in _RESOURCE_FIELDS:
        raise ResourceError("unsupported")
    binding = _cursor_binding(config, request)
    stack: list[list[Any]] = (
        _cursor_decode(request.cursor, binding) if request.cursor else [[None, 0]]
    )
    if kind == "user" and len(stack) != 1:
        raise ResourceError("invalid_cursor")
    items: list[ResourceObject] = []
    async with _resource_api(ctx, config) as api:
        # Count is one request in the per-page backend budget. ACL filtering
        # can leave holes after Keycloak applies first/max.
        root_count = await _resource_root_count(api, kind)
        budget = 199
        for _ in range(budget):
            if not stack or len(items) >= request.limit:
                break
            obj = await _resource_next(api, request, stack, root_count, config)
            if obj is not None and (
                request.query is None
                or any(
                    request.query.casefold() in v.casefold()
                    for v in obj.attributes.values()
                    if isinstance(v, str)
                )
            ):
                items.append(obj)
        freshness = _freshness()
    return ResourcePage(
        items=tuple(items),
        next_cursor=_cursor_encode(binding, stack) if stack else None,
        freshness=freshness,
    )


async def _resource_next(
    api: _API,
    request: ResourceListRequest,
    stack: list[list[Any]],
    root_count: int,
    config: KeycloakConfig,
) -> ResourceObject | None:
    kind = request.resource_type
    parent, offset = stack[-1]
    if parent is None and offset >= root_count:
        stack.pop()
        return None
    value = await _resource_list_entry(api, kind, parent, offset)
    if not value:
        if parent is None:
            _resource_advance(stack)
        else:
            stack.pop()
        return None
    obj = _resource_object(request.source_id, kind, value[0], config)
    _resource_advance(stack)
    if kind == "group":
        if len(stack) >= _RESOURCE_MAX_DEPTH + 1 or any(
            frame[0] == obj.ref.external_id for frame in stack
        ):
            raise ResourceError("invalid_provider_response")
        stack.append([obj.ref.external_id, 0])
    return obj


async def _resource_get(
    ctx: ActionContext, config: KeycloakConfig, request: ResourceGetRequest
) -> ResourceObject:
    ref = request.ref
    if ref.resource_type not in _RESOURCE_FIELDS:
        raise ResourceError("unsupported")
    async with _resource_api(ctx, config) as api:
        value = await api.obj(f"{ref.resource_type}s/{_segment(ref.external_id)}")
        obj = _resource_object(ref.source_id, ref.resource_type, value, config)
        if obj.ref != ref:
            raise ResourceError("invalid_provider_response")
        return obj


def _user(value: dict[str, Any]) -> UserOut:
    try:
        return UserOut(
            user_id=value["id"],
            username=value["username"],
            email=value.get("email"),
            first_name=value.get("firstName"),
            last_name=value.get("lastName"),
            enabled=value["enabled"],
            required_actions=value.get("requiredActions", []),
        )
    except (KeyError, ValidationError):
        raise _fail("InvalidResponse") from None


def _path(user_id: str) -> str:
    return f"users/{_segment(user_id)}"


async def _get(api: _API, user_id: str) -> dict[str, Any]:
    value = await api.obj(_path(user_id))
    if _user(value).user_id != user_id:
        raise _fail("InvalidResponse")
    return value


@action("keycloak.find_user", inputs=FindUserIn, outputs=UserOut, example_output=_USER_EXAMPLE)
async def find_user(ctx: ActionContext, inp: FindUserIn) -> UserOut:
    """Найти пользователя Keycloak по логину."""
    async with _api(ctx, inp.source) as api:
        users = await api.pages("users", {"username": inp.username, "exact": "true"})
        exact = [_user(user) for user in users if user.get("username") == inp.username]
        if not exact:
            raise _fail("NotFound")
        if len(exact) != 1:
            raise _fail("Conflict")
        return exact[0]


@action("keycloak.get_user", inputs=UserIn, outputs=UserOut, example_output=_USER_EXAMPLE)
async def get_user(ctx: ActionContext, inp: UserIn) -> UserOut:
    """Прочитать учётную запись Keycloak."""
    async with _api(ctx, inp.source) as api:
        return _user(await _get(api, inp.user_id))


@action("keycloak.list_users", inputs=ListUsersIn, outputs=UsersOut, example_output={"users": []})
async def list_users(ctx: ActionContext, inp: ListUsersIn) -> UsersOut:
    """Список пользователей Keycloak."""
    async with _api(ctx, inp.source) as api:
        return UsersOut(
            users=[
                _user(user)
                for user in await api.pages(
                    "users",
                    {"search": inp.search} if inp.search is not None else None,
                )
            ]
        )


async def _create_user(ctx: ActionContext, inp: CreateUserIn) -> UserOut:
    """Создать пользователя Keycloak."""
    async with _api(ctx, inp.source, write=True) as api:
        response = await api.request(
            "POST",
            "users",
            body={
                "username": inp.username,
                "email": inp.email,
                "firstName": inp.first_name,
                "lastName": inp.last_name,
                "enabled": inp.enabled,
            },
        )
        if response.status_code != HTTPStatus.CREATED:
            raise _fail("InvalidResponse")
        # Never follow Location: it is untrusted and may target another host.
        location = response.headers.get("Location", "")
        user_id = location.rsplit("/", 1)[-1]
        if not user_id or "?" in user_id or "#" in user_id:
            raise _fail("InvalidResponse")
        observed = _user(await _get(api, user_id))
        if (
            observed.username,
            observed.email,
            observed.first_name,
            observed.last_name,
            observed.enabled,
        ) != (
            inp.username,
            inp.email,
            inp.first_name,
            inp.last_name,
            inp.enabled,
        ):
            raise _fail("EffectMismatch")
        return observed


def _resource_write_failure(error: ApplicationError) -> ResourceError:
    if error.type == "KeycloakConflict":
        return ResourceError("conflict")
    if error.type in {"KeycloakAccessDenied", "KeycloakAuthenticationFailed", "KeycloakReadOnly"}:
        return ResourceError("permission_denied")
    if error.type == "KeycloakSecretUnavailable":
        return ResourceError("invalid_secret")
    if error.type in {"KeycloakUnavailable", "KeycloakRateLimited"}:
        return ResourceError("unavailable")
    if error.type == "KeycloakUncertainEffect":
        return ResourceError("effect_unknown")
    return ResourceError("invalid_provider_response")


@action(
    "keycloak.resource_create_user", inputs=ResourceCreateUserIn, outputs=ResourceOperationResult
)
async def resource_create_user(
    ctx: ActionContext, inp: ResourceCreateUserIn
) -> ResourceOperationResult:
    request = inp.request
    validate_operation(KeycloakProvider.resources, request)
    if (
        not isinstance(request.target, ResourceCollectionTarget)
        or request.target.ref.resource_type != "user"
    ):
        raise ResourceError("invalid_request")
    if request.preconditions.version is not None or request.preconditions.expectations:
        raise ResourceError("invalid_request")
    required = {"username", "email", "first_name", "last_name", "enabled"}
    if set(request.values) != required:
        raise ResourceError("invalid_request")
    if not inp.config.allow_writes:
        raise ResourceError("permission_denied")
    try:
        native = CreateUserIn.model_validate({"source": inp.config, **request.values})
    except ValidationError:
        raise ResourceError("invalid_request") from None
    try:
        observed = await _create_user(ctx, native)
    except ApplicationError as error:
        raise _resource_write_failure(error) from None
    try:
        resource = _resource_object(
            request.target.ref.source_id,
            "user",
            {
                "id": observed.user_id,
                "username": observed.username,
                "email": observed.email,
                "firstName": observed.first_name,
                "lastName": observed.last_name,
                "enabled": observed.enabled,
            },
            inp.config,
        )
        return ResourceOperationResult(
            status="applied", resource=resource, changed_attributes=tuple(sorted(required))
        )
    except Exception:
        raise ResourceError("effect_unknown") from None


@action(
    "keycloak.resource_create_group", inputs=ResourceCreateGroupIn, outputs=ResourceOperationResult
)
async def resource_create_group(
    ctx: ActionContext, inp: ResourceCreateGroupIn
) -> ResourceOperationResult:
    request = inp.request
    validate_operation(KeycloakProvider.resources, request)
    if (
        not isinstance(request.target, ResourceCollectionTarget)
        or request.target.ref.resource_type != "group"
    ):
        raise ResourceError("invalid_request")
    if (
        request.preconditions.version is not None
        or request.preconditions.expectations
        or set(request.values) != {"name"}
    ):
        raise ResourceError("invalid_request")
    if not inp.config.allow_writes:
        raise ResourceError("permission_denied")
    try:
        values = RootGroupValues.model_validate(request.values)
    except ValidationError:
        raise ResourceError("invalid_request") from None
    try:
        async with _api(ctx, inp.config, write=True) as api:
            response = await api.request("POST", "groups", body={"name": values.name})
            if response.status_code != HTTPStatus.CREATED:
                raise _fail("InvalidResponse")
            location = response.headers.get("Location", "")
            identity = location.rsplit("/", 1)[-1]
            if not identity or "?" in identity or "#" in identity:
                raise _fail("InvalidResponse")
            observed = await api.obj(f"groups/{_segment(identity)}")
            if observed.get("id") != identity or observed.get("name") != values.name:
                raise _fail("EffectMismatch")
    except ApplicationError as error:
        raise _resource_write_failure(error) from None
    try:
        resource = _resource_object(request.target.ref.source_id, "group", observed, inp.config)
        return ResourceOperationResult(
            status="applied", resource=resource, changed_attributes=("name",)
        )
    except Exception:
        raise ResourceError("effect_unknown") from None


async def _update(api: _API, user_id: str, changes: dict[str, Any]) -> UserOut:
    current = await _get(api, user_id)
    await api.request("PUT", _path(user_id), body={**current, **changes})
    observed = await _get(api, user_id)
    for key, value in changes.items():
        actual = observed.get(key)
        expected = value
        # Keycloak may reorder required actions; only their exact membership matters.
        if key == "requiredActions":
            actual, expected = set(actual or []), set(value)
        if actual != expected:
            raise _fail("EffectMismatch")
    return _user(observed)


@action(
    "keycloak.resource_update_profile",
    inputs=ResourceUpdateProfileIn,
    outputs=ResourceOperationResult,
)
async def resource_update_profile(
    ctx: ActionContext, inp: ResourceUpdateProfileIn
) -> ResourceOperationResult:
    request = inp.request
    validate_operation(KeycloakProvider.resources, request)
    if (
        not isinstance(request.target, ResourceObjectTarget)
        or request.target.ref.resource_type != "user"
        or request.operation != "update_profile"
    ):
        raise ResourceError("invalid_request")
    if not inp.config.allow_writes:
        raise ResourceError("permission_denied")
    changes = {
        {"first_name": "firstName", "last_name": "lastName"}[key]: value
        for key, value in request.values.items()
    }
    try:
        async with _api(ctx, inp.config, write=True) as api:
            identity = request.target.ref.external_id
            await api.request("PUT", _path(identity), body=changes)
            observed = await api.obj(_path(identity))
            if observed.get("id") != identity or any(
                observed.get(key) != value for key, value in changes.items()
            ):
                raise _fail("EffectMismatch")
    except ApplicationError as error:
        raise _resource_write_failure(error) from None
    try:
        resource = _resource_object(request.target.ref.source_id, "user", observed, inp.config)
        return ResourceOperationResult(
            status="applied", resource=resource, changed_attributes=tuple(sorted(request.values))
        )
    except Exception:
        raise ResourceError("effect_unknown") from None


@action(
    "keycloak.set_user_enabled", inputs=EnabledIn, outputs=UserOut, example_output=_USER_EXAMPLE
)
async def set_user_enabled(ctx: ActionContext, inp: EnabledIn) -> UserOut:
    """Включить или выключить учётную запись Keycloak."""
    async with _api(ctx, inp.source, write=True) as api:
        return await _update(api, inp.user_id, {"enabled": inp.enabled})


@action(
    "keycloak.reset_password",
    inputs=PasswordIn,
    outputs=MutationOut,
    example_output=_MUTATION_EXAMPLE,
)
async def reset_password(ctx: ActionContext, inp: PasswordIn) -> MutationOut:
    """Сбросить пароль Keycloak."""
    async with _api(ctx, inp.source, write=True) as api:
        password = inp.password.get_secret_value()
        api.sensitive.append(password)
        await api.request(
            "PUT",
            _path(inp.user_id) + "/reset-password",
            body={
                "type": "password",
                "value": password,
                "temporary": inp.temporary,
            },
        )
        return MutationOut(user_id=inp.user_id)


async def _credentials(api: _API, user_id: str) -> list[dict[str, Any]]:
    value = api.parsed(await api.request("GET", _path(user_id) + "/credentials"))
    if not isinstance(value, list) or any(
        not isinstance(item, dict)
        or not isinstance(item.get("id"), str)
        or not isinstance(item.get("type"), str)
        for item in value
    ):
        raise _fail("InvalidResponse")
    return value


@action(
    "keycloak.reset_otp",
    inputs=UserIn,
    outputs=OtpOut,
    example_output={**_MUTATION_EXAMPLE, "removed_count": 0, "reconfigure_required": True},
)
async def reset_otp(ctx: ActionContext, inp: UserIn) -> OtpOut:
    """Сбросить OTP и потребовать повторную настройку."""
    async with _api(ctx, inp.source, write=True) as api:
        current = _user(await _get(api, inp.user_id))
        if "CONFIGURE_TOTP" not in current.required_actions:
            await _update(
                api,
                inp.user_id,
                {
                    "requiredActions": [*current.required_actions, "CONFIGURE_TOTP"],
                },
            )
        credentials = await _credentials(api, inp.user_id)
        otp = [item for item in credentials if item["type"] == "otp"]
        for item in otp:
            await api.request("DELETE", _path(inp.user_id) + "/credentials/" + _segment(item["id"]))
        remaining = await _credentials(api, inp.user_id)
        observed = _user(await _get(api, inp.user_id))
        if (
            any(item["type"] == "otp" for item in remaining)
            or "CONFIGURE_TOTP" not in observed.required_actions
        ):
            raise _fail("EffectMismatch")
        return OtpOut(user_id=inp.user_id, removed_count=len(otp), reconfigure_required=True)


@action(
    "keycloak.logout_sessions",
    inputs=UserIn,
    outputs=LogoutOut,
    example_output={**_MUTATION_EXAMPLE, "remaining_sessions": 0},
)
async def logout_sessions(ctx: ActionContext, inp: UserIn) -> LogoutOut:
    """Завершить сессии пользователя Keycloak."""
    async with _api(ctx, inp.source, write=True) as api:
        await api.request("POST", _path(inp.user_id) + "/logout")
        sessions = api.parsed(await api.request("GET", _path(inp.user_id) + "/sessions"))
        if sessions != []:
            raise _fail("EffectMismatch")
        return LogoutOut(user_id=inp.user_id, remaining_sessions=0)


@action(
    "keycloak.unlock_user", inputs=UserIn, outputs=MutationOut, example_output=_MUTATION_EXAMPLE
)
async def unlock_user(ctx: ActionContext, inp: UserIn) -> MutationOut:
    """Снять блокировку Keycloak после неудачных входов."""
    async with _api(ctx, inp.source, write=True) as api:
        path = "attack-detection/brute-force/users/" + _segment(inp.user_id)
        await api.request("DELETE", path)
        status = await api.obj(path)
        if status.get("disabled") is not False or status.get("numFailures") != 0:
            raise _fail("EffectMismatch")
        return MutationOut(user_id=inp.user_id)


async def _group(ctx: ActionContext, inp: GroupIn, *, present: bool) -> GroupOut:
    try:
        group_id = str(UUID(inp.group_id))
    except ValueError:
        group_id = inp.group_id
    if group_id in inp.source.managed_group_ids:
        raise _fail("Unsupported")
    async with _api(ctx, inp.source, write=True) as api:
        path = _path(inp.user_id) + "/groups"
        await api.request("PUT" if present else "DELETE", path + "/" + _segment(inp.group_id))
        groups = await api.pages(path, {"briefRepresentation": "true"})
        observed = any(group["id"] == inp.group_id for group in groups)
        if observed != present:
            raise _fail("EffectMismatch")
        return GroupOut(user_id=inp.user_id, group_id=inp.group_id, present=observed)


@action(
    "keycloak.join_group",
    inputs=GroupIn,
    outputs=GroupOut,
    example_output={**_MUTATION_EXAMPLE, "group_id": "example-group", "present": True},
)
async def join_group(ctx: ActionContext, inp: GroupIn) -> GroupOut:
    """Добавить пользователя в группу Keycloak."""
    return await _group(ctx, inp, present=True)


@action(
    "keycloak.leave_group",
    inputs=GroupIn,
    outputs=GroupOut,
    example_output={**_MUTATION_EXAMPLE, "group_id": "example-group", "present": False},
)
async def leave_group(ctx: ActionContext, inp: GroupIn) -> GroupOut:
    """Убрать пользователя из группы Keycloak."""
    return await _group(ctx, inp, present=False)


async def _role(ctx: ActionContext, inp: RoleIn, *, present: bool) -> RoleOut:
    async with _api(ctx, inp.source, write=True) as api:
        role = await api.obj("roles/" + _segment(inp.role_name))
        if (
            role.get("name") != inp.role_name
            or not isinstance(role.get("id"), str)
            or role.get("clientRole", False) is not False
        ):
            raise _fail("InvalidResponse")
        path = _path(inp.user_id) + "/role-mappings/realm"
        await api.request("POST" if present else "DELETE", path, body=[role])
        # This endpoint is unpaginated by Keycloak contract; not /composite.
        roles = api.parsed(await api.request("GET", path))
        if not isinstance(roles, list) or any(
            not isinstance(item, dict) or not isinstance(item.get("id"), str) for item in roles
        ):
            raise _fail("InvalidResponse")
        observed = any(item["id"] == role["id"] for item in roles)
        if observed != present:
            raise _fail("EffectMismatch")
        return RoleOut(user_id=inp.user_id, role_name=inp.role_name, present=observed)


@action(
    "keycloak.grant_realm_role",
    inputs=RoleIn,
    outputs=RoleOut,
    example_output={**_MUTATION_EXAMPLE, "role_name": "example-role", "present": True},
)
async def grant_realm_role(ctx: ActionContext, inp: RoleIn) -> RoleOut:
    """Назначить realm-роль Keycloak."""
    return await _role(ctx, inp, present=True)


@action(
    "keycloak.revoke_realm_role",
    inputs=RoleIn,
    outputs=RoleOut,
    example_output={**_MUTATION_EXAMPLE, "role_name": "example-role", "present": False},
)
async def revoke_realm_role(ctx: ActionContext, inp: RoleIn) -> RoleOut:
    """Снять realm-роль Keycloak."""
    return await _role(ctx, inp, present=False)

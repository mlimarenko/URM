"""Direct organization binding tuples; no inherited-access or managed-grant claim."""

from __future__ import annotations

import asyncio
import re
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from typing import Annotated, Literal, Self

import httpx
from pydantic import BaseModel, ConfigDict, Field, model_validator

from urm_access_yandex_cloud.auth import (
    ACTION_TIMEOUT,
    OPERATIONS_URI,
    ORGANIZATION_URI,
    ROLES_URI,
    AmbiguousWriteError,
    Identity,
    YandexCloudError,
    access_token,
    parse,
    request,
)
from urm_worker.plugins import ActionContext, Capabilities, Provider, SecretRef, action

type RoleId = Annotated[
    str, Field(min_length=1, max_length=64, pattern=r"^[A-Za-z0-9_-][A-Za-z0-9_.-]*$")
]
type SubjectType = Literal["userAccount", "serviceAccount", "group", "invitee", "system"]
_PAGE_SIZE = 100
_MAX_PAGES = 1000
_OPERATION_POLLS = 30
_EXAMPLE = {
    "organization_id": "example-org",
    "subject_type": "userAccount",
    "subject_id": "example-user",
    "role_id": "example.role",
    "presence": "present",
}


class YandexCloudConfig(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    organization_id: Identity
    service_account_ref: SecretRef


class YandexCloudAccess(Provider):
    kind = "access.yandex_cloud"
    config_schema = YandexCloudConfig

    def capabilities(self) -> Capabilities:
        return Capabilities(
            actions=tuple(
                f"yandex_cloud.{name}"
                for name in (
                    "list_accounts",
                    "list_roles",
                    "list_bindings",
                    "get_binding",
                    "grant_role",
                    "revoke_role",
                )
            )
        )


class SourceIn(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    source: YandexCloudConfig


class BindingIn(SourceIn):
    subject_type: Literal["userAccount"]
    subject_id: Identity
    role_id: RoleId


class BindingOut(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    organization_id: Identity
    subject_type: SubjectType
    subject_id: Annotated[str, Field(min_length=1, max_length=100)]
    role_id: RoleId
    presence: Literal["present", "absent"]


class _Output(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)


class BindingsOut(_Output):
    bindings: list[BindingOut]


class AccountOut(_Output):
    subject_id: Identity
    subject_type: Literal["USER_ACCOUNT", "SERVICE_ACCOUNT", "GROUP", "INVITEE"]
    federation_id: Identity | None
    mutable: bool


class AccountsOut(_Output):
    accounts: list[AccountOut]


class RoleOut(_Output):
    role_id: RoleId


class RolesOut(_Output):
    roles: list[RoleOut]


class _Wire(BaseModel):
    # Ignore documented display claims/metadata, which must never reach exports.
    model_config = ConfigDict(strict=True)


class _Federation(_Wire):
    id: Identity | None = None

    @model_validator(mode="before")
    @classmethod
    def identified(cls, value: object) -> object:
        if isinstance(value, dict) and value and not value.get("id"):
            raise ValueError("Missing federation identity")
        return value

    @model_validator(mode="after")
    def valid(self) -> Self:
        if self.id is None and self.model_fields_set:
            raise ValueError("Malformed federation")
        return self


class _Claims(_Wire):
    sub: Identity
    sub_type: Literal["USER_ACCOUNT", "SERVICE_ACCOUNT", "GROUP", "INVITEE"] = Field(
        alias="subType"
    )
    federation: _Federation = Field(default_factory=_Federation)


class _User(_Wire):
    subject_claims: _Claims = Field(alias="subjectClaims")


class _Subject(_Wire):
    id: Annotated[str, Field(min_length=1, max_length=100)]
    type: SubjectType

    @model_validator(mode="after")
    def valid(self) -> Self:
        pattern = (
            r"(?:allAuthenticatedUsers|allUsers|group:(?:organization|federation|userpool):[A-Za-z0-9_-]+:users)"
            if self.type == "system"
            else r"[A-Za-z0-9_-]+"
        )
        if re.fullmatch(pattern, self.id) is None:
            raise ValueError("Invalid subject identity")
        return self


class _Binding(_Wire):
    role_id: RoleId = Field(alias="roleId")
    subject: _Subject


class _Role(_Wire):
    id: RoleId
    description: Annotated[str, Field(max_length=256)] = ""


class _Page(_Wire):
    next_page_token: Annotated[str, Field(max_length=2000)] = Field(
        default="", alias="nextPageToken"
    )


class _UsersPage(_Page):
    users: Annotated[list[_User], Field(max_length=_PAGE_SIZE)] = Field(default_factory=list)


class _RolesPage(_Page):
    roles: Annotated[list[_Role], Field(max_length=_PAGE_SIZE)] = Field(default_factory=list)


class _BindingsPage(_Page):
    access_bindings: Annotated[list[_Binding], Field(max_length=_PAGE_SIZE)] = Field(
        default_factory=list, alias="accessBindings"
    )


class _OperationError(_Wire):
    code: int = 0


class _Operation(_Wire):
    id: Identity
    done: bool = False
    error: _OperationError | None = None
    response: dict[str, object] | None = None

    @model_validator(mode="after")
    def valid(self) -> Self:
        if (
            (self.error is not None and self.response is not None)
            or (self.done and self.error is None and self.response is None)
            or (not self.done and self.response is not None)
        ):
            raise ValueError("Contradictory operation")
        if ("error" in self.model_fields_set and self.error is None) or (
            "response" in self.model_fields_set and self.response is None
        ):
            raise ValueError("Null operation result")
        return self


class _Organization:
    def __init__(self, client: httpx.AsyncClient, token: str, organization_id: str) -> None:
        self.client, self.token = client, token
        self.url = f"{ORGANIZATION_URI}{organization_id}"
        self.organization_id = organization_id

    async def read[T: BaseModel](
        self, url: str, model: type[T], params: dict[str, str | int] | None = None
    ) -> T:
        return parse(await request(self.client, url, token=self.token, params=params), model)

    async def pages[P: _Page](self, url: str, model: type[P]) -> AsyncIterator[P]:
        cursor = ""
        cursors: set[str] = set()
        for _ in range(_MAX_PAGES):
            page = await self.read(url, model, {"pageSize": _PAGE_SIZE, "pageToken": cursor})
            yield page
            if not page.next_page_token:
                return
            if page.next_page_token in cursors:
                raise YandexCloudError("Yandex pagination cycle")
            cursors.add(page.next_page_token)
            cursor = page.next_page_token
        raise YandexCloudError("Yandex pagination limit exceeded")

    async def accounts(self) -> list[AccountOut]:
        accounts: dict[str, AccountOut] = {}
        async for page in self.pages(f"{self.url}/users", _UsersPage):
            for user in page.users:
                claims = user.subject_claims
                if claims.sub in accounts:
                    raise YandexCloudError("Yandex duplicate account observation")
                accounts[claims.sub] = AccountOut(
                    subject_id=claims.sub,
                    subject_type=claims.sub_type,
                    federation_id=claims.federation.id,
                    mutable=claims.sub_type == "USER_ACCOUNT" and claims.federation.id is None,
                )
        return list(accounts.values())

    async def roles(self) -> list[RoleOut]:
        roles: dict[str, RoleOut] = {}
        async for page in self.pages(ROLES_URI, _RolesPage):
            for role in page.roles:
                if role.id in roles:
                    raise YandexCloudError("Yandex duplicate role observation")
                roles[role.id] = RoleOut(role_id=role.id)
        return list(roles.values())

    async def bindings(self) -> list[BindingOut]:
        bindings: dict[tuple[str, str, str], BindingOut] = {}
        async for page in self.pages(f"{self.url}:listAccessBindings", _BindingsPage):
            for binding in page.access_bindings:
                key = (binding.subject.type, binding.subject.id, binding.role_id)
                if key in bindings:
                    raise YandexCloudError("Yandex duplicate binding observation")
                bindings[key] = BindingOut(
                    organization_id=self.organization_id,
                    subject_type=binding.subject.type,
                    subject_id=binding.subject.id,
                    role_id=binding.role_id,
                    presence="present",
                )
        return list(bindings.values())

    async def observe(self, inp: BindingIn) -> BindingOut:
        return next(
            (
                binding
                for binding in await self.bindings()
                if (binding.subject_type, binding.subject_id, binding.role_id)
                == (inp.subject_type, inp.subject_id, inp.role_id)
            ),
            BindingOut(
                organization_id=self.organization_id,
                subject_type=inp.subject_type,
                subject_id=inp.subject_id,
                role_id=inp.role_id,
                presence="absent",
            ),
        )

    async def eligible(self, inp: BindingIn) -> None:
        account = next((a for a in await self.accounts() if a.subject_id == inp.subject_id), None)
        if account is None or not account.mutable:
            raise YandexCloudError(
                "Yandex requires a non-federated USER_ACCOUNT organization member"
            )
        role = await self.read(f"{ROLES_URI}/{inp.role_id}", _Role)
        if role.id != inp.role_id:
            raise YandexCloudError("Yandex role identity mismatch")

    async def complete(self, operation: _Operation) -> None:
        operation_id = operation.id
        # Evaluate the POST result and every GET, including the final allowed poll.
        for polls in range(_OPERATION_POLLS + 1):
            if operation.error is not None:
                raise YandexCloudError("Yandex operation failed")
            if operation.done:
                return
            if polls == _OPERATION_POLLS:
                break
            # Yield between reads of this known operation; never repeat a delta POST.
            await asyncio.sleep(1)
            operation = await self.read(f"{OPERATIONS_URI}{operation_id}", _Operation)
            if operation.id != operation_id:
                raise YandexCloudError("Yandex operation identity mismatch")
        raise YandexCloudError("Yandex operation pending; observe before retry")

    async def change(self, inp: BindingIn, desired: Literal["present", "absent"]) -> BindingOut:
        await self.eligible(inp)
        observed = await self.observe(inp)
        if observed.presence == desired:
            return observed
        body: dict[str, object] = {
            "accessBindingDeltas": [
                {
                    "action": "ADD" if desired == "present" else "REMOVE",
                    "accessBinding": {
                        "roleId": inp.role_id,
                        "subject": {"id": inp.subject_id, "type": inp.subject_type},
                    },
                }
            ]
        }
        try:
            response = await request(
                self.client,
                f"{self.url}:updateAccessBindings",
                token=self.token,
                body=body,
            )
        except AmbiguousWriteError:
            # Lost reply/conflict is success only when a complete fresh read converges.
            pass
        else:
            await self.complete(parse(response, _Operation))
        observed = await self.observe(inp)
        if observed.presence != desired:
            raise YandexCloudError("Yandex binding did not converge; observe before retry")
        return observed


@asynccontextmanager
async def _organization(
    ctx: ActionContext, source: YandexCloudConfig
) -> AsyncIterator[_Organization]:
    try:
        async with asyncio.timeout(ACTION_TIMEOUT):
            secret = await ctx.secret(source.service_account_ref)
            async with httpx.AsyncClient(
                timeout=15, follow_redirects=False, headers={"Accept": "application/json"}
            ) as client:
                yield _Organization(
                    client, await access_token(client, secret), source.organization_id
                )
    except TimeoutError:
        raise YandexCloudError("Yandex action deadline exceeded; observe before retry") from None


@action(
    "yandex_cloud.list_accounts",
    inputs=SourceIn,
    outputs=AccountsOut,
    example_output={
        "accounts": [
            {
                "subject_id": "example-user",
                "subject_type": "USER_ACCOUNT",
                "federation_id": None,
                "mutable": True,
            }
        ]
    },
)
async def list_accounts(ctx: ActionContext, inp: SourceIn) -> AccountsOut:
    async with _organization(ctx, inp.source) as org:
        return AccountsOut(accounts=await org.accounts())


@action(
    "yandex_cloud.list_roles",
    inputs=SourceIn,
    outputs=RolesOut,
    example_output={"roles": [{"role_id": "example.role"}]},
)
async def list_roles(ctx: ActionContext, inp: SourceIn) -> RolesOut:
    async with _organization(ctx, inp.source) as org:
        return RolesOut(roles=await org.roles())


@action(
    "yandex_cloud.list_bindings",
    inputs=SourceIn,
    outputs=BindingsOut,
    example_output={"bindings": [_EXAMPLE]},
)
async def list_bindings(ctx: ActionContext, inp: SourceIn) -> BindingsOut:
    async with _organization(ctx, inp.source) as org:
        return BindingsOut(bindings=await org.bindings())


@action("yandex_cloud.get_binding", inputs=BindingIn, outputs=BindingOut, example_output=_EXAMPLE)
async def get_binding(ctx: ActionContext, inp: BindingIn) -> BindingOut:
    async with _organization(ctx, inp.source) as org:
        return await org.observe(inp)


@action("yandex_cloud.grant_role", inputs=BindingIn, outputs=BindingOut, example_output=_EXAMPLE)
async def grant_role(ctx: ActionContext, inp: BindingIn) -> BindingOut:
    async with _organization(ctx, inp.source) as org:
        return await org.change(inp, "present")


@action(
    "yandex_cloud.revoke_role",
    inputs=BindingIn,
    outputs=BindingOut,
    example_output={**_EXAMPLE, "presence": "absent"},
)
async def revoke_role(ctx: ActionContext, inp: BindingIn) -> BindingOut:
    async with _organization(ctx, inp.source) as org:
        return await org.change(inp, "absent")

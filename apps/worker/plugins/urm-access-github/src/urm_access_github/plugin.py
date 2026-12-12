"""Worked REST provider: secret references, typed actions and observed effects.

GitHub REST organization members/memberships API (version 2022-11-28).
An invitation is ``pending``, not an assumed active grant. Mutations are followed
by a membership read; retries ensure the requested state. List pagination uses
local page numbers, never a server-provided URL that could receive the token.
"""

from __future__ import annotations

from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from http import HTTPStatus
from typing import Annotated, Literal, Self

import httpx
from pydantic import (
    BaseModel,
    ConfigDict,
    Field,
    HttpUrl,
    TypeAdapter,
    ValidationError,
    model_validator,
)

from urm_worker.plugins import ActionContext, Capabilities, Provider, SecretRef, action

type Role = Literal["admin", "member"]
type Identity = Annotated[
    str, Field(min_length=1, max_length=100, pattern=r"^[A-Za-z0-9][A-Za-z0-9-]*$")
]
_PAGE_SIZE = 100


class GitHubAccessError(RuntimeError):
    """GitHub transport, protocol or effect verification failed (no response body)."""


class GitHubConfig(BaseModel):
    model_config = ConfigDict(extra="forbid")

    base_url: HttpUrl = Field(default=HttpUrl("https://api.github.com"), title="GitHub API URL")
    token_ref: SecretRef = Field(title="Token secret reference")
    organization: Identity = Field(title="Organization")

    @model_validator(mode="after")
    def secure_endpoint(self) -> Self:
        # Bearer credentials must not travel over HTTP or be embedded in URLs/logs.
        url = self.base_url
        if url.scheme != "https" or url.username or url.password or url.query or url.fragment:
            raise ValueError("base_url must be HTTPS without credentials, query or fragment")
        return self


class GitHubAccess(Provider):
    kind = "access.github"
    config_schema = GitHubConfig

    def capabilities(self) -> Capabilities:
        return Capabilities(
            actions=(
                "github.list_members",
                "github.get_membership",
                "github.grant_membership",
                "github.revoke_membership",
            )
        )


class GitHubIn(BaseModel):
    model_config = ConfigDict(extra="forbid")
    source: GitHubConfig
    organization: Identity | None = Field(
        default=None, description="Explicit target; otherwise the configured organization"
    )

    def target(self) -> GitHubConfig:
        return (
            self.source.model_copy(update={"organization": self.organization})
            if self.organization
            else self.source
        )


class ListMembersIn(GitHubIn):
    role: Role | None = None


class MembershipIn(GitHubIn):
    username: Identity


class GrantMembershipIn(MembershipIn):
    role: Role


class MembershipOut(BaseModel):
    model_config = ConfigDict(extra="forbid")
    login: Identity
    role: Role | None
    state: Literal["active", "pending", "absent"]


class MembersOut(BaseModel):
    model_config = ConfigDict(extra="forbid")
    members: list[MembershipOut]


class RevokeMembershipOut(BaseModel):
    model_config = ConfigDict(extra="forbid")
    login: Identity
    state: Literal["absent"]


class _MemberResponse(BaseModel):
    login: Identity


class _MembershipResponse(BaseModel):
    role: Role
    state: Literal["active", "pending"]
    user: _MemberResponse


@asynccontextmanager
async def _client(ctx: ActionContext, source: GitHubConfig) -> AsyncIterator[httpx.AsyncClient]:
    token = await ctx.secret(source.token_ref)
    async with httpx.AsyncClient(
        base_url=str(source.base_url).rstrip("/") + "/",
        headers={
            "Authorization": f"Bearer {token.get_secret_value()}",
            "Accept": "application/vnd.github+json",
            "X-GitHub-Api-Version": "2022-11-28",
        },
        timeout=30,
        follow_redirects=False,
    ) as client:
        yield client


async def _request(  # noqa: PLR0913 — HTTP request fields plus explicit accepted status contract
    client: httpx.AsyncClient,
    method: str,
    path: str,
    expected: tuple[HTTPStatus, ...],
    *,
    params: dict[str, str | int] | None = None,
    body: dict[str, str] | None = None,
) -> httpx.Response:
    try:
        response = await client.request(method, path, params=params, json=body)
    except httpx.HTTPError:
        # Exceptions can contain URLs/headers; never copy them into persisted history.
        raise GitHubAccessError("GitHub request failed") from None
    if response.status_code not in expected:
        raise GitHubAccessError(f"GitHub unexpected HTTP status {response.status_code}")
    # An untrusted response must not echo the bearer token into typed outputs/errors.
    token = client.headers["Authorization"].removeprefix("Bearer ")
    if token and token in response.text:
        raise GitHubAccessError("GitHub response contains credential material")
    return response


def _membership_path(source: GitHubConfig, username: str) -> str:
    return f"orgs/{source.organization}/memberships/{username}"


async def _observe(client: httpx.AsyncClient, source: GitHubConfig, username: str) -> MembershipOut:
    response = await _request(
        client, "GET", _membership_path(source, username), (HTTPStatus.OK, HTTPStatus.NOT_FOUND)
    )
    if response.status_code == HTTPStatus.NOT_FOUND:
        return MembershipOut(login=username, role=None, state="absent")
    try:
        observed = _MembershipResponse.model_validate_json(response.content)
    except ValidationError:
        raise GitHubAccessError("GitHub invalid membership response") from None
    if observed.user.login.lower() != username.lower():
        raise GitHubAccessError("GitHub membership response has a different identity")
    return MembershipOut(login=observed.user.login, role=observed.role, state=observed.state)


@action(
    "github.list_members",
    inputs=ListMembersIn,
    outputs=MembersOut,
    example_output={"members": [{"login": "example-user", "role": "member", "state": "active"}]},
)
async def list_members(ctx: ActionContext, inp: ListMembersIn) -> MembersOut:
    source = inp.target()
    members: list[MembershipOut] = []
    async with _client(ctx, inp.source) as client:
        page = 1
        while True:
            response = await _request(
                client,
                "GET",
                f"orgs/{source.organization}/members",
                (HTTPStatus.OK,),
                params={
                    "role": inp.role or "all",
                    "per_page": _PAGE_SIZE,
                    "page": page,
                },
            )
            try:
                entries = TypeAdapter(list[_MemberResponse]).validate_json(response.content)
            except ValidationError:
                raise GitHubAccessError("GitHub invalid members response") from None
            for entry in entries:
                observed = await _observe(client, source, entry.login)
                # Membership can disappear or change role between the two REST reads.
                if observed.state == "active" and (inp.role is None or observed.role == inp.role):
                    members.append(observed)
            if len(entries) < _PAGE_SIZE:
                break
            page += 1
    return MembersOut(members=members)


@action(
    "github.get_membership",
    inputs=MembershipIn,
    outputs=MembershipOut,
    example_output={"login": "example-user", "role": "member", "state": "active"},
)
async def get_membership(ctx: ActionContext, inp: MembershipIn) -> MembershipOut:
    async with _client(ctx, inp.source) as client:
        return await _observe(client, inp.target(), inp.username)


@action(
    "github.grant_membership",
    inputs=GrantMembershipIn,
    outputs=MembershipOut,
    example_output={"login": "example-user", "role": "member", "state": "pending"},
)
async def grant_membership(ctx: ActionContext, inp: GrantMembershipIn) -> MembershipOut:
    source = inp.target()
    async with _client(ctx, inp.source) as client:
        observed = await _observe(client, source, inp.username)
        if observed.state != "absent" and observed.role == inp.role:
            return observed
        await _request(
            client,
            "PUT",
            _membership_path(source, inp.username),
            (HTTPStatus.OK,),
            body={"role": inp.role},
        )
        observed = await _observe(client, source, inp.username)
        if observed.state == "absent" or observed.role != inp.role:
            raise GitHubAccessError("GitHub grant not observed")
        return observed


@action(
    "github.revoke_membership",
    inputs=MembershipIn,
    outputs=RevokeMembershipOut,
    example_output={"login": "example-user", "state": "absent"},
)
async def revoke_membership(ctx: ActionContext, inp: MembershipIn) -> RevokeMembershipOut:
    source = inp.target()
    async with _client(ctx, inp.source) as client:
        await _request(
            client,
            "DELETE",
            _membership_path(source, inp.username),
            (HTTPStatus.NO_CONTENT, HTTPStatus.NOT_FOUND),
        )
        observed = await _observe(client, source, inp.username)
        if observed.state != "absent":
            raise GitHubAccessError("GitHub revoke not observed")
        return RevokeMembershipOut(login=inp.username, state="absent")

"""Observed team associations, not organization provisioning or licensed access."""

from __future__ import annotations

from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from http import HTTPStatus
from typing import Annotated, Literal

import httpx
from pydantic import BaseModel, ConfigDict, Field, ValidationError

from urm_worker.plugins import ActionContext, Capabilities, Provider, SecretRef, action

type Identity = Annotated[str, Field(min_length=1, max_length=100, pattern=r"^[A-Za-z0-9_-]+$")]
type Role = Literal["member", "admin"]
type ObservedRole = Literal["member", "admin", "non_team"]
_PAGE_LIMIT = 100
_MAX_PAGES = 1000
# Representative simulation payload, not an observation of the requested identity or role.
_EXAMPLE_MEMBERSHIP = {
    "team_id": "example-team",
    "member_id": "example-user",
    "role": "member",
    "presence": "present",
}


class MiroAccessError(RuntimeError):
    """Sanitized transport, protocol or convergence failure."""


class MiroConfig(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    org_id: Identity
    token_ref: SecretRef


class MiroAccess(Provider):
    kind = "access.miro"
    config_schema = MiroConfig

    def capabilities(self) -> Capabilities:
        return Capabilities(
            actions=(
                "miro.list_team_members",
                "miro.get_team_membership",
                "miro.grant_team_membership",
                "miro.revoke_team_membership",
            )
        )


class TeamIn(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    source: MiroConfig
    team_id: Identity


class MembershipIn(TeamIn):
    member_id: Identity


class GrantMembershipIn(MembershipIn):
    role: Role


class MembershipOut(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    member_id: Identity
    team_id: Identity
    role: ObservedRole | None
    presence: Literal["present", "absent"]


class MembersOut(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    members: list[MembershipOut]


class _TeamMember(BaseModel):
    # Vendor metadata is deliberately not copied to outputs or errors.
    model_config = ConfigDict(strict=True)
    id: Identity
    team_id: Identity = Field(alias="teamId")
    role: ObservedRole


class _Page(BaseModel):
    model_config = ConfigDict(strict=True)
    data: list[_TeamMember]
    size: Annotated[int, Field(ge=0, le=_PAGE_LIMIT)]
    limit: Annotated[int, Field(ge=1, le=_PAGE_LIMIT)]
    cursor: Annotated[str, Field(max_length=4096)] = ""


class _OrganizationMember(BaseModel):
    model_config = ConfigDict(strict=True)
    id: Identity
    email: Annotated[str, Field(min_length=3, max_length=254, pattern=r"^[^\s@]+@[^\s@]+$")]
    active: bool
    license: Literal[
        "advanced",
        "standard",
        "basic",
        "full",
        "occasional",
        "free",
        "free_restricted",
        "full_trial",
        "unknown",
    ]
    role: Literal[
        "organization_internal_admin",
        "organization_internal_user",
        "organization_external_user",
        "organization_team_guest_user",
        "unknown",
    ]


@asynccontextmanager
async def _client(ctx: ActionContext, source: MiroConfig) -> AsyncIterator[httpx.AsyncClient]:
    token = (await ctx.secret(source.token_ref)).get_secret_value()
    if not token or not token.isascii() or not token.isprintable() or " " in token:
        raise MiroAccessError("Miro invalid credential format")
    async with httpx.AsyncClient(
        base_url="https://api.miro.com/v2/",
        headers={"Authorization": f"Bearer {token}", "Accept": "application/json"},
        timeout=30,
        follow_redirects=False,
    ) as client:
        yield client


async def _request(
    client: httpx.AsyncClient,
    request: httpx.Request,
    expected: tuple[int, ...],
) -> httpx.Response:
    try:
        response = await client.send(request)
    except httpx.TimeoutException:
        raise MiroAccessError("Miro request timeout; observe before retry") from None
    except httpx.HTTPError:
        raise MiroAccessError("Miro transport failure; observe before retry") from None
    if response.status_code not in expected:
        category = {
            401: "authentication",
            403: "authorization",
            404: "inaccessible resource",
            409: "conflict",
            429: "rate limit",
        }.get(
            response.status_code,
            "server" if response.status_code >= HTTPStatus.INTERNAL_SERVER_ERROR else "protocol",
        )
        raise MiroAccessError(f"Miro {category} failure (HTTP {response.status_code})")
    token = client.headers["Authorization"].removeprefix("Bearer ")
    if token in response.text:
        raise MiroAccessError("Miro response contains credential material")
    return response


def _path(inp: TeamIn) -> str:
    return f"orgs/{inp.source.org_id}/teams/{inp.team_id}/members"


def _member(response: httpx.Response, inp: MembershipIn) -> None:
    try:
        member = _TeamMember.model_validate_json(response.content)
    except ValidationError:
        raise MiroAccessError("Miro invalid member response") from None
    if member.id != inp.member_id or member.team_id != inp.team_id:
        raise MiroAccessError("Miro member identity mismatch")


def _append_members(members: dict[str, MembershipOut], page: _Page, team_id: str) -> None:
    for member in page.data:
        if member.team_id != team_id:
            raise MiroAccessError("Miro team identity mismatch")
        observed = MembershipOut(
            member_id=member.id,
            team_id=member.team_id,
            role=member.role,
            presence="present",
        )
        if member.id in members and members[member.id] != observed:
            raise MiroAccessError("Miro conflicting duplicate member")
        members[member.id] = observed


async def _members(client: httpx.AsyncClient, inp: TeamIn) -> list[MembershipOut]:
    members: dict[str, MembershipOut] = {}
    cursors: set[str] = set()
    cursor = ""
    for _ in range(_MAX_PAGES):
        params: dict[str, str | int] = {"limit": _PAGE_LIMIT}
        if cursor:
            params["cursor"] = cursor
        request = client.build_request("GET", _path(inp), params=params)
        response = await _request(client, request, (200,))
        try:
            page = _Page.model_validate_json(response.content)
        except ValidationError:
            raise MiroAccessError("Miro invalid page response") from None
        if page.size != len(page.data) or page.size > page.limit:
            raise MiroAccessError("Miro inconsistent page size")
        previous_size = len(members)
        _append_members(members, page, inp.team_id)
        if not page.cursor:
            return list(members.values())
        if page.cursor in cursors or len(members) == previous_size:
            raise MiroAccessError("Miro pagination made no progress")
        cursors.add(page.cursor)
        cursor = page.cursor
    raise MiroAccessError("Miro pagination limit exceeded")


async def _observe(client: httpx.AsyncClient, inp: MembershipIn) -> MembershipOut:
    return next(
        (member for member in await _members(client, inp) if member.member_id == inp.member_id),
        MembershipOut(member_id=inp.member_id, team_id=inp.team_id, role=None, presence="absent"),
    )


@action(
    "miro.list_team_members",
    inputs=TeamIn,
    outputs=MembersOut,
    example_output={"members": [_EXAMPLE_MEMBERSHIP]},
)
async def list_team_members(ctx: ActionContext, inp: TeamIn) -> MembersOut:
    """List the complete observed team association collection."""
    async with _client(ctx, inp.source) as client:
        return MembersOut(members=await _members(client, inp))


@action(
    "miro.get_team_membership",
    inputs=MembershipIn,
    outputs=MembershipOut,
    example_output=_EXAMPLE_MEMBERSHIP,
)
async def get_team_membership(ctx: ActionContext, inp: MembershipIn) -> MembershipOut:
    """Observe association presence; inaccessible resources are errors, not absence."""
    async with _client(ctx, inp.source) as client:
        return await _observe(client, inp)


@action(
    "miro.grant_team_membership",
    inputs=GrantMembershipIn,
    outputs=MembershipOut,
    example_output=_EXAMPLE_MEMBERSHIP,
)
async def grant_team_membership(ctx: ActionContext, inp: GrantMembershipIn) -> MembershipOut:
    """Ensure member/admin association for an existing organization user."""
    async with _client(ctx, inp.source) as client:
        observed = await _observe(client, inp)
        if observed.role == inp.role:
            return observed
        if observed.presence == "present":
            response = await _request(
                client,
                client.build_request(
                    "PATCH", f"{_path(inp)}/{inp.member_id}", json={"role": inp.role}
                ),
                (200, 409),
            )
        else:
            response = await _request(
                client,
                client.build_request("GET", f"orgs/{inp.source.org_id}/members/{inp.member_id}"),
                (200,),
            )
            try:
                organization_member = _OrganizationMember.model_validate_json(response.content)
            except ValidationError:
                raise MiroAccessError("Miro invalid organization member response") from None
            if organization_member.id != inp.member_id:
                raise MiroAccessError("Miro organization member identity mismatch")
            response = await _request(
                client,
                client.build_request(
                    "POST", _path(inp), json={"email": organization_member.email, "role": inp.role}
                ),
                (201, 409),
            )
        if response.status_code != HTTPStatus.CONFLICT:
            _member(response, inp)
        observed = await _observe(client, inp)
        if observed.presence != "present" or observed.role != inp.role:
            raise MiroAccessError("Miro grant did not converge")
        return observed


@action(
    "miro.revoke_team_membership",
    inputs=MembershipIn,
    outputs=MembershipOut,
    example_output={**_EXAMPLE_MEMBERSHIP, "role": None, "presence": "absent"},
)
async def revoke_team_membership(ctx: ActionContext, inp: MembershipIn) -> MembershipOut:
    """Remove only the team association, then verify absence; never delete an account."""
    async with _client(ctx, inp.source) as client:
        observed = await _observe(client, inp)
        if observed.presence == "absent":
            return observed
        request = client.build_request("DELETE", f"{_path(inp)}/{inp.member_id}")
        await _request(client, request, (204,))
        observed = await _observe(client, inp)
        if observed.presence != "absent":
            raise MiroAccessError("Miro revoke did not converge")
        return observed

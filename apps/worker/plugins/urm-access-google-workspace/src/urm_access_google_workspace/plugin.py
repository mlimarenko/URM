"""Observed direct membership; no account, license or inherited-rights mutation."""

from __future__ import annotations

from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from http import HTTPStatus
from typing import Annotated, Literal, Self

import httpx
from google.oauth2.service_account import Credentials
from pydantic import BaseModel, ConfigDict, Field, ValidationError, model_validator

from urm_access_google_workspace.auth import (
    GoogleWorkspaceError,
    access_token,
    delegated_credentials,
)
from urm_worker.plugins import ActionContext, Capabilities, Provider, SecretRef, action

type Identity = Annotated[str, Field(min_length=1, max_length=128, pattern=r"^[A-Za-z0-9_-]+$")]
type Email = Annotated[str, Field(min_length=3, max_length=254, pattern=r"^[^\s@/]+@[^\s@/]+$")]
type Domain = Annotated[
    str,
    Field(
        max_length=253,
        pattern=r"^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?)+$",
    ),
]
type Role = Literal["OWNER", "MANAGER", "MEMBER"]
type MemberType = Literal["USER", "GROUP", "CUSTOMER", "EXTERNAL"]
_BASE_URL = "https://admin.googleapis.com/admin/directory/v1/"
_PAGE_SIZE = 200
_MAX_PAGES = 1000
# Representative simulation payload, not an observation of the requested identity or role.
_EXAMPLE_MEMBERSHIP = {
    "group_id": "example-group",
    "member_id": "example-user",
    "type": "USER",
    "role": "MEMBER",
    "presence": "present",
}


class GoogleWorkspaceConfig(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    domain: Domain
    delegated_admin: Email
    service_account_ref: SecretRef

    @model_validator(mode="after")
    def same_domain_admin(self) -> Self:
        if self.delegated_admin.rsplit("@", 1)[1].lower() != self.domain:
            raise ValueError("delegated_admin must belong to the configured domain")
        return self


class GoogleWorkspaceAccess(Provider):
    kind = "access.google_workspace"
    config_schema = GoogleWorkspaceConfig

    def capabilities(self) -> Capabilities:
        return Capabilities(
            actions=(
                "google_workspace.list_group_members",
                "google_workspace.get_group_membership",
                "google_workspace.grant_group_membership",
                "google_workspace.revoke_group_membership",
            )
        )


class GroupIn(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    source: GoogleWorkspaceConfig
    group_id: Identity


class MembershipIn(GroupIn):
    member_id: Identity


class GrantMembershipIn(MembershipIn):
    role: Role


class MembershipOut(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    group_id: Identity
    member_id: Identity
    type: MemberType | None
    role: Role | None
    presence: Literal["present", "absent"]


class MembersOut(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    members: list[MembershipOut]


class _Member(BaseModel):
    model_config = ConfigDict(strict=True)
    id: Identity
    type: MemberType
    role: Role


class _Page(BaseModel):
    model_config = ConfigDict(strict=True)
    # Directory omits members on an empty page; explicit null is not an empty collection.
    members: Annotated[list[_Member], Field(max_length=_PAGE_SIZE)] = Field(default_factory=list)
    next_page_token: Annotated[str, Field(max_length=4096)] = Field(
        default="", alias="nextPageToken"
    )


class _Group(BaseModel):
    model_config = ConfigDict(strict=True)
    id: Identity
    email: Email


class _User(BaseModel):
    model_config = ConfigDict(strict=True)
    id: Identity
    primary_email: Email = Field(alias="primaryEmail")


def _parse[T: BaseModel](response: httpx.Response, model: type[T]) -> T:
    try:
        return model.model_validate_json(response.content)
    except ValidationError:
        raise GoogleWorkspaceError("Google invalid Directory response") from None


class _Directory:
    def __init__(self, client: httpx.AsyncClient, credentials: Credentials) -> None:
        self.client = client
        self.credentials = credentials

    async def request(
        self,
        method: str,
        path: str,
        expected: tuple[int, ...] = (200,),
        *,
        params: dict[str, str | int] | None = None,
        body: dict[str, str] | None = None,
    ) -> httpx.Response:
        token = await access_token(self.credentials)
        try:
            response = await self.client.request(
                method,
                path,
                headers={"Authorization": f"Bearer {token}"},
                params=params,
                json=body,
            )
        except httpx.TimeoutException:
            raise GoogleWorkspaceError("Google request timeout; observe before retry") from None
        except httpx.HTTPError:
            raise GoogleWorkspaceError("Google transport failure; observe before retry") from None
        if response.status_code not in expected:
            category = {
                401: "authentication",
                403: "authorization",
                404: "inaccessible resource",
                409: "conflict",
                429: "rate limit",
            }.get(response.status_code, "protocol or server")
            raise GoogleWorkspaceError(f"Google {category} failure (HTTP {response.status_code})")
        if token.encode() in response.content:
            raise GoogleWorkspaceError("Google response contains credential material")
        return response


@asynccontextmanager
async def _directory(
    ctx: ActionContext, source: GoogleWorkspaceConfig
) -> AsyncIterator[_Directory]:
    secret = await ctx.secret(source.service_account_ref)
    credentials = delegated_credentials(secret, source.delegated_admin)
    async with httpx.AsyncClient(
        base_url=_BASE_URL,
        headers={"Accept": "application/json"},
        timeout=30,
        follow_redirects=False,
    ) as client:
        yield _Directory(client, credentials)


def _path(inp: GroupIn) -> str:
    # Identity permits only URI-unreserved ASCII, so no escape or double-encoding is possible.
    return f"groups/{inp.group_id}/members"


def _same_domain(email: str, domain: str) -> None:
    if email.rsplit("@", 1)[1].lower() != domain:
        raise GoogleWorkspaceError("Google resource outside configured domain")


async def _group(directory: _Directory, inp: GroupIn) -> None:
    group = _parse(await directory.request("GET", f"groups/{inp.group_id}"), _Group)
    if group.id != inp.group_id:
        raise GoogleWorkspaceError("Google group identity mismatch")
    _same_domain(group.email, inp.source.domain)


async def _user(directory: _Directory, inp: MembershipIn) -> _User:
    user = _parse(await directory.request("GET", f"users/{inp.member_id}"), _User)
    if user.id != inp.member_id:
        raise GoogleWorkspaceError("Google user identity mismatch")
    _same_domain(user.primary_email, inp.source.domain)
    return user


def _output(member: _Member, inp: GroupIn) -> MembershipOut:
    return MembershipOut(
        group_id=inp.group_id,
        member_id=member.id,
        type=member.type,
        role=member.role,
        presence="present",
    )


def _append(members: dict[str, MembershipOut], page: _Page, inp: GroupIn) -> None:
    for member in page.members:
        observed = _output(member, inp)
        if member.id in members and members[member.id] != observed:
            raise GoogleWorkspaceError("Google conflicting duplicate member")
        members[member.id] = observed


async def _members(directory: _Directory, inp: GroupIn) -> list[MembershipOut]:
    members: dict[str, MembershipOut] = {}
    cursors: set[str] = set()
    cursor = ""
    for _ in range(_MAX_PAGES):
        params: dict[str, str | int] = {
            "maxResults": _PAGE_SIZE,
            "includeDerivedMembership": "false",
        }
        if cursor:
            params["pageToken"] = cursor
        page = _parse(await directory.request("GET", _path(inp), params=params), _Page)
        previous = len(members)
        _append(members, page, inp)
        if not page.next_page_token:
            return list(members.values())
        if page.next_page_token in cursors or len(members) == previous:
            raise GoogleWorkspaceError("Google pagination made no progress")
        cursors.add(page.next_page_token)
        cursor = page.next_page_token
    raise GoogleWorkspaceError("Google pagination limit exceeded")


async def _observe(directory: _Directory, inp: MembershipIn) -> MembershipOut:
    await _group(directory, inp)
    response = await directory.request("GET", f"{_path(inp)}/{inp.member_id}", (200, 404))
    single = _parse(response, _Member) if response.status_code == HTTPStatus.OK else None
    if single is not None and single.id != inp.member_id:
        raise GoogleWorkspaceError("Google member identity mismatch")
    observed = next(
        (member for member in await _members(directory, inp) if member.member_id == inp.member_id),
        None,
    )
    if (None if single is None else _output(single, inp)) != observed:
        raise GoogleWorkspaceError("Google contradictory membership observations")
    return observed or MembershipOut(
        group_id=inp.group_id, member_id=inp.member_id, type=None, role=None, presence="absent"
    )


def _mutable(observed: MembershipOut) -> None:
    if observed.presence == "present" and observed.type != "USER":
        raise GoogleWorkspaceError("Google only direct USER membership can be changed")


@action(
    "google_workspace.list_group_members",
    inputs=GroupIn,
    outputs=MembersOut,
    example_output={"members": [_EXAMPLE_MEMBERSHIP]},
)
async def list_group_members(ctx: ActionContext, inp: GroupIn) -> MembersOut:
    """Read all direct members, without inferring active or inherited access."""
    async with _directory(ctx, inp.source) as directory:
        await _group(directory, inp)
        return MembersOut(members=await _members(directory, inp))


@action(
    "google_workspace.get_group_membership",
    inputs=MembershipIn,
    outputs=MembershipOut,
    example_output=_EXAMPLE_MEMBERSHIP,
)
async def get_group_membership(ctx: ActionContext, inp: MembershipIn) -> MembershipOut:
    """Verify the group and reconcile member GET with a complete direct collection."""
    async with _directory(ctx, inp.source) as directory:
        return await _observe(directory, inp)


async def _grant(directory: _Directory, inp: GrantMembershipIn, observed: MembershipOut) -> None:
    user = await _user(directory, inp)
    if observed.role == inp.role:
        return
    if observed.presence == "present":
        response = await directory.request(
            "PATCH", f"{_path(inp)}/{inp.member_id}", (200, 409), body={"role": inp.role}
        )
    else:
        # Directory insert accepts email, not an atomic immutable-ID precondition. A fresh
        # user read narrows but cannot eliminate reassignment races; never compensate blindly.
        response = await directory.request(
            "POST", _path(inp), (200, 409), body={"email": user.primary_email, "role": inp.role}
        )
    if response.status_code != HTTPStatus.CONFLICT:
        member = _parse(response, _Member)
        if member.id != inp.member_id or member.type != "USER" or member.role != inp.role:
            raise GoogleWorkspaceError("Google mutation returned a different membership")


@action(
    "google_workspace.grant_group_membership",
    inputs=GrantMembershipIn,
    outputs=MembershipOut,
    example_output=_EXAMPLE_MEMBERSHIP,
)
async def grant_group_membership(ctx: ActionContext, inp: GrantMembershipIn) -> MembershipOut:
    """Ensure an existing same-domain user's explicit OWNER, MANAGER or MEMBER role."""
    async with _directory(ctx, inp.source) as directory:
        observed = await _observe(directory, inp)
        _mutable(observed)
        await _grant(directory, inp, observed)
        if observed.role == inp.role:
            return observed
        observed = await _observe(directory, inp)
        if observed.presence != "present" or observed.type != "USER" or observed.role != inp.role:
            raise GoogleWorkspaceError("Google grant did not converge")
        return observed


@action(
    "google_workspace.revoke_group_membership",
    inputs=MembershipIn,
    outputs=MembershipOut,
    example_output={**_EXAMPLE_MEMBERSHIP, "type": None, "role": None, "presence": "absent"},
)
async def revoke_group_membership(ctx: ActionContext, inp: MembershipIn) -> MembershipOut:
    """Remove only an observed same-domain USER relation and confirm direct absence."""
    async with _directory(ctx, inp.source) as directory:
        observed = await _observe(directory, inp)
        _mutable(observed)
        if observed.presence == "absent":
            return observed
        await _user(directory, inp)
        await directory.request("DELETE", f"{_path(inp)}/{inp.member_id}", (204, 404, 409))
        observed = await _observe(directory, inp)
        if observed.presence != "absent":
            raise GoogleWorkspaceError("Google revoke did not converge")
        return observed

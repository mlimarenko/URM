"""Registered GitHub actions over MockTransport: effects, retries and secret safety."""

from __future__ import annotations

import json
import logging
from collections.abc import Callable
from http import HTTPStatus
from typing import Any

import httpx
import pytest
from _catalog import catalog_source_id
from pydantic import SecretStr, ValidationError
from urm_access_github import plugin

from urm_worker.plugins import ActionContext, SecretRef, load_manifest
from urm_worker.template_activities import resolve_action_inputs

_TOKEN = "github-test-secret-canary"
_SOURCE: dict[str, object] = {"token_ref": "secret://github", "organization": "configured-org"}
_MEMBER = {"role": "member", "state": "active", "user": {"login": "jdoe"}}


def _ctx() -> ActionContext:
    async def resolve(ref: SecretRef) -> SecretStr:
        assert ref == "secret://github"
        return SecretStr(_TOKEN)

    return ActionContext(secret_resolver=resolve)


def _transport(
    monkeypatch: pytest.MonkeyPatch, handler: Callable[[httpx.Request], httpx.Response]
) -> None:
    real_client = httpx.AsyncClient

    def client(**kwargs: Any) -> httpx.AsyncClient:  # noqa: ANN401 — mirrors httpx constructor kwargs
        def authenticated(request: httpx.Request) -> httpx.Response:
            assert request.headers["Authorization"] == f"Bearer {_TOKEN}"
            assert request.headers["Accept"] == "application/vnd.github+json"
            assert request.headers["X-GitHub-Api-Version"] == "2022-11-28"
            assert request.url.scheme == "https"
            return handler(request)

        return real_client(**kwargs, transport=httpx.MockTransport(authenticated))

    monkeypatch.setattr(httpx, "AsyncClient", client)


async def _invoke(name: str, **inputs: object) -> dict[str, Any]:
    spec = next(spec for spec in load_manifest().actions if spec.name == f"github.{name}")
    output = await spec.invoke(_ctx(), {"source": _SOURCE, **inputs})
    return output.model_dump(mode="json")


@pytest.mark.asyncio
async def test_get_and_missing_membership(monkeypatch: pytest.MonkeyPatch) -> None:
    def respond(request: httpx.Request) -> httpx.Response:
        assert request.method == "GET"
        if request.url.path.endswith("/missing"):
            return httpx.Response(HTTPStatus.NOT_FOUND)
        assert request.url.path == "/orgs/target-org/memberships/jdoe"
        return httpx.Response(HTTPStatus.OK, json=_MEMBER)

    _transport(monkeypatch, respond)
    assert await _invoke("get_membership", username="jdoe", organization="target-org") == {
        "login": "jdoe",
        "role": "member",
        "state": "active",
    }
    assert await _invoke("get_membership", username="missing") == {
        "login": "missing",
        "role": None,
        "state": "absent",
    }


@pytest.mark.asyncio
async def test_list_paginates_and_observes_roles(monkeypatch: pytest.MonkeyPatch) -> None:
    pages: list[str] = []

    def respond(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/members"):
            assert request.url.params["role"] == "member"
            assert request.url.params["per_page"] == "100"
            page = request.url.params["page"]
            pages.append(page)
            entries = (
                [{"login": f"user-{i}"} for i in range(100)]
                if page == "1"
                else [{"login": "missing"}]
            )
            return httpx.Response(HTTPStatus.OK, json=entries)
        if request.url.path.endswith("/missing"):
            return httpx.Response(HTTPStatus.NOT_FOUND)
        return httpx.Response(
            HTTPStatus.OK, json={**_MEMBER, "user": {"login": request.url.path.rsplit("/", 1)[-1]}}
        )

    _transport(monkeypatch, respond)
    output = await _invoke("list_members", role="member")
    assert pages == ["1", "2"]
    assert output["members"] == [
        {"login": f"user-{i}", "role": "member", "state": "active"} for i in range(100)
    ]


@pytest.mark.asyncio
@pytest.mark.parametrize("initial_role", [None, "admin"])
async def test_grant_observes_pending_and_repeat_is_noop(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    initial_role: str | None,
) -> None:
    membership: dict[str, object] | None = (
        {"role": initial_role, "state": "active", "user": {"login": "jdoe"}}
        if initial_role
        else None
    )
    mutations: list[httpx.Request] = []

    def respond(request: httpx.Request) -> httpx.Response:
        nonlocal membership
        if request.method == "PUT":
            assert json.loads(request.content) == {"role": "member"}
            mutations.append(request)
            membership = {"role": "member", "state": "pending", "user": {"login": "jdoe"}}
            # PUT body is not used as proof: GET below supplies the observed state.
            return httpx.Response(HTTPStatus.OK, json={"role": "member", "state": "active"})
        return (
            httpx.Response(HTTPStatus.OK, json=membership)
            if membership
            else httpx.Response(HTTPStatus.NOT_FOUND)
        )

    _transport(monkeypatch, respond)
    with caplog.at_level(logging.DEBUG):
        first = await _invoke("grant_membership", username="jdoe", role="member")
        repeat = await _invoke("grant_membership", username="jdoe", role="member")
    assert first == repeat == {"login": "jdoe", "role": "member", "state": "pending"}
    assert len(mutations) == 1
    assert _TOKEN not in json.dumps([first, repeat]) + caplog.text


@pytest.mark.asyncio
async def test_revoke_checks_204_and_repeat_404(monkeypatch: pytest.MonkeyPatch) -> None:
    present = True
    methods: list[str] = []

    def respond(request: httpx.Request) -> httpx.Response:
        nonlocal present
        methods.append(request.method)
        if request.method == "DELETE":
            status = HTTPStatus.NO_CONTENT if present else HTTPStatus.NOT_FOUND
            present = False
            return httpx.Response(status)
        return httpx.Response(HTTPStatus.NOT_FOUND)

    _transport(monkeypatch, respond)
    first = await _invoke("revoke_membership", username="jdoe")
    assert (
        first
        == await _invoke("revoke_membership", username="jdoe")
        == {"login": "jdoe", "state": "absent"}
    )
    assert methods == ["DELETE", "GET", "DELETE", "GET"]


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "name", ["list_members", "get_membership", "grant_membership", "revoke_membership"]
)
async def test_unexpected_status_is_loud_and_does_not_echo_secret(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    name: str,
) -> None:
    _transport(monkeypatch, lambda _: httpx.Response(HTTPStatus.FORBIDDEN, text=_TOKEN))
    inputs: dict[str, object] = {} if name == "list_members" else {"username": "jdoe"}
    if name == "grant_membership":
        inputs["role"] = "member"
    with (
        caplog.at_level(logging.DEBUG),
        pytest.raises(plugin.GitHubAccessError, match="HTTP status 403") as exc,
    ):
        await _invoke(name, **inputs)
    assert _TOKEN not in str(exc.value) + caplog.text


@pytest.mark.asyncio
@pytest.mark.parametrize("name", ["grant_membership", "revoke_membership"])
async def test_mutation_must_be_observed(monkeypatch: pytest.MonkeyPatch, name: str) -> None:
    def respond(request: httpx.Request) -> httpx.Response:
        if request.method == "PUT":
            return httpx.Response(HTTPStatus.OK, json=_MEMBER)
        if request.method == "DELETE":
            return httpx.Response(HTTPStatus.NO_CONTENT)
        return (
            httpx.Response(HTTPStatus.NOT_FOUND)
            if name == "grant_membership"
            else httpx.Response(HTTPStatus.OK, json=_MEMBER)
        )

    _transport(monkeypatch, respond)
    inputs: dict[str, object] = {"username": "jdoe"}
    if name == "grant_membership":
        inputs["role"] = "member"
    with pytest.raises(plugin.GitHubAccessError, match="not observed"):
        await _invoke(name, **inputs)


@pytest.mark.asyncio
@pytest.mark.parametrize("body", [b"not-json", b'{"state":"unknown","role":"member"}'])
async def test_invalid_response_is_typed(monkeypatch: pytest.MonkeyPatch, body: bytes) -> None:
    _transport(monkeypatch, lambda _: httpx.Response(HTTPStatus.OK, content=body))
    with pytest.raises(plugin.GitHubAccessError, match="invalid membership response"):
        await _invoke("get_membership", username="jdoe")


@pytest.mark.asyncio
async def test_transport_failure_is_sanitized(monkeypatch: pytest.MonkeyPatch) -> None:
    def respond(request: httpx.Request) -> httpx.Response:
        raise httpx.ConnectError(_TOKEN, request=request)

    _transport(monkeypatch, respond)
    with pytest.raises(plugin.GitHubAccessError, match="request failed") as exc:
        await _invoke("get_membership", username="jdoe")
    assert _TOKEN not in str(exc.value)
    assert exc.value.__suppress_context__


@pytest.mark.asyncio
async def test_success_response_cannot_echo_token(monkeypatch: pytest.MonkeyPatch) -> None:
    _transport(
        monkeypatch, lambda _: httpx.Response(HTTPStatus.OK, json={**_MEMBER, "echo": _TOKEN})
    )
    with pytest.raises(plugin.GitHubAccessError, match="credential material"):
        await _invoke("get_membership", username="jdoe")


@pytest.mark.asyncio
async def test_canonical_login_is_observed_and_wrong_identity_rejected(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _transport(monkeypatch, lambda _: httpx.Response(HTTPStatus.OK, json=_MEMBER))
    output = await _invoke("get_membership", username="JDOE")
    assert output["login"] == "jdoe"
    with pytest.raises(plugin.GitHubAccessError, match="different identity"):
        await _invoke("get_membership", username="someone-else")


@pytest.mark.parametrize(
    "url",
    [
        "http://github.example",
        "https://user:pass@github.example",
        "https://github.example/?token=value",
    ],
)
def test_insecure_endpoint_rejected(url: str) -> None:
    with pytest.raises(ValidationError, match="base_url must be HTTPS"):
        plugin.GitHubConfig.model_validate({**_SOURCE, "base_url": url})


@pytest.mark.asyncio
async def test_invalid_identity_rejected_before_transport() -> None:
    with pytest.raises(ValidationError):
        await _invoke("get_membership", username="../other/path")


@pytest.mark.asyncio
async def test_source_id_boundary_and_dry_run() -> None:
    source_id = catalog_source_id("corp-github")

    async def resolve(received_id: str) -> dict[str, object]:
        assert received_id == source_id
        return _SOURCE

    inputs = await resolve_action_inputs(
        {
            "source": source_id,
            "username": "jdoe",
            "organization": "target-org",
            "role": "member",
        },
        resolve_source=resolve,
        secret_resolver=None,
    )
    spec = next(spec for spec in load_manifest().actions if spec.name == "github.grant_membership")
    # No automatic compensation: revocation is not a safe inverse of an
    # idempotent grant (it would drop a membership that predated the grant), and
    # the compensation boundary replays the original grant inputs unchanged.
    assert spec.undo is None
    result = await spec.invoke(_ctx(), inputs, dry_run=True)
    assert result.model_dump() == {"login": "example-user", "role": "member", "state": "pending"}

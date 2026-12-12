"""Installed SDK actions over isolated official-shape HTTP responses, not live Miro."""

from __future__ import annotations

import json
from collections.abc import Callable
from typing import Any
from unittest.mock import AsyncMock, Mock

import httpx
import pytest
from execution_fixtures import manifest_from_registered
from pydantic import SecretStr, ValidationError
from urm_access_miro import plugin

from urm_worker.dry_run import run_dry_run
from urm_worker.graph import Graph
from urm_worker.plugins import ActionContext, SecretRef, find_action, load_manifest, secret_ref_name
from urm_worker.plugins.loader import PluginLoadError
from urm_worker.template_activities import build_snapshot, resolve_action_inputs
from urm_worker.template_contract import ActionPin, RunTemplateInput

_TOKEN = "miro-sensitive-canary-credential"
_EMAIL = "private-address@example.test"
_SOURCE = {"org_id": "org-1", "token_ref": "secret:miro-token"}
_PATH = "/v2/orgs/org-1/teams/team-1/members"
_MEMBER: dict[str, object] = {"id": "user-1", "teamId": "team-1", "role": "member"}
_ORG_MEMBER = {
    "id": "user-1",
    "email": _EMAIL,
    "active": False,
    "license": "free_restricted",
    "role": "organization_internal_user",
}


def _ctx() -> ActionContext:
    async def resolve(ref: SecretRef) -> SecretStr:
        assert ref == "secret:miro-token"
        return SecretStr(_TOKEN)

    return ActionContext(secret_resolver=resolve)


def _pin(name: str) -> ActionPin:
    owner = next(p for p in load_manifest().plugins if any(a.name == name for a in p.actions))
    spec = next(a for a in owner.actions if a.name == name)
    return ActionPin(
        name=name,
        package=owner.package,
        content_digest=owner.content_digest,
        inputs_schema=spec.inputs.model_json_schema(),
        outputs_schema=spec.outputs.model_json_schema(),
        form_check=spec.form_check,
        undo=None,
    )


async def _invoke(name: str, **inputs: object) -> dict[str, Any]:
    name = f"miro.{name}"
    spec = find_action(name, expected=_pin(name))
    output = await spec.invoke(_ctx(), {"source": _SOURCE, "team_id": "team-1", **inputs})
    return output.model_dump(mode="json")


def _transport(
    monkeypatch: pytest.MonkeyPatch,
    handler: Callable[[httpx.Request], httpx.Response],
) -> None:
    real_client = httpx.AsyncClient

    def client(
        *, base_url: str, headers: dict[str, str], timeout: int, follow_redirects: bool
    ) -> httpx.AsyncClient:
        def authenticated(request: httpx.Request) -> httpx.Response:
            assert request.url.host == "api.miro.com"
            assert request.url.scheme == "https"
            assert request.headers["Authorization"] == f"Bearer {_TOKEN}"
            assert not follow_redirects
            return handler(request)

        return real_client(
            base_url=base_url,
            headers=headers,
            timeout=timeout,
            follow_redirects=follow_redirects,
            transport=httpx.MockTransport(authenticated),
        )

    monkeypatch.setattr(httpx, "AsyncClient", client)


def _page(data: list[dict[str, object]], cursor: str = "") -> httpx.Response:
    return httpx.Response(
        200, json={"data": data, "size": len(data), "limit": 100, "cursor": cursor}
    )


@pytest.mark.asyncio
async def test_short_cursor_pages_and_presence_not_licensed_access(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    calls: list[str] = []

    def respond(request: httpx.Request) -> httpx.Response:
        assert request.method == "GET"
        assert request.url.path == _PATH
        assert request.url.params["limit"] == "100"
        cursor = request.url.params.get("cursor", "")
        calls.append(cursor)
        return (
            _page([_MEMBER], "opaque+/=?")
            if not cursor
            else _page(
                [
                    {"id": "user-2", "teamId": "team-1", "role": "non_team", "email": _EMAIL},
                ]
            )
        )

    _transport(monkeypatch, respond)
    output = await _invoke("list_team_members")
    assert calls == ["", "opaque+/=?"]
    assert output == {
        "members": [
            {"member_id": "user-1", "team_id": "team-1", "role": "member", "presence": "present"},
            {"member_id": "user-2", "team_id": "team-1", "role": "non_team", "presence": "present"},
        ]
    }
    assert (await _invoke("get_team_membership", member_id="missing"))["presence"] == "absent"


@pytest.mark.asyncio
@pytest.mark.parametrize("initial_role", [None, "admin", "non_team", "member"])
async def test_grant_replay_observes_then_invites_or_patches(
    monkeypatch: pytest.MonkeyPatch,
    initial_role: str | None,
) -> None:
    member = {**_MEMBER, "role": initial_role} if initial_role else None
    methods: list[str] = []

    def respond(request: httpx.Request) -> httpx.Response:
        nonlocal member
        methods.append(request.method)
        if request.method == "GET" and request.url.path == _PATH:
            return _page([member] if member else [])
        if request.method == "GET":
            assert request.url.path == "/v2/orgs/org-1/members/user-1"
            return httpx.Response(200, json=_ORG_MEMBER)
        body = json.loads(request.content)
        if request.method == "POST":
            assert request.url.path == _PATH
            assert body == {"email": _EMAIL, "role": "member"}
        else:
            assert request.method == "PATCH"
            assert request.url.path == f"{_PATH}/user-1"
            assert body == {"role": "member"}
        member = dict(_MEMBER)
        return httpx.Response(201 if request.method == "POST" else 200, json=member)

    _transport(monkeypatch, respond)
    first = await _invoke("grant_team_membership", member_id="user-1", role="member")
    assert first["presence"] == "present"
    assert first["role"] == "member"
    assert _EMAIL not in json.dumps(first)
    before = len(methods)
    assert await _invoke("grant_team_membership", member_id="user-1", role="member") == first
    assert methods[before:] == ["GET"]
    assert methods.count("POST") == (1 if initial_role is None else 0)
    assert methods.count("PATCH") == (1 if initial_role in {"admin", "non_team"} else 0)


@pytest.mark.asyncio
async def test_revoke_observed_absence_and_repeat_noop(monkeypatch: pytest.MonkeyPatch) -> None:
    member: dict[str, object] | None = dict(_MEMBER)
    methods: list[str] = []

    def respond(request: httpx.Request) -> httpx.Response:
        nonlocal member
        methods.append(request.method)
        if request.method == "GET":
            assert request.url.path == _PATH
            return _page([member] if member else [])
        assert request.method == "DELETE"
        assert request.url.path == f"{_PATH}/user-1"
        member = None
        return httpx.Response(204)

    _transport(monkeypatch, respond)
    for _ in range(2):
        assert await _invoke("revoke_team_membership", member_id="user-1") == {
            "member_id": "user-1",
            "team_id": "team-1",
            "role": None,
            "presence": "absent",
        }
    assert methods == ["GET", "DELETE", "GET", "GET"]


@pytest.mark.asyncio
@pytest.mark.parametrize("status", [301, 400, 401, 403, 404, 409, 429, 500, 503])
async def test_inaccessible_or_failed_observation_never_mutates_or_leaks(
    monkeypatch: pytest.MonkeyPatch,
    status: int,
    caplog: pytest.LogCaptureFixture,
) -> None:
    def respond(request: httpx.Request) -> httpx.Response:
        assert request.method == "GET"
        return httpx.Response(
            status, text=f"{_TOKEN} {_EMAIL}", headers={"Location": "https://evil.test"}
        )

    _transport(monkeypatch, respond)
    with pytest.raises(plugin.MiroAccessError) as error:
        await _invoke("grant_team_membership", member_id="user-1", role="member")
    assert _TOKEN not in str(error.value) + caplog.text
    assert _EMAIL not in str(error.value) + caplog.text


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "fault",
    [
        "repeat",
        "no-progress",
        "conflict",
        "size",
        "missing",
        "identity",
        "role",
        "unsafe",
        "credential",
    ],
)
async def test_partial_or_malformed_collection_fails_closed(
    monkeypatch: pytest.MonkeyPatch,
    fault: str,
) -> None:
    calls = 0

    def respond(request: httpx.Request) -> httpx.Response:
        nonlocal calls
        assert request.method == "GET"
        calls += 1
        if fault in {"repeat", "no-progress", "conflict"}:
            if calls == 1:
                return _page([_MEMBER], "next")
            if fault == "conflict":
                return _page([{**_MEMBER, "role": "admin"}])
            return _page([_MEMBER], "next" if fault == "repeat" else "another")
        data: dict[str, object] = {"data": [_MEMBER], "size": 1, "limit": 100}
        if fault == "size":
            data["size"] = 0
        elif fault == "missing":
            data.pop("data")
        elif fault == "identity":
            data["data"] = [{**_MEMBER, "teamId": "wrong"}]
        elif fault == "role":
            data["data"] = [{**_MEMBER, "role": "team_guest"}]
        elif fault == "unsafe":
            data["data"] = [{**_MEMBER, "id": "../wrong"}]
        else:
            data["metadata"] = _TOKEN
        return httpx.Response(200, json=data)

    _transport(monkeypatch, respond)
    with pytest.raises(plugin.MiroAccessError):
        await _invoke("revoke_team_membership", member_id="user-1")


@pytest.mark.asyncio
async def test_depth_limit_does_not_return_partial(monkeypatch: pytest.MonkeyPatch) -> None:
    depth_limit = 2
    monkeypatch.setattr(plugin, "_MAX_PAGES", depth_limit)
    count = 0

    def respond(request: httpx.Request) -> httpx.Response:
        nonlocal count
        assert request.method == "GET"
        count += 1
        return _page([{**_MEMBER, "id": f"user-{count}"}], str(count))

    _transport(monkeypatch, respond)
    with pytest.raises(plugin.MiroAccessError, match="pagination limit"):
        await _invoke("get_team_membership", member_id="missing")
    assert count == depth_limit


@pytest.mark.asyncio
@pytest.mark.parametrize("converge", [True, False])
async def test_conflict_requires_fresh_matching_observation(
    monkeypatch: pytest.MonkeyPatch,
    converge: bool,
) -> None:
    mutated = False

    def respond(request: httpx.Request) -> httpx.Response:
        nonlocal mutated
        if request.method == "PATCH":
            mutated = True
            return httpx.Response(409, text=_EMAIL)
        return _page([{**_MEMBER, "role": "member" if mutated and converge else "admin"}])

    _transport(monkeypatch, respond)
    if converge:
        assert (await _invoke("grant_team_membership", member_id="user-1", role="member"))[
            "role"
        ] == "member"
    else:
        with pytest.raises(plugin.MiroAccessError, match="did not converge"):
            await _invoke("grant_team_membership", member_id="user-1", role="member")


@pytest.mark.asyncio
async def test_lost_invite_response_retry_starts_with_observation(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    member: dict[str, object] | None = None
    calls: list[str] = []

    def respond(request: httpx.Request) -> httpx.Response:
        nonlocal member
        calls.append(request.method)
        if request.method == "POST":
            member = dict(_MEMBER)
            raise httpx.ReadTimeout(f"{_TOKEN} {_EMAIL}", request=request)
        if request.url.path == _PATH:
            return _page([member] if member else [])
        return httpx.Response(200, json=_ORG_MEMBER)

    _transport(monkeypatch, respond)
    with pytest.raises(plugin.MiroAccessError, match="timeout") as error:
        await _invoke("grant_team_membership", member_id="user-1", role="member")
    assert error.value.__suppress_context__
    assert _TOKEN not in str(error.value)
    assert _EMAIL not in str(error.value)
    assert (await _invoke("grant_team_membership", member_id="user-1", role="member"))[
        "presence"
    ] == "present"
    assert calls == ["GET", "GET", "POST", "GET"]


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("field", "value"), [("team_id", "../other"), ("member_id", "a/b"), ("role", "non_team")]
)
async def test_unsafe_inputs_rejected_before_secret(field: str, value: str) -> None:
    inputs: dict[str, object] = {"member_id": "user-1", "role": "member", field: value}
    with pytest.raises(ValidationError):
        await _invoke("grant_team_membership", **inputs)


@pytest.mark.asyncio
@pytest.mark.parametrize("fault", ["wrong-id", "invalid-email", "missing-license", "not-found"])
async def test_absent_grant_requires_valid_existing_org_user(
    monkeypatch: pytest.MonkeyPatch,
    fault: str,
) -> None:
    def respond(request: httpx.Request) -> httpx.Response:
        assert request.method == "GET"
        if request.url.path == _PATH:
            return _page([])
        data = dict(_ORG_MEMBER)
        if fault == "not-found":
            return httpx.Response(404, text=_EMAIL)
        if fault == "wrong-id":
            data["id"] = "another-user"
        elif fault == "invalid-email":
            data["email"] = "bad\naddress"
        else:
            data.pop("license")
        return httpx.Response(200, json=data)

    _transport(monkeypatch, respond)
    with pytest.raises(plugin.MiroAccessError):
        await _invoke("grant_team_membership", member_id="user-1", role="member")


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "fault", ["wrong-id", "wrong-team", "malformed", "not-converged", "bare-404"]
)
@pytest.mark.parametrize("operation", ["grant", "revoke"])
async def test_mutation_cannot_claim_unverified_effect(
    monkeypatch: pytest.MonkeyPatch,
    fault: str,
    operation: str,
) -> None:
    mutated = False

    def respond(request: httpx.Request) -> httpx.Response:
        nonlocal mutated
        if request.method == "GET":
            return _page(
                [_MEMBER] if not mutated or operation == "grant" or fault == "not-converged" else []
            )
        mutated = True
        if fault == "bare-404":
            return httpx.Response(404)
        if operation == "revoke":
            # DELETE's sole success contract is 204, not a member response.
            if fault == "not-converged":
                return httpx.Response(204)
            return httpx.Response(200, json=_MEMBER)
        if fault == "malformed":
            return httpx.Response(200, text=f"bad {_EMAIL}")
        data = {**_MEMBER, "role": "admin"}
        if fault == "wrong-id":
            data["id"] = "other"
        elif fault == "wrong-team":
            data["teamId"] = "other"
        return httpx.Response(200, json=data)

    _transport(monkeypatch, respond)
    with pytest.raises(plugin.MiroAccessError) as error:
        await _invoke(
            f"{operation}_team_membership",
            member_id="user-1",
            **({"role": "admin"} if operation == "grant" else {}),
        )
    assert _EMAIL not in str(error.value)


@pytest.mark.asyncio
async def test_invite_conflict_requires_exact_role_and_member(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    invited = False
    calls: list[str] = []

    def respond(request: httpx.Request) -> httpx.Response:
        nonlocal invited
        calls.append(request.method)
        if request.method == "POST":
            assert json.loads(request.content) == {"email": _EMAIL, "role": "admin"}
            invited = True
            return httpx.Response(409)
        if request.url.path == _PATH:
            return _page([{**_MEMBER, "role": "admin"}] if invited else [])
        return httpx.Response(200, json=_ORG_MEMBER)

    _transport(monkeypatch, respond)
    assert (await _invoke("grant_team_membership", member_id="user-1", role="admin"))[
        "role"
    ] == "admin"
    assert calls == ["GET", "GET", "POST", "GET"]


@pytest.mark.asyncio
@pytest.mark.parametrize("named_source", [False, True])
async def test_transport_source_reference_is_resolved_once_by_handler(
    monkeypatch: pytest.MonkeyPatch, named_source: bool
) -> None:
    lookups = 0
    name = str(_SOURCE["token_ref"])
    source: dict[str, object] = {**_SOURCE, "token_ref": f"secret://{name}"}

    async def resolve_source(source_name: str) -> dict[str, object]:
        assert source_name == "configured-miro"
        return source

    async def resolve_secret(ref: SecretRef) -> SecretStr:
        nonlocal lookups
        lookups += 1
        if secret_ref_name(ref) != name:
            raise RuntimeError("unexpected secret lookup")
        return SecretStr(_TOKEN)

    _transport(monkeypatch, lambda _request: _page([_MEMBER]))
    inputs = await resolve_action_inputs(
        {
            "source": "configured-miro" if named_source else source,
            "team_id": "team-1",
            "member_id": "user-1",
        },
        resolve_source=resolve_source,
        secret_resolver=resolve_secret,
    )
    action_name = "miro.get_team_membership"
    spec = find_action(action_name, expected=_pin(action_name))
    output = await spec.invoke(ActionContext(secret_resolver=resolve_secret), inputs)
    assert output.model_dump()["presence"] == "present"
    assert lookups == 1


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "operation",
    ["list_team_members", "get_team_membership", "grant_team_membership", "revoke_team_membership"],
)
@pytest.mark.parametrize("source_state", ["named", "inline", "missing", "invalid"])
async def test_native_preview_uses_examples_without_provider_or_secret_io(
    monkeypatch: pytest.MonkeyPatch, operation: str, source_state: str
) -> None:
    source_reads: list[str] = []
    preview_source = {"org_id": "input-org", "token_ref": "secret://preview-miro"}

    async def source(name: str) -> dict[str, str]:
        source_reads.append(name)
        if name == "missing-miro":
            raise KeyError("source not configured")
        return preview_source

    provider_entry = Mock(side_effect=AssertionError("Preview entered provider handler"))
    secret = AsyncMock(side_effect=AssertionError("Preview resolved a secret"))
    http = AsyncMock(side_effect=AssertionError("Preview queried Miro"))
    monkeypatch.setattr(plugin, "_client", provider_entry)
    monkeypatch.setattr(ActionContext, "secret", secret)
    monkeypatch.setattr(httpx.AsyncClient, "request", http)
    name = f"miro.{operation}"
    source_input = {
        "named": "configured-miro",
        "inline": preview_source,
        "missing": "missing-miro",
        "invalid": {},
    }[source_state]
    inputs: dict[str, object] = {"source": source_input, "team_id": "input-team"}
    if operation != "list_team_members":
        inputs["member_id"] = "input-user"
    if operation == "grant_team_membership":
        inputs["role"] = "admin"
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "preview",
            "nodes": [{"id": "preview", "type": "action", "action": name, "inputs": inputs}],
            "edges": [],
        }
    )
    snapshot = build_snapshot(
        graph,
        template_run_request_id="preview-run",
        execution_manifest=manifest_from_registered(graph),
    )
    request = RunTemplateInput(
        id="preview-run", template_name="provider-preview", template_revision=1, snapshot=snapshot
    )
    result = await run_dry_run(request, resolve_source=source)
    assert provider_entry.call_count == secret.call_count == http.call_count == 0
    assert source_reads == ([str(source_input)] if source_state in ("named", "missing") else [])
    if source_state in ("missing", "invalid"):
        assert result.status == "failed"
        assert result.trace[0].outputs is None
        return
    assert result.status == "succeeded", result.error
    spec = find_action(name, expected=_pin(name))
    output = spec.outputs.model_validate(result.trace[0].outputs)
    assert output.model_dump(mode="json") == spec.example_output
    members = (
        output.model_dump()["members"]
        if operation == "list_team_members"
        else [output.model_dump()]
    )
    assert all(member["team_id"].startswith("example-") for member in members)
    assert all(member["member_id"].startswith("example-") for member in members)
    assert all(
        member["presence"] == ("absent" if operation == "revoke_team_membership" else "present")
        for member in members
    )


@pytest.mark.asyncio
async def test_named_source_and_native_pin_contract() -> None:
    async def resolve(name: str) -> dict[str, object]:
        assert name == "configured-miro"
        return dict(_SOURCE)

    inputs = await resolve_action_inputs(
        {"source": "configured-miro", "team_id": "team-1", "member_id": "user-1", "role": "admin"},
        resolve_source=resolve,
        secret_resolver=None,
    )
    assert inputs["source"] == _SOURCE
    owner = next(p for p in load_manifest().plugins if p.package == "access-miro")
    provider = next(p for p in owner.providers if p.kind == "access.miro")
    assert set(plugin.MiroAccess().capabilities().actions) == {a.name for a in owner.actions}
    assert provider.config_schema is plugin.MiroConfig
    for spec in owner.actions:
        assert not spec.form_check
        assert spec.undo is None
        pin = _pin(spec.name)
        assert find_action(spec.name, expected=pin) == spec
        changes: tuple[dict[str, object], ...] = (
            {"content_digest": "sha256:" + "0" * 64},
            {"inputs_schema": {}},
            {"outputs_schema": {}},
            {"form_check": True},
        )
        for change in changes:
            invalid_pin = pin.model_copy(update=change)
            with pytest.raises(PluginLoadError):
                find_action(spec.name, expected=invalid_pin)
    with pytest.raises(ValidationError):
        plugin.MiroConfig.model_validate({**_SOURCE, "base_url": "https://evil.test"})

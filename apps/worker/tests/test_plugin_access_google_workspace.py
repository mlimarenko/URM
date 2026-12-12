"""Installed actions, native RSA signing and refresh over isolated HTTP transports."""

from __future__ import annotations

import base64
import json
import logging
from collections.abc import Callable
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from typing import Any
from unittest.mock import AsyncMock, Mock
from urllib.parse import parse_qs

import httpx
import pytest
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import padding, rsa
from execution_fixtures import manifest_from_registered
from pydantic import SecretStr, ValidationError
from urm_access_google_workspace import auth, plugin

from urm_worker.dry_run import run_dry_run
from urm_worker.graph import Graph
from urm_worker.plugins import ActionContext, SecretRef, find_action, load_manifest
from urm_worker.plugins.loader import PluginLoadError
from urm_worker.template_activities import build_snapshot
from urm_worker.template_contract import ActionPin, RunTemplateInput

_SOURCE = {
    "domain": "example.test",
    "delegated_admin": "admin@example.test",
    "service_account_ref": "secret://google-service-account",
}
_ROOT = "/admin/directory/v1"
_GROUP = {"id": "group-1", "email": "team@example.test"}
_USER = {"id": "user-1", "primaryEmail": "private-user@example.test"}
_MEMBER = {"id": "user-1", "type": "USER", "role": "MEMBER", "status": "SUSPENDED"}
_TOKEN = "synthetic-google-token-canary"
_ERROR_CANARY = "synthetic-google-private-error-canary"
_ONE_HOUR = 3600


@dataclass
class SigningMaterial:
    key: rsa.RSAPrivateKey = field(repr=False)
    info: dict[str, str] = field(repr=False)


@pytest.fixture(autouse=True)
def no_vendor_network(monkeypatch: pytest.MonkeyPatch) -> None:
    def blocked(_self: httpx.HTTPTransport, _request: httpx.Request) -> httpx.Response:
        raise AssertionError("Unexpected real network request")

    async def blocked_async(
        _self: httpx.AsyncHTTPTransport, _request: httpx.Request
    ) -> httpx.Response:
        raise AssertionError("Unexpected real network request")

    monkeypatch.setattr(httpx.HTTPTransport, "handle_request", blocked)
    monkeypatch.setattr(httpx.AsyncHTTPTransport, "handle_async_request", blocked_async)


@pytest.fixture(scope="session")
def signing() -> SigningMaterial:
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    pem = key.private_bytes(
        serialization.Encoding.PEM,
        serialization.PrivateFormat.PKCS8,
        serialization.NoEncryption(),
    ).decode()
    return SigningMaterial(
        key,
        {
            "type": "service_account",
            "client_email": "provider@synthetic-project.iam.gserviceaccount.com",
            "private_key": pem,
            "private_key_id": "synthetic-key-id",
            "token_uri": auth.TOKEN_URI,
            "universe_domain": "googleapis.com",
        },
    )


def _ctx(info: dict[str, str], resolved: list[SecretRef] | None = None) -> ActionContext:
    async def resolve(ref: SecretRef) -> SecretStr:
        if resolved is not None:
            resolved.append(ref)
        return SecretStr(json.dumps(info))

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


async def _invoke(
    signing: SigningMaterial, name: str, *, ctx: ActionContext | None = None, **inputs: object
) -> dict[str, Any]:
    name = f"google_workspace.{name}"
    spec = find_action(name, expected=_pin(name))
    result = await spec.invoke(
        ctx or _ctx(signing.info), {"source": _SOURCE, "group_id": "group-1", **inputs}
    )
    return result.model_dump(mode="json")


def _decode(value: str) -> bytes:
    return base64.urlsafe_b64decode(value + "=" * (-len(value) % 4))


def _verify_assertion(request: httpx.Request, signing: SigningMaterial) -> None:
    assert request.method == "POST"
    assert str(request.url) == auth.TOKEN_URI
    form = parse_qs(request.content.decode())
    assert form["grant_type"] == ["urn:ietf:params:oauth:grant-type:jwt-bearer"]
    header, payload, signature = form["assertion"][0].split(".")
    signing.key.public_key().verify(
        _decode(signature), f"{header}.{payload}".encode(), padding.PKCS1v15(), hashes.SHA256()
    )
    assert json.loads(_decode(header))["alg"] == "RS256"
    claims = json.loads(_decode(payload))
    assert claims["iss"] == signing.info["client_email"]
    assert claims["sub"] == _SOURCE["delegated_admin"]
    assert claims["aud"] == auth.TOKEN_URI
    assert set(claims["scope"].split()) == set(auth.SCOPES)
    assert 0 < claims["exp"] - claims["iat"] <= _ONE_HOUR


def _transport(
    monkeypatch: pytest.MonkeyPatch,
    signing: SigningMaterial,
    handler: Callable[[httpx.Request], httpx.Response],
    oauth: Callable[[httpx.Request], httpx.Response] | None = None,
) -> list[int]:
    real_sync, real_async = httpx.Client, httpx.AsyncClient
    exchanges: list[int] = []

    def exchange(request: httpx.Request) -> httpx.Response:
        _verify_assertion(request, signing)
        exchanges.append(1)
        return (
            oauth(request)
            if oauth
            else httpx.Response(
                200, json={"access_token": _TOKEN, "token_type": "Bearer", "expires_in": 3600}
            )
        )

    def sync_client(*, timeout: int, follow_redirects: bool) -> httpx.Client:
        assert follow_redirects is False
        return real_sync(
            timeout=timeout, follow_redirects=False, transport=httpx.MockTransport(exchange)
        )

    def directory(request: httpx.Request) -> httpx.Response:
        assert request.url.scheme == "https"
        assert request.url.host == "admin.googleapis.com"
        assert request.headers["Authorization"] == f"Bearer {_TOKEN}"
        return handler(request)

    def async_client(
        *, base_url: str, headers: dict[str, str], timeout: int, follow_redirects: bool
    ) -> httpx.AsyncClient:
        assert follow_redirects is False
        return real_async(
            base_url=base_url,
            headers=headers,
            timeout=timeout,
            follow_redirects=False,
            transport=httpx.MockTransport(directory),
        )

    monkeypatch.setattr(httpx, "Client", sync_client)
    monkeypatch.setattr(httpx, "AsyncClient", async_client)
    return exchanges


@dataclass
class Directory:
    member: dict[str, str] | None = None
    group: dict[str, str] = field(default_factory=lambda: dict(_GROUP))
    user: dict[str, str] = field(default_factory=lambda: dict(_USER))
    writes: list[tuple[str, dict[str, str] | None]] = field(default_factory=list)
    conflict: bool = False
    converge: bool = True

    def respond(self, request: httpx.Request) -> httpx.Response:
        path = request.url.path.removeprefix(_ROOT)
        if request.method == "GET":
            return self.read(path, request)
        body = json.loads(request.content) if request.method != "DELETE" else None
        self.writes.append((request.method, body))
        if self.converge:
            if request.method == "DELETE":
                self.member = None
            else:
                assert body is not None
                self.member = {**_MEMBER, "role": body["role"]}
        if self.conflict:
            return httpx.Response(409, json={"private": _ERROR_CANARY})
        return (
            httpx.Response(204)
            if request.method == "DELETE"
            else httpx.Response(200, json=self.member)
        )

    def read(self, path: str, request: httpx.Request) -> httpx.Response:
        if path == "/groups/group-1":
            return httpx.Response(200, json=self.group)
        if path == "/users/user-1":
            return httpx.Response(200, json=self.user)
        if path == "/groups/group-1/members":
            assert request.url.params["maxResults"] == "200"
            assert request.url.params["includeDerivedMembership"] == "false"
            return httpx.Response(200, json={"members": [self.member]} if self.member else {})
        assert path == "/groups/group-1/members/user-1"
        return httpx.Response(200, json=self.member) if self.member else httpx.Response(404)


@pytest.mark.asyncio
@pytest.mark.parametrize("initial", [None, "OWNER", "MANAGER", "MEMBER"])
@pytest.mark.parametrize("role", ["OWNER", "MANAGER", "MEMBER"])
async def test_grant_native_signing_observation_and_replay(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial, initial: str | None, role: str
) -> None:
    directory = Directory({**_MEMBER, "role": initial} if initial else None)
    exchanges = _transport(monkeypatch, signing, directory.respond)
    first = await _invoke(signing, "grant_group_membership", member_id="user-1", role=role)
    second = await _invoke(signing, "grant_group_membership", member_id="user-1", role=role)
    assert (
        first
        == second
        == {
            "group_id": "group-1",
            "member_id": "user-1",
            "type": "USER",
            "role": role,
            "presence": "present",
        }
    )
    expected = (
        []
        if initial == role
        else [
            ("PATCH", {"role": role})
            if initial
            else ("POST", {"email": _USER["primaryEmail"], "role": role})
        ]
    )
    assert directory.writes == expected
    assert exchanges == [1, 1]


@pytest.mark.asyncio
@pytest.mark.parametrize("present", [True, False])
async def test_revoke_only_relation_and_replay(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial, present: bool
) -> None:
    directory = Directory(dict(_MEMBER) if present else None)
    _transport(monkeypatch, signing, directory.respond)
    first = await _invoke(signing, "revoke_group_membership", member_id="user-1")
    assert first == await _invoke(signing, "revoke_group_membership", member_id="user-1")
    assert first == {
        "group_id": "group-1",
        "member_id": "user-1",
        "type": None,
        "role": None,
        "presence": "absent",
    }
    assert directory.writes == ([("DELETE", None)] if present else [])


@pytest.mark.asyncio
async def test_paginated_direct_list_reads_other_types_without_private_metadata(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial
) -> None:
    cursors: list[str] = []

    def respond(request: httpx.Request) -> httpx.Response:
        if request.url.path == f"{_ROOT}/groups/group-1":
            return httpx.Response(200, json=_GROUP)
        assert request.url.params["includeDerivedMembership"] == "false"
        cursor = request.url.params.get("pageToken", "")
        cursors.append(cursor)
        if not cursor:
            return httpx.Response(200, json={"members": [_MEMBER], "nextPageToken": "opaque+/=?"})
        return httpx.Response(
            200,
            json={
                "members": [
                    {"id": f"member-{kind}", "type": kind, "role": "MEMBER", "email": _ERROR_CANARY}
                    for kind in ("GROUP", "CUSTOMER", "EXTERNAL")
                ]
            },
        )

    _transport(monkeypatch, signing, respond)
    output = await _invoke(signing, "list_group_members")
    assert cursors == ["", "opaque+/=?"]
    assert [m["type"] for m in output["members"]] == ["USER", "GROUP", "CUSTOMER", "EXTERNAL"]
    assert all(
        set(m) == {"group_id", "member_id", "type", "role", "presence"} for m in output["members"]
    )
    assert _ERROR_CANARY not in json.dumps(output)


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ["GROUP", "CUSTOMER", "EXTERNAL"])
@pytest.mark.parametrize("operation", ["grant_group_membership", "revoke_group_membership"])
async def test_non_user_mutation_fails_closed(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial, kind: str, operation: str
) -> None:
    directory = Directory({**_MEMBER, "type": kind})
    _transport(monkeypatch, signing, directory.respond)
    inputs: dict[str, Any] = {"role": "MEMBER"} if operation.startswith("grant") else {}
    with pytest.raises(auth.GoogleWorkspaceError, match="only direct USER"):
        await _invoke(signing, operation, member_id="user-1", **inputs)
    assert not directory.writes


@pytest.mark.asyncio
@pytest.mark.parametrize("target", ["group_id", "member_id"])
@pytest.mark.parametrize("value", ["../user", "a/b", "%2f", "https://evil.test", "x\n", "", "a b"])
async def test_unsafe_identity_rejected_before_secret(
    signing: SigningMaterial, target: str, value: str
) -> None:
    resolved: list[SecretRef] = []
    inputs = {"group_id": "group-1", "member_id": "user-1", target: value}
    ctx = _ctx(signing.info, resolved)
    with pytest.raises(ValidationError):
        await _invoke(signing, "get_group_membership", ctx=ctx, **inputs)
    assert not resolved


@pytest.mark.asyncio
async def test_wrong_pin_rejected_before_secret_or_http() -> None:
    name = "google_workspace.grant_group_membership"
    pin = _pin(name).model_copy(update={"content_digest": "sha256:" + "0" * 64})
    with pytest.raises(PluginLoadError):
        find_action(name, expected=pin)


@pytest.mark.asyncio
@pytest.mark.parametrize("role", ["member", "admin", "ACTIVE", "", None])
async def test_role_requires_explicit_official_value(
    signing: SigningMaterial, role: object
) -> None:
    resolved: list[SecretRef] = []
    ctx = _ctx(signing.info, resolved)
    with pytest.raises(ValidationError):
        await _invoke(
            signing,
            "grant_group_membership",
            ctx=ctx,
            member_id="user-1",
            role=role,
        )
    assert not resolved


@pytest.mark.asyncio
@pytest.mark.parametrize(("present_in_get", "present_in_list"), [(True, False), (False, True)])
async def test_bare_404_and_contradictory_collection_are_not_absence(
    monkeypatch: pytest.MonkeyPatch,
    signing: SigningMaterial,
    present_in_get: bool,
    present_in_list: bool,
) -> None:
    directory = Directory()

    def respond(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/members/user-1"):
            return httpx.Response(200, json=_MEMBER) if present_in_get else httpx.Response(404)
        if request.url.path.endswith("/members"):
            return httpx.Response(200, json={"members": [_MEMBER]} if present_in_list else {})
        return directory.respond(request)

    _transport(monkeypatch, signing, respond)
    with pytest.raises(auth.GoogleWorkspaceError, match="contradictory"):
        await _invoke(signing, "get_group_membership", member_id="user-1")


@pytest.mark.asyncio
@pytest.mark.parametrize("status", [301, 302, 401, 403, 404, 409, 429, 500, 503])
async def test_group_inaccessible_never_absent_and_errors_sanitized(
    monkeypatch: pytest.MonkeyPatch,
    signing: SigningMaterial,
    status: int,
    caplog: pytest.LogCaptureFixture,
) -> None:
    def respond(request: httpx.Request) -> httpx.Response:
        assert request.url.path == f"{_ROOT}/groups/group-1"
        return httpx.Response(
            status, json={"error": _ERROR_CANARY}, headers={"Location": "https://evil.test"}
        )

    _transport(monkeypatch, signing, respond)
    caplog.set_level(logging.DEBUG)
    with pytest.raises(auth.GoogleWorkspaceError) as caught:
        await _invoke(signing, "get_group_membership", member_id="user-1")
    assert _ERROR_CANARY not in str(caught.value) + caplog.text
    assert _TOKEN not in str(caught.value) + caplog.text
    assert caught.value.__cause__ is None


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("resource", "field", "value"),
    [
        ("group", "id", "other"),
        ("group", "email", "team@external.test"),
        ("user", "id", "other"),
        ("user", "primaryEmail", "user@external.test"),
    ],
)
async def test_fresh_group_and_user_identity_domain_guards(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial, resource: str, field: str, value: str
) -> None:
    directory = Directory()
    getattr(directory, resource)[field] = value
    _transport(monkeypatch, signing, directory.respond)
    with pytest.raises(auth.GoogleWorkspaceError):
        await _invoke(signing, "grant_group_membership", member_id="user-1", role="MEMBER")
    assert not directory.writes


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "page",
    [
        None,
        [],
        {"members": None},
        {"members": {}},
        {"members": [{"id": "user-1"}]},
        {"members": [{**_MEMBER, "type": "UNKNOWN"}]},
        {"nextPageToken": None},
        {"members": [], "nextPageToken": "more"},
        {"members": [*[_MEMBER] * 201]},
    ],
)
async def test_malformed_or_incomplete_page_fails_closed(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial, page: object
) -> None:
    def respond(request: httpx.Request) -> httpx.Response:
        return httpx.Response(200, json=_GROUP if request.url.path.endswith("group-1") else page)

    _transport(monkeypatch, signing, respond)
    with pytest.raises(auth.GoogleWorkspaceError):
        await _invoke(signing, "list_group_members")


@pytest.mark.asyncio
@pytest.mark.parametrize("mode", ["repeat", "no-progress", "conflict", "cap"])
async def test_pagination_repetition_duplicates_and_cap(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial, mode: str
) -> None:
    monkeypatch.setattr(plugin, "_MAX_PAGES", 2)
    pages: list[int] = []

    def respond(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("group-1"):
            return httpx.Response(200, json=_GROUP)
        pages.append(1)
        member = (
            {**_MEMBER, "id": f"user-{len(pages)}"} if mode in ("repeat", "cap") else dict(_MEMBER)
        )
        if mode == "conflict" and len(pages) > 1:
            member["role"] = "OWNER"
        cursor = "same" if mode == "repeat" else str(len(pages))
        return httpx.Response(200, json={"members": [member], "nextPageToken": cursor})

    _transport(monkeypatch, signing, respond)
    with pytest.raises(auth.GoogleWorkspaceError):
        await _invoke(signing, "list_group_members")
    assert pages == [1, 1]


@pytest.mark.asyncio
@pytest.mark.parametrize("operation", ["grant_group_membership", "revoke_group_membership"])
@pytest.mark.parametrize("converge", [True, False])
async def test_conflict_accepted_only_after_fresh_convergence(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial, operation: str, converge: bool
) -> None:
    directory = Directory(
        dict(_MEMBER) if operation.startswith("revoke") else None, conflict=True, converge=converge
    )
    _transport(monkeypatch, signing, directory.respond)
    inputs: dict[str, Any] = {"role": "MEMBER"} if operation.startswith("grant") else {}
    if converge:
        await _invoke(signing, operation, member_id="user-1", **inputs)
    else:
        with pytest.raises(auth.GoogleWorkspaceError, match="did not converge"):
            await _invoke(signing, operation, member_id="user-1", **inputs)
    assert len(directory.writes) == 1


@pytest.mark.asyncio
async def test_lost_post_response_next_invocation_observes_without_blind_retry(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial
) -> None:
    directory = Directory()

    def respond(request: httpx.Request) -> httpx.Response:
        response = directory.respond(request)
        if request.method == "POST":
            raise httpx.ReadTimeout(_ERROR_CANARY, request=request)
        return response

    _transport(monkeypatch, signing, respond)
    with pytest.raises(auth.GoogleWorkspaceError, match="observe before retry"):
        await _invoke(signing, "grant_group_membership", member_id="user-1", role="MEMBER")
    output = await _invoke(signing, "grant_group_membership", member_id="user-1", role="MEMBER")
    assert output["presence"] == "present"
    assert len(directory.writes) == 1


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("field", "value"),
    [
        ("type", "authorized_user"),
        ("token_uri", "https://evil.test/token"),
        ("universe_domain", "evil.test"),
        ("private_key", _ERROR_CANARY),
        ("client_email", "admin@example.test"),
    ],
)
async def test_bad_credential_rejected_without_network_or_private_error(
    signing: SigningMaterial, field: str, value: str, caplog: pytest.LogCaptureFixture
) -> None:
    info = {**signing.info, field: value}
    ctx = _ctx(info)
    with pytest.raises(auth.GoogleWorkspaceError) as caught:
        await _invoke(signing, "get_group_membership", ctx=ctx, member_id="user-1")
    assert _ERROR_CANARY not in str(caught.value) + caplog.text
    assert caught.value.__cause__ is None


@pytest.mark.asyncio
@pytest.mark.parametrize("value", [None, "", 5, True, {}, "contains space"])
async def test_invalid_oauth_token_never_reaches_directory(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial, value: object
) -> None:
    directory_calls: list[int] = []

    def directory(_request: httpx.Request) -> httpx.Response:
        directory_calls.append(1)
        return httpx.Response(200, json=_GROUP)

    def oauth(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200, json={"access_token": value, "token_type": "Bearer", "expires_in": 3600}
        )

    exchanges = _transport(monkeypatch, signing, directory, oauth)
    with pytest.raises(auth.GoogleWorkspaceError, match="invalid OAuth"):
        await _invoke(signing, "get_group_membership", member_id="user-1")
    assert len(exchanges) == 1
    assert not directory_calls


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "fields",
    [
        {"expires_in": True},
        {"expires_in": 0},
        {"expires_in": "3600"},
        {"expires_in": 1},
        {"token_type": "Basic"},
    ],
)
async def test_unusable_token_metadata_rejected(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial, fields: dict[str, object]
) -> None:
    def oauth(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200, json={"access_token": _TOKEN, "token_type": "Bearer", "expires_in": 3600, **fields}
        )

    _transport(monkeypatch, signing, Directory().respond, oauth)
    with pytest.raises(auth.GoogleWorkspaceError, match="invalid OAuth"):
        await _invoke(signing, "get_group_membership", member_id="user-1")


@pytest.mark.asyncio
@pytest.mark.parametrize("status", [302, 400, 401, 403, 429, 500, 503])
async def test_native_oauth_errors_not_retried_or_logged(
    monkeypatch: pytest.MonkeyPatch,
    signing: SigningMaterial,
    status: int,
    caplog: pytest.LogCaptureFixture,
) -> None:
    def oauth(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(status, json={"error": _ERROR_CANARY, "error_description": _TOKEN})

    exchanges = _transport(monkeypatch, signing, Directory().respond, oauth)
    caplog.set_level(logging.DEBUG)
    with pytest.raises(auth.GoogleWorkspaceError) as caught:
        await _invoke(signing, "get_group_membership", member_id="user-1")
    assert len(exchanges) == 1
    assert _ERROR_CANARY not in str(caught.value) + caplog.text
    assert _TOKEN not in str(caught.value) + caplog.text
    assert "BEGIN PRIVATE KEY" not in caplog.text
    assert caught.value.__cause__ is None


@pytest.mark.asyncio
async def test_native_expiry_refresh_and_memory_reuse(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial
) -> None:
    exchanges = _transport(monkeypatch, signing, Directory().respond)
    credentials = auth.delegated_credentials(
        SecretStr(json.dumps(signing.info)), "admin@example.test"
    )
    assert await auth.access_token(credentials) == _TOKEN
    assert await auth.access_token(credentials) == _TOKEN
    assert len(exchanges) == 1
    credentials.expiry = datetime.now(UTC).replace(tzinfo=None) - timedelta(seconds=1)
    assert await auth.access_token(credentials) == _TOKEN
    assert exchanges == [1, 1]


@pytest.mark.asyncio
async def test_missing_secret_and_external_admin_fail_before_exchange(
    signing: SigningMaterial,
) -> None:
    async def missing(_ref: SecretRef) -> SecretStr:
        raise KeyError("secret not found")

    missing_ctx = ActionContext(secret_resolver=missing)
    spec = find_action(
        "google_workspace.get_group_membership",
        expected=_pin("google_workspace.get_group_membership"),
    )
    with pytest.raises(KeyError, match="secret"):
        await spec.invoke(
            missing_ctx, {"source": _SOURCE, "group_id": "group-1", "member_id": "user-1"}
        )
    resolved: list[SecretRef] = []
    ctx = _ctx(signing.info, resolved)
    with pytest.raises(ValidationError):
        await spec.invoke(
            ctx,
            {
                "source": {**_SOURCE, "delegated_admin": "admin@outside.test"},
                "group_id": "group-1",
                "member_id": "user-1",
            },
        )
    assert not resolved


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "mode", ["wrong-id", "wrong-type", "wrong-role", "malformed", "reflect-token"]
)
async def test_write_response_identity_type_role_and_private_body_rejected(
    monkeypatch: pytest.MonkeyPatch,
    signing: SigningMaterial,
    mode: str,
    caplog: pytest.LogCaptureFixture,
) -> None:
    directory = Directory()

    def respond(request: httpx.Request) -> httpx.Response:
        if request.method != "POST":
            return directory.respond(request)
        member = dict(_MEMBER)
        if mode == "wrong-id":
            member["id"] = "other"
        elif mode == "wrong-type":
            member["type"] = "GROUP"
        elif mode == "wrong-role":
            member["role"] = "OWNER"
        elif mode == "malformed":
            return httpx.Response(200, content=_ERROR_CANARY)
        else:
            member["email"] = _TOKEN
        return httpx.Response(200, json=member)

    _transport(monkeypatch, signing, respond)
    caplog.set_level(logging.DEBUG)
    with pytest.raises(auth.GoogleWorkspaceError) as caught:
        await _invoke(signing, "grant_group_membership", member_id="user-1", role="MEMBER")
    assert _ERROR_CANARY not in str(caught.value) + caplog.text
    assert _TOKEN not in str(caught.value) + caplog.text


@pytest.mark.asyncio
@pytest.mark.parametrize("mode", ["wrong-id", "different-role", "different-type"])
async def test_single_member_and_collection_must_agree(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial, mode: str
) -> None:
    directory = Directory(dict(_MEMBER))

    def respond(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/members/user-1"):
            field, value = {
                "wrong-id": ("id", "other"),
                "different-role": ("role", "OWNER"),
                "different-type": ("type", "GROUP"),
            }[mode]
            return httpx.Response(200, json={**_MEMBER, field: value})
        return directory.respond(request)

    _transport(monkeypatch, signing, respond)
    with pytest.raises(auth.GoogleWorkspaceError):
        await _invoke(signing, "get_group_membership", member_id="user-1")


@pytest.mark.asyncio
@pytest.mark.parametrize("mode", ["timeout", "transport", "malformed-json"])
async def test_oauth_transport_and_json_failures_sanitized_and_not_retried(
    monkeypatch: pytest.MonkeyPatch,
    signing: SigningMaterial,
    mode: str,
    caplog: pytest.LogCaptureFixture,
) -> None:
    def oauth(request: httpx.Request) -> httpx.Response:
        if mode == "timeout":
            raise httpx.ReadTimeout(_ERROR_CANARY, request=request)
        if mode == "transport":
            raise httpx.ConnectError(_ERROR_CANARY, request=request)
        return httpx.Response(200, content=_ERROR_CANARY)

    exchanges = _transport(monkeypatch, signing, Directory().respond, oauth)
    caplog.set_level(logging.DEBUG)
    with pytest.raises(auth.GoogleWorkspaceError) as caught:
        await _invoke(signing, "get_group_membership", member_id="user-1")
    assert exchanges == [1]
    assert _ERROR_CANARY not in str(caught.value) + caplog.text
    assert _TOKEN not in str(caught.value) + caplog.text


@pytest.mark.asyncio
async def test_native_oauth_success_does_not_log_key_assertion_token_or_private_metadata(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial, caplog: pytest.LogCaptureFixture
) -> None:
    def oauth(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200,
            json={
                "access_token": _TOKEN,
                "token_type": "Bearer",
                "expires_in": 3600,
                "private": _ERROR_CANARY,
            },
        )

    _transport(monkeypatch, signing, Directory(dict(_MEMBER)).respond, oauth)
    caplog.set_level(logging.DEBUG)
    await _invoke(signing, "get_group_membership", member_id="user-1")
    assert _TOKEN not in caplog.text
    assert _ERROR_CANARY not in caplog.text
    assert "BEGIN PRIVATE KEY" not in caplog.text
    assert "assertion=" not in caplog.text


@pytest.mark.asyncio
@pytest.mark.parametrize("status", [401, 403, 404, 429, 500])
async def test_mutation_failure_no_blind_retry(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial, status: int
) -> None:
    directory = Directory()
    writes: list[int] = []

    def respond(request: httpx.Request) -> httpx.Response:
        if request.method == "POST":
            writes.append(1)
            return httpx.Response(status, json={"error": _ERROR_CANARY})
        return directory.respond(request)

    _transport(monkeypatch, signing, respond)
    with pytest.raises(auth.GoogleWorkspaceError):
        await _invoke(signing, "grant_group_membership", member_id="user-1", role="MEMBER")
    assert writes == [1]


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "operation",
    [
        "list_group_members",
        "get_group_membership",
        "grant_group_membership",
        "revoke_group_membership",
    ],
)
@pytest.mark.parametrize("source_state", ["named", "inline", "missing", "invalid"])
async def test_native_preview_uses_examples_without_provider_or_secret_io(
    monkeypatch: pytest.MonkeyPatch, operation: str, source_state: str
) -> None:
    source_reads: list[str] = []

    async def source(name: str) -> dict[str, str]:
        source_reads.append(name)
        if name == "missing-google":
            raise KeyError("source not configured")
        return dict(_SOURCE)

    provider_entry = Mock(side_effect=AssertionError("Preview entered provider handler"))
    secret = AsyncMock(side_effect=AssertionError("Preview resolved a secret"))
    oauth = Mock(side_effect=AssertionError("Preview exchanged OAuth credentials"))
    directory = AsyncMock(side_effect=AssertionError("Preview queried Directory"))
    monkeypatch.setattr(plugin, "_directory", provider_entry)
    monkeypatch.setattr(ActionContext, "secret", secret)
    monkeypatch.setattr(httpx.Client, "request", oauth)
    monkeypatch.setattr(httpx.AsyncClient, "request", directory)
    name = f"google_workspace.{operation}"
    source_input = {
        "named": "configured-google",
        "inline": _SOURCE,
        "missing": "missing-google",
        "invalid": {},
    }[source_state]
    inputs: dict[str, object] = {"source": source_input, "group_id": "input-group"}
    if operation != "list_group_members":
        inputs["member_id"] = "input-user"
    if operation == "grant_group_membership":
        inputs["role"] = "OWNER"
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
    assert (
        provider_entry.call_count
        == secret.call_count
        == oauth.call_count
        == directory.call_count
        == 0
    )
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
        if operation == "list_group_members"
        else [output.model_dump()]
    )
    assert all(member["group_id"].startswith("example-") for member in members)
    assert all(member["member_id"].startswith("example-") for member in members)
    assert all(
        member["presence"] == ("absent" if operation == "revoke_group_membership" else "present")
        for member in members
    )

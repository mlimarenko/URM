"""Installed SDK actions with native PS256 and synthetic, isolated vendor transport."""

from __future__ import annotations

import asyncio
import json
from collections.abc import Callable
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from typing import Any
from unittest.mock import AsyncMock

import httpx
import jwt
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa
from pydantic import SecretStr, ValidationError
from urm_access_yandex_cloud import auth, plugin

from urm_worker.plugins import ActionContext, ActionSpec, SecretRef, find_action, load_manifest
from urm_worker.plugins.loader import PluginLoadError
from urm_worker.template_contract import ActionPin

SOURCE = {"organization_id": "org-1", "service_account_ref": "secret://source/yandex-key"}
INPUTS = {
    "source": SOURCE,
    "subject_type": "userAccount",
    "subject_id": "user-1",
    "role_id": "example.role",
}
_TOKEN = "synthetic-iam-token"
_CANARY = "private-vendor-body"
_ORG = f"{auth.ORGANIZATION_URI}org-1"
_TWO = 2
_ONE_HOUR = 3600


@dataclass
class SigningMaterial:
    key: rsa.RSAPrivateKey = field(repr=False)
    info: dict[str, str] = field(repr=False)


@pytest.fixture(autouse=True)
def no_vendor_network(monkeypatch: pytest.MonkeyPatch) -> None:
    async def blocked(_self: httpx.AsyncHTTPTransport, _request: httpx.Request) -> httpx.Response:
        raise AssertionError("Unexpected real network")

    monkeypatch.setattr(httpx.AsyncHTTPTransport, "handle_async_request", blocked)


@pytest.fixture(scope="session")
def signing() -> SigningMaterial:
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    return SigningMaterial(
        key,
        {
            "id": "key-1",
            "service_account_id": "service-1",
            "private_key": key.private_bytes(
                serialization.Encoding.PEM,
                serialization.PrivateFormat.PKCS8,
                serialization.NoEncryption(),
            ).decode(),
        },
    )


def context(signing: SigningMaterial) -> tuple[ActionContext, list[SecretRef]]:
    resolved: list[SecretRef] = []

    async def resolve(ref: SecretRef) -> SecretStr:
        resolved.append(ref)
        return SecretStr(json.dumps(signing.info))

    return ActionContext(secret_resolver=resolve), resolved


def spec(name: str) -> ActionSpec:
    owner = next(p for p in load_manifest().plugins if p.package == "access-yandex-cloud")
    action = next(a for a in owner.actions if a.name == f"yandex_cloud.{name}")
    return find_action(
        action.name,
        expected=ActionPin(
            name=action.name,
            package=owner.package,
            content_digest=owner.content_digest,
            inputs_schema=action.inputs.model_json_schema(),
            outputs_schema=action.outputs.model_json_schema(),
            form_check=False,
            undo=None,
        ),
    )


def transport(
    monkeypatch: pytest.MonkeyPatch,
    signing: SigningMaterial,
    handler: Callable[[httpx.Request], httpx.Response],
) -> list[str]:
    real_client = httpx.AsyncClient
    requests: list[str] = []

    def respond(request: httpx.Request) -> httpx.Response:
        requests.append(str(request.url))
        if str(request.url) == auth.TOKEN_URI:
            assert request.method == "POST"
            assertion = json.loads(request.content)["jwt"]
            claims = jwt.decode(
                assertion,
                signing.key.public_key(),
                algorithms=["PS256"],
                issuer="service-1",
                audience=auth.TOKEN_URI,
            )
            assert jwt.get_unverified_header(assertion)["kid"] == "key-1"
            assert 0 < claims["exp"] - claims["iat"] <= _ONE_HOUR
            return httpx.Response(
                200,
                json={
                    "iamToken": _TOKEN,
                    "expiresAt": (datetime.now(UTC) + timedelta(hours=1)).isoformat(),
                },
            )
        assert request.headers["authorization"] == f"Bearer {_TOKEN}"
        assert request.url.host in {
            "iam.api.cloud.yandex.net",
            "organization-manager.api.cloud.yandex.net",
            "operation.api.cloud.yandex.net",
        }
        return handler(request)

    def client(**kwargs: Any) -> httpx.AsyncClient:  # noqa: ANN401 — forwards HTTPX constructor
        assert kwargs["follow_redirects"] is False
        return real_client(**kwargs, transport=httpx.MockTransport(respond))

    monkeypatch.setattr(httpx, "AsyncClient", client)
    return requests


@dataclass
class Organization:
    bindings: list[dict[str, Any]] = field(default_factory=list)
    writes: list[dict[str, Any]] = field(default_factory=list)
    mode: str = "done"
    member: dict[str, Any] = field(
        default_factory=lambda: {
            "sub": "user-1",
            "subType": "USER_ACCOUNT",
            "email": "private@example.test",
        }
    )
    operation_reads: int = 0

    def respond(self, request: httpx.Request) -> httpx.Response:  # noqa: PLR0911 — vendor routes
        url = str(request.url).split("?")[0]
        if url == f"{_ORG}/users":
            return httpx.Response(200, json={"users": [{"subjectClaims": self.member}]})
        if url == f"{auth.ROLES_URI}/example.role":
            return httpx.Response(200, json={"id": "example.role"})
        if url == f"{_ORG}:listAccessBindings":
            return httpx.Response(200, json={"accessBindings": self.bindings})
        if url == f"{_ORG}:updateAccessBindings":
            assert request.method == "POST"
            body = json.loads(request.content)
            self.writes.append(body)
            delta = body["accessBindingDeltas"][0]
            if self.mode != "nonconvergence":
                if delta["action"] == "ADD":
                    self.bindings.append(delta["accessBinding"])
                else:
                    self.bindings.remove(delta["accessBinding"])
            if self.mode == "lost":
                raise httpx.ReadError(_CANARY, request=request)
            if self.mode in {"conflict", "nonconvergence"}:
                return httpx.Response(409, json={"message": _CANARY})
            if self.mode == "failure":
                return httpx.Response(
                    200,
                    json={
                        "id": "operation-1",
                        "done": True,
                        "error": {"code": 7, "message": _CANARY},
                    },
                )
            return httpx.Response(
                200,
                json={
                    "id": "operation-1",
                    "done": self.mode == "done",
                    **({"response": {}} if self.mode == "done" else {}),
                },
            )
        if url == f"{auth.OPERATIONS_URI}operation-1":
            self.operation_reads += 1
            return httpx.Response(
                200,
                json={
                    "id": "operation-1",
                    "done": self.mode != "pending",
                    **({"response": {}} if self.mode != "pending" else {}),
                },
            )
        raise AssertionError(f"Unexpected synthetic request {request.method} {request.url.path}")


def binding(
    subject: str = "user-1", role: str = "example.role", kind: str = "userAccount"
) -> dict[str, Any]:
    return {"roleId": role, "subject": {"id": subject, "type": kind}}


@pytest.mark.asyncio
@pytest.mark.parametrize("operation", ["grant_role", "revoke_role"])
async def test_exact_tuple_converges_replay_does_not_write(
    monkeypatch: pytest.MonkeyPatch,
    signing: SigningMaterial,
    operation: str,
) -> None:
    unrelated = [binding(role="other.role"), binding("user-2"), binding("allUsers", kind="system")]
    org = Organization(bindings=[*unrelated, *([binding()] if operation == "revoke_role" else [])])
    calls = transport(monkeypatch, signing, org.respond)
    ctx, resolved = context(signing)
    for _ in range(2):
        result = await spec(operation).invoke(ctx, INPUTS)
        assert result.model_dump()["presence"] == (
            "present" if operation == "grant_role" else "absent"
        )
    assert len(org.writes) == 1
    assert org.writes[0] == {
        "accessBindingDeltas": [
            {"action": "ADD" if operation == "grant_role" else "REMOVE", "accessBinding": binding()}
        ]
    }
    assert all(item in org.bindings for item in unrelated)
    assert calls.count(auth.TOKEN_URI) == _TWO
    assert len(resolved) == _TWO
    assert all(str(ref) == SOURCE["service_account_ref"] for ref in resolved)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "mode", ["conflict", "lost", "async", "nonconvergence", "failure", "pending"]
)
async def test_ambiguous_and_async_delta(
    monkeypatch: pytest.MonkeyPatch,
    signing: SigningMaterial,
    mode: str,
) -> None:
    monkeypatch.setattr(asyncio, "sleep", AsyncMock())
    org = Organization(mode=mode)
    transport(monkeypatch, signing, org.respond)
    ctx, _ = context(signing)
    if mode in {"nonconvergence", "failure", "pending"}:
        action_spec = spec("grant_role")
        with pytest.raises(auth.YandexCloudError) as caught:
            await action_spec.invoke(ctx, INPUTS)
        assert _CANARY not in str(caught.value)
    else:
        assert (await spec("grant_role").invoke(ctx, INPUTS)).model_dump()["presence"] == "present"
    assert len(org.writes) == 1
    assert org.operation_reads == (
        plugin._OPERATION_POLLS if mode == "pending" else int(mode == "async")
    )


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "invalid",
    [
        {"subject_type": "system"},
        {"subject_type": "serviceAccount"},
        {"subject_id": "../other"},
        {"role_id": "role/other"},
        {"role_id": ".."},
        {"source": {**SOURCE, "organization_id": "../other"}},
    ],
)
async def test_input_rejected_before_effects(
    signing: SigningMaterial, invalid: dict[str, object]
) -> None:
    ctx, resolved = context(signing)
    action_spec = spec("grant_role")
    with pytest.raises(ValidationError):
        await action_spec.invoke(ctx, {**INPUTS, **invalid})
    assert not resolved


@pytest.mark.asyncio
@pytest.mark.parametrize("terminal", ["success", "error"])
async def test_final_allowed_operation_poll_is_evaluated(
    monkeypatch: pytest.MonkeyPatch,
    signing: SigningMaterial,
    terminal: str,
) -> None:
    poll_limit = 30
    interval = AsyncMock()
    monkeypatch.setattr(asyncio, "sleep", interval)
    org = Organization(mode="pending")

    def respond(request: httpx.Request) -> httpx.Response:
        response = org.respond(request)
        if (
            request.url.host == "operation.api.cloud.yandex.net"
            and org.operation_reads == poll_limit
        ):
            result = (
                {"response": {}}
                if terminal == "success"
                else {"error": {"code": 7, "message": _CANARY}}
            )
            return httpx.Response(200, json={"id": "operation-1", "done": True, **result})
        return response

    calls = transport(monkeypatch, signing, respond)
    ctx, _ = context(signing)
    started = asyncio.get_running_loop().time()
    if terminal == "error":
        action_spec = spec("grant_role")
        with pytest.raises(auth.YandexCloudError, match="Yandex operation failed") as caught:
            await action_spec.invoke(ctx, INPUTS)
        assert _CANARY not in str(caught.value)
        assert sum(":listAccessBindings" in url for url in calls) == 1
    else:
        output = await spec("grant_role").invoke(ctx, INPUTS)
        assert output.model_dump() == {
            "organization_id": "org-1",
            "subject_type": "userAccount",
            "subject_id": "user-1",
            "role_id": "example.role",
            "presence": "present",
        }
        assert calls[-1].split("?")[0] == f"{_ORG}:listAccessBindings"
        assert binding() in org.bindings
    assert asyncio.get_running_loop().time() - started < auth.ACTION_TIMEOUT
    assert org.operation_reads == poll_limit
    assert interval.await_count == poll_limit
    assert len(org.writes) == 1


@pytest.mark.asyncio
@pytest.mark.parametrize("reply", ["lost", "conflict", "server-error"])
@pytest.mark.parametrize("converged", [True, False])
async def test_revoke_ambiguous_reply_requires_fresh_convergence(
    monkeypatch: pytest.MonkeyPatch,
    signing: SigningMaterial,
    reply: str,
    converged: bool,
) -> None:
    unrelated = [binding(role="other.role"), binding("user-2")]
    org = Organization(
        bindings=[binding(), *unrelated], mode="done" if converged else "nonconvergence"
    )

    def respond(request: httpx.Request) -> httpx.Response:
        response = org.respond(request)
        if request.url.path.endswith(":updateAccessBindings"):
            if reply == "lost":
                raise httpx.ReadError(_CANARY, request=request)
            return httpx.Response(409 if reply == "conflict" else 500, text=_CANARY)
        return response

    calls = transport(monkeypatch, signing, respond)
    ctx, _ = context(signing)
    if converged:
        output = await spec("revoke_role").invoke(ctx, INPUTS)
        assert output.model_dump()["presence"] == "absent"
        # The next activity attempt observes absence and never repeats the POST.
        assert (await spec("revoke_role").invoke(ctx, INPUTS)).model_dump()["presence"] == "absent"
    else:
        action_spec = spec("revoke_role")
        with pytest.raises(auth.YandexCloudError, match="binding did not converge") as caught:
            await action_spec.invoke(ctx, INPUTS)
        assert _CANARY not in str(caught.value)
    assert calls[-1].split("?")[0] == f"{_ORG}:listAccessBindings"
    assert len(org.writes) == 1
    assert org.writes[0] == {
        "accessBindingDeltas": [{"action": "REMOVE", "accessBinding": binding()}]
    }
    assert org.bindings == (unrelated if converged else [binding(), *unrelated])


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "member",
    [
        {"sub": "other", "subType": "USER_ACCOUNT"},
        {"sub": "user-1", "subType": "SERVICE_ACCOUNT"},
        {"sub": "user-1", "subType": "USER_ACCOUNT", "federation": {"id": "federation-1"}},
        {"sub": "user-1", "subType": "USER_ACCOUNT", "federation": {"name": "bad"}},
    ],
)
async def test_only_observed_nonfederated_member_is_mutable(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial, member: dict[str, Any]
) -> None:
    org = Organization(member=member)
    transport(monkeypatch, signing, org.respond)
    ctx, _ = context(signing)
    action_spec = spec("grant_role")
    with pytest.raises(auth.YandexCloudError):
        await action_spec.invoke(ctx, INPUTS)
    assert not org.writes


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("action_name", "field", "items"),
    [
        (
            "list_accounts",
            "users",
            [
                {"subjectClaims": {"sub": "user-1", "subType": "USER_ACCOUNT"}},
                {"subjectClaims": {"sub": "user-2", "subType": "INVITEE"}},
            ],
        ),
        ("list_roles", "roles", [{"id": "example.role"}, {"id": "other.role"}]),
        (
            "list_bindings",
            "accessBindings",
            [binding(), binding("allAuthenticatedUsers", kind="system")],
        ),
    ],
)
async def test_complete_pagination(
    monkeypatch: pytest.MonkeyPatch,
    signing: SigningMaterial,
    action_name: str,
    field: str,
    items: list[dict[str, Any]],
) -> None:
    def respond(request: httpx.Request) -> httpx.Response:
        assert request.url.params["pageSize"] == "100"
        second = request.url.params["pageToken"] == "next"
        return httpx.Response(
            200, json={field: [items[int(second)]], **({} if second else {"nextPageToken": "next"})}
        )

    transport(monkeypatch, signing, respond)
    ctx, _ = context(signing)
    result = await spec(action_name).invoke(ctx, {"source": SOURCE})
    assert len(next(iter(result.model_dump().values()))) == _TWO


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "payload",
    [
        {"accessBindings": None},
        {"accessBindings": [binding(), binding()]},
        {"accessBindings": [binding()], "nextPageToken": "cycle"},
        {"nextPageToken": None},
        {
            "accessBindings": [
                {"roleId": "example.role", "subject": {"id": "user-1", "type": "unknown"}}
            ]
        },
    ],
)
async def test_bad_pages_are_not_absence(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial, payload: dict[str, Any]
) -> None:
    transport(monkeypatch, signing, lambda _: httpx.Response(200, json=payload))
    ctx, _ = context(signing)
    action_spec = spec("get_binding")
    with pytest.raises(auth.YandexCloudError):
        await action_spec.invoke(ctx, INPUTS)


@pytest.mark.asyncio
async def test_omitted_empty_collection_is_absence(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial
) -> None:
    transport(monkeypatch, signing, lambda _: httpx.Response(200, json={}))
    ctx, _ = context(signing)
    assert (await spec("get_binding").invoke(ctx, INPUTS)).model_dump()["presence"] == "absent"


@pytest.mark.asyncio
@pytest.mark.parametrize("status", [401, 403, 404, 429, 302])
async def test_rejected_reads_do_not_infer_absence(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial, status: int
) -> None:
    calls = transport(
        monkeypatch,
        signing,
        lambda _: httpx.Response(
            status, json={"message": _CANARY}, headers={"Location": "https://example.invalid/"}
        ),
    )
    ctx, _ = context(signing)
    action_spec = spec("get_binding")
    with pytest.raises(auth.YandexCloudError) as caught:
        await action_spec.invoke(ctx, INPUTS)
    assert _CANARY not in str(caught.value)
    assert len(calls) == _TWO


@pytest.mark.asyncio
async def test_preview_and_pin_failures_have_zero_effects(signing: SigningMaterial) -> None:
    ctx, resolved = context(signing)
    owner = next(p for p in load_manifest().plugins if p.package == "access-yandex-cloud")
    for action in owner.actions:
        assert action.undo is None
        assert not action.form_check
        inp = INPUTS if action.inputs is plugin.BindingIn else {"source": SOURCE}
        preview = await action.invoke(ctx, inp, dry_run=True)
        action.outputs.model_validate(preview.model_dump())
        pin = ActionPin(
            name=action.name,
            package=owner.package,
            content_digest=owner.content_digest,
            inputs_schema=action.inputs.model_json_schema(),
            outputs_schema=action.outputs.model_json_schema(),
            form_check=False,
            undo=None,
        )
        pin_copy = pin.model_copy(update={"content_digest": "wrong"})
        with pytest.raises(PluginLoadError):
            find_action(action.name, expected=pin_copy)
    assert not resolved


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "key_change", [{"id": ""}, {"service_account_id": "bad/id"}, {"private_key": "not-a-key"}]
)
async def test_bad_authorized_key_never_authenticates(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial, key_change: dict[str, str]
) -> None:
    calls = transport(monkeypatch, signing, lambda _: httpx.Response(200, json={}))
    bad = SigningMaterial(signing.key, {**signing.info, **key_change})
    ctx, resolved = context(bad)
    action_spec = spec("list_roles")
    with pytest.raises(auth.YandexCloudError, match="invalid authorized key"):
        await action_spec.invoke(ctx, {"source": SOURCE})
    assert len(resolved) == 1
    assert not calls


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "payload",
    [
        {"iamToken": _TOKEN, "expiresAt": "bad"},
        {"iamToken": _TOKEN, "expiresAt": "2000-01-01T00:00:00Z"},
        {"iamToken": _TOKEN, "expiresAt": "2999-01-01T00:00:00Z"},
        {"iamToken": _TOKEN, "expiresAt": "2030-01-01T00:00:00"},
        {"iamToken": None, "expiresAt": "bad"},
    ],
)
async def test_bad_iam_expiry_is_sanitized(
    signing: SigningMaterial, payload: dict[str, object]
) -> None:
    async with httpx.AsyncClient(
        transport=httpx.MockTransport(lambda _: httpx.Response(200, json=payload))
    ) as client:
        credentials = SecretStr(json.dumps(signing.info))
        with pytest.raises(auth.YandexCloudError) as caught:
            await auth.access_token(client, credentials)
    assert _TOKEN not in str(caught.value)


@pytest.mark.asyncio
@pytest.mark.parametrize("status", [401, 403, 429, 302])
async def test_iam_rejection_is_sanitized(signing: SigningMaterial, status: int) -> None:
    async with httpx.AsyncClient(
        follow_redirects=False,
        transport=httpx.MockTransport(lambda _: httpx.Response(status, text=_CANARY)),
    ) as client:
        credentials = SecretStr(json.dumps(signing.info))
        with pytest.raises(auth.YandexCloudError) as caught:
            await auth.access_token(client, credentials)
    assert _CANARY not in str(caught.value)


@pytest.mark.asyncio
async def test_role_not_found_blocks_delta(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial
) -> None:
    org = Organization()

    def respond(request: httpx.Request) -> httpx.Response:
        return (
            httpx.Response(404)
            if request.url.path.startswith("/iam/v1/roles/")
            else org.respond(request)
        )

    transport(monkeypatch, signing, respond)
    ctx, _ = context(signing)
    action_spec = spec("grant_role")
    with pytest.raises(auth.YandexCloudError):
        await action_spec.invoke(ctx, INPUTS)
    assert not org.writes


@pytest.mark.asyncio
async def test_operation_cancellation_propagates(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial
) -> None:
    org = Organization(mode="pending")
    transport(monkeypatch, signing, org.respond)
    monkeypatch.setattr(asyncio, "sleep", AsyncMock(side_effect=asyncio.CancelledError))
    ctx, _ = context(signing)
    action_spec = spec("grant_role")
    with pytest.raises(asyncio.CancelledError):
        await action_spec.invoke(ctx, INPUTS)
    assert len(org.writes) == 1


@pytest.mark.asyncio
async def test_body_limit_fails_closed(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial
) -> None:
    transport(
        monkeypatch, signing, lambda _: httpx.Response(200, content=b"x" * (auth._BODY_LIMIT + 1))
    )
    ctx, _ = context(signing)
    action_spec = spec("list_roles")
    with pytest.raises(auth.YandexCloudError, match="response limit"):
        await action_spec.invoke(ctx, {"source": SOURCE})


@pytest.mark.asyncio
async def test_page_limit_fails_closed(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial
) -> None:
    monkeypatch.setattr(plugin, "_MAX_PAGES", 1)
    transport(monkeypatch, signing, lambda _: httpx.Response(200, json={"nextPageToken": "next"}))
    ctx, _ = context(signing)
    action_spec = spec("list_roles")
    with pytest.raises(auth.YandexCloudError, match="pagination limit"):
        await action_spec.invoke(ctx, {"source": SOURCE})


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "operation",
    [
        {"id": "different-operation", "done": True, "response": {}},
        {"id": "operation-1", "done": True},
        {"id": "operation-1", "done": True, "error": {}, "response": {}},
        {"id": "operation-1", "done": False, "response": {}},
    ],
)
async def test_bad_operation_observation_is_not_success(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial, operation: dict[str, object]
) -> None:
    org = Organization(mode="async")

    def respond(request: httpx.Request) -> httpx.Response:
        return (
            httpx.Response(200, json=operation)
            if request.url.host == "operation.api.cloud.yandex.net"
            else org.respond(request)
        )

    transport(monkeypatch, signing, respond)
    monkeypatch.setattr(asyncio, "sleep", AsyncMock())
    ctx, _ = context(signing)
    action_spec = spec("grant_role")
    with pytest.raises(auth.YandexCloudError):
        await action_spec.invoke(ctx, INPUTS)
    assert len(org.writes) == 1


@pytest.mark.asyncio
async def test_observation_supports_all_documented_subjects_without_claims(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial
) -> None:
    claims = [
        {
            "subjectClaims": {
                "sub": f"subject-{index}",
                "subType": kind,
                "email": "private@example.test",
                **({"federation": {"id": "fed-1", "name": "private"}} if index == 0 else {}),
            }
        }
        for index, kind in enumerate(("USER_ACCOUNT", "SERVICE_ACCOUNT", "GROUP", "INVITEE"))
    ]
    transport(monkeypatch, signing, lambda _: httpx.Response(200, json={"users": claims}))
    ctx, _ = context(signing)
    accounts = (await spec("list_accounts").invoke(ctx, {"source": SOURCE})).model_dump()
    assert all(not a["mutable"] for a in accounts["accounts"])
    assert "private" not in json.dumps(accounts)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("name", "payload"),
    [
        ("list_roles", {"roles": None}),
        (
            "list_roles",
            {
                "roles": [
                    {"id": "example.role"},
                    {"id": "example.role", "description": "contradiction"},
                ]
            },
        ),
        ("list_accounts", {"users": None}),
        (
            "list_accounts",
            {
                "users": [
                    {"subjectClaims": {"sub": "user-1", "subType": "USER_ACCOUNT"}},
                    {"subjectClaims": {"sub": "user-1", "subType": "SERVICE_ACCOUNT"}},
                ]
            },
        ),
    ],
)
async def test_account_and_role_lists_reject_contradictions(
    monkeypatch: pytest.MonkeyPatch, signing: SigningMaterial, name: str, payload: dict[str, object]
) -> None:
    transport(monkeypatch, signing, lambda _: httpx.Response(200, json=payload))
    ctx, _ = context(signing)
    action_spec = spec(name)
    with pytest.raises(auth.YandexCloudError):
        await action_spec.invoke(ctx, {"source": SOURCE})


@pytest.mark.asyncio
async def test_action_deadline_is_sanitized(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(plugin, "ACTION_TIMEOUT", 0)

    async def unresolved(_ref: SecretRef) -> SecretStr:
        await asyncio.Future[None]()
        raise AssertionError("Unreachable")

    action_spec = spec("list_roles")
    action_context = ActionContext(secret_resolver=unresolved)
    with pytest.raises(auth.YandexCloudError, match="action deadline exceeded"):
        await action_spec.invoke(action_context, {"source": SOURCE})

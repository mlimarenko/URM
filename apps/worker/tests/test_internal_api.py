from __future__ import annotations

import json
import logging
from asyncio import CancelledError
from datetime import UTC, datetime
from types import SimpleNamespace
from typing import Any, Literal, TypedDict, cast
from uuid import UUID, uuid4

import httpx
import pytest
from pydantic import BaseModel, ValidationError
from temporalio import activity

from urm_worker import internal_api as internal_api_module
from urm_worker.grant_contract import AcquiredGrantWrite, PendingGrantWrite
from urm_worker.internal_api import (
    CatalogSyncError,
    GrantLifecycleError,
    InternalApiError,
    ManifestRegistrationError,
    PeopleCreateError,
    SecretResolutionError,
    SecretStoreError,
    SourceSyncError,
    StepSecretWrite,
    ToolResultCleanupGoneError,
    ToolResultDeliveryError,
    admit_person_create,
    check_offboarding_access,
    claim_grant_write,
    fetch_secret,
    list_expired_unrevoked,
    list_pending_grants_for_apply,
    list_pending_grants_for_remove,
    list_pending_offboardings,
    list_pending_people_creates,
    load_offboarding_mailboxes,
    mark_offboarding_started,
    mark_sync_started,
    mark_template_run_finished,
    mark_template_run_started,
    path_segment,
    prepare_grant_notices,
    register_manifest,
    report_grant_apply,
    report_grant_removed,
    report_offboarding_result,
    report_person_create_result,
    report_run_canceled,
    report_run_steps,
    report_step_tools,
    request_scheduled_run,
    revoke_expired_grant,
    secret_resolver,
    store_step_secret,
    sync_catalog,
    sync_mailboxes,
)
from urm_worker.logging import JsonFormatter
from urm_worker.people_contract import PendingPersonCreate
from urm_worker.person_offboarding_contract import (
    MAIL_STALWART_KIND,
    AccessClosureResult,
    OffboardingMailbox,
    PendingOffboarding,
)
from urm_worker.plugins import ActionContext, SecretRef, action, load_manifest
from urm_worker.plugins.actions import action_spec
from urm_worker.plugins.manifest import Manifest, PluginManifest
from urm_worker.plugins.resources import ResourceRef
from urm_worker.run_contract import RunStep, RunStepsReport, ToolResultBatch, ToolResultInput
from urm_worker.sync_contract import MailboxBatch, MailboxRecord


@pytest.mark.parametrize("outcome", ["success", "http_error", "transport_error", "canceled"])
@pytest.mark.parametrize("in_activity", [False, True])
@pytest.mark.asyncio
async def test_internal_request_timing_is_numeric_and_preserves_errors(
    outcome: str,
    in_activity: bool,
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    clock = iter([0.0, 1.0, 3.0])
    monkeypatch.setattr(internal_api_module, "perf_counter", lambda: next(clock))
    canary = "request-timing-private-payload-canary"
    run_id = str(uuid4())
    monkeypatch.setattr(activity, "in_activity", lambda: in_activity)
    monkeypatch.setattr(
        activity,
        "info",
        lambda: SimpleNamespace(workflow_run_id=run_id, workflow_id=canary),
    )

    async def handler(request: httpx.Request) -> httpx.Response:
        if outcome == "transport_error":
            raise httpx.ConnectError(canary, request=request)
        if outcome == "canceled":
            raise CancelledError(canary)
        return httpx.Response(500 if outcome == "http_error" else 200, json={"value": canary})

    endpoint = internal_api_module._Endpoint(
        "http://api", uuid4().hex, httpx.MockTransport(handler)
    )
    with caplog.at_level(logging.INFO, logger="urm_worker.internal_api"):
        if outcome == "success":
            response = await endpoint.request("POST", "/internal/profile", json={"value": canary})
            assert response.status_code == httpx.codes.OK
        else:
            expected_error = {
                "http_error": httpx.HTTPStatusError,
                "transport_error": httpx.ConnectError,
                "canceled": CancelledError,
            }[outcome]
            with pytest.raises(expected_error):
                await endpoint.request("POST", "/internal/profile", json={"value": canary})

    records = [record for record in caplog.records if record.name == "urm_worker.internal_api"]
    assert len(records) == 1
    record = records[0]
    assert record.getMessage() == "internal API request duration"
    assert record.exc_info is None
    rendered = JsonFormatter().format(record)
    fields = json.loads(rendered)
    milliseconds_per_second = 1000
    assert fields["duration_ms"] == 3 * milliseconds_per_second
    assert fields["client_setup_ms"] == milliseconds_per_second
    assert fields["status_code"] == {"success": 200, "http_error": 500}.get(outcome)
    assert fields["temporal_run_id"] == (run_id if in_activity else None)
    assert canary not in rendered
    assert endpoint.internal_token not in rendered
    assert "/internal/profile" not in rendered
    assert "http://api" not in rendered


class GreetIn(BaseModel):
    name: str


class GreetOut(BaseModel):
    message: str


@action(
    "test.greet",
    inputs=GreetIn,
    outputs=GreetOut,
    undo="test.ungreet",
    example_output={"message": "hi"},
)
async def greet(_ctx: ActionContext, inp: GreetIn) -> GreetOut:
    return GreetOut(message=f"hi {inp.name}")


def _manifest() -> Manifest:
    spec = action_spec(greet)
    assert spec is not None
    plugin = PluginManifest(
        package="test-package",
        providers=(),
        actions=(spec,),
        content_digest=_TEST_DIGEST,
        distribution_version="9.9.9",
    )
    return Manifest(plugins=(plugin,))


#: Канонический вид идентичности на проводе: ровно ``sha256:`` и 64 строчные
#: hex-цифры; версия — отображаемая метадата дистрибутива.
_TEST_DIGEST = "sha256:" + "0123456789abcdef" * 4


@pytest.mark.asyncio
async def test_successful_registration_returns_the_reported_counts() -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(200, json={"providers": 0, "actions": 1})

    summary = await register_manifest(
        _manifest(),
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    assert summary.providers == 0
    assert summary.actions == 1


@pytest.mark.asyncio
async def test_request_carries_the_bearer_token_and_the_expected_path() -> None:
    seen: dict[str, str | None] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["url"] = str(request.url)
        seen["auth"] = request.headers.get("authorization")
        return httpx.Response(200, json={"providers": 0, "actions": 1})

    await register_manifest(
        _manifest(),
        api_url="http://api.internal:8090",
        internal_token="my-token",
        transport=httpx.MockTransport(handler),
    )

    assert seen["url"] == "http://api.internal:8090/internal/plugins/manifest"
    assert seen["auth"] == "Bearer my-token"


@pytest.mark.asyncio
async def test_request_body_mirrors_the_action_spec_field_for_field() -> None:
    seen: dict[str, object] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["body"] = json.loads(request.content)
        return httpx.Response(200, json={"providers": 0, "actions": 1})

    await register_manifest(
        _manifest(),
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    body = seen["body"]
    assert isinstance(body, dict)
    plugin = body["plugins"][0]
    assert plugin["package"] == "test-package"
    assert plugin["content_digest"] == _TEST_DIGEST
    assert plugin["distribution_version"] == "9.9.9"
    assert plugin["providers"] == []
    action_payload = plugin["actions"][0]
    assert action_payload["name"] == "test.greet"
    assert action_payload["undo"] == "test.ungreet"
    assert action_payload["form_check"] is False
    assert action_payload["example_output"] == {"message": "hi"}
    assert action_payload["inputs_schema"] == GreetIn.model_json_schema()
    assert action_payload["outputs_schema"] == GreetOut.model_json_schema()


@pytest.mark.asyncio
async def test_a_non_2xx_response_raises_manifest_registration_error() -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(401, text="unauthorized")

    manifest = _manifest()
    transport = httpx.MockTransport(handler)
    with pytest.raises(ManifestRegistrationError):
        await register_manifest(
            manifest,
            api_url="http://api.internal",
            internal_token="wrong",
            transport=transport,
        )


@pytest.mark.asyncio
async def test_a_network_failure_raises_manifest_registration_error() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        raise httpx.ConnectError("connection refused", request=request)

    manifest = _manifest()
    transport = httpx.MockTransport(handler)
    with pytest.raises(ManifestRegistrationError):
        await register_manifest(
            manifest,
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )


@pytest.mark.asyncio
async def test_registering_the_real_example_plugin_manifest_never_logs_a_resolved_secret(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Значение секрета не появляется в логах
    регистрации. Манифест структурно не может нести разрешённое значение —
    `_manifest_payload` берёт только `model_json_schema()` у классов,
    никогда вызванный `ctx.secret()`; проверяется, что в лог не попадает
    даже сам bearer-токен запроса. Тест не вакуумный ровно настолько,
    насколько `caplog.text` доказанно не пуст — тот же приём, что в
    `test_plugin_actions.py::test_invoking_an_action_that_resolves_a_secret_never_logs_its_value`.
    """
    manifest = load_manifest()

    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(200, json={"providers": 1, "actions": 1})

    with caplog.at_level(logging.DEBUG):
        await register_manifest(
            manifest,
            api_url="http://api.internal",
            internal_token="bearer-token-must-not-be-logged",
            transport=httpx.MockTransport(handler),
        )

    assert "registered plugin manifest" in caplog.text
    assert "bearer-token-must-not-be-logged" not in caplog.text


@pytest.mark.asyncio
async def test_catalog_sync_parses_the_mixed_statuses_of_the_response() -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200,
            json={
                "items": [
                    {"name": "onboarding", "status": "unchanged", "revision": 1, "error": None},
                    {"name": "access-revoke", "status": "created", "revision": 1, "error": None},
                    {"name": "changed", "status": "updated", "revision": 2, "error": None},
                    {
                        "name": "bad",
                        "status": "rejected",
                        "revision": None,
                        "error": "unknown action 'x'",
                    },
                ]
            },
        )

    summary = await sync_catalog(
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    assert [item.name for item in summary.items] == [
        "onboarding",
        "access-revoke",
        "changed",
        "bad",
    ]
    assert [item.status for item in summary.items] == [
        "unchanged",
        "created",
        "updated",
        "rejected",
    ]
    assert [item.revision for item in summary.items] == [1, 1, 2, None]
    assert summary.items[-1].error == "unknown action 'x'"


@pytest.mark.parametrize("revision", [1, 2**63 - 1])
@pytest.mark.asyncio
async def test_catalog_sync_preserves_positive_i64_revision(revision: int) -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200,
            json={
                "items": [
                    {"name": "process", "status": "updated", "revision": revision, "error": None}
                ]
            },
        )

    summary = await sync_catalog(
        api_url="http://api.internal", internal_token="tok", transport=httpx.MockTransport(handler)
    )
    assert summary.items[0].revision == revision


@pytest.mark.parametrize(
    "item",
    [
        *(
            {"name": "process", "status": "updated", "revision": revision, "error": None}
            for revision in (0, -1, True, 1.0, "1", 2**63)
        ),
        {"name": "process", "status": "unchanged", "error": None},
        {"name": "process", "status": "unchanged", "version": 1, "error": None},
        {"name": "process", "status": "unchanged", "revision": 1, "version": 1, "error": None},
        *(
            {"name": "process", "status": status, "revision": 1, "error": None}
            for status in ("versioned", "published")
        ),
    ],
)
@pytest.mark.asyncio
async def test_catalog_sync_rejects_incompatible_item(item: dict[str, object]) -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(200, json={"items": [item]})

    mock_transport = httpx.MockTransport(handler)
    with pytest.raises(CatalogSyncError):
        await sync_catalog(
            api_url="http://api.internal",
            internal_token="tok",
            transport=mock_transport,
        )


@pytest.mark.asyncio
async def test_catalog_sync_posts_without_a_body_and_carries_the_bearer_token() -> None:
    seen: dict[str, str | None] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["method"] = request.method
        seen["url"] = str(request.url)
        seen["auth"] = request.headers.get("authorization")
        seen["body"] = request.content.decode()
        return httpx.Response(200, json={"items": []})

    summary = await sync_catalog(
        api_url="http://api.internal:8090",
        internal_token="my-token",
        transport=httpx.MockTransport(handler),
    )

    assert summary.items == []
    assert seen["method"] == "POST"
    assert seen["url"] == "http://api.internal:8090/internal/catalog/sync"
    assert seen["auth"] == "Bearer my-token"
    assert seen["body"] == ""


@pytest.mark.asyncio
async def test_a_non_2xx_response_raises_catalog_sync_error() -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(401, text="unauthorized")

    # Транспорт собран до блока с одним падающим вызовом: внутри
    # ``pytest.raises`` остаётся ровно одно обращение, которое может бросить.
    transport = httpx.MockTransport(handler)
    with pytest.raises(CatalogSyncError):
        await sync_catalog(
            api_url="http://api.internal",
            internal_token="wrong",
            transport=transport,
        )


@pytest.mark.asyncio
async def test_a_network_failure_raises_catalog_sync_error() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        raise httpx.ConnectError("connection refused", request=request)

    transport = httpx.MockTransport(handler)
    with pytest.raises(CatalogSyncError):
        await sync_catalog(
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )


@pytest.mark.parametrize(
    "response",
    [
        pytest.param(httpx.Response(200, text="<html>proxy</html>"), id="not-json"),
        pytest.param(
            httpx.Response(200, json={"items": [{"name": "x", "status": "removed"}]}),
            id="unknown-status",
        ),
    ],
)
@pytest.mark.asyncio
async def test_a_2xx_with_an_unexpected_body_raises_catalog_sync_error(
    response: httpx.Response,
) -> None:
    """2xx с неразбираемым телом — та же деградация, что сетевая ошибка.

    Воркер только запускает синхронизацию: ответ, который он не понял (не
    JSON или неизвестный ``status``), обязан стать ``CatalogSyncError``, а не
    необработанным ``ValueError``, который уронил бы старт.
    """

    def handler(_request: httpx.Request) -> httpx.Response:
        return response

    transport = httpx.MockTransport(handler)
    with pytest.raises(CatalogSyncError):
        await sync_catalog(
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )


@pytest.mark.asyncio
async def test_fetch_secret_returns_the_value_from_the_secrets_endpoint() -> None:
    seen: dict[str, str | None] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["url"] = str(request.url)
        seen["auth"] = request.headers.get("authorization")
        return httpx.Response(200, json={"name": "ldap.bind", "value": "hunter2"})

    secret = await fetch_secret(
        "ldap.bind",
        api_url="http://api.internal:8090/",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    assert secret.get_secret_value() == "hunter2"
    assert seen["url"] == "http://api.internal:8090/internal/secrets/ldap.bind"
    assert seen["auth"] == "Bearer tok"


@pytest.mark.asyncio
async def test_fetch_secret_percent_encodes_the_name_path_segment() -> None:
    seen: dict[str, bytes] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["raw_path"] = request.url.raw_path
        return httpx.Response(200, json={"value": "not-logged"})

    await fetch_secret(
        "config/a?b#c",
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    assert seen["raw_path"] == b"/internal/secrets/config%2Fa%3Fb%23c"


@pytest.mark.asyncio
async def test_fetch_secret_never_logs_the_value_even_at_debug(
    caplog: pytest.LogCaptureFixture,
) -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(200, json={"name": "ldap.bind", "value": "hunter2-canary"})

    with caplog.at_level(logging.DEBUG):
        await fetch_secret(
            "ldap.bind",
            api_url="http://api.internal",
            internal_token="tok",
            transport=httpx.MockTransport(handler),
        )

    assert "resolved secret ldap.bind" in caplog.text
    assert "hunter2-canary" not in caplog.text


@pytest.mark.asyncio
async def test_an_unknown_secret_name_raises_secret_resolution_error() -> None:
    """404 — ошибка конфигурации источника, а не пустой секрет."""

    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(404, text="no secret with this name")

    transport = httpx.MockTransport(handler)
    with pytest.raises(SecretResolutionError):
        await fetch_secret(
            "missing",
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )


@pytest.mark.asyncio
async def test_secret_resolver_feeds_action_context() -> None:
    """Боевой путь `ctx.secret()` → `GET /internal/secrets/{name}`."""

    def handler(request: httpx.Request) -> httpx.Response:
        name = request.url.path.rsplit("/", 1)[-1]
        return httpx.Response(200, json={"name": name, "value": f"value-of-{name}"})

    ctx = ActionContext(
        secret_resolver=secret_resolver(
            api_url="http://api.internal",
            internal_token="tok",
            transport=httpx.MockTransport(handler),
        )
    )

    secret = await ctx.secret(SecretRef("ldap.bind"))

    assert secret.get_secret_value() == "value-of-ldap.bind"


@pytest.mark.asyncio
async def test_secret_resolver_accepts_a_transport_reference() -> None:
    seen: dict[str, str] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["path"] = request.url.path
        return httpx.Response(200, json={"value": "test-value"})

    resolver = secret_resolver(
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    secret = await resolver(SecretRef("secret://ldap.bind"))

    assert secret.get_secret_value() == "test-value"
    assert seen["path"] == "/internal/secrets/ldap.bind"


@pytest.mark.asyncio
async def test_store_step_secret_posts_attempt_and_value_without_logging_value(
    caplog: pytest.LogCaptureFixture,
) -> None:
    seen: dict[str, object] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["path"] = request.url.path
        seen["body"] = json.loads(request.content)
        return httpx.Response(204)

    with caplog.at_level(logging.DEBUG):
        await store_step_secret(
            "11111111-1111-4111-8111-111111111111",
            StepSecretWrite.model_validate(
                {
                    "attempt": 2,
                    "name": "step-run-1-password",
                    "value": "canary-stored-not-a-real-secret",
                }
            ),
            api_url="http://api.internal",
            internal_token="tok",
            transport=httpx.MockTransport(handler),
        )

    assert seen == {
        "path": "/internal/journal/steps/11111111-1111-4111-8111-111111111111/secrets",
        "body": {
            "attempt": 2,
            "name": "step-run-1-password",
            "value": "canary-stored-not-a-real-secret",
        },
    }
    assert "stored secret step-run-1-password" in caplog.text
    assert "canary-stored-not-a-real-secret" not in caplog.text


@pytest.mark.asyncio
@pytest.mark.parametrize("status", [400, 401, 404, 409, 410, 503])
async def test_store_step_secret_errors_do_not_retain_payload(status: int) -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(status, text="private response diagnostic")

    transport = httpx.MockTransport(handler)
    write = StepSecretWrite.model_validate(
        {
            "attempt": 2,
            "name": "step-run-1-password",
            "value": "canary-stored-not-a-real-secret",
        }
    )
    with pytest.raises(SecretStoreError) as captured:
        await store_step_secret(
            "11111111-1111-4111-8111-111111111111",
            write,
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )
    assert captured.value.__cause__ is None
    assert captured.value.__suppress_context__
    assert "canary-stored-not-a-real-secret" not in str(captured.value)
    assert "private response diagnostic" not in str(captured.value)


@pytest.mark.asyncio
async def test_store_step_secret_encodes_one_step_path_segment() -> None:
    attempt = 3

    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.raw_path == b"/internal/journal/steps/step%2Fa%3Fb%23c/secrets"
        assert json.loads(request.content)["attempt"] == attempt
        return httpx.Response(204)

    await store_step_secret(
        "step/a?b#c",
        StepSecretWrite.model_validate(
            {"attempt": attempt, "name": "output-ref", "value": "synthetic-output"}
        ),
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )


def test_step_secret_write_does_not_expose_value_in_repr_or_json() -> None:
    write = StepSecretWrite.model_validate(
        {"attempt": 1, "name": "output-ref", "value": "synthetic-output"}
    )
    assert "synthetic-output" not in repr(write)
    assert "synthetic-output" not in write.model_dump_json()


_GRANT = PendingGrantWrite(
    grant_id="11111111-1111-4111-8111-111111111111",
    member_ref=ResourceRef(
        source_id=UUID(int=1), resource_type="user", external_id=str(UUID(int=2))
    ),
    group_ref=ResourceRef(
        source_id=UUID(int=1), resource_type="group", external_id=str(UUID(int=3))
    ),
    source_kind="directory.ldap",
    source_config={"allow_writes": True},
)
_ACQUIRED_GRANT = AcquiredGrantWrite.model_validate(
    {
        **_GRANT.model_dump(mode="json"),
        "package": "urm-directory-ldap",
        "content_digest": "sha256:" + "0" * 64,
        "resource_spec": {
            "version": 1,
            "types": [
                {
                    "name": "user",
                    "title": "Users",
                    "identity_attribute": "id",
                    "attributes": [
                        {
                            "name": "id",
                            "title": "ID",
                            "value_type": "string",
                            "mutation_class": "protected",
                        }
                    ],
                }
            ],
        },
    }
)
#: Срок, который тик видел в списке должных; тело запроса штампа несёт его.
_OPERATION_ID = "22222222-2222-4222-8222-222222222222"


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ["apply", "remove"])
@pytest.mark.parametrize(
    ("claimed", "record_present"), [(True, True), (False, False), (False, True), (True, False)]
)
async def test_write_claim_wire_contract(
    kind: Literal["apply", "remove"], claimed: bool, record_present: bool
) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        assert request.method == "POST"
        assert request.url.path == f"/internal/grants/{_GRANT.grant_id}/write-claim"
        assert request.headers["authorization"] == "Bearer tok"
        assert json.loads(request.content) == {"operation_id": _OPERATION_ID, "kind": kind}
        return httpx.Response(
            200,
            json={
                "claimed": claimed,
                "record": _ACQUIRED_GRANT.model_dump(mode="json") if record_present else None,
            },
        )

    record = await claim_grant_write(
        _GRANT.grant_id,
        operation_id=_OPERATION_ID,
        kind=kind,
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )
    assert record == (_ACQUIRED_GRANT if claimed and record_present else None)


@pytest.mark.asyncio
async def test_repeated_write_claim_with_same_operation_does_not_reuse_record() -> None:
    requests: list[dict[str, object]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        requests.append(json.loads(request.content))
        won = len(requests) == 1
        return httpx.Response(
            200,
            json={
                "claimed": won,
                "record": _ACQUIRED_GRANT.model_dump(mode="json") if won else None,
            },
        )

    transport = httpx.MockTransport(handler)
    first = await claim_grant_write(
        _GRANT.grant_id,
        operation_id=_OPERATION_ID,
        kind="remove",
        api_url="http://api.internal",
        internal_token="tok",
        transport=transport,
    )
    replay = await claim_grant_write(
        _GRANT.grant_id,
        operation_id=_OPERATION_ID,
        kind="remove",
        api_url="http://api.internal",
        internal_token="tok",
        transport=transport,
    )
    assert first == _ACQUIRED_GRANT
    assert replay is None
    assert requests == [{"operation_id": _OPERATION_ID, "kind": "remove"}] * 2


@pytest.mark.asyncio
@pytest.mark.parametrize("status", [401, 409, 500])
async def test_write_claim_http_failure_is_closed(status: int) -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(status)

    transport = httpx.MockTransport(handler)
    with pytest.raises(GrantLifecycleError, match="failed to claim"):
        await claim_grant_write(
            _GRANT.grant_id,
            operation_id=_OPERATION_ID,
            kind="remove",
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "payload",
    [
        {"claimed": "true", "record": _ACQUIRED_GRANT.model_dump(mode="json")},
        {"claimed": 1, "record": _ACQUIRED_GRANT.model_dump(mode="json")},
        {"claimed": True},
        {"claimed": True, "record": {"grant_id": _GRANT.grant_id}},
    ],
)
async def test_write_claim_rejects_malformed_authorization(payload: dict[str, object]) -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(200, json=payload)

    transport = httpx.MockTransport(handler)
    with pytest.raises(ValidationError):
        await claim_grant_write(
            _GRANT.grant_id,
            operation_id=_OPERATION_ID,
            kind="apply",
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )


@pytest.mark.asyncio
async def test_write_claim_rejects_a_different_grant() -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200,
            json={
                "claimed": True,
                "record": {**_ACQUIRED_GRANT.model_dump(mode="json"), "grant_id": _OPERATION_ID},
            },
        )

    transport = httpx.MockTransport(handler)
    with pytest.raises(GrantLifecycleError, match="different grant"):
        await claim_grant_write(
            _GRANT.grant_id,
            operation_id=_OPERATION_ID,
            kind="apply",
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )


@pytest.mark.asyncio
async def test_list_pending_grants_for_apply_reads_the_api_payload() -> None:
    seen: dict[str, str] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["path"] = request.url.path
        return httpx.Response(200, json=[_GRANT.model_dump(mode="json")])

    grants = await list_pending_grants_for_apply(
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    assert seen["path"] == "/internal/grants/pending-apply"
    assert grants == [_GRANT]


@pytest.mark.asyncio
async def test_list_pending_grants_for_remove_reads_the_api_payload() -> None:
    seen: dict[str, str] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["path"] = request.url.path
        return httpx.Response(200, json=[_GRANT.model_dump(mode="json")])

    grants = await list_pending_grants_for_remove(
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    assert seen["path"] == "/internal/grants/pending-remove"
    assert grants == [_GRANT]


@pytest.mark.asyncio
async def test_report_grant_apply_posts_the_outcome() -> None:
    seen: dict[str, object] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["path"] = request.url.path
        seen["body"] = json.loads(request.content)
        return httpx.Response(200, json={"grant_id": _GRANT.grant_id, "apply_state": "ready"})

    await report_grant_apply(
        _GRANT.grant_id,
        operation_id=_OPERATION_ID,
        ok=False,
        owned=False,
        error="directory writes are disabled",
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    assert seen["path"] == f"/internal/grants/{_GRANT.grant_id}/apply-result"
    assert seen["body"] == {
        "operation_id": _OPERATION_ID,
        "ok": False,
        "error": "directory writes are disabled",
        "owned": False,
    }


@pytest.mark.asyncio
async def test_report_grant_removed_posts_the_outcome() -> None:
    seen: dict[str, object] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["path"] = request.url.path
        seen["body"] = json.loads(request.content)
        return httpx.Response(
            200, json={"grant_id": _GRANT.grant_id, "membership_removed_at": "2031-01-01T00:00:00Z"}
        )

    await report_grant_removed(
        _GRANT.grant_id,
        operation_id=_OPERATION_ID,
        ok=True,
        error=None,
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    assert seen["path"] == f"/internal/grants/{_GRANT.grant_id}/remove-result"
    assert seen["body"] == {"operation_id": _OPERATION_ID, "ok": True, "error": None}


@pytest.mark.asyncio
async def test_revoke_expired_grant_posts_an_empty_body() -> None:
    seen: dict[str, object] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["path"] = request.url.path
        seen["body"] = json.loads(request.content)
        return httpx.Response(200, json={"grant_id": _GRANT.grant_id, "revoked_at": "2031-01-01Z"})

    await revoke_expired_grant(
        _GRANT.grant_id,
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    assert seen["path"] == f"/internal/grants/{_GRANT.grant_id}/revoke-expired"
    assert seen["body"] == {}


@pytest.mark.asyncio
async def test_list_expired_unrevoked_returns_the_grant_ids() -> None:
    seen: dict[str, str] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["path"] = request.url.path
        return httpx.Response(200, json=[{"grant_id": _GRANT.grant_id}])

    grant_ids = await list_expired_unrevoked(
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    assert seen["path"] == "/internal/grants/expired-unrevoked"
    assert grant_ids == [_GRANT.grant_id]


@pytest.mark.asyncio
async def test_a_non_2xx_response_raises_grant_lifecycle_error() -> None:
    """Каждый новый вызов жизненного цикла переводит сбой транспорта в один
    класс ошибки: решение о продолжении батча принимает воркфлоу."""

    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(409, text="conflict")

    transport = httpx.MockTransport(handler)
    with pytest.raises(GrantLifecycleError):
        await report_grant_apply(
            _GRANT.grant_id,
            operation_id=_OPERATION_ID,
            ok=True,
            owned=True,
            error=None,
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )
    with pytest.raises(GrantLifecycleError):
        await list_pending_grants_for_apply(
            api_url="http://api.internal", internal_token="tok", transport=transport
        )
    with pytest.raises(GrantLifecycleError):
        await revoke_expired_grant(
            _GRANT.grant_id,
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )


@pytest.mark.asyncio
async def test_preparation_maps_a_non_2xx_to_redacted_grant_lifecycle_error() -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(409, text="private-response-canary")

    transport = httpx.MockTransport(handler)
    with pytest.raises(GrantLifecycleError, match=r"^failed to prepare grant notices$"):
        await prepare_grant_notices(
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )


def _mailbox_batch() -> MailboxBatch:
    return MailboxBatch(
        source_id="11111111-2222-4333-8444-555555555555",
        mailboxes=[
            MailboxRecord(external_id="acc-1", address="ada.engine@urm.test", enabled=True),
            MailboxRecord(
                external_id="acc-2",
                address="bram.compiler@urm.test",
                enabled=False,
                quota_bytes=1073741824,
                used_bytes=0,
            ),
        ],
    )


@pytest.mark.asyncio
async def test_sync_mailboxes_posts_the_batch_and_returns_the_count() -> None:
    seen: dict[str, object] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["url"] = str(request.url)
        seen["auth"] = request.headers.get("authorization")
        seen["body"] = json.loads(request.content)
        return httpx.Response(200, json={"mailboxes": 2})

    batch = _mailbox_batch()

    count = await sync_mailboxes(
        batch,
        api_url="http://api.internal:8090/",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    assert count == len(batch.mailboxes)
    assert seen["url"] == "http://api.internal:8090/internal/sync/mailboxes"
    assert seen["auth"] == "Bearer tok"
    assert seen["body"] == batch.model_dump()


@pytest.mark.asyncio
async def test_sync_mailboxes_maps_a_rejected_batch_to_source_sync_error() -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(404, text="unknown source")

    transport = httpx.MockTransport(handler)

    with pytest.raises(SourceSyncError):
        await sync_mailboxes(
            {"source_id": "11111111-2222-4333-8444-555555555555", "mailboxes": []},
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )


_PERSON = PendingPersonCreate(
    request_id="11111111-1111-4111-8111-111111111111",
)


@pytest.mark.asyncio
async def test_list_pending_people_creates_reads_the_api_payload() -> None:
    seen: dict[str, str] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["path"] = request.url.path
        return httpx.Response(200, json=[_PERSON.model_dump()])

    requests = await list_pending_people_creates(
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    assert seen["path"] == "/internal/people/pending-create"
    assert requests == [_PERSON]


@pytest.mark.asyncio
async def test_person_admission_posts_only_empty_body_and_no_identity_payload() -> None:
    seen: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        seen.append(request)
        return httpx.Response(200, json={"id": "opaque-ticket"})

    await admit_person_create(
        _PERSON.request_id,
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )
    assert seen[0].url.path == f"/internal/people/{_PERSON.request_id}/resource-operation"
    assert json.loads(seen[0].content) == {}


@pytest.mark.asyncio
async def test_person_settlement_rejects_mismatched_request_id() -> None:
    transport = httpx.MockTransport(
        lambda _request: httpx.Response(
            200, json={"request_id": "22222222-2222-4222-8222-222222222222", "state": "created"}
        )
    )
    with pytest.raises(PeopleCreateError, match="identity mismatch"):
        await report_person_create_result(
            _PERSON.request_id,
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )


@pytest.mark.asyncio
async def test_report_person_create_result_posts_the_outcome_and_returns_the_state() -> None:
    seen: dict[str, object] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["path"] = request.url.path
        seen["body"] = json.loads(request.content)
        return httpx.Response(200, json={"request_id": _PERSON.request_id, "state": "created"})

    state = await report_person_create_result(
        _PERSON.request_id,
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    assert seen["path"] == f"/internal/people/{_PERSON.request_id}/create-result"
    assert seen["body"] == {}
    assert state == "created"


@pytest.mark.asyncio
async def test_a_non_2xx_response_raises_people_create_error() -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(409, text="conflict")

    transport = httpx.MockTransport(handler)
    with pytest.raises(PeopleCreateError):
        await list_pending_people_creates(
            api_url="http://api.internal", internal_token="tok", transport=transport
        )
    with pytest.raises(PeopleCreateError):
        await report_person_create_result(
            _PERSON.request_id,
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )


@pytest.mark.asyncio
async def test_malformed_json_raises_instead_of_being_treated_as_an_empty_result() -> None:
    """Битый ответ — ошибка, а не «заявок нет»: молчаливый пустой список
    выглядел бы как успешный тик."""

    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(200, text="not json")

    transport = httpx.MockTransport(handler)
    with pytest.raises(json.JSONDecodeError):
        await list_pending_people_creates(
            api_url="http://api.internal", internal_token="tok", transport=transport
        )
    with pytest.raises(json.JSONDecodeError):
        await report_person_create_result(
            _PERSON.request_id,
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )


_OFFBOARDING_REQUEST_ID = "11111111-1111-4111-8111-111111111111"

_OFFBOARDING = PendingOffboarding(
    request_id=_OFFBOARDING_REQUEST_ID,
    person_id="22222222-2222-4222-8222-222222222222",
    display_name="Alice Adams",
    source_id="33333333-3333-4333-8333-333333333333",
    reason="left the company",
)

_OFFBOARDING_MAILBOX = OffboardingMailbox(
    address="alice@example.org",
    enabled=True,
    source_id="44444444-4444-4444-8444-444444444444",
    source_kind=MAIL_STALWART_KIND,
    source_config={"base_url": "http://stalwart", "admin_password_ref": "mail.admin"},
)


@pytest.mark.asyncio
async def test_list_pending_offboardings_parses_the_items() -> None:
    seen: dict[str, object] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["path"] = request.url.path
        return httpx.Response(200, json={"items": [_OFFBOARDING.model_dump()]})

    requests = await list_pending_offboardings(
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    assert seen["path"] == "/internal/offboarding/pending"
    assert requests == [_OFFBOARDING]


@pytest.mark.asyncio
async def test_mark_offboarding_started_posts_the_temporal_run_id() -> None:
    seen: dict[str, object] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["path"] = request.url.path
        seen["body"] = json.loads(request.content)
        return httpx.Response(200, json={})

    await mark_offboarding_started(
        _OFFBOARDING_REQUEST_ID,
        temporal_run_id="run-1",
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    assert seen["path"] == f"/internal/offboarding/{_OFFBOARDING_REQUEST_ID}/started"
    assert seen["body"] == {"temporal_run_id": "run-1"}


@pytest.mark.asyncio
@pytest.mark.parametrize("closed", [False, True])
async def test_check_offboarding_access_reads_closure_without_payload(closed: bool) -> None:
    seen: dict[str, object] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["path"] = request.url.path
        assert request.method == "GET"
        assert request.content == b""
        assert "Authorization" in request.headers
        return httpx.Response(200, json={"closed": closed})

    result = await check_offboarding_access(
        _OFFBOARDING_REQUEST_ID,
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    assert seen["path"] == f"/internal/offboarding/{_OFFBOARDING_REQUEST_ID}/access-closure"
    assert result == AccessClosureResult(closed=closed)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "payload",
    [
        {},
        {"closed": None},
        {"closed": 0},
        {"closed": 1},
        {"closed": "true"},
        {"closed": "false"},
        {"closed": True, "revoked": 0},
    ],
)
async def test_access_closure_rejects_missing_coerced_or_obsolete_fields(
    payload: dict[str, object],
) -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(200, json=payload)

    transport = httpx.MockTransport(handler)
    with pytest.raises(ValidationError):
        await check_offboarding_access(
            _OFFBOARDING_REQUEST_ID,
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )


@pytest.mark.asyncio
@pytest.mark.parametrize("error_type", [httpx.ConnectError, httpx.ReadTimeout])
async def test_access_closure_transport_failure_is_not_positive_proof(
    error_type: type[httpx.RequestError],
) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        raise error_type("unavailable", request=request)

    transport = httpx.MockTransport(handler)
    with pytest.raises(InternalApiError, match="failed to check access closure"):
        await check_offboarding_access(
            _OFFBOARDING_REQUEST_ID,
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )


@pytest.mark.asyncio
async def test_load_offboarding_mailboxes_parses_the_items_and_their_sources() -> None:
    seen: dict[str, object] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["path"] = request.url.path
        return httpx.Response(200, json={"items": [_OFFBOARDING_MAILBOX.model_dump()]})

    mailboxes = await load_offboarding_mailboxes(
        _OFFBOARDING_REQUEST_ID,
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    assert seen["path"] == f"/internal/offboarding/{_OFFBOARDING_REQUEST_ID}/mailboxes"
    assert mailboxes == [_OFFBOARDING_MAILBOX]
    assert mailboxes[0].source_config["admin_password_ref"] == "mail.admin"


@pytest.mark.asyncio
async def test_report_offboarding_result_posts_the_outcome() -> None:
    seen: dict[str, object] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["path"] = request.url.path
        seen["body"] = json.loads(request.content)
        return httpx.Response(200, json={})

    await report_offboarding_result(
        _OFFBOARDING_REQUEST_ID,
        ok=False,
        error="mailbox stayed enabled",
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    assert seen["path"] == f"/internal/offboarding/{_OFFBOARDING_REQUEST_ID}/result"
    assert seen["body"] == {"ok": False, "error": "mailbox stayed enabled"}


@pytest.mark.asyncio
async def test_a_non_2xx_offboarding_response_raises_internal_api_error() -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(409, text="conflict")

    transport = httpx.MockTransport(handler)
    with pytest.raises(InternalApiError):
        await list_pending_offboardings(
            api_url="http://api.internal", internal_token="tok", transport=transport
        )
    with pytest.raises(InternalApiError):
        await mark_offboarding_started(
            _OFFBOARDING_REQUEST_ID,
            temporal_run_id="run-1",
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )
    with pytest.raises(InternalApiError):
        await check_offboarding_access(
            _OFFBOARDING_REQUEST_ID,
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )
    with pytest.raises(InternalApiError):
        await load_offboarding_mailboxes(
            _OFFBOARDING_REQUEST_ID,
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )
    with pytest.raises(InternalApiError):
        await report_offboarding_result(
            _OFFBOARDING_REQUEST_ID,
            ok=True,
            error=None,
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )


#: Идентификатор со всеми reserved-символами, которые path-сегмент обязан
#: кодировать: слэш, пробел, процент и маркеры query/fragment.
_RESERVED_IDENTIFIER = "a b/c%d?e#f"
_ENCODED_IDENTIFIER = "a%20b%2Fc%25d%3Fe%23f"


class _EndpointKwargs(TypedDict):
    api_url: str
    internal_token: str
    transport: httpx.AsyncBaseTransport


def test_a_path_segment_encodes_every_reserved_character() -> None:
    assert path_segment(_RESERVED_IDENTIFIER) == _ENCODED_IDENTIFIER
    assert path_segment("dry-run/13d78dab-1c2e-4f3a-9b6d-0e5f7a8c9d10") == (
        "dry-run%2F13d78dab-1c2e-4f3a-9b6d-0e5f7a8c9d10"
    )
    # Обычный идентификатор без reserved-символов не меняется: helper не
    # трогает литеральные сегменты и не перекодирует уже чистые значения.
    assert path_segment("11111111-2222-4333-8444-555555555555") == (
        "11111111-2222-4333-8444-555555555555"
    )


@pytest.mark.asyncio
async def test_every_internal_identifier_is_one_encoded_path_segment() -> None:
    seen: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        seen.append(request.url.raw_path.decode())
        # 5xx держит каждый случай на одной проверке пути: клиент поднимает
        # типизированную ошибку границы раньше, чем разберёт тело ответа.
        return httpx.Response(500)

    base: _EndpointKwargs = {
        "api_url": "http://api.internal",
        "internal_token": "tok",
        "transport": httpx.MockTransport(handler),
    }
    ident = _RESERVED_IDENTIFIER
    enc = _ENCODED_IDENTIFIER
    calls = [
        fetch_secret(ident, **base),
        mark_sync_started(ident, **base),
        report_grant_apply(
            ident, operation_id=_OPERATION_ID, ok=True, error=None, owned=True, **base
        ),
        report_grant_removed(ident, operation_id=_OPERATION_ID, ok=True, error=None, **base),
        revoke_expired_grant(ident, **base),
        mark_offboarding_started(ident, temporal_run_id="run", **base),
        check_offboarding_access(ident, **base),
        load_offboarding_mailboxes(ident, **base),
        report_offboarding_result(ident, ok=True, error=None, **base),
        report_run_steps(
            RunStepsReport(
                temporal_run_id=ident,
                steps=[
                    RunStep(
                        name="step",
                        node_id="step",
                        status="running",
                        started_at=datetime(2026, 1, 1, tzinfo=UTC),
                    )
                ],
            ),
            **base,
        ),
        report_run_canceled(ident, **base),
        mark_template_run_started(ident, temporal_run_id="run", **base),
        mark_template_run_finished(ident, status="succeeded", error=None, **base),
        request_scheduled_run(ident, fire_key="key", **base),
        report_step_tools(
            ident, ToolResultBatch(attempt=1, results=[_tool_result_input()]), **base
        ),
    ]
    expected = [
        f"/internal/secrets/{enc}",
        f"/internal/sources/{enc}/sync-started",
        f"/internal/grants/{enc}/apply-result",
        f"/internal/grants/{enc}/remove-result",
        f"/internal/grants/{enc}/revoke-expired",
        f"/internal/offboarding/{enc}/started",
        f"/internal/offboarding/{enc}/access-closure",
        f"/internal/offboarding/{enc}/mailboxes",
        f"/internal/offboarding/{enc}/result",
        f"/internal/runs/{enc}/journal/open",
        f"/internal/runs/{enc}/canceled",
        f"/internal/template-runs/{enc}/started",
        f"/internal/template-runs/{enc}/finished",
        f"/internal/template-schedules/{enc}/request",
        f"/internal/journal/steps/{enc}/tools",
    ]

    for call in calls:
        with pytest.raises(InternalApiError):
            await call

    assert seen == expected


def _tool_result_input(*, provider: str | None = None) -> ToolResultInput:
    return ToolResultInput(
        invocation=1,
        tool="ldapadd",
        provider=provider,
        started_at=datetime(2026, 1, 1, tzinfo=UTC),
        finished_at=datetime(2026, 1, 1, tzinfo=UTC),
        outcome="completed",
        exit_code=0,
        stdout="ok",
    )


@pytest.mark.asyncio
async def test_report_step_tools_posts_the_batch_and_carries_the_bearer_token() -> None:
    seen: dict[str, Any] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["path"] = request.url.path
        seen["auth"] = request.headers.get("Authorization")
        seen["body"] = json.loads(request.content)
        return httpx.Response(200, json={"accepted": 1})

    batch = ToolResultBatch(attempt=2, results=[_tool_result_input(provider="ldap")])
    await report_step_tools(
        "step-uuid",
        batch,
        api_url="http://api.internal",
        internal_token="tok",
        transport=httpx.MockTransport(handler),
    )

    assert seen["path"] == "/internal/journal/steps/step-uuid/tools"
    assert seen["auth"] == "Bearer tok"
    body = cast(dict[str, Any], seen["body"])
    assert body["attempt"] == batch.attempt
    assert body["results"][0]["invocation"] == _tool_result_input().invocation
    assert body["results"][0]["provider"] == "ldap"
    assert body["results"][0]["stdout"] == "ok"


@pytest.mark.asyncio
async def test_report_step_tools_maps_a_network_failure_to_delivery_error() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        raise httpx.ConnectError("down", request=request)

    payload = ToolResultBatch(attempt=1, results=[_tool_result_input()])
    transport = httpx.MockTransport(handler)
    with pytest.raises(ToolResultDeliveryError):
        await report_step_tools(
            "step-uuid",
            payload,
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )


@pytest.mark.asyncio
async def test_report_step_tools_maps_410_to_the_cleanup_gone_error() -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(410)

    payload = ToolResultBatch(attempt=1, results=[_tool_result_input()])
    transport = httpx.MockTransport(handler)
    with pytest.raises(ToolResultCleanupGoneError):
        await report_step_tools(
            "step-uuid",
            payload,
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )


@pytest.mark.asyncio
async def test_report_step_tools_maps_a_non_2xx_to_delivery_error() -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(404, text="no such step")

    payload = ToolResultBatch(attempt=1, results=[_tool_result_input()])
    transport = httpx.MockTransport(handler)
    with pytest.raises(ToolResultDeliveryError):
        await report_step_tools(
            "step-uuid",
            payload,
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )

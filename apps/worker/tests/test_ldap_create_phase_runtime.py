"""Real generic resource-operation boundary for the ADWS Create phase owner."""

from __future__ import annotations

import asyncio
import json
import threading
from collections.abc import Callable
from typing import Any
from unittest.mock import AsyncMock, Mock
from uuid import UUID

import httpx
import pytest
from ldap3.core.exceptions import (
    LDAPCertificateError,
    LDAPInvalidCredentialsResult,
    LDAPOperationResult,
)
from temporalio.exceptions import ApplicationError
from test_ldap_user_create_native import Connection as NativeConnection
from test_plugin_directory_group_ou import add_root, parent, root, script
from urm_directory_ldap import group_managed, user_create
from urm_directory_ldap.adws_create import AdwsError, CreatedIdentity, CreateRequest
from urm_directory_ldap.resource_read import RESOURCE_SPEC

from urm_worker.internal_api import (
    InternalApiError,
    ResourceOperationEndpoint,
)
from urm_worker.plugins import (
    ActionContext,
    PluginManifest,
    Secret,
    SecretRef,
    SecretResolver,
    loader,
)
from urm_worker.plugins.resources import ResourceError
from urm_worker.resource_operations import RESOURCE_EXECUTE_ACTION, ProcessResourceOperation
from urm_worker.template_contract import ActionPin

SOURCE = UUID("00000000-0000-0000-0000-000000000001")
OPERATION = UUID(int=20)
LEASE = UUID(int=21)
STEP = "11111111-1111-4111-8111-111111111111"


def _directory_manifest() -> PluginManifest:
    return next(
        plugin for plugin in loader.load_manifest().plugins if plugin.package == "directory-ldap"
    )


def _action_pin(name: str) -> ActionPin:
    plugin = _directory_manifest()
    spec = next(spec for spec in plugin.actions if spec.name == name)
    return ActionPin(
        name=spec.name,
        package=plugin.package,
        content_digest=plugin.content_digest,
        inputs_schema=spec.inputs.model_json_schema(),
        outputs_schema=spec.outputs.model_json_schema(),
        form_check=spec.form_check,
        undo=None,
    )


def _wrapper_pin() -> ActionPin:
    plugin = next(
        plugin
        for plugin in loader.load_manifest().plugins
        if plugin.package == "urm-resource-operations"
    )
    spec = next(spec for spec in plugin.actions if spec.name == RESOURCE_EXECUTE_ACTION)
    return ActionPin(
        name=spec.name,
        package=plugin.package,
        content_digest=plugin.content_digest,
        inputs_schema=spec.inputs.model_json_schema(),
        outputs_schema=spec.outputs.model_json_schema(),
        form_check=spec.form_check,
        undo=None,
    )


def _claim() -> dict[str, Any]:
    manifest = _directory_manifest()
    return {
        "state": "execute",
        "operation_id": str(OPERATION),
        "lease_id": str(LEASE),
        "source_id": str(SOURCE),
        "kind": "directory.ldap",
        "config": {
            "dialect": "active_directory",
            "mode": "ldaps",
            "hosts": ["unused"],
            "base_dn": "dc=example,dc=com",
            "bind_dn": "cn=service,dc=example,dc=com",
            "bind_password_ref": "secret://bind",
            "allow_writes": True,
            "adws_host": "dc1.example.test",
            "adws_username": "svc@example.test",
        },
        "content_digest": manifest.content_digest,
        "resource_spec": RESOURCE_SPEC.model_dump(mode="json"),
        "request": {
            "target": {
                "kind": "collection",
                "ref": {"source_id": str(SOURCE), "resource_type": "group"},
            },
            "operation": "create",
            "required_guarantee": "create",
            "values": {
                "name": "Team",
                "sam_account_name": "team",
                "group_type": -2147483646,
            },
        },
        "action": _action_pin("directory.create_group").model_dump(mode="json"),
    }


class _Api:
    def __init__(
        self,
        secret_failure: Exception | None = None,
        claim: dict[str, Any] | None = None,
    ) -> None:
        self.claim_body = claim or _claim()
        self.secret_failure = secret_failure
        self.completions: list[dict[str, Any]] = []
        self.secrets = 0

    def handler(self, request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/resource-operations/claim"):
            return httpx.Response(200, json=self.claim_body)
        if request.url.path.endswith("/secret"):
            self.secrets += 1
            if self.secret_failure is not None:
                raise self.secret_failure
            return httpx.Response(200, json={"name": "bind", "value": "secret"})
        completion = json.loads(request.content)
        self.completions.append(completion)
        error = completion["error"]
        return httpx.Response(
            200,
            json={
                "operation_id": str(OPERATION),
                "lease_id": completion["lease_id"],
                "status": "succeeded"
                if error is None
                else ("unknown" if error["code"] == "effect_unknown" else "failed"),
                "result": None if error is not None else completion["result"],
                "ref": None if error is not None else completion["result"]["resource"]["ref"],
                "error": error,
            },
        )


async def _resolver(ref: SecretRef) -> Secret:
    del ref
    return Secret("secret")


def _runtime(api: _Api, resolver: SecretResolver = _resolver) -> ProcessResourceOperation:
    return ProcessResourceOperation(
        ResourceOperationEndpoint(
            "run/opaque",
            STEP,
            3,
            _wrapper_pin(),
            "http://api.invalid",
            "test",
            httpx.MockTransport(api.handler),
        ),
        ActionContext(secret_resolver=resolver),
    )


async def _run(api: _Api, resolver: SecretResolver = _resolver) -> ApplicationError:
    runtime = _runtime(api, resolver)
    with pytest.raises(ApplicationError) as raised:
        await runtime(OPERATION)
    return raised.value


class _FailingTransport:
    dispatched = 0

    def __init__(self, *_args: object, **_kwargs: object) -> None:
        pass

    def __enter__(self) -> _FailingTransport:
        return self

    def __exit__(self, *_exc: object) -> None:
        pass

    def create(self, _request: object, *, on_dispatch: Callable[[], None] | None = None) -> None:
        assert on_dispatch is not None
        on_dispatch()
        _FailingTransport.dispatched += 1
        raise AdwsError("effect_unknown", stage="transport", effect_possible=True)


def _claim_user() -> dict[str, Any]:
    claim = _claim()
    claim["config"]["user_create_enabled"] = False
    claim["request"] = {
        "target": {
            "kind": "collection",
            "ref": {"source_id": str(SOURCE), "resource_type": "user"},
        },
        "operation": "create",
        "required_guarantee": "create",
        "values": {
            "login_names": ["sample"],
            "given_names": ["Sample"],
            "surnames": ["User"],
            "mail_addresses": ["sample@example.test"],
        },
    }
    claim["action"] = _action_pin("directory.create_user").model_dump(mode="json")
    return claim


def _claim_plain() -> dict[str, Any]:
    claim = _claim()
    claim["config"] = {**claim["config"], "mode": "plain"}
    return claim


class _BlockingTransport:
    dispatched = 0

    def __init__(self, entered: threading.Event, release: threading.Event) -> None:
        self._entered = entered
        self._release = release

    def __enter__(self) -> _BlockingTransport:
        return self

    def __exit__(self, *_exc: object) -> None:
        pass

    def create(self, built: CreateRequest, *, on_dispatch: Callable[[], None]) -> CreatedIdentity:
        on_dispatch()
        _BlockingTransport.dispatched += 1
        self._entered.set()
        assert self._release.wait(5)
        return CreatedIdentity(guid=UUID(int=42), message_id=built.message_id)


class _PreDispatchTransport:
    constructed = 0

    def __init__(self, *_args: object, **_kwargs: object) -> None:
        _PreDispatchTransport.constructed += 1

    def __enter__(self) -> _PreDispatchTransport:
        return self

    def __exit__(self, *_exc: object) -> None:
        pass

    def create(self, *_args: object, **_kwargs: object) -> None:
        raise AdwsError("permission_denied", stage="auth", effect_possible=False)


@pytest.mark.asyncio
async def test_pre_effect_parent_ldap_failure_is_terminal_and_not_dispatched(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(_PreDispatchTransport, "constructed", 0)
    monkeypatch.setattr(group_managed, "AdwsTransport", _PreDispatchTransport)

    def fail(*_args: object, **_kwargs: object) -> None:
        raise LDAPInvalidCredentialsResult(result=49)

    monkeypatch.setattr(group_managed, "_connect", fail)
    api = _Api()
    error = await _run(api)
    assert error.type == "ResourceOperationFailed"
    assert api.completions[-1]["error"]["code"] == "conflict"
    assert _PreDispatchTransport.constructed == 0


@pytest.mark.asyncio
async def test_secret_resolver_denial_is_terminal(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(_PreDispatchTransport, "constructed", 0)
    monkeypatch.setattr(group_managed, "AdwsTransport", _PreDispatchTransport)

    async def deny(_ref: SecretRef) -> Secret:
        raise InternalApiError("denied")

    api = _Api()
    error = await _run(api, deny)
    assert error.type == "ResourceOperationFailed"
    assert api.completions[-1]["error"]["code"] == "conflict"
    assert _PreDispatchTransport.constructed == 0


@pytest.mark.asyncio
async def test_wrong_kerberos_pre_effect_is_terminal(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(_PreDispatchTransport, "constructed", 0)
    monkeypatch.setattr(group_managed, "AdwsTransport", _PreDispatchTransport)
    monkeypatch.setattr(group_managed, "_connect", lambda *_args: AsyncMock())
    monkeypatch.setattr(
        group_managed,
        "_search",
        lambda *_args, **_kwargs: [
            {
                "type": "searchResEntry",
                "dn": "dc=example,dc=com",
                "attributes": {"objectClass": ["top", "domain", "domainDNS"]},
                "raw_attributes": {"objectGUID": [bytes(range(16))]},
            }
        ],
    )
    api = _Api()
    error = await _run(api)
    assert error.type == "ResourceOperationFailed"
    assert api.completions[-1]["error"]["code"] == "conflict"
    assert _PreDispatchTransport.constructed == 1


@pytest.mark.asyncio
async def test_lost_reply_after_dispatch_is_unknown_without_retry(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(_FailingTransport, "dispatched", 0)
    monkeypatch.setattr(group_managed, "AdwsTransport", _FailingTransport)
    monkeypatch.setattr(group_managed, "_connect", lambda *_args: AsyncMock())
    monkeypatch.setattr(
        group_managed,
        "_search",
        lambda *_args, **_kwargs: [
            {
                "type": "searchResEntry",
                "dn": "dc=example,dc=com",
                "attributes": {"objectClass": ["top", "domain", "domainDNS"]},
                "raw_attributes": {"objectGUID": [bytes(range(16))]},
            }
        ],
    )
    api = _Api()
    error = await _run(api)
    assert error.type == "ResourceEffectUncertain"
    assert api.completions[-1]["error"]["code"] == "effect_unknown"
    assert _FailingTransport.dispatched == 1
    assert len(api.completions) == 1


def _parent_record() -> dict[str, object]:
    return {
        "type": "searchResEntry",
        "dn": "dc=example,dc=com",
        "attributes": {"objectClass": ["top", "domain", "domainDNS"]},
        "raw_attributes": {"objectGUID": [bytes(range(16))]},
    }


def test_parent_guid_accepts_ou_equal_to_base(monkeypatch: pytest.MonkeyPatch) -> None:
    claim = _claim()
    claim["config"]["base_dn"] = "OU=People,OU=URM,DC=urm,DC=test"
    record = _parent_record()
    record["attributes"] = {"objectClass": ["top", "organizationalUnit"]}
    monkeypatch.setattr(group_managed, "_search", lambda *_args, **_kwargs: [record])
    assert group_managed._parent_guid(AsyncMock(), claim["config"]["base_dn"]) == UUID(
        bytes_le=bytes(range(16))
    )


@pytest.mark.parametrize(
    "records",
    [
        [],
        [_parent_record(), _parent_record()],
        [
            {
                "attributes": {"objectClass": ["user"]},
                "raw_attributes": {"objectGUID": [bytes(range(16))]},
            }
        ],
        [{"attributes": {"objectClass": ["domainDNS"]}, "raw_attributes": {}}],
        [
            {
                "attributes": {"objectClass": ["domainDNS"]},
                "raw_attributes": {"objectGUID": [b"bad"]},
            }
        ],
        [{"attributes": {"objectClass": 42}, "raw_attributes": {"objectGUID": [bytes(range(16))]}}],
    ],
)
def test_parent_guid_rejects_invalid_records(
    monkeypatch: pytest.MonkeyPatch, records: list[dict[str, object]]
) -> None:
    monkeypatch.setattr(group_managed, "_search", lambda *_args, **_kwargs: records)
    connection = AsyncMock()
    with pytest.raises(ResourceError) as raised:
        group_managed._parent_guid(connection, "dc=example,dc=com")
    assert raised.value.code == "unsupported"


def test_parent_guid_accepts_domain_root(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(group_managed, "_search", lambda *_args, **_kwargs: [_parent_record()])
    assert group_managed._parent_guid(AsyncMock(), "dc=example,dc=com") == UUID(
        bytes_le=bytes(range(16))
    )


@pytest.mark.asyncio
async def test_group_create_rejects_unsupported_parent_before_dispatch(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(_PreDispatchTransport, "constructed", 0)
    monkeypatch.setattr(group_managed, "AdwsTransport", _PreDispatchTransport)
    monkeypatch.setattr(group_managed, "_connect", lambda *_args: Mock())
    record = _parent_record()
    record["attributes"] = {"objectClass": ["top", "user"]}
    monkeypatch.setattr(group_managed, "_search", lambda *_args, **_kwargs: [record])
    api = _Api()
    error = await _run(api)
    assert error.type == "ResourceOperationFailed"
    assert api.completions[-1]["error"]["code"] == "unsupported"
    assert _PreDispatchTransport.constructed == 0


@pytest.mark.asyncio
async def test_tls_certificate_failure_is_a_definite_conflict(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(_PreDispatchTransport, "constructed", 0)
    monkeypatch.setattr(group_managed, "AdwsTransport", _PreDispatchTransport)
    monkeypatch.setattr(
        group_managed,
        "_connect",
        lambda *_args: (_ for _ in ()).throw(LDAPCertificateError("cert")),
    )
    api = _Api()
    error = await _run(api)
    assert error.type == "ResourceOperationFailed"
    assert api.completions[-1]["error"]["code"] == "conflict"
    assert _PreDispatchTransport.constructed == 0


@pytest.mark.asyncio
async def test_cleartext_mode_is_definite_without_secret_or_dispatch(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(_PreDispatchTransport, "constructed", 0)
    monkeypatch.setattr(group_managed, "AdwsTransport", _PreDispatchTransport)
    api = _Api(claim=_claim_plain())
    resolver = AsyncMock(side_effect=AssertionError("secret must not be resolved"))
    error = await _run(api, resolver)
    assert error.type == "ResourceOperationFailed"
    assert api.completions[-1]["error"]["code"] == "conflict"
    assert api.secrets == 0
    assert _PreDispatchTransport.constructed == 0


@pytest.mark.asyncio
async def test_group_cancel_after_send_is_unknown(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    entered, release = threading.Event(), threading.Event()
    monkeypatch.setattr(_BlockingTransport, "dispatched", 0)
    monkeypatch.setattr(
        group_managed, "AdwsTransport", lambda _e, _c: _BlockingTransport(entered, release)
    )
    monkeypatch.setattr(group_managed, "_connect", lambda *_args: AsyncMock())
    monkeypatch.setattr(group_managed, "_search", lambda *_args, **_kwargs: [_parent_record()])
    api = _Api()
    task = asyncio.create_task(_runtime(api)(OPERATION))
    assert await asyncio.to_thread(entered.wait, 5)
    task.cancel()
    release.set()
    with pytest.raises(ApplicationError) as raised:
        await task
    assert raised.value.type == "ResourceEffectUncertain"
    assert api.completions[-1]["error"]["code"] == "effect_unknown"
    assert _BlockingTransport.dispatched == 1


@pytest.mark.asyncio
async def test_user_cancel_before_send_then_dispatch_is_unknown(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    entered, release = threading.Event(), threading.Event()
    state = {"dispatch": 0}

    def connect(*_args: object, **_kwargs: object) -> object:
        entered.set()
        assert release.wait(5)
        return object()

    class _Transport:
        def __init__(self, *_args: object) -> None:
            pass

        def __enter__(self) -> _Transport:
            return self

        def __exit__(self, *_exc: object) -> None:
            pass

        def create(
            self, built: CreateRequest, *, on_dispatch: Callable[[], None]
        ) -> CreatedIdentity:
            on_dispatch()
            state["dispatch"] += 1
            return CreatedIdentity(guid=UUID(int=42), message_id=built.message_id)

    monkeypatch.setattr(user_create, "_connect", connect)
    monkeypatch.setattr(group_managed, "_parent_guid", lambda *_args: UUID(int=42))
    monkeypatch.setattr(user_create, "AdwsTransport", _Transport)
    api = _Api(claim=_claim_user())
    task = asyncio.create_task(_runtime(api)(OPERATION))
    assert await asyncio.to_thread(entered.wait, 5)
    task.cancel()
    release.set()
    with pytest.raises(ApplicationError) as raised:
        await task
    assert raised.value.type == "ResourceEffectUncertain"
    assert api.completions[-1]["error"]["code"] == "effect_unknown"
    assert state["dispatch"] == 1


def _claim_user_openldap() -> dict[str, Any]:
    claim = _claim_user()
    claim["config"] = {
        "dialect": "openldap",
        "mode": "ldaps",
        "hosts": ["unused"],
        "base_dn": "dc=example,dc=test",
        "bind_dn": "cn=service,dc=example,dc=test",
        "bind_password_ref": "secret://bind",
        "allow_writes": True,
    }
    return claim


@pytest.mark.asyncio
async def test_openldap_cancel_after_add_is_unknown(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    entered, release = threading.Event(), threading.Event()

    class BlockingConnection(NativeConnection):
        def add(
            self,
            dn: str,
            *,
            object_class: object,
            attributes: object,
            controls: list[object],
        ) -> bool:
            entered.set()
            assert release.wait(5)
            return super().add(
                dn, object_class=object_class, attributes=attributes, controls=controls
            )

    connection = BlockingConnection()
    monkeypatch.setattr(user_create, "_connect", lambda *_args: connection)
    monkeypatch.setattr(user_create, "_search", lambda *_args, **_kwargs: [])
    api = _Api(claim=_claim_user_openldap())
    task = asyncio.create_task(_runtime(api)(OPERATION))
    assert await asyncio.to_thread(entered.wait, 5)
    task.cancel()
    release.set()
    with pytest.raises(ApplicationError) as raised:
        await task
    assert raised.value.type == "ResourceEffectUncertain"
    assert api.completions[-1]["error"]["code"] == "effect_unknown"
    assert len(connection.calls) == 1


def _claim_ou_openldap() -> dict[str, Any]:
    claim = _claim()
    claim["config"] = {
        "dialect": "openldap",
        "mode": "ldaps",
        "hosts": ["unused"],
        "base_dn": "dc=example,dc=com",
        "bind_dn": "cn=service,dc=example,dc=com",
        "bind_password_ref": "secret://bind",
        "allow_writes": True,
    }
    claim["request"] = {
        "target": {
            "kind": "collection",
            "ref": {"source_id": str(SOURCE), "resource_type": "ou"},
        },
        "operation": "create",
        "required_guarantee": "create",
        "values": {"name": "Team"},
    }
    claim["action"] = _action_pin("directory.create_ou").model_dump(mode="json")
    return claim


def _claim_group_openldap() -> dict[str, Any]:
    claim = _claim_ou_openldap()
    claim["request"] = {
        "target": {
            "kind": "collection",
            "ref": {"source_id": str(SOURCE), "resource_type": "group"},
        },
        "operation": "create",
        "required_guarantee": "create",
        "values": {"name": "Team", "sam_account_name": "team", "group_type": -2147483646},
    }
    claim["action"] = _action_pin("directory.create_group").model_dump(mode="json")
    return claim


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("code", "expected"),
    [(50, "conflict"), (19, "conflict"), (65, "conflict"), (12, "unsupported")],
)
async def test_openldap_ou_add_refusal_is_proven(
    monkeypatch: pytest.MonkeyPatch, code: int, expected: str
) -> None:
    connection = script([parent(), add_root()])
    calls: list[int] = []

    def refuse(*_args: object, **_kwargs: object) -> bool:
        calls.append(1)
        connection.result = {"result": code}
        return False

    connection.add = refuse
    monkeypatch.setattr(group_managed, "_connect", lambda *_args: connection)
    api = _Api(claim=_claim_ou_openldap())
    error = await _run(api)
    assert error.type == "ResourceOperationFailed"
    assert api.completions[-1]["error"]["code"] == expected
    assert calls == [1]


@pytest.mark.asyncio
async def test_openldap_group_create_is_unsupported_without_dispatch(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def fail(*_args: object, **_kwargs: object) -> None:
        raise AssertionError("OpenLDAP group create must not connect")

    monkeypatch.setattr(group_managed, "_connect", fail)
    api = _Api(claim=_claim_group_openldap())
    error = await _run(api)
    assert error.type == "ResourceOperationFailed"
    assert api.completions[-1]["error"]["code"] == "unsupported"


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("code", "expected"),
    [(50, "conflict"), (19, "conflict"), (65, "conflict"), (12, "unsupported")],
)
async def test_user_add_refusal_is_proven(
    monkeypatch: pytest.MonkeyPatch, code: int, expected: str
) -> None:
    class Refuse(NativeConnection):
        def add(self, *_args: object, **_kwargs: object) -> bool:
            self.result = {"result": code}
            return False

    connection = Refuse()
    monkeypatch.setattr(user_create, "_connect", lambda *_args: connection)
    monkeypatch.setattr(user_create, "_search", lambda *_args, **_kwargs: [])
    api = _Api(claim=_claim_user_openldap())
    error = await _run(api)
    assert error.type == "ResourceOperationFailed"
    assert api.completions[-1]["error"]["code"] == expected


@pytest.mark.asyncio
async def test_openldap_ou_missing_post_read_control_is_definite(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    connection = script([parent(), root(supported=False)])
    monkeypatch.setattr(group_managed, "_connect", lambda *_args: connection)
    api = _Api(claim=_claim_ou_openldap())
    error = await _run(api)
    assert error.type == "ResourceOperationFailed"
    assert api.completions[-1]["error"]["code"] == "unsupported"
    connection.add.assert_not_called()


@pytest.mark.asyncio
async def test_openldap_ou_invalid_name_is_definite_without_connection(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def fail(*_args: object, **_kwargs: object) -> None:
        raise AssertionError("invalid preflight must not connect")

    monkeypatch.setattr(group_managed, "_connect", fail)
    claim = _claim_ou_openldap()
    claim["request"]["values"]["name"] = "Bad\x00Name"
    api = _Api(claim=claim)
    error = await _run(api)
    assert error.type == "ResourceOperationFailed"
    assert api.completions[-1]["error"]["code"] == "conflict"


@pytest.mark.asyncio
async def test_foreign_exception_result_is_not_add_proof(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    connection = script([parent(), add_root()])

    def foreign(*_args: object, **_kwargs: object) -> bool:
        failure = RuntimeError("foreign")
        failure.result = 12  # type: ignore[attr-defined]
        raise failure

    connection.add = foreign
    monkeypatch.setattr(group_managed, "_connect", lambda *_args: connection)
    api = _Api(claim=_claim_ou_openldap())
    error = await _run(api)
    assert error.type == "ResourceEffectUncertain"
    assert api.completions[-1]["error"]["code"] == "effect_unknown"


@pytest.mark.asyncio
async def test_real_ldap_result_12_is_proven_unsupported(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    connection = script([parent(), add_root()])

    def refuse(*_args: object, **_kwargs: object) -> bool:
        raise LDAPOperationResult(12)

    connection.add = refuse
    monkeypatch.setattr(group_managed, "_connect", lambda *_args: connection)
    api = _Api(claim=_claim_ou_openldap())
    error = await _run(api)
    assert error.type == "ResourceOperationFailed"
    assert api.completions[-1]["error"]["code"] == "unsupported"

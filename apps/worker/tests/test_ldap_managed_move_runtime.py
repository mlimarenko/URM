"""Real generic resource-operation boundary for the phased managed move."""

from __future__ import annotations

import asyncio
import threading
from datetime import UTC, datetime
from typing import Any
from uuid import UUID, uuid4

import pytest
from pyasn1.codec.ber import encoder
from temporalio.exceptions import ApplicationError
from test_ldap_create_phase_runtime import LEASE, OPERATION, _Api, _runtime
from urm_directory_ldap import managed_move, resource_read
from urm_directory_ldap import plugin as plugin_mod
from urm_directory_ldap.resource_read import RESOURCE_SPEC

from urm_worker import resource_operations as ro
from urm_worker.plugins.actions import ActionSpec
from urm_worker.plugins.resources import (
    ResourceExecutionReceipt,
    ResourceFreshness,
    ResourceObject,
    ResourceOperationResult,
    ResourceRef,
)
from urm_worker.template_contract import ActionPin

SOURCE = UUID("00000000-0000-0000-0000-000000000001")
TARGET = ResourceRef(source_id=SOURCE, resource_type="user", external_id=str(uuid4()))
PARENT = ResourceRef(source_id=SOURCE, resource_type="ou", external_id=str(uuid4()))


def _claim() -> dict[str, Any]:
    digest = "sha256:" + "0" * 64
    return {
        "state": "execute",
        "operation_id": str(OPERATION),
        "lease_id": str(LEASE),
        "source_id": str(SOURCE),
        "kind": "directory.ldap",
        "config": {
            "dialect": "openldap",
            "mode": "ldaps",
            "hosts": ["unused"],
            "base_dn": "dc=example,dc=test",
            "bind_dn": "cn=service,dc=example,dc=test",
            "bind_password_ref": "secret://bind",
            "allow_writes": True,
        },
        "content_digest": digest,
        "resource_spec": RESOURCE_SPEC.model_dump(mode="json"),
        "request": {
            "target": {"kind": "object", "ref": TARGET.model_dump(mode="json")},
            "operation": "move",
            "required_guarantee": "backend_atomic",
            "values": {},
            "preconditions": {"version": "one"},
            "destination": {
                "parent": PARENT.model_dump(mode="json"),
                "name": "renamed",
            },
        },
        "action": ActionPin(
            name="directory.move_managed",
            package="directory-ldap",
            content_digest=digest,
            inputs_schema={},
            outputs_schema={},
            form_check=False,
            undo=None,
        ).model_dump(mode="json"),
    }


class _Conn:
    def __init__(self) -> None:
        self.strategy_type = "SYNC"
        self.bound = True
        self.auto_referrals = True
        self.result: dict[str, Any] = {"result": 0}
        self.moved = False
        self.start_code = 0
        self.queue_code = 0
        self.end_code: int | None = 0
        self.end_ack = True
        self.end_response: bytes | None = None
        self.bad_readback = False
        self.modify_calls = 0
        self.modify_dn_calls = 0
        self.extended_calls: list[str] = []
        self.entered = threading.Event()
        self.release = threading.Event()
        self.next_mid = 1
        self.strategy = self

    def extended(self, oid: str, _request_value: object = None) -> bool:
        self.extended_calls.append(oid)
        if oid == managed_move._START:
            self.result = {"result": self.start_code, "responseValue": b""}
            return self.start_code == 0
        self.result = {"result": self.end_code}
        if self.end_response is not None:
            self.result["responseValue"] = self.end_response
        return self.end_ack

    def send(self, kind: str, _request: object, _controls: object) -> int:
        mid = self.next_mid
        self.next_mid += 1
        if kind == "modifyRequest":
            self.modify_calls += 1
            self.entered.set()
            assert self.release.wait(5)
            self.result = {"result": self.queue_code}
        else:
            self.modify_dn_calls += 1
            self.moved = True
            self.result = {"result": 0}
        return mid

    def post_send_single_response(self, _mid: int) -> None:
        return None

    def modify(self, _dn: str, _changes: object, *, controls: object) -> bool:
        del controls
        self.modify_calls += 1
        self.entered.set()
        assert self.release.wait(5)
        self.result = {"result": self.queue_code}
        return self.queue_code == 0

    def modify_dn(self, _dn: str, _rdn: str, **_kwargs: object) -> bool:
        self.modify_dn_calls += 1
        self.moved = True
        self.result = {"result": 0}
        return True

    def unbind(self) -> None:
        pass


def _observation(ref: ResourceRef, dn: str, version: str) -> ResourceObject:
    return ResourceObject(
        ref=ref,
        attributes={"id": ref.external_id, "dn": dn},
        version=version,
        freshness=ResourceFreshness(origin="live", observed_at=datetime.now(UTC)),
        supported_operations=("move",),
    )


def _install(monkeypatch: pytest.MonkeyPatch, conn: _Conn) -> None:
    action = ActionSpec(
        name="directory.move_managed",
        inputs=plugin_mod.LdapMoveInput,
        outputs=ResourceOperationResult,
        handler=plugin_mod.move_managed,
    )
    config = plugin_mod.LdapConfig.model_validate(_claim()["config"])
    monkeypatch.setattr(ro, "_pinned_resource_action", lambda _claim: (action, config))

    async def read_target(*_args: object, **_kwargs: object) -> ResourceObject:
        return _observation(TARGET, "uid=user,ou=People,dc=example,dc=test", "one")

    monkeypatch.setattr(ro, "dispatch_resource_read", read_target)
    monkeypatch.setattr(managed_move, "_connect", lambda *_a: conn)
    monkeypatch.setattr(managed_move, "_prepare", lambda _c: None)
    monkeypatch.setattr(managed_move, "_root", lambda _c: None)
    monkeypatch.setattr(managed_move, "protect_bind_identity", lambda *_a, **_k: None)

    def observe(_conn: object, _config: object, ref: ResourceRef, _type: str) -> ResourceObject:
        if ref == PARENT:
            return _observation(ref, "ou=People,dc=example,dc=test", "parent")
        moved = getattr(conn, "moved", False) and not getattr(conn, "bad_readback", False)
        return _observation(
            ref,
            f"uid={'renamed' if moved else 'user'},ou=People,dc=example,dc=test",
            "two" if moved else "one",
        )

    monkeypatch.setattr(managed_move, "_observe", observe)

    target = _observation(TARGET, "uid=user,ou=People,dc=example,dc=test", "one")
    monkeypatch.setattr(resource_read, "_get_sync", lambda *_a, **_k: target)


async def _invoke(api: _Api) -> ResourceExecutionReceipt:
    return await _runtime(api)(OPERATION)


@pytest.mark.asyncio
async def test_real_apply_move_commits_and_marks_phase(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _Conn()
    conn.release.set()
    _install(monkeypatch, conn)
    api = _Api(claim=_claim())
    receipt = await _invoke(api)
    assert receipt.status == "applied"
    assert receipt.ref == TARGET
    assert conn.modify_calls == 1
    assert conn.modify_dn_calls == 1
    assert conn.extended_calls == [managed_move._START, managed_move._END]


@pytest.mark.asyncio
async def test_real_apply_pre_effect_secret_denial_is_conflict(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _Conn()
    conn.release.set()
    _install(monkeypatch, conn)

    api = _Api(claim=_claim(), secret_failure=RuntimeError("denied"))
    runtime = _runtime(api)
    with pytest.raises(ApplicationError) as raised:
        await runtime(OPERATION)
    assert api.completions[-1]["error"]["code"] == "conflict"
    assert conn.extended_calls == []
    assert raised.value is not None


@pytest.mark.asyncio
async def test_real_apply_acl50_with_abort_is_conflict(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _Conn()
    conn.queue_code = 50
    conn.end_code = 0
    conn.release.set()
    _install(monkeypatch, conn)
    api = _Api(claim=_claim())
    with pytest.raises(ApplicationError):
        await _invoke(api)
    assert api.completions[-1]["error"]["code"] == "conflict"
    assert conn.modify_dn_calls == 0


@pytest.mark.asyncio
async def test_real_apply_cancel_before_commit_returns_unknown_after_join(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _Conn()
    _install(monkeypatch, conn)
    api = _Api(claim=_claim())
    task = asyncio.create_task(_invoke(api))
    assert await asyncio.to_thread(conn.entered.wait, 5)
    task.cancel()
    conn.release.set()
    with pytest.raises(ApplicationError):
        await task
    assert api.completions[-1]["error"]["code"] == "effect_unknown"
    assert conn.modify_calls == 1
    assert conn.moved
    assert conn.extended_calls[-1] == managed_move._END


@pytest.mark.asyncio
async def test_real_apply_lost_end_is_unknown(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = _Conn()
    conn.release.set()
    conn.end_ack = False
    _install(monkeypatch, conn)
    api = _Api(claim=_claim())
    with pytest.raises(ApplicationError):
        await _invoke(api)
    assert api.completions[-1]["error"]["code"] == "effect_unknown"


@pytest.mark.asyncio
async def test_real_apply_malformed_end_is_unknown(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = _Conn()
    conn.release.set()
    conn.end_code = None
    _install(monkeypatch, conn)
    api = _Api(claim=_claim())
    with pytest.raises(ApplicationError):
        await _invoke(api)
    assert api.completions[-1]["error"]["code"] == "effect_unknown"


@pytest.mark.asyncio
async def test_real_apply_readback_mismatch_is_unknown(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = _Conn()
    conn.release.set()
    conn.bad_readback = True
    _install(monkeypatch, conn)
    api = _Api(claim=_claim())
    with pytest.raises(ApplicationError):
        await _invoke(api)
    assert api.completions[-1]["error"]["code"] == "effect_unknown"


@pytest.mark.asyncio
async def test_real_apply_parsed_failed_end_is_conflict(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _Conn()
    conn.release.set()
    conn.end_code = 80
    response = managed_move.TxnEndRes()
    response["messageID"] = 2
    conn.end_response = encoder.encode(response)
    _install(monkeypatch, conn)
    api = _Api(claim=_claim())
    with pytest.raises(ApplicationError):
        await _invoke(api)
    assert api.completions[-1]["error"]["code"] == "conflict"


@pytest.mark.asyncio
@pytest.mark.parametrize(("code", "expected"), [(2, "unsupported"), (49, "conflict")])
async def test_real_apply_start_refusal_is_definite(
    monkeypatch: pytest.MonkeyPatch, code: int, expected: str
) -> None:
    conn = _Conn()
    conn.release.set()
    conn.start_code = code
    _install(monkeypatch, conn)
    api = _Api(claim=_claim())
    with pytest.raises(ApplicationError):
        await _invoke(api)
    assert api.completions[-1]["error"]["code"] == expected
    assert conn.modify_calls == 0

"""Managed OpenLDAP move transaction, deterministic offline coverage."""

from __future__ import annotations

from datetime import UTC, datetime
from typing import Any
from uuid import UUID, uuid4

import pytest
from pyasn1.codec.ber import decoder, encoder
from urm_directory_ldap import managed_move
from urm_directory_ldap.effect_phase import EffectPhase
from urm_directory_ldap.plugin import LdapConfig
from urm_directory_ldap.resource_read import RESOURCE_SPEC

from urm_worker.plugins import ActionContext
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceFreshness,
    ResourceObject,
    ResourceObjectTarget,
    ResourceOperationRequest,
    ResourceOperationResult,
    ResourceRef,
    build_resource_plan,
)

SOURCE = ResourceRef(source_id=UUID(int=1), resource_type="user", external_id=str(uuid4()))
PARENT = ResourceRef(source_id=UUID(int=1), resource_type="ou", external_id=str(uuid4()))


def _config() -> LdapConfig:
    return LdapConfig.model_validate(
        {
            "dialect": "openldap",
            "mode": "ldaps",
            "hosts": ["unused"],
            "base_dn": "dc=example,dc=test",
            "bind_dn": "cn=bind,dc=example,dc=test",
            "bind_password_ref": "unused",
            "allow_writes": True,
        }
    )


def _request(version: str = "one") -> ResourceOperationRequest:
    return ResourceOperationRequest.model_validate(
        {
            "target": {"kind": "object", "ref": SOURCE.model_dump(mode="json")},
            "operation": "move",
            "required_guarantee": "backend_atomic",
            "values": {},
            "preconditions": {"version": version},
            "destination": {
                "parent": PARENT.model_dump(mode="json"),
                "name": "renamed",
            },
        }
    )


class _Conn:
    def __init__(self) -> None:
        self.strategy_type = "SYNC"
        self.bound = True
        self.auto_referrals = True
        self.result: dict[str, Any] = {"result": 0}
        self.extended_calls: list[tuple[str, object]] = []
        self.modify_calls: list[dict[str, Any]] = []
        self.modify_dn_calls: list[dict[str, Any]] = []
        self.moved = False
        self.next_mid = 1
        self.strategy = self
        self.start_code = 0
        self.start_value: object = b"txn-1"
        self.queue_code = 0
        self.end_code: int | None = 0
        self.end_ack = True
        self.end_commit: bool | None = None
        self.end_request: Any = None
        self.end_response_value: bytes | None = None
        self.end_response_name: str | None = None
        self.bad_readback = False

    def extended(self, oid: str, request_value: object = None, controls: object = None) -> bool:
        if controls is not None:
            raise AssertionError("End must not carry a .21.2 control")
        self.extended_calls.append((oid, request_value))
        if oid == managed_move._START:
            self.result = {"result": self.start_code, "responseValue": self.start_value}
            return self.start_code == 0
        self.result = {"result": self.end_code}
        if self.end_response_value is not None:
            self.result["responseValue"] = self.end_response_value
        if self.end_response_name is not None:
            self.result["responseName"] = self.end_response_name
        if oid == managed_move._END and request_value is not None:
            parsed, _ = decoder.decode(
                encoder.encode(request_value), asn1Spec=managed_move.TxnEndReq()
            )
            self.end_commit = bool(parsed["commit"])
            self.end_request = parsed
        return self.end_ack

    def send(self, kind: str, request: object, controls: object) -> int:
        mid = self.next_mid
        self.next_mid += 1
        if kind == "modifyRequest":
            self.modify_calls.append({"dn": "parent", "changes": {}, "controls": controls})
            self.result = {"result": self.queue_code}
        else:
            try:
                rdn = request["newrdn"]  # type: ignore[index]
            except Exception:
                rdn = None
            if isinstance(rdn, bytes):
                rdn = rdn.decode()
            elif rdn is not None:
                rdn = str(rdn)
            self.modify_dn_calls.append({"dn": "child", "rdn": rdn, "controls": controls})
            self.moved = True
            self.result = {"result": 0}
        return mid

    def post_send_single_response(self, _mid: int) -> None:
        return None

    def modify(self, dn: str, changes: object, *, controls: object) -> bool:
        self.modify_calls.append({"dn": dn, "changes": changes, "controls": controls})
        self.result = {"result": self.queue_code}
        return self.queue_code == 0

    def modify_dn(self, dn: str, rdn: str, **kwargs: object) -> bool:
        self.modify_dn_calls.append({"dn": dn, "rdn": rdn, **kwargs})
        self.moved = True
        self.result = {"result": 0}
        return True

    def unbind(self) -> None:
        pass


def _observe(
    connection: object, _config: object, ref: ResourceRef, _resource_type: str
) -> ResourceObject:
    is_parent = ref == PARENT
    moved = getattr(connection, "moved", False)
    wrong = getattr(connection, "bad_readback", False)
    dn = (
        "ou=people,dc=example,dc=test"
        if is_parent
        else f"uid={'renamed' if moved and not wrong else 'user'},ou=people,dc=example,dc=test"
    )
    return ResourceObject(
        ref=ref,
        attributes={"id": ref.external_id, "dn": dn},
        version="two" if moved else "one",
        freshness=ResourceFreshness(origin="live", observed_at=datetime.now(UTC)),
    )


def _native(monkeypatch: pytest.MonkeyPatch) -> _Conn:
    conn = _Conn()
    monkeypatch.setattr(managed_move, "_connect", lambda *_args: conn)
    monkeypatch.setattr(managed_move, "_prepare", lambda _conn: None)
    monkeypatch.setattr(managed_move, "_root", lambda _conn: None)
    monkeypatch.setattr(managed_move, "_observe", _observe)
    monkeypatch.setattr(managed_move, "protect_bind_identity", lambda *_a, **_k: None)
    return conn


def _run(_conn: _Conn, version: str = "one") -> ResourceOperationResult:
    return managed_move._move_sync(
        _config(), "bind", _request(version), PARENT, "renamed", version, EffectPhase()
    )


@pytest.mark.parametrize("resource_type", ["user", "group", "ou"])
def test_move_plan_discloses_destination_parent_effect(resource_type: str) -> None:
    ref = SOURCE.model_copy(update={"resource_type": resource_type})
    request = _request().model_copy(update={"target": ResourceObjectTarget(kind="object", ref=ref)})
    observation = ResourceObject(
        ref=ref,
        attributes={"id": ref.external_id},
        version="one",
        supported_operations=("move",),
        freshness=ResourceFreshness(origin="live", observed_at=datetime(2026, 11, 5, tzinfo=UTC)),
    )

    plan = build_resource_plan(RESOURCE_SPEC, request, observation)

    assert plan.limitations == ("destination_parent_metadata",)
    assert plan.destination == request.destination
    assert plan.changes == ()


def test_positive_move_uses_actual_transaction_and_readback(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _native(monkeypatch)
    result = _run(conn)
    assert result.status == "applied"
    assert result.resource is not None
    assert result.resource.ref == SOURCE
    assert result.resource.attributes["dn"] == "uid=renamed,ou=people,dc=example,dc=test"
    assert conn.extended_calls[0][0] == managed_move._START
    assert conn.extended_calls[-1][0] == managed_move._END
    assert conn.extended_calls[-1][1] is not None
    assert conn.end_commit is True
    assert bytes(conn.end_request["identifier"]) == b"txn-1"
    assert conn.modify_calls[0]["changes"] == {}
    assert conn.modify_dn_calls[0]["rdn"] == "uid=renamed"
    assert conn.moved


def test_stale_source_refuses_before_transaction(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = _native(monkeypatch)
    with pytest.raises(ResourceError, match="conflict"):
        _run(conn, version="stale")
    assert not conn.extended_calls
    assert not conn.modify_calls


def test_missing_transaction_support_is_unsupported(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = _native(monkeypatch)
    conn.start_code = 2
    with pytest.raises(ResourceError, match="unsupported"):
        _run(conn)
    assert not conn.modify_calls
    assert not conn.modify_dn_calls


def test_queue_failure_with_proved_abort_is_conflict(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _native(monkeypatch)
    conn.queue_code = 19
    conn.end_code = 0
    with pytest.raises(ResourceError, match="conflict"):
        _run(conn)
    assert conn.extended_calls[-1][0] == managed_move._END
    assert conn.end_commit is False
    assert not conn.moved


def test_lost_commit_ack_is_unknown(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = _native(monkeypatch)
    conn.end_ack = False
    with pytest.raises(ResourceError, match="effect_unknown"):
        _run(conn)
    assert conn.moved


def test_malformed_end_result_is_unknown(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = _native(monkeypatch)
    conn.end_code = None
    with pytest.raises(ResourceError, match="effect_unknown"):
        _run(conn)


def test_readback_mismatch_is_unknown(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = _native(monkeypatch)
    conn.bad_readback = True
    with pytest.raises(ResourceError, match="effect_unknown"):
        _run(conn)


def test_empty_transaction_identifier_is_used_verbatim(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _native(monkeypatch)
    conn.start_value = b""
    result = _run(conn)
    assert result.status == "applied"
    assert bytes(conn.end_request["identifier"]) == b""


def test_group_parent_type_is_refused_before_io(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _native(monkeypatch)
    request = _request()
    assert request.destination is not None
    bad = request.model_copy(
        update={
            "destination": request.destination.model_copy(
                update={
                    "parent": request.destination.parent.model_copy(
                        update={"resource_type": "group"}
                    )
                }
            )
        }
    )
    source_config = _config()
    with pytest.raises(ResourceError) as error:
        managed_move._validate(source_config, bad)
    assert getattr(error.value, "stage", None) == "preflight"
    assert not conn.extended_calls


def test_parent_acl50_with_proved_abort_is_definite_conflict(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _native(monkeypatch)
    conn.queue_code = 50
    conn.end_code = 0
    with pytest.raises(ResourceError) as error:
        _run(conn)
    assert error.value.code == "conflict"
    assert getattr(error.value, "stage", None) == "queue"
    assert getattr(error.value, "definite", False) is True


def test_parsed_failed_end_non122_is_proved_abort(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _native(monkeypatch)
    conn.end_code = 80
    response = managed_move.TxnEndRes()
    response["messageID"] = 2
    conn.end_response_value = encoder.encode(response)
    with pytest.raises(ResourceError) as error:
        _run(conn)
    assert error.value.code == "conflict"
    assert getattr(error.value, "stage", None) == "commit"


@pytest.mark.asyncio
async def test_bind_secret_failure_is_preflight(monkeypatch: pytest.MonkeyPatch) -> None:
    async def broken(_ref: object) -> object:
        raise RuntimeError("secret")

    monkeypatch.setattr(
        managed_move, "_connect", lambda *_a: (_ for _ in ()).throw(AssertionError("io"))
    )
    context = ActionContext(secret_resolver=broken)  # type: ignore[arg-type]
    source_config = _config()
    request = _request()
    with pytest.raises(ResourceError) as error:
        await managed_move.move(context, source_config, request)
    assert error.value.code == "conflict"


@pytest.mark.parametrize(
    ("updates", "code"),
    [
        ({"allow_writes": False}, "permission_denied"),
        ({"mode": "plain"}, "permission_denied"),
        ({"dialect": "active_directory"}, "unsupported"),
    ],
)
def test_source_write_guards_are_preflight(updates: dict[str, object], code: str) -> None:
    source = _config().model_copy(update=updates)
    request = _request()
    with pytest.raises(ResourceError) as error:
        managed_move._validate(source, request)
    assert error.value.code == code
    assert getattr(error.value, "stage", None) == "preflight"


@pytest.mark.parametrize(
    ("code", "expected"),
    [(53, "conflict"), (52, "conflict"), (80, "conflict"), (2, "unsupported"), (12, "unsupported")],
)
def test_known_start_refusal_is_definite(
    monkeypatch: pytest.MonkeyPatch, code: int, expected: str
) -> None:
    conn = _native(monkeypatch)
    conn.start_code = code
    with pytest.raises(ResourceError, match=expected) as error:
        _run(conn)
    assert getattr(error.value, "stage", None) == "start"
    assert not conn.modify_calls


@pytest.mark.parametrize(
    ("message_id", "trailing", "response_name"),
    [(2, b"\x00", None), (2, b"", "1.2.3"), (0, b"", None), (99, b"", None)],
)
def test_end_receipt_rejects_unproved_abort(
    monkeypatch: pytest.MonkeyPatch,
    message_id: int,
    trailing: bytes,
    response_name: str | None,
) -> None:
    conn = _native(monkeypatch)
    conn.end_code = 80
    response = managed_move.TxnEndRes()
    response["messageID"] = message_id
    conn.end_response_value = encoder.encode(response) + trailing
    conn.end_response_name = response_name
    with pytest.raises(ResourceError, match="effect_unknown"):
        _run(conn)


def test_native_shaped_empty_txn_receipt_matches_queued_message(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _native(monkeypatch)
    conn.start_value = b""
    conn.end_code = 80
    response = managed_move.TxnEndRes()
    response["messageID"] = 2
    conn.end_response_value = encoder.encode(response)
    with pytest.raises(ResourceError, match="conflict"):
        _run(conn)


def test_failed_queue_id_is_registered_for_abort_proof(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _native(monkeypatch)
    conn.queue_code = 19
    conn.end_code = 80
    response = managed_move.TxnEndRes()
    response["messageID"] = 1
    conn.end_response_value = encoder.encode(response)
    with pytest.raises(ResourceError, match="conflict"):
        _run(conn)


def test_failed_queue_foreign_end_id_stays_unknown(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _native(monkeypatch)
    conn.queue_code = 19
    conn.end_code = 80
    response = managed_move.TxnEndRes()
    response["messageID"] = 99
    conn.end_response_value = encoder.encode(response)
    with pytest.raises(ResourceError, match="effect_unknown"):
        _run(conn)


def test_start_missing_or_malformed_identifier_stays_unknown(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _native(monkeypatch)
    conn.start_value = None
    with pytest.raises(ResourceError, match="effect_unknown"):
        _run(conn)

"""Native OpenLDAP user and OU deletion fails closed on a wrong or stale identity.

A group is refused as an unsupported kind before any effect: the atomic
assertion would have to prove an empty group while ``groupOfNames`` requires a
member.
"""

from typing import Any
from unittest.mock import MagicMock
from uuid import UUID

import pytest
import urm_directory_ldap.directory_delete as deletion
import urm_directory_ldap.plugin as plugin_module
from ldap3.core.exceptions import (
    LDAPNoSuchObjectResult,
    LDAPOperationResult,
    LDAPResponseTimeoutError,
)
from ldap3.utils.ciDict import CaseInsensitiveDict
from urm_directory_ldap.directory_delete import (
    delete_entry,
    delete_entry_by_reference,
)
from urm_directory_ldap.group_ou import DirectoryError, ExpectedEntry
from urm_directory_ldap.plugin import LdapConfig

from urm_worker.plugins import ActionContext, Secret, SecretRef
from urm_worker.plugins.resources import ResourceError, ResourceObject, ResourceRef

IDENTITY = UUID("550e8400-e29b-41d4-a716-446655440000")
#: OpenLDAP ``entryUUID`` on the wire is the ASCII canonical UUID, so the
#: fixture and ``ExpectedEntry`` both carry the hex of those 36 bytes.
WIRE_IDENTITY = str(IDENTITY).encode("ascii")
REVISION = "20261105000000.000000Z#000001#000#000000"
DN = {"user": "uid=alice,ou=People,dc=example,dc=com", "group": "cn=staff,dc=example,dc=com"}
CLASSES = {
    "user": ["top", "person", "organizationalPerson", "inetOrgPerson"],
    "group": ["top", "groupOfNames"],
}
_PREFLIGHT_SEARCHES = 3
_EXPECTED_ADAPTER_CALLS = 1
_PROVIDER_READBACK_SEARCH = 5
_READBACK_SEARCH = 4


def source() -> LdapConfig:
    return LdapConfig(
        dialect="openldap",
        mode="ldaps",
        hosts=["unused"],
        base_dn="dc=example,dc=com",
        bind_dn="cn=service,dc=example,dc=com",
        bind_password_ref=SecretRef("unused"),
        allow_writes=True,
    )


def root(*, supported: bool = True) -> dict[str, Any]:
    return {
        "type": "searchResEntry",
        "dn": "",
        "raw_attributes": {"supportedControl": [b"1.3.6.1.1.12" if supported else b"1.2.3"]},
    }


def bind_entry() -> dict[str, Any]:
    return {
        "type": "searchResEntry",
        "dn": "cn=service,dc=example,dc=com",
        "raw_attributes": {"entryUUID": [b"service-identity"]},
    }


def entry(
    kind: str,
    *,
    identity: UUID = IDENTITY,
    revision: str = REVISION,
    dn: str | None = None,
) -> dict[str, Any]:
    classes = CLASSES[kind]
    return {
        "type": "searchResEntry",
        "dn": dn or DN[kind],
        "attributes": {"objectClass": classes, "description": []},
        "raw_attributes": CaseInsensitiveDict(
            {
                "objectClass": [item.encode() for item in classes],
                "entryUUID": [str(identity).encode("ascii")],
                "entryCSN": [revision.encode()],
            }
        ),
    }


def script(conn: MagicMock, records: list[dict[str, Any]]) -> MagicMock:
    queue = iter(records)

    def search(*_args: object, **_kwargs: object) -> bool:
        conn.response = [next(queue)]
        conn.result = {"result": 0, "referrals": None}
        return True

    conn.search.side_effect = search
    return conn


def connection(records: list[dict[str, Any]]) -> MagicMock:
    conn = MagicMock()
    conn.strategy_type = "SYNC"
    conn.bound = True
    conn.delete.return_value = True
    return script(conn, records)


def expected(kind: str) -> ExpectedEntry:
    return ExpectedEntry(dn=DN[kind], identity=WIRE_IDENTITY.hex(), revision=REVISION)


def readback_absent(conn: MagicMock) -> MagicMock:
    base = conn.search.side_effect

    def search(*args: object, **kwargs: object) -> object:
        if conn.search.call_count == _READBACK_SEARCH:
            conn.response = []
            conn.result = {"result": 0, "referrals": None}
            return False
        return base(*args, **kwargs)

    conn.search.side_effect = search
    return conn


def test_user_delete_asserts_exact_identity_and_proves_uuid_absence() -> None:
    conn = readback_absent(connection([root(), entry("user"), bind_entry()]))
    delete_entry(source(), conn, expected("user"), "user")
    conn.delete.assert_called_once()
    assert conn.delete.call_args.args == (DN["user"],)
    controls = conn.delete.call_args.kwargs["controls"]
    assert len(controls) == 1
    assert str(controls[0]["controlType"]) == "1.3.6.1.1.12"
    assert bool(controls[0]["criticality"])
    encoded = bytes(controls[0]["controlValue"])
    assert b"entryUUID" in encoded
    assert b"entryCSN" in encoded
    assert b"inetOrgPerson" in encoded
    readback = conn.search.call_args.args
    assert readback[0] == "dc=example,dc=com"
    assert str(IDENTITY) in readback[1]


def test_group_delete_is_refused_before_any_effect() -> None:
    conn = connection([root(), entry("group"), bind_entry()])
    config = source()
    expected_entry = expected("group")
    with pytest.raises(DirectoryError, match="unsupported"):
        delete_entry(config, conn, expected_entry, "group")  # type: ignore[arg-type]
    conn.delete.assert_not_called()
    conn.modify.assert_not_called()
    conn.search.assert_not_called()


@pytest.mark.asyncio
async def test_group_delete_request_is_unsupported_before_secret_and_io(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = connection([root(), entry("group"), bind_entry()])
    connections: list[MagicMock] = []

    def connect(*_args: object, **_kwargs: object) -> MagicMock:
        connections.append(conn)
        return conn

    resolved: list[SecretRef] = []

    async def resolver(ref: SecretRef) -> Secret:
        resolved.append(ref)
        return Secret("bind-secret")

    monkeypatch.setattr(deletion, "_connect", connect)
    request = plugin_module.LdapDeleteInput.model_validate(
        {
            "config": source(),
            "request": {
                "target": {"kind": "object", "ref": target("group")},
                "operation": "delete",
                "required_guarantee": "backend_atomic",
                "preconditions": {"version": REVISION},
            },
        }
    )
    action_context = ActionContext(secret_resolver=resolver)
    with pytest.raises(ResourceError, match="unsupported") as failure:
        await plugin_module.delete_object(action_context, request)
    assert failure.value.code == "unsupported"
    assert resolved == []
    assert connections == []
    conn.delete.assert_not_called()
    conn.modify.assert_not_called()


@pytest.mark.parametrize(
    ("target_entry", "config", "wanted", "kind"),
    [
        (entry("user", identity=UUID(int=1)), source(), expected("user"), "user"),
        (entry("user", revision="stale"), source(), expected("user"), "user"),
        (
            entry("user"),
            source().model_copy(update={"bind_dn": "cn=service,ou=People,dc=example,dc=com"}),
            expected("user"),
            "user",
        ),
        (
            entry("user"),
            source(),
            ExpectedEntry(
                dn="uid=x,dc=outside,dc=com", identity=WIRE_IDENTITY.hex(), revision=REVISION
            ),
            "user",
        ),
        (entry("group"), source(), expected("user"), "user"),
    ],
)
def test_delete_refuses_wrong_identity_revision_scope_or_class(
    target_entry: dict[str, Any], config: LdapConfig, wanted: ExpectedEntry, kind: str
) -> None:
    conn = connection([root(), target_entry, bind_entry()])
    with pytest.raises(DirectoryError):
        delete_entry(config, conn, wanted, kind)  # type: ignore[arg-type]
    conn.delete.assert_not_called()


def test_delete_refuses_root_missing_control_and_nonempty_ou() -> None:
    conn = connection([root(), entry("user"), bind_entry()])
    config = source()
    expected_entry = ExpectedEntry(
        dn=source().base_dn, identity=WIRE_IDENTITY.hex(), revision=REVISION
    )
    with pytest.raises(DirectoryError, match="protected_dn"):
        delete_entry(
            config,
            conn,
            expected_entry,
            "user",
        )
    conn.delete.assert_not_called()
    conn = connection([root(supported=False), entry("user"), bind_entry()])
    config = source()
    expected_entry = expected("user")
    with pytest.raises(DirectoryError, match="assertion_unsupported"):
        delete_entry(config, conn, expected_entry, "user")
    conn.delete.assert_not_called()


@pytest.mark.parametrize(
    ("code", "reason"),
    [
        (12, "assertion_unsupported"),
        (50, "permission_denied"),
        (66, "dependency"),
        (122, "stale_entry"),
    ],
)
@pytest.mark.parametrize("raises", [False, True])
def test_delete_maps_explicit_ldap_failure(code: int, reason: str, raises: bool) -> None:
    conn = connection([root(), entry("user"), bind_entry()])

    def delete(*_args: object, **_kwargs: object) -> bool:
        if raises:
            raise LDAPOperationResult(result=code)
        conn.result = {"result": code}
        return False

    conn.delete.side_effect = delete
    config = source()
    expected_entry = expected("user")
    with pytest.raises(DirectoryError, match=reason):
        delete_entry(config, conn, expected_entry, "user")
    conn.delete.assert_called_once()
    assert conn.search.call_count == _PREFLIGHT_SEARCHES


def test_delete_lost_ack_is_uncertain_and_not_retried() -> None:
    conn = connection([root(), entry("user"), bind_entry()])
    conn.delete.side_effect = LDAPResponseTimeoutError("lost")
    config = source()
    expected_entry = expected("user")
    with pytest.raises(DirectoryError, match="write_failed_or_uncertain"):
        delete_entry(config, conn, expected_entry, "user")
    conn.delete.assert_called_once()
    assert conn.search.call_count == _PREFLIGHT_SEARCHES


@pytest.mark.parametrize("outcome", ["timeout", "reoccupied", "error", "malformed"])
def test_delete_requires_explicit_absence_readback(outcome: str) -> None:
    conn = connection([root(), entry("user"), bind_entry()])
    base = conn.search.side_effect

    def readback(*args: object, **kwargs: object) -> object:
        if conn.search.call_count != _READBACK_SEARCH:
            return base(*args, **kwargs)
        if outcome == "timeout":
            raise LDAPResponseTimeoutError("timeout")
        conn.result = {"result": 32 if outcome == "error" else 0, "referrals": None}
        conn.response = [] if outcome != "reoccupied" else [entry("user")]
        if outcome == "malformed":
            conn.response = None
        return True

    conn.search.side_effect = readback
    config = source()
    expected_entry = expected("user")
    with pytest.raises(DirectoryError, match="readback_uncertain"):
        delete_entry(config, conn, expected_entry, "user")
    conn.delete.assert_called_once()


@pytest.mark.parametrize("kind", ["user", "ou"])
def test_delete_is_openldap_only(kind: str) -> None:
    ad_config = source().model_copy(update={"dialect": "active_directory"})
    connection_mock = MagicMock()
    expected_entry = ExpectedEntry(dn=DN["user"], identity=WIRE_IDENTITY.hex(), revision=REVISION)
    with pytest.raises(DirectoryError, match="unsupported"):
        delete_entry(
            ad_config,
            connection_mock,
            expected_entry,
            kind,  # type: ignore[arg-type]
        )


def observed(kind: str, *, origin: str = "live", version: str | None = REVISION) -> ResourceObject:
    return ResourceObject.model_validate(
        {
            "ref": {
                "source_id": str(UUID(int=7)),
                "resource_type": kind,
                "external_id": str(IDENTITY),
            },
            "attributes": {"id": str(IDENTITY), "dn": DN[kind]},
            "version": version,
            "freshness": {"origin": origin, "observed_at": "2026-11-05T00:00:00Z"},
        }
    )


def target(kind: str, *, external_id: str = str(IDENTITY)) -> ResourceRef:
    return ResourceRef(source_id=UUID(int=7), resource_type=kind, external_id=external_id)


def test_reference_adapter_requires_live_exact_identity_and_version(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    seen: list[tuple[ExpectedEntry, str]] = []
    monkeypatch.setattr(
        "urm_directory_ldap.directory_delete.delete_entry",
        lambda _source, _connection, request, kind: seen.append((request, kind)),
    )
    connection_mock = MagicMock()
    version = REVISION
    delete_entry_by_reference(source(), connection_mock, target("user"), version, observed("user"))
    assert [kind for _, kind in seen] == ["user"]
    assert [request.dn for request, _ in seen] == [DN["user"]]
    for changed_target, changed_version, changed_observed in [
        (target("user", external_id=str(UUID(int=1)).upper()), version, observed("user")),
        (target("user", external_id=str(UUID(int=0))), version, observed("user")),
        (target("user").model_copy(update={"source_id": UUID(int=0)}), version, observed("user")),
        (target("user"), "stale", observed("user")),
        (target("user"), version, observed("user", origin="snapshot")),
        (target("user"), None, observed("user", version=None)),
    ]:
        config = source()
        with pytest.raises(DirectoryError):
            delete_entry_by_reference(
                config, connection_mock, changed_target, changed_version, changed_observed
            )
    config = source()
    target_ref = target("group")
    observed_object = observed("group")
    with pytest.raises(DirectoryError, match="unsupported"):
        delete_entry_by_reference(config, connection_mock, target_ref, version, observed_object)
    ad_config = source().model_copy(update={"dialect": "active_directory"})
    target_ref = target("user")
    observed_object = observed("user")
    with pytest.raises(DirectoryError, match="unsupported"):
        delete_entry_by_reference(
            ad_config,
            connection_mock,
            target_ref,
            version,
            observed_object,
        )
    assert len(seen) == _EXPECTED_ADAPTER_CALLS


def _provider_connection(records: list[dict[str, Any]]) -> MagicMock:
    return connection(records)


def _sync_delete(monkeypatch: pytest.MonkeyPatch, conn: MagicMock, kind: str = "user") -> None:
    monkeypatch.setattr(deletion, "_connect", lambda *_args: conn)
    deletion._delete_sync(source(), "secret", target(kind), REVISION, kind)  # type: ignore[arg-type]


def test_precondition_no_such_object_exception_is_not_found_before_delete(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _provider_connection([])

    def search(*_args: object, **_kwargs: object) -> bool:
        raise LDAPNoSuchObjectResult(result=32)

    conn.search.side_effect = search
    with pytest.raises(ResourceError, match="not_found"):
        _sync_delete(monkeypatch, conn)
    conn.delete.assert_not_called()


def test_precondition_no_such_object_result_is_not_found_before_delete(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _provider_connection([])

    def search(*_args: object, **_kwargs: object) -> bool:
        conn.result = {"result": 32, "referrals": None}
        conn.response = []
        return False

    conn.search.side_effect = search
    with pytest.raises(ResourceError, match="not_found"):
        _sync_delete(monkeypatch, conn)
    conn.delete.assert_not_called()


def test_preflight_search_failure_is_unavailable_and_never_unknown(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _provider_connection([entry("user")])
    base = conn.search.side_effect
    calls = 0

    def search(*args: object, **kwargs: object) -> object:
        nonlocal calls
        calls += 1
        if calls == 1:
            return base(*args, **kwargs)
        raise LDAPResponseTimeoutError("search lost")

    conn.search.side_effect = search
    with pytest.raises(ResourceError, match="unavailable") as failure:
        _sync_delete(monkeypatch, conn)
    assert failure.value.code != "effect_unknown"
    conn.delete.assert_not_called()


def test_preflight_incomplete_search_is_invalid_provider_response(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _provider_connection([entry("user")])
    base = conn.search.side_effect
    calls = 0

    def search(*args: object, **kwargs: object) -> object:
        nonlocal calls
        calls += 1
        if calls == 1:
            return base(*args, **kwargs)
        conn.response = [{"type": "searchResRef"}]
        conn.result = {"result": 0, "referrals": None}
        return True

    conn.search.side_effect = search
    with pytest.raises(ResourceError, match="invalid_provider_response") as failure:
        _sync_delete(monkeypatch, conn)
    assert failure.value.code != "effect_unknown"
    conn.delete.assert_not_called()


def test_assertion_encoding_failure_is_unsupported_before_delete(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _provider_connection([entry("user")])

    def broken_live(*_args: object, **_kwargs: object) -> object:
        raise DirectoryError("assertion_encoding_failed")

    monkeypatch.setattr(deletion, "_live", broken_live)
    with pytest.raises(ResourceError, match="unsupported") as failure:
        _sync_delete(monkeypatch, conn)
    assert failure.value.code != "effect_unknown"
    conn.delete.assert_not_called()


@pytest.mark.parametrize(
    ("code", "canonical"),
    [
        ("search_failed", "unavailable"),
        ("incomplete_search", "invalid_provider_response"),
        ("assertion_encoding_failed", "unsupported"),
        ("protected_dn", "conflict"),
    ],
)
def test_pre_effect_directory_codes_never_become_unknown(code: str, canonical: str) -> None:
    translated = deletion._translate(DirectoryError(code))
    assert translated.code == canonical
    assert translated.code != "effect_unknown"


def test_lost_ack_after_delete_is_effect_unknown_and_not_retried(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _provider_connection([entry("user"), root(), entry("user"), bind_entry()])
    conn.delete.side_effect = LDAPResponseTimeoutError("lost")
    with pytest.raises(ResourceError, match="effect_unknown"):
        _sync_delete(monkeypatch, conn)
    conn.delete.assert_called_once()


def test_uncertain_readback_after_delete_is_effect_unknown(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _provider_connection([entry("user"), root(), entry("user"), bind_entry()])
    base = conn.search.side_effect
    calls = 0

    def search(*args: object, **kwargs: object) -> object:
        nonlocal calls
        calls += 1
        if calls == _PROVIDER_READBACK_SEARCH:
            raise LDAPResponseTimeoutError("readback lost")
        return base(*args, **kwargs)

    conn.search.side_effect = search
    with pytest.raises(ResourceError, match="effect_unknown"):
        _sync_delete(monkeypatch, conn)
    conn.delete.assert_called_once()


def _absent_after_provider_readback(conn: MagicMock) -> MagicMock:
    base = conn.search.side_effect
    calls = 0

    def search(*args: object, **kwargs: object) -> object:
        nonlocal calls
        calls += 1
        if calls == _PROVIDER_READBACK_SEARCH:
            conn.response = []
            conn.result = {"result": 0, "referrals": None}
            return False
        return base(*args, **kwargs)

    conn.search.side_effect = search
    return conn


def test_provider_success_asserts_wire_identity_and_reads_back_canonical_uuid(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _absent_after_provider_readback(
        _provider_connection([entry("user"), root(), entry("user"), bind_entry()])
    )
    _sync_delete(monkeypatch, conn)
    conn.delete.assert_called_once()
    assert conn.delete.call_args.args == (DN["user"],)
    encoded = bytes(conn.delete.call_args.kwargs["controls"][0]["controlValue"])
    assert str(IDENTITY).encode("ascii") in encoded
    readback = conn.search.call_args.args
    assert readback[0] == "dc=example,dc=com"
    assert f"({deletion._IDENTITY}={IDENTITY})" in readback[1]


@pytest.mark.asyncio
async def test_user_delete_request_resolves_only_the_bind_secret_and_deletes_once(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _absent_after_provider_readback(
        _provider_connection([entry("user"), root(), entry("user"), bind_entry()])
    )
    monkeypatch.setattr(deletion, "_connect", lambda *_args: conn)
    resolved: list[SecretRef] = []

    async def resolver(ref: SecretRef) -> Secret:
        resolved.append(ref)
        return Secret("bind-secret")

    await deletion.delete_object(
        ActionContext(secret_resolver=resolver), source(), target("user"), REVISION
    )
    assert resolved == [source().bind_password_ref]
    conn.delete.assert_called_once()
    assert conn.delete.call_args.args == (DN["user"],)
    encoded = bytes(conn.delete.call_args.kwargs["controls"][0]["controlValue"])
    assert b"entryUUID" in encoded
    assert b"entryCSN" in encoded
    assert b"inetOrgPerson" in encoded
    conn.modify.assert_not_called()


def _readback_connection(
    *, result: object, response: object, searched: object = False
) -> MagicMock:
    conn = MagicMock()
    conn.search.return_value = searched
    conn.result = result
    conn.response = response
    return conn


@pytest.mark.parametrize("searched", [False, True])
def test_confirm_absent_accepts_typed_empty_synchronous_result(searched: bool) -> None:
    conn = _readback_connection(
        result={"result": 0, "referrals": None}, response=[], searched=searched
    )
    deletion._confirm_absent(conn, "dc=example,dc=com", WIRE_IDENTITY.hex())
    assert conn.search.call_args.args[1] == f"(entryUUID={IDENTITY})"


@pytest.mark.parametrize(
    ("result", "response"),
    [
        (None, []),
        ({"result": 32, "referrals": None}, []),
        ({"result": 0, "referrals": ["ldap://other"]}, []),
        ({"result": 0, "referrals": None}, [entry("user")]),
        ({"result": 0, "referrals": None}, None),
        ({"result": True, "referrals": None}, []),
        ({"result": "0", "referrals": None}, []),
    ],
)
def test_confirm_absent_refuses_incomplete_or_nonempty_readback(
    result: object, response: object
) -> None:
    conn = _readback_connection(result=result, response=response, searched=True)
    identity_hex = WIRE_IDENTITY.hex()
    with pytest.raises(DirectoryError, match="readback_uncertain"):
        deletion._confirm_absent(conn, "dc=example,dc=com", identity_hex)


def test_target_equal_bind_is_conflict_before_delete_not_unknown(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _provider_connection([entry("user", dn=source().bind_dn)])
    with pytest.raises(ResourceError, match="conflict") as failure:
        _sync_delete(monkeypatch, conn)
    assert failure.value.code == "conflict"
    conn.delete.assert_not_called()

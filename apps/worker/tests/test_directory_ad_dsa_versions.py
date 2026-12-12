"""AD revisions are scoped to the DSA that produced the USN."""

from typing import Any, Literal, cast
from unittest.mock import MagicMock
from uuid import UUID

import ldap3
import pytest
from urm_directory_ldap import group_ou, resource_read, user_profile
from urm_directory_ldap.plugin import LdapConfig

from urm_worker.plugins import SecretRef
from urm_worker.plugins.resources import ResourceError, ResourceRef

GUID = "550e8400-e29b-41d4-a716-446655440000"
INVOCATION = str(UUID(int=2))
OTHER = str(UUID(int=3))
DN = "ou=People,dc=example,dc=com"
ID = UUID(int=4)


def config() -> LdapConfig:
    return LdapConfig(
        dialect="active_directory",
        mode="ldaps",
        hosts=["unused"],
        base_dn="dc=example,dc=com",
        bind_dn="cn=service,dc=example,dc=com",
        bind_password_ref=SecretRef("unused"),
        allow_writes=True,
    )


def test_versions_distinguish_both_dsa_identifiers() -> None:
    version = resource_read._ad_version((GUID, INVOCATION), "42")
    assert resource_read._parse_ad_version(version) == ((GUID, INVOCATION), "42")
    assert version != resource_read._ad_version((OTHER, INVOCATION), "42")
    assert version != resource_read._ad_version((GUID, OTHER), "42")


@pytest.mark.parametrize(
    "version",
    [
        "42",
        "ad1:x:y:42",
        f"ad1:{GUID}:{INVOCATION}:042",
        f"ad1:{GUID}:{INVOCATION}:-1",
        f"ad1:{GUID.upper()}:{INVOCATION}:42",
    ],
)
def test_malformed_versions_are_rejected(version: str) -> None:
    with pytest.raises(ValueError, match="invalid AD version"):
        resource_read._parse_ad_version(version)


def test_metadata_reads_real_dsa_and_fails_closed() -> None:
    conn = MagicMock(check_names=True, strategy_type=ldap3.SYNC, bound=True)
    dsa_dn = "cn=NTDS Settings,cn=DC,dc=example,dc=com"
    records = [
        {
            "type": "searchResEntry",
            "dn": "",
            "raw_attributes": {"dsServiceName": [dsa_dn.encode()]},
        },
        {
            "type": "searchResEntry",
            "dn": dsa_dn,
            "raw_attributes": {
                "objectGUID": [UUID(GUID).bytes_le],
                "invocationId": [UUID(INVOCATION).bytes_le],
            },
        },
    ]

    def receive(_message_id: object) -> list[object]:
        result: list[object] = [records.pop(0)]
        conn.response = result
        conn.result = {"result": 0}
        return result

    conn.post_send_search.side_effect = receive
    assert resource_read._ad_context(conn) == (GUID, INVOCATION)
    assert conn.check_names is True
    conn.post_send_search.side_effect = None
    conn.result = {"result": 50}
    with pytest.raises(ResourceError, match="unavailable"):
        resource_read._ad_context(conn)
    assert conn.check_names is True


def test_metadata_request_with_real_ad_schema(monkeypatch: pytest.MonkeyPatch) -> None:
    server = ldap3.Server("offline", get_info=cast(Literal["ALL"], ldap3.OFFLINE_AD_2012_R2))
    schema = server.schema
    assert "dsServiceName" not in schema.attribute_types
    connection = ldap3.Connection(server, client_strategy=ldap3.SYNC, check_names=True)
    connection.bound = True
    dsa_dn = "cn=NTDS Settings,cn=DC,dc=example,dc=com"
    records = [
        {
            "type": "searchResEntry",
            "dn": "",
            "raw_attributes": {"dsServiceName": [dsa_dn.encode()]},
        },
        {
            "type": "searchResEntry",
            "dn": dsa_dn,
            "raw_attributes": {
                "objectGUID": [UUID(GUID).bytes_le],
                "invocationId": [UUID(INVOCATION).bytes_le],
            },
        },
    ]
    requests: list[Any] = []

    def send(kind: str, request: object, controls: object) -> int:
        assert kind == "searchRequest"
        assert controls is None
        requests.append(request)
        return len(requests)

    def receive(_message_id: int) -> list[object]:
        connection.result = {"result": 0}
        connection.response = [records.pop(0)]
        return connection.response

    monkeypatch.setattr(connection, "send", send)
    monkeypatch.setattr(connection, "post_send_search", receive)
    assert resource_read._ad_context(connection) == (GUID, INVOCATION)
    assert [[str(value) for value in request["attributes"]] for request in requests] == [
        ["dsServiceName"],
        ["objectGUID", "invocationId"],
    ]
    assert [str(request["baseObject"]) for request in requests] == ["", dsa_dn]
    assert connection.server.schema is schema
    assert connection.check_names is True


def test_atomic_guard_asserts_raw_usn(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = MagicMock()
    monkeypatch.setattr(group_ou, "_root", lambda _: None)
    monkeypatch.setattr(group_ou, "_dsa_context", lambda _: (GUID, INVOCATION))
    record = {
        "type": "searchResEntry",
        "dn": DN,
        "attributes": {"objectClass": ["top", "organizationalUnit"]},
        "raw_attributes": {
            "objectGUID": [ID.bytes_le],
            "uSNChanged": [b"42"],
            "adminCount": [b"0"],
            "isCriticalSystemObject": [b"FALSE"],
        },
    }
    monkeypatch.setattr(group_ou, "_read_raw", lambda *_: record)
    expected = group_ou.ExpectedEntry(
        dn=DN,
        identity=ID.bytes_le.hex(),
        revision=resource_read._ad_version((GUID, INVOCATION), "42"),
    )
    _, assertion = group_ou._live(config(), conn, expected, relocate=False)
    control = cast(Any, assertion)
    assert str(control["controlType"]) == "1.3.6.1.1.12"
    assert bool(control["criticality"])
    encoded = bytes(control["controlValue"])
    assert b"uSNChanged" in encoded
    assert b"42" in encoded
    assert b"ad1:" not in encoded
    expected.revision = resource_read._ad_version((OTHER, INVOCATION), "42")
    ldap_config = config()
    with pytest.raises(group_ou.DirectoryError, match="endpoint_mismatch"):
        group_ou._live(ldap_config, conn, expected, relocate=False)


def test_observed_profile_rejects_other_dsa_before_effect(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = MagicMock(strategy_type=ldap3.SYNC, bound=True)
    monkeypatch.setattr(user_profile, "_connect", lambda *_: conn)
    monkeypatch.setattr(user_profile, "_ad_context", lambda _: (GUID, INVOCATION))
    row = {
        "type": "searchResEntry",
        "dn": "cn=user,dc=example,dc=com",
        "attributes": {"objectClass": ["top", "user"], "description": ["before"]},
        "raw_attributes": {"objectGUID": [ID.bytes_le], "uSNChanged": [b"42"]},
    }
    monkeypatch.setattr(user_profile, "_search", lambda *_args, **_kwargs: [row])
    ref = ResourceRef(source_id=UUID(int=5), resource_type="user", external_id=str(ID))
    ldap_config = config()
    foreign_revision = resource_read._ad_version((OTHER, INVOCATION), "42")
    with pytest.raises(ResourceError, match="conflict"):
        user_profile._write_sync(
            ldap_config,
            "secret",
            ref,
            foreign_revision,
            {"description": ["after"]},
            mode="observed",
        )
    conn.modify.assert_not_called()


def test_missing_dsa_and_malformed_version_never_write(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = MagicMock(strategy_type=ldap3.SYNC, bound=True, check_names=True)
    monkeypatch.setattr(user_profile, "_connect", lambda *_: conn)
    conn.result = {"result": 0}
    conn.response = [{"type": "searchResEntry", "dn": "", "raw_attributes": {}}]
    ref = ResourceRef(source_id=UUID(int=5), resource_type="user", external_id=str(ID))
    ldap_config = config()
    observed_revision = resource_read._ad_version((GUID, INVOCATION), "42")
    with pytest.raises(ResourceError, match="unavailable"):
        user_profile._write_sync(
            ldap_config,
            "secret",
            ref,
            observed_revision,
            {"description": ["after"]},
            mode="observed",
        )
    with pytest.raises(ResourceError, match="invalid_request"):
        user_profile._write_sync(
            ldap_config, "secret", ref, "42", {"description": ["after"]}, mode="observed"
        )
    conn.modify.assert_not_called()

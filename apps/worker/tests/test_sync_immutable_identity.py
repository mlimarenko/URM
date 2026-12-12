from types import SimpleNamespace
from typing import Any, cast
from uuid import UUID

import ldap3
import pytest
from pydantic import ValidationError
from urm_directory_ldap.identity import decode_identity
from urm_directory_ldap.plugin import _search_sync

from urm_worker.sync import build_batch

A = "00000000-0000-4000-8000-000000000001"
B = "00000000-0000-4000-8000-000000000002"
C = "00000000-0000-4000-8000-000000000003"


@pytest.mark.parametrize(
    ("identity", "raw"), [("objectGUID", UUID(A).bytes_le), ("entryUUID", A.encode())]
)
def test_list_search_decodes_raw_identity_and_rejects_missing(identity: str, raw: bytes) -> None:
    record: dict[str, Any] = {
        "type": "searchResEntry",
        "dn": "cn=a",
        "attributes": {"cn": ["a"]},
        "raw_attributes": {identity: [raw]},
    }
    connection = SimpleNamespace(
        extend=SimpleNamespace(standard=SimpleNamespace(paged_search=lambda *_a, **_kw: [record])),
        result={"result": 0},
    )
    assert _search_sync(cast(ldap3.Connection, connection), "dc=x", "(cn=*)", [identity])[0][1][
        "_external_id"
    ] == [A]
    record["raw_attributes"] = {}
    client = cast(ldap3.Connection, connection)
    with pytest.raises(ValueError, match="LDAP identity"):
        _search_sync(client, "dc=x", "(cn=*)", [identity])


def test_raw_identity_codecs_and_invalid_values() -> None:
    assert decode_identity({"objectGUID": [UUID(A).bytes_le]}, "active_directory") == A
    assert decode_identity({"entryUUID": [A.encode()]}, "openldap") == A
    invalid: list[dict[str, object]] = [
        {},
        {"entryUUID": []},
        {"entryUUID": [b"bad"]},
        {"entryUUID": [A.encode()] * 2},
    ]
    for raw in invalid:
        with pytest.raises(ValueError, match="LDAP identity"):
            decode_identity(raw, "openldap")


def test_snapshot_translation_and_rename() -> None:
    users = [
        {"external_id": A, "dn": "cn=a", "login": "a", "manager": "CN=B"},
        {"external_id": B, "dn": "cn=b", "login": "b", "manager": "cn=outside"},
    ]
    groups = [{"external_id": C, "dn": "cn=g", "name": "g", "member_dns": ["CN=A", "cn=outside"]}]
    batch = build_batch("source", users, groups).model_dump(mode="json")
    assert batch["accounts"][0]["manager_external_id"] == B
    assert batch["accounts"][1]["manager_external_id"] is None
    assert batch["memberships"] == [{"account_external_id": A, "group_external_id": C}]
    assert batch == build_batch("source", users, groups).model_dump(mode="json")
    users[0]["dn"] = "cn=renamed"
    renamed = build_batch("source", users, groups).model_dump(mode="json")
    assert renamed["accounts"][0]["external_id"] == A
    users[0]["external_id"] = C
    with pytest.raises(ValidationError):
        build_batch("source", users, groups)
    users[0]["external_id"] = "00000000-0000-4000-8000-000000000004"
    assert (
        build_batch("source", users, groups).model_dump(mode="json")["accounts"][0]["external_id"]
        != A
    )


def test_missing_and_duplicate_snapshot_identity() -> None:
    user = {"external_id": A, "dn": "cn=a", "login": "a"}
    with pytest.raises(KeyError):
        build_batch("source", [{"dn": "cn=a", "login": "a"}], [])
    with pytest.raises(ValidationError):
        build_batch("source", [user], [{"external_id": A, "dn": "cn=g", "name": "g"}])
    with pytest.raises(ValidationError):
        build_batch("source", [user], [{"external_id": B, "dn": "CN=A", "name": "g"}])

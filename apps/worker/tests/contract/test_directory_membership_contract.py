"""Private provider membership behavior against the isolated directory fixture.

This does not test the API access lifecycle or ACL-hidden Compare behavior.
"""

from __future__ import annotations

import json
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from pathlib import Path
from typing import Any, Literal, cast
from uuid import UUID, uuid4

import ldap3
import pytest
from ldap3.core.results import RESULT_COMPARE_FALSE, RESULT_COMPARE_TRUE
from ldap3.utils.conv import escape_filter_chars
from urm_directory_ldap import membership, resource_read
from urm_directory_ldap.group_ou import _assertion_control
from urm_directory_ldap.identity import decode_identity
from urm_directory_ldap.plugin import (
    LdapConfig,
    LdapDirectory,
    LdapUserEntry,
    _bind_sync,
    _list_users,
)

from urm_worker.plugins import ActionContext, Secret, SecretRef
from urm_worker.plugins.capabilities import MembershipWriteRequest
from urm_worker.plugins.resources import ResourceError, ResourceRef

from .conftest import DirectoryFixture
from .test_directory_resources_contract import _fixture_certificate_name

pytestmark = pytest.mark.contract
_REQUIRED_USERS = 2


async def _users(directory: DirectoryFixture) -> tuple[LdapUserEntry, LdapUserEntry]:
    found = await _list_users(
        directory.source, directory.password, None, valid_names=directory.valid_names
    )
    by_login = {user.login: user for user in found.users}
    eligible = sorted(set(by_login) & directory.expected.people_logins)
    assert len(eligible) >= _REQUIRED_USERS
    first, second = (by_login[login] for login in eligible[:2])
    for user in (first, second):
        assert str(UUID(user.external_id)) == user.external_id
        assert user.dn.casefold() == directory.person_dns[user.login].casefold()
    assert first.external_id != second.external_id
    return first, second


def _raw_group(connection: ldap3.Connection, dn: str, dialect: str) -> dict[str, Any]:
    identity, revision = (
        ("objectGUID", "uSNChanged") if dialect == "active_directory" else ("entryUUID", "entryCSN")
    )
    assert connection.search(
        dn, "(objectClass=*)", ldap3.BASE, attributes=[identity, revision, "member"], size_limit=2
    )
    assert connection.result["result"] == 0
    response = connection.response
    assert isinstance(response, list)
    assert len(response) == 1
    assert response[0]["type"] == "searchResEntry"
    assert response[0]["dn"].casefold() == dn.casefold()
    return cast(dict[str, Any], response[0]["raw_attributes"])


@contextmanager
def _owned_group(  # noqa: PLR0913 - explicit ownership, cleanup and fixture inputs
    directory: DirectoryFixture,
    connection: ldap3.Connection,
    first: LdapUserEntry,
    source_id: UUID,
    artifact: Path,
    *,
    posix: bool = False,
    parent_dn: str | None = None,
) -> Iterator[ResourceRef]:
    name = f"urm-membership-{uuid4().hex}"
    dn = f"cn={name},{parent_dn or directory.source.base_dn}"
    group_id: str | None = None
    created = False

    def receipt(state: str) -> None:
        artifact.write_text(
            json.dumps(
                {
                    "state": state,
                    "dialect": directory.dialect,
                    "group_name": name,
                    "group_id": group_id,
                }
            ),
            encoding="utf-8",
        )

    # Persist the recovery handle before add: a lost acknowledgement is uncertain.
    receipt("creation_unconfirmed")
    try:
        if posix:
            classes = ["top", "posixGroup"]
            attrs: dict[str, object] = {
                "cn": name,
                "gidNumber": str(1000000 + uuid4().int % 500000000),
                "memberUid": [first.login],
            }
        elif directory.dialect == "active_directory":
            classes = ["top", "group"]
            attrs = {
                "cn": name,
                "sAMAccountName": f"um-{uuid4().hex[:16]}",
                "groupType": "-2147483646",
                "member": [first.dn],
            }
        else:
            classes = ["top", "groupOfNames"]
            # Explicit fixture setup; this does not prove product bootstrap support.
            attrs = {"cn": name, "member": [first.dn]}
        add = cast(Callable[..., bool], connection.add)
        assert add(dn, object_class=classes, attributes=attrs)
        assert connection.result["result"] == 0
        created = True
        group_id = decode_identity(_raw_group(connection, dn, directory.dialect), directory.dialect)
        receipt("owned")
        yield ResourceRef(source_id=source_id, resource_type="group", external_id=group_id)
    finally:
        if created and group_id is not None:
            try:
                raw = _raw_group(connection, dn, directory.dialect)
                if decode_identity(raw, directory.dialect) != group_id:
                    raise ValueError("identity changed")
                target = dn
                controls: list[object] | None = None
                if directory.dialect == "active_directory":
                    target = f"<GUID={group_id}>"
                else:
                    revisions = raw.get("entryCSN")
                    if (
                        not isinstance(revisions, list)
                        or len(revisions) != 1
                        or not isinstance(revisions[0], bytes)
                    ):
                        raise ValueError("missing revision")
                    revision = revisions[0].decode("ascii")
                    controls = [
                        _assertion_control(
                            f"(&(entryUUID={escape_filter_chars(group_id)})(entryCSN={escape_filter_chars(revision)}))"
                        )
                    ]
                delete = cast(Callable[..., bool], connection.delete)
                if not delete(target, controls=controls) or connection.result.get("result") != 0:
                    raise ValueError("delete not confirmed")
                receipt("deleted")
            except Exception:
                receipt("cleanup_unconfirmed")
                pytest.fail("owned group cleanup unconfirmed; see recorded artifact", pytrace=False)
        elif created:
            receipt("identity_unconfirmed")


def _request(
    group: ResourceRef, user: LdapUserEntry, kind: Literal["apply", "remove"]
) -> MembershipWriteRequest:
    return MembershipWriteRequest(
        group_ref=group,
        member_ref=ResourceRef(
            source_id=group.source_id, resource_type="user", external_id=user.external_id
        ),
        kind=kind,
    )


def _compare(
    connection: ldap3.Connection,
    directory: DirectoryFixture,
    group: ResourceRef,
    dn: str,
    member_dn: str,
) -> bool:
    target = f"<GUID={group.external_id}>" if directory.dialect == "active_directory" else dn
    compare = cast(Callable[..., bool], connection.compare)
    present = compare(target, "member", member_dn)
    assert connection.result["type"] == "compareResponse"
    assert connection.result["result"] == (RESULT_COMPARE_TRUE if present else RESULT_COMPARE_FALSE)
    return present


@pytest.mark.asyncio
async def test_private_membership_provider_on_owned_group(
    directory: DirectoryFixture,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    record_property: Callable[[str, object], None],
) -> None:
    if directory.dialect != "active_directory":
        pytest.skip("membership writes require AD GUID-addressed values")
    first, second = await _users(directory)
    connection = _bind_sync(directory.source, directory.password, valid_names=directory.valid_names)
    artifact = tmp_path / "membership-owned-group.json"
    record_property("membership_owned_group_artifact", str(artifact))
    try:
        with _owned_group(directory, connection, first, uuid4(), artifact) as group:
            name = json.loads(artifact.read_text(encoding="utf-8"))["group_name"]
            dn = f"cn={name},{directory.source.base_dn}"
            _fixture_certificate_name(directory, monkeypatch)
            config = directory.source.model_copy(update={"allow_writes": True})

            async def secret(ref: SecretRef) -> Secret:
                assert ref == config.bind_password_ref
                return Secret(directory.password)

            provider, ctx = LdapDirectory(), ActionContext(secret_resolver=secret)
            assert _compare(connection, directory, group, dn, first.dn)
            assert not _compare(connection, directory, group, dn, second.dn)
            existing = await provider.membership_write(ctx, config, _request(group, first, "apply"))
            assert existing.changed is False
            added = await provider.membership_write(ctx, config, _request(group, second, "apply"))
            assert added.changed is True
            assert _compare(connection, directory, group, dn, second.dn)
            removed = await provider.membership_write(
                ctx, config, _request(group, second, "remove")
            )
            assert removed.changed is True
            assert not _compare(connection, directory, group, dn, second.dn)
            repeated = await provider.membership_write(
                ctx, config, _request(group, second, "remove")
            )
            assert repeated.changed is False
            assert not _compare(connection, directory, group, dn, second.dn)
            wrong = group.model_copy(update={"external_id": str(uuid4())})
            request = _request(wrong, first, "remove")
            with pytest.raises(ResourceError, match="not_found"):
                await provider.membership_write(ctx, config, request)
            assert _compare(connection, directory, group, dn, first.dn)
            assert not _compare(connection, directory, group, dn, second.dn)
    finally:
        connection.unbind()


@pytest.mark.asyncio
async def test_openldap_transactional_membership_round_trip(
    directory: DirectoryFixture,
    tmp_path: Path,
    record_property: Callable[[str, object], None],
) -> None:
    if directory.dialect != "openldap":
        pytest.skip("OpenLDAP transactional membership contract")
    first, second = await _users(directory)
    group_parent = f"ou=Groups,{directory.source.base_dn}"
    source = LdapConfig.model_validate(
        {
            **directory.source.model_dump(),
            "allow_writes": True,
            "openldap_transactional_memberships": True,
            "user_parent_dn": f"ou=People,{directory.source.base_dn}",
            "group_parent_dn": group_parent,
        }
    )
    connection = _bind_sync(source, directory.password, valid_names=directory.valid_names)
    artifact = tmp_path / "transactional-membership-owned-group.json"
    record_property("membership_owned_group_artifact", str(artifact))

    async def secret(ref: SecretRef) -> Secret:
        assert ref == source.bind_password_ref
        return Secret(directory.password)

    try:
        with _owned_group(
            directory, connection, first, uuid4(), artifact, parent_dn=group_parent
        ) as group:
            name = json.loads(artifact.read_text(encoding="utf-8"))["group_name"]
            dn = f"cn={name},{group_parent}"
            provider = LdapDirectory()
            ctx = ActionContext(secret_resolver=secret)

            def mirrored() -> bool:
                assert connection.search(
                    second.dn, "(objectClass=*)", ldap3.BASE, attributes=["memberOf"]
                )
                response = connection.response
                assert isinstance(response, list)
                assert len(response) == 1
                values = response[0]["raw_attributes"]["memberOf"]
                return dn.casefold() in {value.decode("utf-8").casefold() for value in values}

            assert not _compare(connection, directory, group, dn, second.dn)
            assert not mirrored()
            assert (
                await provider.membership_write(ctx, source, _request(group, second, "apply"))
            ).changed
            assert _compare(connection, directory, group, dn, second.dn)
            assert mirrored()
            assert not (
                await provider.membership_write(ctx, source, _request(group, second, "apply"))
            ).changed
            assert (
                await provider.membership_write(ctx, source, _request(group, second, "remove"))
            ).changed
            assert not _compare(connection, directory, group, dn, second.dn)
            assert not mirrored()
            assert not (
                await provider.membership_write(ctx, source, _request(group, second, "remove"))
            ).changed
            assert _compare(connection, directory, group, dn, first.dn)
    finally:
        connection.unbind()


@pytest.mark.asyncio
async def test_openldap_private_membership_refuses_without_side_effects(
    directory: DirectoryFixture,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    record_property: Callable[[str, object], None],
) -> None:
    if directory.dialect != "openldap":
        pytest.skip("OpenLDAP DN membership cannot bind an immutable user identity")
    first, second = await _users(directory)
    connection = _bind_sync(directory.source, directory.password, valid_names=directory.valid_names)
    artifact = tmp_path / "membership-refusal-owned-group.json"
    record_property("membership_owned_group_artifact", str(artifact))
    secret_calls = 0
    connect_calls = 0
    native_connect = resource_read._connect

    def connect(config: LdapConfig, password: str) -> ldap3.Connection:
        nonlocal connect_calls
        connect_calls += 1
        return native_connect(config, password)

    async def secret(ref: SecretRef) -> Secret:
        nonlocal secret_calls
        secret_calls += 1
        assert ref == directory.source.bind_password_ref
        return Secret(directory.password)

    monkeypatch.setattr(membership, "_connect", connect)
    try:
        with _owned_group(directory, connection, first, uuid4(), artifact) as group:
            name = json.loads(artifact.read_text(encoding="utf-8"))["group_name"]
            dn = f"cn={name},{directory.source.base_dn}"
            before = _raw_group(connection, dn, directory.dialect)
            assert _compare(connection, directory, group, dn, first.dn)
            assert not _compare(connection, directory, group, dn, second.dn)
            provider, ctx = LdapDirectory(), ActionContext(secret_resolver=secret)
            config = directory.source.model_copy(update={"allow_writes": True})
            for user in (first, second):
                for kind in ("apply", "remove"):
                    request = _request(group, user, kind)
                    with pytest.raises(ResourceError) as failure:
                        await provider.membership_write(ctx, config, request)
                    assert failure.value.code == "unsupported"
                    assert failure.value.effect == "not_applied"
                    assert failure.value.retryable is False
                    assert _raw_group(connection, dn, directory.dialect) == before
            assert secret_calls == 0
            assert connect_calls == 0
            assert _compare(connection, directory, group, dn, first.dn)
            assert not _compare(connection, directory, group, dn, second.dn)
            record_property("membership_refusal", "apply/remove, present/absent: unsupported")
            record_property("provider_connection_count", connect_calls)
            record_property("group_identity_revision_members_unchanged", True)
    finally:
        connection.unbind()


@pytest.mark.asyncio
async def test_private_membership_refuses_owned_posix_group(
    directory: DirectoryFixture,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    record_property: Callable[[str, object], None],
) -> None:
    if directory.dialect != "openldap":
        pytest.skip("POSIX fixture is available only on OpenLDAP")
    first, _ = await _users(directory)
    connection = _bind_sync(directory.source, directory.password, valid_names=directory.valid_names)
    artifact = tmp_path / "membership-owned-posix-group.json"
    record_property("membership_owned_group_artifact", str(artifact))
    try:
        with _owned_group(directory, connection, first, uuid4(), artifact, posix=True) as group:
            name = json.loads(artifact.read_text(encoding="utf-8"))["group_name"]
            dn = f"cn={name},{directory.source.base_dn}"
            _fixture_certificate_name(directory, monkeypatch)
            config = directory.source.model_copy(update={"allow_writes": True})

            async def secret(ref: SecretRef) -> Secret:
                assert ref == config.bind_password_ref
                return Secret(directory.password)

            provider, ctx, request = (
                LdapDirectory(),
                ActionContext(secret_resolver=secret),
                _request(group, first, "apply"),
            )
            with pytest.raises(ResourceError, match="unsupported"):
                await provider.membership_write(ctx, config, request)
            assert connection.search(
                dn,
                "(objectClass=*)",
                ldap3.BASE,
                attributes=["entryUUID", "memberUid"],
                size_limit=2,
            )
            assert connection.result["result"] == 0
            response = connection.response
            assert isinstance(response, list)
            assert len(response) == 1
            raw = response[0]["raw_attributes"]
            assert decode_identity(raw, directory.dialect) == group.external_id
            assert raw["memberUid"] == [first.login.encode()]
    finally:
        connection.unbind()

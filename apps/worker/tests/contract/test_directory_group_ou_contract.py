"""Native group/OU observations against the isolated directory fixture.

Run with the leader-owned proof harness, never an organization source:
``uv run pytest -m contract tests/contract/test_directory_group_ou_contract.py``.
"""

from collections.abc import Callable
from typing import cast
from uuid import UUID, uuid4

import pytest
from ldap3.core.results import RESULT_NO_SUCH_OBJECT
from urm_directory_ldap.directory_delete import delete_entry
from urm_directory_ldap.group_ou import (
    CreateOuInput,
    DirectoryEntry,
    DirectoryError,
    ExpectedEntry,
    GetInput,
    ListInput,
    MoveInput,
    RenameInput,
    UpdateInput,
    _live,
    create_ou,
    get_entry,
    list_entries,
    move_entry,
    rename_entry,
    update_entry,
)
from urm_directory_ldap.plugin import _bind_sync

from .conftest import DirectoryFixture

pytestmark = pytest.mark.contract


def test_native_group_ou_identity_is_stable_on_provider(directory: DirectoryFixture) -> None:
    connection = _bind_sync(directory.source, directory.password, valid_names=directory.valid_names)
    try:
        entries = list_entries(
            directory.source, connection, ListInput(base_dn=directory.source.base_dn)
        )
        assert {entry.kind for entry in entries} >= {"group", "ou"}
        for kind in ("group", "ou"):
            observed = next(entry for entry in entries if entry.kind == kind)
            reread = get_entry(directory.source, connection, GetInput(dn=observed.dn))
            assert reread == observed
            wire_identity = bytes.fromhex(observed.identity)
            if directory.dialect == "active_directory":
                assert UUID(bytes_le=wire_identity).bytes_le == wire_identity
            else:
                assert str(UUID(wire_identity.decode("ascii"))) == wire_identity.decode("ascii")
            assert observed.revision
    finally:
        connection.unbind()


def test_native_list_limit_cannot_publish_a_partial_fixture(directory: DirectoryFixture) -> None:
    connection = _bind_sync(directory.source, directory.password, valid_names=directory.valid_names)
    try:
        list_input = ListInput(base_dn=directory.source.base_dn, limit=1)
        with pytest.raises(DirectoryError) as failure:
            list_entries(
                directory.source,
                connection,
                list_input,
            )
        assert failure.value.code in {"search_failed", "list_limit_exceeded"}
    finally:
        connection.unbind()


def test_native_openldap_empty_ou_lifecycle(directory: DirectoryFixture) -> None:
    if directory.dialect != "openldap":
        pytest.skip(
            "AD guarded mutations require separate endpoint/protection capability acceptance"
        )
    source = directory.source.model_copy(update={"allow_writes": True})
    connection = _bind_sync(source, directory.password, valid_names=directory.valid_names)
    owned: list[DirectoryEntry] = []
    try:
        root = create_ou(
            source,
            connection,
            CreateOuInput(parent_dn=source.base_dn, name=f"urm-native-{uuid4().hex}"),
        )
        owned.append(root)
        # This is the test-owned subtree, not a scope supplied to a public action.
        source = source.model_copy(update={"base_dn": root.dn})
        destination = create_ou(
            source, connection, CreateOuInput(parent_dn=root.dn, name="Destination")
        )
        owned.append(destination)
        current = create_ou(source, connection, CreateOuInput(parent_dn=root.dn, name="Before"))
        owned.append(current)
        original_identity = current.identity
        stale = ExpectedEntry(dn=current.dn, identity=current.identity, revision=current.revision)
        current = update_entry(
            source,
            connection,
            UpdateInput(**stale.model_dump(), description=["native fixture"]),
        )
        owned[-1] = current
        update_input = UpdateInput(**stale.model_dump(), description=[])
        with pytest.raises(DirectoryError, match="stale_entry"):
            update_entry(source, connection, update_input)
        current = rename_entry(
            source,
            connection,
            RenameInput(
                dn=current.dn, identity=current.identity, revision=current.revision, name="After"
            ),
        )
        owned[-1] = current
        current = move_entry(
            source,
            connection,
            MoveInput(
                dn=current.dn,
                identity=current.identity,
                revision=current.revision,
                parent_dn=destination.dn,
            ),
        )
        owned[-1] = current
        assert current.identity == original_identity
        assert current.description == ["native fixture"]
        assert current.dn.casefold() == f"ou=After,{destination.dn}".casefold()
        assert get_entry(source, connection, GetInput(dn=current.dn)) == current
    finally:
        try:
            # Exact test-owned leaves only. Identity/assertion guards also protect
            # fixture cleanup; uncertain relocation leaves evidence rather than a scan.
            for created in reversed(owned):
                current = get_entry(source, connection, GetInput(dn=created.dn))
                assert current.identity == created.identity, "fixture identity changed"
                expected = ExpectedEntry(
                    dn=current.dn, identity=current.identity, revision=current.revision
                )
                _, assertion = _live(source, connection, expected, relocate=False)
                delete = cast(Callable[[str, list[object]], bool], connection.delete)
                assert delete(current.dn, [assertion]), "fixture cleanup failed"
        finally:
            connection.unbind()


def _precondition(entry: DirectoryEntry) -> ExpectedEntry:
    return ExpectedEntry(dn=entry.dn, identity=entry.identity, revision=entry.revision)


def test_native_empty_ou_delete_is_conditional(directory: DirectoryFixture) -> None:
    if directory.dialect != "openldap":
        pytest.skip("This destructive contract requires the measured OpenLDAP assertion capability")
    source = directory.source.model_copy(update={"allow_writes": True})
    connection = _bind_sync(source, directory.password, valid_names=directory.valid_names)
    owned: list[DirectoryEntry] = []
    try:
        parent = create_ou(
            source,
            connection,
            CreateOuInput(parent_dn=source.base_dn, name=f"urm-248-{uuid4().hex}"),
        )
        owned.append(parent)
        child = create_ou(source, connection, CreateOuInput(parent_dn=parent.dn, name="Leaf"))
        owned.append(child)
        wrong = _precondition(child).model_copy(update={"identity": parent.identity})
        with pytest.raises(DirectoryError, match="stale_entry"):
            delete_entry(source, connection, wrong, "ou")
        assert get_entry(source, connection, GetInput(dn=child.dn)) == child
        current_parent = get_entry(source, connection, GetInput(dn=parent.dn))
        precondition = _precondition(current_parent)
        with pytest.raises(DirectoryError, match="nonempty_ou"):
            delete_entry(source, connection, precondition, "ou")
        root = get_entry(source, connection, GetInput(dn=source.base_dn))
        precondition = _precondition(root)
        with pytest.raises(DirectoryError, match="protected_dn"):
            delete_entry(source, connection, precondition, "ou")
        stale = _precondition(child)
        current = update_entry(
            source,
            connection,
            UpdateInput(**stale.model_dump(), description=["delete precondition proof"]),
        )
        owned[-1] = current
        with pytest.raises(DirectoryError, match="stale_entry"):
            delete_entry(source, connection, stale, "ou")
        assert get_entry(source, connection, GetInput(dn=current.dn)) == current
        delete_entry(source, connection, _precondition(current), "ou")
        owned.pop()
        reader = _bind_sync(source, directory.password, valid_names=directory.valid_names)
        try:
            assert not reader.search(
                current.dn, "(objectClass=*)", "BASE", attributes=["entryUUID"]
            )
            assert reader.result["result"] == RESULT_NO_SUCH_OBJECT
        finally:
            reader.unbind()
        current_parent = get_entry(source, connection, GetInput(dn=parent.dn))
        delete_entry(source, connection, _precondition(current_parent), "ou")
        owned.pop()
    finally:
        try:
            # No recursive cleanup: only the exact UUID-tracked objects created above.
            for created in reversed(owned):
                current = get_entry(source, connection, GetInput(dn=created.dn))
                assert current.identity == created.identity
                delete_entry(source, connection, _precondition(current), "ou")
        finally:
            connection.unbind()

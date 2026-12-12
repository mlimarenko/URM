from types import SimpleNamespace

import pytest
import urm_access.plugin as access
import urm_directory_ldap.plugin as ldap

from urm_worker.plugins import loader
from urm_worker.plugins.manifest import Manifest
from urm_worker.plugins.resources import validate_resource_actions


def test_directory_manifest_exposes_access_owner_not_raw_actions(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    identity = SimpleNamespace(digest="sha256:" + "0" * 64, distribution_version=None)
    monkeypatch.setitem(loader._IDENTITIES, "ldap-test", identity)
    monkeypatch.setitem(loader._IDENTITIES, "access-test", identity)
    directory = loader._inspect_plugin("ldap-test", ldap)
    access_plugin = loader._inspect_plugin("access-test", access)
    manifest = Manifest(plugins=(directory, access_plugin))
    validate_resource_actions(manifest)
    names = {action.name for action in manifest.actions}
    assert {"access.grant", "access.adopt", "access.renew", "access.revoke"} <= names
    assert names.isdisjoint({"directory.add_to_groups", "directory.remove_from_groups"})
    assert not hasattr(ldap, "add_to_groups")
    assert not hasattr(ldap, "remove_from_groups")
    spec = ldap.LdapDirectory.resources
    assert spec is not None
    group = next(item for item in spec.types if item.name == "group")
    access_operations = [
        operation for operation in group.operations if operation.effect == "access"
    ]
    for operation in access_operations:
        assert operation.action == f"access.{operation.name}"
        assert operation.permission == "access.manage"
        assert operation.effect == "access"
        assert operation.managed_by == "access"
        assert operation.guarantee == "access_owner"
        assert operation.target == "object"
        assert operation.idempotency == "unsafe"
        assert not operation.attributes
        assert not operation.expectation_attributes
    assert {operation.name for operation in access_operations} == {
        "grant",
        "adopt",
        "renew",
        "revoke",
    }

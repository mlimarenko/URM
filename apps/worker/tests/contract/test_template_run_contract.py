"""Native directory membership contract; process authorization is tested separately."""

from __future__ import annotations

from uuid import uuid4

import ldap3
import pytest
import urm_directory_ldap.plugin as plugin_module
from pydantic import SecretStr
from urm_directory_ldap.plugin import LdapConfig, LdapDirectory, _list_groups, _list_users

from urm_worker.plugins import ActionContext, SecretRef
from urm_worker.plugins.capabilities import MembershipWriteRequest
from urm_worker.plugins.resources import ResourceRef

from .conftest import DirectoryFixture

pytestmark = pytest.mark.contract


@pytest.mark.asyncio
async def test_private_membership_add_then_remove(
    directory: DirectoryFixture, monkeypatch: pytest.MonkeyPatch
) -> None:
    source = directory.source.model_copy(update={"allow_writes": True})
    original_tls = plugin_module._build_tls

    def build_tls(config: LdapConfig, *, valid_names: list[str] | None = None) -> ldap3.Tls:
        return original_tls(config, valid_names=directory.valid_names or valid_names)

    monkeypatch.setattr(plugin_module, "_build_tls", build_tls)
    users = await _list_users(
        source, directory.password, "cleo.ledger", valid_names=directory.valid_names
    )
    groups = await _list_groups(
        source, directory.password, "urm-vpn", valid_names=directory.valid_names
    )
    assert len(users.users) == len(groups.groups) == 1
    user, group = users.users[0], groups.groups[0]
    assert user.dn.casefold() not in {dn.casefold() for dn in group.member_dns}
    source_id = uuid4()
    member_ref = ResourceRef(
        source_id=source_id, resource_type="user", external_id=user.external_id
    )
    group_ref = ResourceRef(
        source_id=source_id, resource_type="group", external_id=group.external_id
    )

    async def resolve(_ref: SecretRef) -> SecretStr:
        return SecretStr(directory.password)

    provider = LdapDirectory()
    ctx = ActionContext(secret_resolver=resolve)
    add = MembershipWriteRequest(member_ref=member_ref, group_ref=group_ref, kind="apply")
    remove = MembershipWriteRequest(member_ref=member_ref, group_ref=group_ref, kind="remove")
    added = False
    try:
        added = (await provider.membership_write(ctx, source, add)).changed
        assert added
        assert not (await provider.membership_write(ctx, source, add)).changed
    finally:
        if added:
            await provider.membership_write(ctx, source, remove)
    groups = await _list_groups(
        source, directory.password, "urm-vpn", valid_names=directory.valid_names
    )
    assert user.dn.casefold() not in {dn.casefold() for dn in groups.groups[0].member_dns}

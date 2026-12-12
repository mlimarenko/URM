"""OpenLDAP critical post-read creation of an isolated, retained user."""

from uuid import UUID, uuid4

import ldap3
import pytest
import urm_directory_ldap.plugin as plugin_module
from pydantic import SecretStr
from urm_directory_ldap.group_ou import _dn_parts
from urm_directory_ldap.user_create import create_user

from urm_worker.plugins import ActionContext, SecretRef
from urm_worker.plugins.resources import ResourceError, ResourceGetRequest, ResourceObject

from .conftest import DirectoryFixture

pytestmark = pytest.mark.contract


async def _assert_identity_readback(
    directory: DirectoryFixture,
    source: plugin_module.LdapConfig,
    created: ResourceObject,
    expected: dict[str, list[str]],
) -> None:
    async def resolve(ref: SecretRef) -> SecretStr:
        assert ref == source.bind_password_ref
        return SecretStr(directory.password)

    observed = await plugin_module.LdapDirectory().resource_get(
        ActionContext(secret_resolver=resolve), source, ResourceGetRequest(ref=created.ref)
    )
    assert observed.ref == created.ref
    assert str(UUID(observed.ref.external_id)) == created.ref.external_id
    observed_dn, created_dn = observed.attributes["dn"], created.attributes["dn"]
    assert isinstance(observed_dn, str)
    assert isinstance(created_dn, str)
    assert _dn_parts(observed_dn) == _dn_parts(created_dn)
    for name, value in expected.items():
        assert observed.attributes[name] == value


@pytest.mark.asyncio
async def test_openldap_add_returns_created_uuid(
    directory: DirectoryFixture, monkeypatch: pytest.MonkeyPatch, record_property: object
) -> None:
    if directory.dialect != "openldap":
        pytest.skip("AD has no proven Add-correlated identity control")
    original_tls = plugin_module._build_tls

    def build_tls(
        config: plugin_module.LdapConfig, *, valid_names: list[str] | None = None
    ) -> ldap3.Tls:
        return original_tls(config, valid_names=directory.valid_names or valid_names)

    monkeypatch.setattr(plugin_module, "_build_tls", build_tls)
    source = directory.source.model_copy(update={"allow_writes": True})
    login = f"create-{uuid4().hex}"
    values = {
        "login_names": [login],
        "given_names": ["Isolated"],
        "surnames": ["Proof"],
        "mail_addresses": [f"{login}@example.test"],
    }
    resource = await create_user(
        source,
        uuid4(),
        values,
        SecretStr(directory.password),
    )
    assert str(UUID(resource.ref.external_id)) == resource.ref.external_id
    assert resource.attributes["login_names"] == [login]
    assert resource.version
    await _assert_identity_readback(directory, source, resource, values)
    # Never delete by DN after an Add: retain this exact identified object.
    assert callable(record_property)
    record_property("identity_readback", "verified")
    record_property("retained_entry_uuid", resource.ref.external_id)
    record_property("retained_entry_dn", resource.attributes["dn"])


@pytest.mark.asyncio
async def test_ad_create_without_adws_refuses_before_add(
    directory: DirectoryFixture, monkeypatch: pytest.MonkeyPatch, record_property: object
) -> None:
    if directory.dialect != "active_directory":
        pytest.skip("AD-specific ADWS contract")
    source = directory.source.model_copy(update={"allow_writes": True})
    login = f"create-{uuid4().hex}"
    values = {
        "login_names": [login],
        "given_names": ["Isolated"],
        "surnames": ["Proof"],
        "mail_addresses": [f"{login}@example.test"],
    }

    def unexpected_add(*_args: object, **_kwargs: object) -> None:
        raise AssertionError("AD create without ADWS must not receive LDAP Add")

    monkeypatch.setattr(ldap3.Connection, "add", unexpected_add)
    source_id = uuid4()
    bind_password = SecretStr(directory.password)
    with pytest.raises(ResourceError) as error:
        await create_user(source, source_id, values, bind_password)
    assert error.value.code == "unsupported"
    assert callable(record_property)
    record_property("ad_create_outcome", "unsupported_no_adws_endpoint")

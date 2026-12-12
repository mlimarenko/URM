"""Resource behavior against isolated directory fixtures, never organization sources."""

from collections.abc import Callable
from typing import Any, cast
from uuid import UUID, uuid4

import ldap3
import pytest
from ldap3.operation.search import compile_filter, parse_filter
from ldap3.protocol.controls import build_control
from ldap3.utils.conv import escape_bytes, escape_filter_chars
from urm_directory_ldap import plugin as directory_plugin
from urm_directory_ldap import user_profile as profile_module
from urm_directory_ldap.plugin import LdapConfig, _bind_sync
from urm_directory_ldap.user_profile import write_profile, write_profile_observed

from urm_worker.plugins import ActionContext, Secret, SecretRef, loader
from urm_worker.plugins.loader import ResourceProviderPin
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceGetRequest,
    ResourceListRequest,
    ResourceObject,
    ResourceOperationResult,
    ResourcePage,
    ResourceProbeRequest,
    ResourceProbeResult,
    ResourceRef,
    dispatch_resource_read,
)

from .conftest import DirectoryFixture

pytestmark = pytest.mark.contract


def _read_pin() -> ResourceProviderPin:
    plugin = next(p for p in loader.load_manifest().plugins if p.package == "directory-ldap")
    return ResourceProviderPin(
        package=plugin.package, kind="directory.ldap", content_digest=plugin.content_digest
    )


def _fixture_certificate_name(directory: DirectoryFixture, monkeypatch: pytest.MonkeyPatch) -> None:
    if directory.valid_names is None:
        return
    original = directory_plugin._build_tls

    def build_tls(config: LdapConfig, *, valid_names: list[str] | None = None) -> ldap3.Tls:
        assert config.hosts == directory.source.hosts
        assert config.bind_dn == directory.source.bind_dn
        assert config.ca_certificate_pem == directory.source.ca_certificate_pem
        # Продукт строит TLS без собственного имени сертификата; имя харнесса
        # передаёт вызывающий. Постороннее имя — ошибка, отсутствие — норма:
        # ниже подставляется имя фикстуры.
        assert valid_names in (None, directory.valid_names)
        # Same isolated-certificate name override as the native contract fixture.
        # Chain validation and all real LDAP requests remain enabled.
        return original(config, valid_names=directory.valid_names)

    monkeypatch.setattr(directory_plugin, "_build_tls", build_tls)


@pytest.mark.asyncio
async def test_resource_facet_reads_live_fixture(
    directory: DirectoryFixture, monkeypatch: pytest.MonkeyPatch
) -> None:
    _fixture_certificate_name(directory, monkeypatch)

    async def secret(ref: SecretRef) -> Secret:
        assert ref == directory.source.bind_password_ref
        return Secret(directory.password)

    context = ActionContext(secret_resolver=secret)
    source_id = uuid4()
    config = directory.source.model_dump()
    probe = await dispatch_resource_read(
        pin=_read_pin(),
        ctx=context,
        config=config,
        request=ResourceProbeRequest(source_id=source_id),
    )
    assert isinstance(probe, ResourceProbeResult)
    assert probe.freshness.origin == "live"
    for kind in ("user", "group", "ou"):
        page = await dispatch_resource_read(
            pin=_read_pin(),
            ctx=context,
            config=config,
            request=ResourceListRequest(source_id=source_id, resource_type=kind, limit=1),
        )
        assert isinstance(page, ResourcePage)
        assert len(page.items) == 1
        observed = page.items[0]
        assert str(UUID(observed.ref.external_id)) == observed.ref.external_id
        assert observed.freshness.origin == "live"
        assert observed.supported_operations == ()
        fetched = await dispatch_resource_read(
            pin=_read_pin(),
            ctx=context,
            config=config,
            request=ResourceGetRequest(ref=observed.ref),
        )
        assert isinstance(fetched, ResourceObject)
        assert fetched.ref == observed.ref
        assert fetched.attributes == observed.attributes
        if page.next_cursor is not None:
            second = await dispatch_resource_read(
                pin=_read_pin(),
                ctx=context,
                config=config,
                request=ResourceListRequest(
                    source_id=source_id, resource_type=kind, limit=1, cursor=page.next_cursor
                ),
            )
            assert isinstance(second, ResourcePage)
            assert all(item.ref != observed.ref for item in second.items)
    missing = {**config, "base_dn": f"ou=absent-{uuid4().hex},{directory.source.base_dn}"}
    read_pin = _read_pin()
    resource_probe_request = ResourceProbeRequest(source_id=source_id)
    with pytest.raises(ResourceError):
        await dispatch_resource_read(
            pin=read_pin,
            ctx=context,
            config=missing,
            request=resource_probe_request,
        )


def _raw_profile(connection: ldap3.Connection, dn: str, *, ad: bool) -> dict[str, Any]:
    names = ["objectGUID", "uSNChanged"] if ad else ["entryUUID", "entryCSN"]
    assert connection.search(
        dn,
        "(objectClass=*)",
        ldap3.BASE,
        attributes=[*names, "description", "mail"],
        size_limit=2,
    )
    assert connection.result["result"] == 0
    response = connection.response
    assert isinstance(response, list)
    assert len(response) == 1
    return dict(response[0]["raw_attributes"])


def _delete_owned_user(connection: ldap3.Connection, dn: str, identity: bytes) -> None:
    raw = _raw_profile(connection, dn, ad=False)
    assert raw["entryUUID"] == [identity], "fixture user identity changed"
    assert len(raw["entryCSN"]) == 1
    revision = raw["entryCSN"][0].decode("ascii")
    query = (
        f"(&(entryUUID={escape_bytes(identity)})(entryCSN={escape_filter_chars(revision)})"
        "(objectClass=inetOrgPerson))"
    )
    parser = cast(Callable[..., Any], parse_filter)
    compiler = cast(Callable[..., Any], compile_filter)
    parsed = parser(query, None, False, False, None, False)
    assertion = build_control("1.3.6.1.1.12", True, compiler(parsed.elements[0]))
    delete = cast(Callable[[str, list[object]], bool], connection.delete)
    assert delete(dn, [assertion]), "guarded cleanup of the exact owned user failed"
    assert connection.result["result"] == 0


def _create_profile_user(
    connection: ldap3.Connection,
    directory: DirectoryFixture,
    record_property: Callable[[str, object], None],
) -> str:
    login = f"u245-{uuid4().hex[:12]}"
    create = cast(Callable[[str, list[str], dict[str, object]], bool], connection.add)
    if directory.dialect == "active_directory":
        dn = f"CN={login},{directory.source.base_dn}"
        assert create(
            dn,
            ["top", "person", "organizationalPerson", "user"],
            {"cn": login, "sAMAccountName": login, "userAccountControl": 514},
        )
        # This disabled, test-owned object stays in the isolated volume because
        # this fixture offers no assertion-guarded AD cleanup delete.
        record_property("retained_disabled_fixture_user_dn", dn)
    else:
        dn = f"uid={login},{directory.source.base_dn}"
        assert create(
            dn,
            ["top", "person", "organizationalPerson", "inetOrgPerson"],
            {"uid": login, "cn": login, "sn": "Fixture"},
        )
    return dn


@pytest.mark.asyncio
async def test_native_user_profile_on_live_fixture(
    directory: DirectoryFixture,
    monkeypatch: pytest.MonkeyPatch,
    record_property: Callable[[str, object], None],
) -> None:
    source = directory.source.model_copy(update={"allow_writes": True})
    connection = _bind_sync(source, directory.password, valid_names=directory.valid_names)
    ad = directory.dialect == "active_directory"
    owned_dn: str | None = None
    owned_identity: bytes | None = None
    try:
        dn = _create_profile_user(connection, directory, record_property)
        if not ad:
            owned_dn = dn
        before = _raw_profile(connection, dn, ad=ad)
        identity = before["objectGUID" if ad else "entryUUID"][0]
        if not ad:
            owned_identity = identity
        identifier = UUID(bytes_le=identity) if ad else UUID(identity.decode("ascii"))
        if ad:
            record_property("retained_disabled_fixture_user_guid", str(identifier))
        ref = ResourceRef(source_id=uuid4(), resource_type="user", external_id=str(identifier))
        _fixture_certificate_name(directory, monkeypatch)

        async def secret(secret_ref: SecretRef) -> Secret:
            assert secret_ref == source.bind_password_ref
            return Secret(directory.password)

        context = ActionContext(secret_resolver=secret)
        config = source.model_dump()
        observed = await dispatch_resource_read(
            pin=_read_pin(),
            ctx=context,
            config=config,
            request=ResourceGetRequest(ref=ref),
        )
        assert isinstance(observed, ResourceObject)
        assert observed.version
        # Selection is explicit before the effect. This exercises private native
        # mechanics, not SDK guarantee planning, serialization, or UI acceptance.
        write = write_profile_observed if ad else write_profile
        values: dict[str, object] = {"description": ["isolated profile proof"]}
        result, changed = await write(context, source, ref, observed.version, values)
        assert result.ref == ref
        assert result.version != observed.version
        assert changed == ("description",)
        after = _raw_profile(connection, dn, ad=ad)
        identity_name = "objectGUID" if ad else "entryUUID"
        assert after[identity_name] == before[identity_name]
        assert after["description"] == [b"isolated profile proof"]
        with pytest.raises(ResourceError, match="conflict"):
            await write(context, source, ref, observed.version, values)
        assert _raw_profile(connection, dn, ad=ad) == after
        unchanged, changed = await write(context, source, ref, result.version, values)
        assert unchanged.ref == ref
        assert changed == ()
        assert _raw_profile(connection, dn, ad=ad) == after
    finally:
        try:
            if owned_dn is not None and owned_identity is not None:
                _delete_owned_user(connection, owned_dn, owned_identity)
        finally:
            connection.unbind()


@pytest.mark.asyncio
async def test_native_ad_observed_profile_expectations_on_bound_connection(  # noqa: PLR0915 - one owned fixture spans both precondition outcomes
    directory: DirectoryFixture,
    monkeypatch: pytest.MonkeyPatch,
    record_property: Callable[[str, object], None],
) -> None:
    """Direct provider proof only; this does not exercise API scope or authorization."""
    if directory.dialect != "active_directory":
        pytest.skip("observed profile mutation is the AD contract")
    source = directory.source.model_copy(update={"allow_writes": True})
    connection = _bind_sync(source, directory.password, valid_names=directory.valid_names)
    try:
        dn = _create_profile_user(connection, directory, record_property)
        initial = _raw_profile(connection, dn, ad=True)
        identity = initial["objectGUID"][0]
        identifier = str(UUID(bytes_le=identity))
        record_property("retained_disabled_fixture_user_guid", identifier)
        modify = cast(Callable[..., bool], connection.modify)
        assert modify(
            f"<GUID={identifier}>",
            {"description": [(ldap3.MODIFY_REPLACE, ["visible initial value"])]},
        )
        assert connection.result["result"] == 0
        initial = _raw_profile(connection, dn, ad=True)
        assert initial["objectGUID"] == [identity]
        assert initial["description"] == [b"visible initial value"]
        ref = ResourceRef(source_id=uuid4(), resource_type="user", external_id=identifier)
        _fixture_certificate_name(directory, monkeypatch)

        async def secret(secret_ref: SecretRef) -> Secret:
            assert secret_ref == source.bind_password_ref
            return Secret(directory.password)

        context = ActionContext(secret_resolver=secret)
        provider = directory_plugin.LdapDirectory()
        observed = await provider.resource_get(context, source, ResourceGetRequest(ref=ref))
        assert observed.ref == ref
        assert observed.version
        assert observed.version.startswith("ad1:")
        assert "description" not in observed.unavailable_fields
        assert observed.attributes["description"] == ["visible initial value"]
        original_modify = profile_module._modify
        calls: list[ldap3.Connection] = []

        def counted_modify(
            bound: ldap3.Connection, target: str, changes: dict[str, Any], control: object | None
        ) -> None:
            assert bound.bound is True
            calls.append(bound)
            original_modify(bound, target, changes, control)

        monkeypatch.setattr(profile_module, "_modify", counted_modify)

        def action_input(expectation: dict[str, object]) -> directory_plugin.LdapProfileInput:
            return directory_plugin.LdapProfileInput.model_validate(
                {
                    "config": source,
                    "request": {
                        "target": {"kind": "object", "ref": ref},
                        "operation": "update_profile_observed",
                        "required_guarantee": "observed_precondition",
                        "values": {"description": ["owned expectation proof"]},
                        "preconditions": {
                            "version": observed.version,
                            "expectations": {"description": expectation},
                        },
                    },
                }
            )

        action_input_value = action_input({"kind": "present", "value": ["wrong expectation"]})
        with pytest.raises(ResourceError, match="conflict"):
            await directory_plugin.update_profile_observed(context, action_input_value)
        assert calls == []
        assert _raw_profile(connection, dn, ad=True) == initial

        result = await directory_plugin.update_profile_observed(
            context, action_input({"kind": "present", "value": ["visible initial value"]})
        )
        assert isinstance(result, ResourceOperationResult)
        assert result.status == "applied"
        assert result.changed_attributes == ("description",)
        assert result.resource is not None
        assert result.resource.ref == ref
        assert len(calls) == 1
        after = _raw_profile(connection, dn, ad=True)
        assert after["objectGUID"] == initial["objectGUID"]
        assert after["description"] == [b"owned expectation proof"]
    finally:
        # The existing fixture retains disabled AD users rather than risk unguarded cleanup.
        connection.unbind()

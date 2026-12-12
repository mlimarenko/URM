"""Managed LDAP user creation and native identity availability contracts."""

from collections.abc import Callable
from typing import cast
from uuid import UUID, uuid4

import ldap3
import pytest
import urm_directory_ldap.plugin as plugin_module
from urm_directory_ldap.plugin import LdapConfig, _list_users

from urm_worker.plugins import ActionContext, FormCheckResult, Secret, SecretRef, find_action
from urm_worker.plugins.resources import ResourceError, ResourceGetRequest, ResourceOperationResult

from .conftest import DirectoryFixture, _domain_dn, _seed
from .test_directory_resources_contract import _fixture_certificate_name

pytestmark = pytest.mark.contract
_SEED = cast(dict[str, object], _seed())


def _probe() -> tuple[str, str]:
    suffix = uuid4().hex
    return f"probe-{suffix[:12]}", f"Person{suffix[12:20]}"


def _people_parent_dn(directory: DirectoryFixture) -> str:
    assert "People" in cast(list[str], _SEED["organizational_units"])
    realm, base = cast(str, _SEED["realm"]), cast(str, _SEED["base_ou"])
    if directory.dialect == "active_directory":
        return f"OU=People,OU={base},{_domain_dn(realm, 'DC')}"
    return f"ou=People,ou={base},{_domain_dn(realm, 'dc')}"


@pytest.mark.asyncio
async def test_native_identity_availability(
    directory: DirectoryFixture, monkeypatch: pytest.MonkeyPatch
) -> None:
    bind = plugin_module._bind_sync
    monkeypatch.setattr(
        plugin_module,
        "_bind_sync",
        lambda source, password, **_kwargs: bind(
            source, password, valid_names=directory.valid_names
        ),
    )

    async def resolver(_ref: SecretRef) -> Secret:
        return Secret(directory.password)

    ctx = ActionContext(secret_resolver=resolver)
    spec = find_action("directory.check_user_create")
    assert spec.form_check
    login, surname = _probe()
    source = directory.source.model_copy(update={"user_parent_dn": _people_parent_dn(directory)})
    inputs = {
        "source": source,
        "login": login,
        "given_name": "Native",
        "surname": surname,
        "mail": f"{login}@urm.qa",
    }
    assert FormCheckResult.model_validate(await spec.invoke(ctx, inputs)).valid
    seeded = next(iter(directory.expected.people_logins))
    collision = FormCheckResult.model_validate(
        await spec.invoke(ctx, {**inputs, "login": seeded.upper()})
    )
    assert not collision.valid
    assert any(issue.input_path == "/login" for issue in collision.issues)
    users = await _list_users(source, directory.password, seeded, valid_names=directory.valid_names)
    assert users.users
    if users.users[0].email:
        collision = FormCheckResult.model_validate(
            await spec.invoke(ctx, {**inputs, "mail": users.users[0].email.upper()})
        )
        assert not collision.valid
        assert any(issue.input_path == "/mail" for issue in collision.issues)
    person = next(p for p in _seed()["people"] if p["login"] == seeded)
    if directory.dialect == "active_directory":
        parent = directory.person_dns[seeded].split(",", 1)[1]
        collision = FormCheckResult.model_validate(
            await spec.invoke(
                ctx,
                {
                    **inputs,
                    "source": source.model_copy(update={"user_parent_dn": parent}),
                    "given_name": person["given_name"],
                    "surname": person["surname"],
                },
            )
        )
        assert not collision.valid

    async def denied(_ref: SecretRef) -> Secret:
        return Secret(uuid4().hex)

    action_context = ActionContext(secret_resolver=denied)
    with pytest.raises(ConnectionError, match="could not be established"):
        await spec.invoke(action_context, inputs)
    connection = bind(source, directory.password, valid_names=directory.valid_names)
    try:
        paged = connection.extend.standard.paged_search
        monkeypatch.setattr(
            connection.extend.standard,
            "paged_search",
            lambda *args, **kwargs: paged(*args, **kwargs, size_limit=1),
        )
        if directory.dialect == "openldap":
            with pytest.raises(ConnectionError):
                plugin_module._search_sync(
                    connection, source.base_dn, "(objectClass=*)", ["objectClass"]
                )
        else:
            plugin_module._search_sync(
                connection, source.base_dn, "(objectClass=*)", ["objectClass"]
            )
            assert connection.result["result"] == 0
    finally:
        connection.unbind()


def _create_input(source: LdapConfig, login: str, surname: str) -> plugin_module.LdapCreateInput:
    return plugin_module.LdapCreateInput.model_validate(
        {
            "config": source,
            "request": {
                "target": {
                    "kind": "collection",
                    "ref": {"source_id": str(uuid4()), "resource_type": "user"},
                },
                "operation": "create",
                "required_guarantee": "create",
                "values": {
                    "login_names": [login],
                    "given_names": ["Probe"],
                    "surnames": [surname],
                    "mail_addresses": [f"{login}@urm.test"],
                },
            },
        }
    )


@pytest.mark.asyncio
async def test_managed_create_user_and_duplicate(
    directory: DirectoryFixture,
    monkeypatch: pytest.MonkeyPatch,
    record_property: Callable[[str, object], None],
) -> None:
    source = directory.source.model_copy(
        update={"allow_writes": True, "user_parent_dn": _people_parent_dn(directory)}
    )
    login, surname = _probe()
    _fixture_certificate_name(directory, monkeypatch)

    async def resolver(ref: SecretRef) -> Secret:
        assert ref == source.bind_password_ref
        return Secret(directory.password)

    ctx = ActionContext(secret_resolver=resolver)
    inp = _create_input(source, login, surname)
    record_property("create_fixture_login_unconfirmed", login)
    if directory.dialect == "active_directory":

        def unexpected_add(*_args: object, **_kwargs: object) -> None:
            raise AssertionError("unsupported AD create must not send Add")

        monkeypatch.setattr(ldap3.Connection, "add", unexpected_add)
        with pytest.raises(ResourceError, match="unsupported"):
            await plugin_module.create_user(ctx, inp)
        return
    result = await plugin_module.create_user(ctx, inp)
    assert isinstance(result, ResourceOperationResult)
    assert result.status == "applied"
    assert result.resource is not None
    created = result.resource
    assert str(UUID(created.ref.external_id)) == created.ref.external_id
    record_property("retained_fixture_user_uuid", created.ref.external_id)
    record_property("retained_fixture_user_dn", created.attributes["dn"])
    observed = await plugin_module.LdapDirectory().resource_get(
        ctx, source, ResourceGetRequest(ref=created.ref)
    )
    assert observed.ref == created.ref
    assert observed.attributes["login_names"] == [login]
    assert observed.attributes["given_names"] == ["Probe"]
    assert observed.attributes["surnames"] == [surname]
    assert observed.attributes["mail_addresses"] == [f"{login}@urm.test"]
    with pytest.raises(ResourceError, match="conflict"):
        await plugin_module.create_user(ctx, inp)
    reread = await plugin_module.LdapDirectory().resource_get(
        ctx, source, ResourceGetRequest(ref=created.ref)
    )
    assert reread.ref == created.ref
    assert reread.attributes == observed.attributes


@pytest.mark.asyncio
async def test_managed_created_user_password_bind(
    directory: DirectoryFixture,
    monkeypatch: pytest.MonkeyPatch,
    record_property: Callable[[str, object], None],
) -> None:
    if directory.dialect != "openldap":
        pytest.skip("Samba does not advertise an Add-correlated identity control")
    source = directory.source.model_copy(
        update={"allow_writes": True, "user_parent_dn": _people_parent_dn(directory)}
    )
    login, surname = _probe()
    password = f"Q7!vB2-{uuid4().hex}"
    password_ref = SecretRef("secret://fixture-initial-password")
    _fixture_certificate_name(directory, monkeypatch)

    async def resolve(ref: SecretRef) -> Secret:
        if ref == password_ref:
            return Secret(password)
        assert ref == source.bind_password_ref
        return Secret(directory.password)

    base = _create_input(source, login, surname).model_dump(mode="json")
    base["request"]["values"]["password"] = str(password_ref)
    record_property("create_fixture_login_unconfirmed", login)
    result = await plugin_module.create_user(
        ActionContext(secret_resolver=resolve), plugin_module.LdapCreateInput.model_validate(base)
    )
    assert isinstance(result, ResourceOperationResult)
    assert result.resource is not None
    record_property("retained_fixture_user_uuid", result.resource.ref.external_id)
    dn = result.resource.attributes["dn"]
    assert isinstance(dn, str)
    record_property("retained_fixture_user_dn", dn)
    connection = ldap3.Connection(
        plugin_module._build_server(source, valid_names=directory.valid_names),
        user=dn,
        password=password,
    )
    try:
        assert connection.bind()
        assert connection.bound
    finally:
        connection.unbind()


@pytest.mark.asyncio
async def test_create_user_refuses_a_source_that_does_not_allow_writes(
    directory: DirectoryFixture,
) -> None:
    async def refuse(_ref: SecretRef) -> Secret:
        raise AssertionError("secret must not be resolved")

    login, surname = _probe()
    action_context = ActionContext(secret_resolver=refuse)
    create_input = _create_input(directory.source, login, surname)
    with pytest.raises(ResourceError) as refusal:
        await plugin_module.create_user(action_context, create_input)
    # Гейт записей стоит до секрета и до сети: подменённый резолвер упал бы
    # раньше любого отказа. Владелец managed-эффекта приводит отказ гейта
    # ``permission_denied`` к определённому ``conflict`` — общий runtime
    # операций принимает до эффекта только ``conflict``/``unsupported``
    # (``effect_phase._definite``), поэтому ``conflict`` здесь и есть отказ
    # по запрету записей, а не конфликт состояния каталога.
    assert refusal.value.code == "conflict"
    assert refusal.value.effect == "not_applied"

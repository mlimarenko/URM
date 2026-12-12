"""Нативные контракты managed LDAP create/profile и защиты атрибутов.

Фикстура ``directory`` задает диалект. Набор проверяет отказ до сети при
запрещенных writes, изменение разрешенного профиля и защиту атрибутов пароля.
Членство проверяется отдельным private membership набором; этот модуль не
разрешает OpenLDAP membership writes.

Запуск: ``make harness-up``, затем
``uv run pytest -m contract tests/contract/test_directory_writes_contract.py``.
"""

from __future__ import annotations

import asyncio
from collections.abc import Callable
from typing import Any, cast
from uuid import UUID

import ldap3
import pytest
import urm_directory_ldap.plugin as plugin_module
from pydantic import BaseModel, ValidationError
from urm_directory_ldap.plugin import (
    LdapConfig,
    _bind_sync,
    _list_users,
)
from urm_directory_ldap.resource_read import RESOURCE_SPEC

from urm_worker.plugins import SECRET_REF_SCHEME, ActionContext, Secret, SecretRef
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceGetRequest,
    ResourceObject,
    ResourceOperationSpec,
    ResourceRef,
    ResourceTypeSpec,
    dispatch_resource_read,
)

from .conftest import DirectoryFixture, OwnedFixtureUser
from .test_directory_resources_contract import _fixture_certificate_name, _read_pin

pytestmark = pytest.mark.contract

#: Пара «человек/группа», которой нет в ``directory-seed.json``: добавление и
#: снятие членства не оставляют за собой изменённого каталога.
_LOGIN = "cleo.ledger"
_GROUP = "urm-vpn"


def _writable_source(directory: DirectoryFixture) -> LdapConfig:
    return directory.source.model_copy(update={"allow_writes": True})


async def _resolve_user_dn(
    directory: DirectoryFixture, source: LdapConfig, login: str = _LOGIN
) -> str:
    users = await _list_users(source, directory.password, login, valid_names=directory.valid_names)
    assert len(users.users) == 1
    return users.users[0].dn


def _can_bind_as(
    directory: DirectoryFixture, source: LdapConfig, user_dn: str, password: str
) -> bool:
    """Пробный простой bind под самой учёткой: доказывает, что значение пароля
    реально не установилось. Отдельный ``ldap3.Connection``, не ``_bind_sync``
    (тот входит сервисной учёткой)."""
    connection = ldap3.Connection(
        plugin_module._build_server(source, valid_names=directory.valid_names),
        user=user_dn,
        password=password,
    )
    connection.bind()
    bound = connection.bound
    connection.unbind()
    return bound


def _parent_of(dn: str) -> str:
    """Родитель DN пересеянного человека: ``uid=<login>,<ou>``. DN сидов
    экранированных запятых не содержат, поэтому достаточно первого."""
    return dn.split(",", 1)[1]


#: Действие → тип ресурса провайдера. Операция, её гарантия и каналы значений
#: приходят из ``RESOURCE_SPEC`` провайдера, а не из рукописной копии.
_ACTION_RESOURCE_TYPE = {
    "create_user": "user",
    "rename_user_managed": "user",
    "move_managed": "user",
    "delete_object": "user",
    "disable_user_managed": "user",
    "enable_user_managed": "user",
    "unlock_user_managed": "user",
    "reset_password_managed": "user",
    "create_ou": "ou",
    "update_ou": "ou",
    "rename_ou": "ou",
    "create_group": "group",
    "update_group": "group",
    "rename_group": "group",
}

#: Значения защищённого канала: гейт ``allow_writes`` стоит раньше любой записи,
#: поэтому вход обязан пройти только проверку формы запроса.
_SECURITY_VALUES: dict[str, object] = {"enabled": False, "locked": False}


def _operation(action_name: str, source: LdapConfig) -> tuple[str, str]:
    """Тип ресурса и имя операции, которой действие отвечает на этом диалекте."""
    resource = _ACTION_RESOURCE_TYPE[action_name]
    item = next(entry for entry in RESOURCE_SPEC.types if entry.name == resource)
    candidates = [entry for entry in item.operations if entry.action == f"directory.{action_name}"]
    for entry in candidates:
        if entry.name.endswith("_observed") == (source.dialect == "active_directory"):
            return resource, entry.name
    return resource, candidates[0].name


def _specification(
    action_name: str, source: LdapConfig
) -> tuple[ResourceTypeSpec, ResourceOperationSpec, str]:
    """Узел типа, объявление операции и тип ресурса для этого диалекта."""
    resource, name = _operation(action_name, source)
    item = next(entry for entry in RESOURCE_SPEC.types if entry.name == resource)
    operation = next(entry for entry in item.operations if entry.name == name)
    return item, operation, resource


def _sample_value(item: ResourceTypeSpec, name: str) -> object:
    """Значение объявленного типа атрибута: форма важна, содержимое — нет."""
    attribute = next(entry for entry in item.attributes if entry.name == name)
    if attribute.value_type == "string_list":
        return ["probe-urm"]
    return "probe-urm" if attribute.value_type == "string" else 1


def _write_action_input(action_name: str, source: LdapConfig) -> object:
    """Вход мутирующего действия для гейта ``allow_writes``: один список
    действий, чтобы забытый гвард валил гейт, а не проходил молча."""
    if action_name in ("update_profile", "update_profile_observed"):
        return _profile_input(
            source,
            action_name,
            ResourceRef(source_id=UUID(int=1), resource_type="user", external_id=str(UUID(int=2))),
            "revision",
            {"mail_addresses": ["nobody@example.test"]},
            {"mail_addresses": {"kind": "absent"}},
        )
    item, operation, resource = _specification(action_name, source)
    values: dict[str, object] = {}
    if operation.attributes:
        name = operation.attributes[0]
        values[name] = _sample_value(item, name)
    for secret_name in operation.secret_attributes:
        values[secret_name] = f"{SECRET_REF_SCHEME}probe-urm"
    for security_name in operation.security_attributes:
        values[security_name] = _SECURITY_VALUES[security_name]
    target: dict[str, object] = (
        {"kind": "collection", "ref": {"source_id": str(UUID(int=1)), "resource_type": resource}}
        if operation.target == "collection"
        else {
            "kind": "object",
            "ref": {
                "source_id": str(UUID(int=1)),
                "resource_type": resource,
                "external_id": str(UUID(int=2)),
            },
        }
    )
    request: dict[str, object] = {
        "target": target,
        "operation": operation.name,
        "required_guarantee": operation.guarantee,
        "values": values,
    }
    if operation.guarantee in {"backend_atomic", "observed_write"}:
        request["preconditions"] = {"version": "revision"}
    if operation.destination == "required":
        request["destination"] = {
            "parent": {
                "source_id": str(UUID(int=1)),
                "resource_type": "ou",
                "external_id": str(UUID(int=7)),
            },
            "name": "probe-parent",
        }
    return _INPUT_MODELS[action_name].model_validate({"config": source, "request": request})


#: Модель входа объявлена у самого действия провайдера: вход строится ею, а не
#: рукописной формой, чтобы новая обязательность ломала гейт, а не проходила.
_INPUT_MODELS: dict[str, type[BaseModel]] = {
    "create_user": plugin_module.LdapCreateInput,
    "rename_user_managed": plugin_module.LdapRenameInput,
    "move_managed": plugin_module.LdapMoveInput,
    "delete_object": plugin_module.LdapDeleteInput,
    "disable_user_managed": plugin_module.LdapStateInput,
    "enable_user_managed": plugin_module.LdapStateInput,
    "unlock_user_managed": plugin_module.LdapStateInput,
    "reset_password_managed": plugin_module.LdapCredentialInput,
    "create_ou": plugin_module.LdapGroupOuInput,
    "update_ou": plugin_module.LdapGroupOuInput,
    "rename_ou": plugin_module.LdapGroupOuInput,
    "create_group": plugin_module.LdapGroupOuInput,
    "update_group": plugin_module.LdapGroupOuInput,
    "rename_group": plugin_module.LdapGroupOuInput,
}


async def _refuse_secret(_ref: SecretRef) -> Secret:
    message = "секрет не должен разрешаться: записи в каталог запрещены"
    raise AssertionError(message)


@pytest.mark.asyncio
async def test_write_actions_refuse_a_source_that_does_not_allow_writes(
    directory: DirectoryFixture,
    mutating_action: str,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """``allow_writes`` по умолчанию выключен: КАЖДОЕ мутирующее действие
    обязано отказать типизированной ошибкой с именем ключа, не разрешая секрет
    и не открывая соединение. Подменённые резолвер и ``_bind_sync`` падали бы
    иначе — тест поймал бы это как чужую ошибку, а не как
    ``DirectoryWritesDisabledError``. Набор действий приходит из
    ``capabilities()`` (``tests/conftest.py``), а не из рукописного списка —
    забытый гвард валит гейт, а не проходит молча.
    """

    def _refuse_connection(*_args: object, **_kwargs: object) -> object:
        message = "соединение с каталогом не должно открываться: записи запрещены"
        raise AssertionError(message)

    monkeypatch.setattr(plugin_module, "_bind_sync", _refuse_connection)
    handler = getattr(plugin_module, mutating_action)
    ctx = ActionContext(secret_resolver=_refuse_secret)
    inp = _write_action_input(mutating_action, directory.source)

    # Отказ обязан быть определённым и доказывать, что ничего не применено.
    # Код называет владелец managed-операции: гейт записей поднимает
    # ``permission_denied`` (действие вне владельца фазы) или приводит его к
    # ``conflict`` (внутри владельца), а объявленная возможность, которой у
    # источника нет, отказывает ``unsupported`` до гейта. Ни один из них не
    # открывает соединение и не разрешает секрет — за это отвечают подменённые
    # резолвер и ``_bind_sync``: ``effect_unknown`` или чужой код означал бы,
    # что отказ случился после попытки ввода-вывода.
    with pytest.raises(ResourceError) as refusal:
        await handler(ctx, inp)
    assert refusal.value.effect == "not_applied"
    assert refusal.value.code in {"conflict", "permission_denied", "unsupported"}


def _profile_input(  # noqa: PLR0913, PLR0917 - build a complete managed request
    source: LdapConfig,
    operation: str,
    ref: ResourceRef,
    version: str,
    values: dict[str, Any],
    expectations: dict[str, Any],
) -> plugin_module.LdapProfileInput:
    return plugin_module.LdapProfileInput.model_validate(
        {
            "config": source,
            "request": {
                "target": {"kind": "object", "ref": ref.model_dump(mode="json")},
                "operation": operation,
                "required_guarantee": "observed_precondition"
                if operation.endswith("_observed")
                else "backend_atomic",
                "values": values,
                "preconditions": {
                    "version": version,
                    "expectations": expectations if operation.endswith("_observed") else {},
                },
            },
        }
    )


def _profile_context(directory: DirectoryFixture) -> ActionContext:
    async def secret(_ref: SecretRef) -> Secret:
        return Secret(directory.password)

    return ActionContext(secret_resolver=secret)


async def _observe_profile(
    directory: DirectoryFixture, source: LdapConfig, ctx: ActionContext, login: str
) -> ResourceObject:
    users = await _list_users(source, directory.password, login, valid_names=directory.valid_names)
    assert len(users.users) == 1
    ref = ResourceRef(
        source_id=UUID(int=1), resource_type="user", external_id=users.users[0].external_id
    )
    result = await dispatch_resource_read(
        pin=_read_pin(),
        ctx=ctx,
        config=source.model_dump(),
        request=ResourceGetRequest(ref=ref),
    )
    assert isinstance(result, ResourceObject)
    assert result.version is not None
    return result


@pytest.mark.asyncio
async def test_managed_profile_round_trip(
    directory: DirectoryFixture,
    monkeypatch: pytest.MonkeyPatch,
    owned_user_factory: Callable[[str, str | None], OwnedFixtureUser],
) -> None:
    source = _writable_source(directory)
    _fixture_certificate_name(directory, monkeypatch)
    parent_dn = _parent_of(await _resolve_user_dn(directory, source, "ada.engine"))
    created = owned_user_factory(parent_dn, None)
    dn = created.dn
    try:
        connection = await asyncio.to_thread(
            _bind_sync, source, directory.password, valid_names=directory.valid_names
        )
        try:
            modify = cast(Callable[..., bool], connection.modify)
            assert modify(dn, {"displayName": [(ldap3.MODIFY_REPLACE, ["Probe Original"])]})
            assert connection.result["result"] == 0
        finally:
            connection.unbind()
        ctx = _profile_context(directory)
        operation = (
            "update_profile_observed"
            if directory.dialect == "active_directory"
            else "update_profile"
        )
        handler = getattr(plugin_module, operation)
        values = {
            "display_names": ["Probe Renamed"],
            "mail_addresses": [f"renamed.{created.login}@urm.test"],
        }
        before = await _observe_profile(directory, source, ctx, created.login)
        assert before.version is not None
        expectations = {
            name: {"kind": "present", "value": before.attributes[name]} for name in values
        }
        written = await handler(
            ctx, _profile_input(source, operation, before.ref, before.version, values, expectations)
        )
        assert written.status == "applied"
        assert set(written.changed_attributes) == set(values)

        users = await _list_users(
            source, directory.password, created.login, valid_names=directory.valid_names
        )
        assert users.users[0].display_name == "Probe Renamed"
        assert users.users[0].email == f"renamed.{created.login}@urm.test"

        after = await _observe_profile(directory, source, ctx, created.login)
        assert after.version is not None
        expectations = {
            name: {"kind": "present", "value": after.attributes[name]} for name in values
        }
        again = await handler(
            ctx, _profile_input(source, operation, after.ref, after.version, values, expectations)
        )
        assert again.status == "unchanged"
        assert again.changed_attributes == ()
    finally:
        pass  # The uniquely identified fixture is retained.


#: Явное перечисление защищённых имён и их OID по диалекту, парами (имя, OID):
#: держит гейт красным, пока отказ не реализован, и падает, если дескриптор
#: получит имя или OID, которого здесь нет (согласованность ловит unit-тест).
_ENUMERATED_PROTECTED: dict[str, tuple[tuple[str, str], ...]] = {
    "active_directory": (
        ("member", "2.5.4.31"),
        ("memberUid", "1.3.6.1.1.1.1.12"),
        ("gidNumber", "1.3.6.1.1.1.1.1"),
        ("objectClass", "2.5.4.0"),
        ("userPassword", "2.5.4.35"),
        ("unicodePwd", "1.2.840.113556.1.4.90"),
        ("userAccountControl", "1.2.840.113556.1.4.8"),
        ("lockoutTime", "1.2.840.113556.1.4.662"),
    ),
    "openldap": (
        ("member", "2.5.4.31"),
        ("memberUid", "1.3.6.1.1.1.1.12"),
        ("gidNumber", "1.3.6.1.1.1.1.1"),
        ("objectClass", "2.5.4.0"),
        ("userPassword", "2.5.4.35"),
        ("pwdAccountLockedTime", "1.3.6.1.4.1.42.2.27.8.1.23"),
    ),
}


def _refuse_connection(*_args: object, **_kwargs: object) -> object:
    message = "соединение не должно открываться для защищённого атрибута"
    raise AssertionError(message)


@pytest.mark.asyncio
async def test_write_attributes_refuses_protected_attributes_before_network(
    directory: DirectoryFixture,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Каждое защищённое описание диалекта (имя и OID) отвергается до соединения
    и до секрета. Подменённые ``_bind_sync`` и резолвер упали бы иначе — тест
    поймал бы это как чужую ошибку."""
    monkeypatch.setattr(plugin_module, "_bind_sync", _refuse_connection)
    ctx = ActionContext(secret_resolver=_refuse_secret)
    source = _writable_source(directory)
    operation = (
        "update_profile_observed" if directory.dialect == "active_directory" else "update_profile"
    )
    handler = getattr(plugin_module, operation)
    ref = ResourceRef(source_id=UUID(int=1), resource_type="user", external_id=str(UUID(int=2)))
    protected = dict(_ENUMERATED_PROTECTED[directory.dialect])
    # Имена и OID диалекта, плюс варианты описания, которые нельзя проверить:
    # другой регистр, суффикс опций, посторонний числовой OID (2.5.4.3 — cn).
    descriptions = sorted(set(protected) | set(protected.values()))
    descriptions += ["UserPassword", "userPassword;binary", "2.5.4.3", "Member", "memberUid;binary"]

    for description in descriptions:

        async def attempt(description: str = description) -> None:
            inp = _profile_input(
                source,
                operation,
                ref,
                "revision",
                {description: ["secret-value"]},
                {description: {"kind": "absent"}},
            )
            await handler(ctx, inp)

        with pytest.raises((ResourceError, ValidationError)):
            await attempt()


#: Значение, которым обходной путь пытается установить пароль через OID.
_BYPASS_PASSWORD = "Oid-Bypass-Pw1!"


@pytest.mark.asyncio
async def test_protected_oid_never_changes_the_password(
    directory: DirectoryFixture,
    monkeypatch: pytest.MonkeyPatch,
    owned_user_factory: Callable[[str, str | None], OwnedFixtureUser],
) -> None:
    """Решающее доказательство FIX 8 на OpenLDAP: парольный OID ``2.5.4.35``
    отвергается, а ``bind`` самой учётки с испробованным значением ПРОВАЛЕН —
    пароль действительно не установлен. Без отказа (pre-fix) запись меняла
    пароль и bind проходил. AD здесь пропускается: ``unicodePwd`` недоступен
    так, а учётка рождается выключенной — отказ OID там покрыт
    ``*_refuses_protected_attributes_before_network`` на обоих диалектах."""
    if directory.dialect != "openldap":
        pytest.skip("решающая проверка password-bind — на OpenLDAP (AD unicodePwd недоступен)")
    source = _writable_source(directory)
    _fixture_certificate_name(directory, monkeypatch)
    parent_dn = _parent_of(await _resolve_user_dn(directory, source, "ada.engine"))
    created = owned_user_factory(parent_dn, None)
    dn = created.dn
    oid = dict(_ENUMERATED_PROTECTED["openldap"])["userPassword"]
    try:
        ctx = _profile_context(directory)
        observed = await _observe_profile(directory, source, ctx, created.login)
        assert observed.version is not None
        refused = True
        try:
            inp = _profile_input(
                source,
                "update_profile",
                observed.ref,
                observed.version,
                {oid: [_BYPASS_PASSWORD]},
                {},
            )
            await plugin_module.update_profile(ctx, inp)
        except (ResourceError, ValidationError):
            pass
        else:
            refused = False

        bind_succeeded = _can_bind_as(directory, source, dn, _BYPASS_PASSWORD)
        assert bind_succeeded is False, (
            f"пароль учётки изменён через OID {oid} — обход отложенного set_password не закрыт"
        )
        assert refused, f"защищённый OID {oid} принят без отказа"
    finally:
        pass  # The uniquely identified fixture is retained.

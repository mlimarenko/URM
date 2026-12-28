"""``config_schema`` отвергает незашифрованный ``mode`` до сетевого
обращения, ``capabilities()`` провайдера ``LdapDirectory`` и построение
LDAP-фильтра поиска (диалект как данные, D-6).

Приоритет атрибутов, из которых складывается отображаемое имя —
``displayName`` → ``cn`` → ``givenName``+``sn`` → login-атрибут диалекта →
DN, если каталог не отдал вообще ничего осмысленного.

Поиск проверяет код результата и пагинируется (иначе обрыв/ACL/
sizelimit молча дали бы пустой список и API пометил бы весь каталог
исчезнувшим); повреждённая запись пропускается со счётчиком, а не роняет
батч; ``user_filter`` сужает поиск людей; для AD членство групп запрашивается
диапазонно (``member;range=0-*``) и склеивается обратно в ``member``.

Действия, меняющие членство в группах, выключены по умолчанию и требуют
``allow_writes`` в конфигурации источника; повторное добавление/удаление
идемпотентно и не считается изменением.
"""

from __future__ import annotations

import logging
import ssl
import uuid
from collections.abc import Generator, Sequence
from datetime import UTC, datetime
from typing import Any
from unittest.mock import AsyncMock, MagicMock

import ldap3
import pytest
import urm_directory_ldap.plugin as plugin_module
from pydantic import ValidationError
from urm_directory_ldap import user_create as native_create
from urm_directory_ldap.plugin import (
    _ACCOUNT_METRIC_ATTRIBUTES,
    DirectoryCleartextChannelError,
    LdapConfig,
    LdapDirectory,
    _build_filter,
    _build_tls,
    _display_name,
    _ensure_encrypted_channel,
    _group_member_dns,
    _list_groups,
    _list_users,
    _metric_datetime,
    _parse_user_entries,
    _rfc3339,
    _search_sync,
)
from urm_directory_ldap.resource_read import RESOURCE_SPEC

from urm_worker.plugins import (
    ActionContext,
    FormCheckIssue,
    FormCheckResult,
    Secret,
    SecretRef,
    action_spec,
)
from urm_worker.plugins.loader import load_manifest
from urm_worker.plugins.resources import (
    ResourceActionInput,
    ResourceError,
    ResourceOperationResult,
    validate_operation,
)


class _FakeLdapConnection:
    """Двойник ``ldap3.Connection`` для юнит-тестов: пагинированный
    поиск (``extend.standard.paged_search``), ``add``/``modify``/``modify_dn``
    и код последнего результата — ровно тот контракт, который используют
    ``_search_sync`` и действия записи.

    ``result_sequence`` задаёт коды по порядку операций (чтение → запись):
    без него все операции видят один и тот же ``result``, как в тестах
    членства, где чтения нет. ``call_sequence`` задаёт исход каждого
    обращения поиском или ``add`` отдельно (страницы и код) — так тест
    создания отдаёт разные исходы поиску до ``add`` и повторному поиску
    после него."""

    def __init__(
        self,
        pages: list[list[dict[str, object]]],
        result: dict[str, object] | None,
        result_sequence: Sequence[dict[str, object] | None] | None = None,
        *,
        call_sequence: (
            list[tuple[list[list[dict[str, object]]], dict[str, object] | None]] | None
        ) = None,
    ) -> None:
        self._pages = pages
        self.result = result
        self._result_sequence = list(result_sequence or [])
        self._call_sequence = list(call_sequence) if call_sequence is not None else None
        self.seen_filters: list[str] = []
        self.seen_bases: list[str] = []
        self.seen_attributes: list[object] = []
        self.seen_paged_sizes: list[int] = []
        self.seen_search_scopes: list[str] = []
        self.modify_calls: list[tuple[str, dict[str, list[tuple[str, list[Any]]]]]] = []
        self.modify_password_calls: list[tuple[str, str | None]] = []
        self.add_calls: list[tuple[str, list[str], dict[str, list[str] | str | bytes]]] = []
        self.modify_dn_calls: list[tuple[str, str, bool, str | None]] = []
        self.extend = _FakeExtend(self)

    def _next_result(self) -> dict[str, object] | None:
        if self._result_sequence:
            return self._result_sequence.pop(0)
        return self.result

    def _take_call(self) -> tuple[list[list[dict[str, object]]], dict[str, object] | None]:
        """Исход следующего обращения (``paged_search``/``add``): при
        ``call_sequence`` — по очереди, иначе статичные ``pages``/``result``."""
        if self._call_sequence is None:
            return self._pages, self.result
        return self._call_sequence.pop(0)

    def unbind(self) -> None:
        pass

    def modify(self, dn: str, changes: dict[str, list[tuple[str, list[str]]]]) -> None:
        """Двойник ``ldap3.Connection.modify``: запоминает запрошенное
        изменение, а код результата читается из ``self.result`` — тест задаёт
        им и успех, и идемпотентный случай, и отказ каталога. Значения — ``str``
        или ``bytes``: AD ``unicodePwd`` едет байтами UTF-16LE."""
        self.modify_calls.append((dn, changes))
        self.result = self._next_result()

    def add(
        self,
        dn: str,
        object_class: list[str],
        attributes: dict[str, Any],
    ) -> None:
        """Двойник ``ldap3.Connection.add``: запоминает DN, objectClass и
        атрибуты, а код результата берёт из очереди обращений — тест задаёт им
        и успех, и 68 при коллизии RDN, и отказ каталога."""
        self.add_calls.append((dn, object_class, attributes))
        if self._call_sequence is not None:
            _pages, result = self._take_call()
        else:
            result = self._next_result()
        self.result = result

    def modify_dn(
        self,
        dn: str,
        relative_dn: str,
        delete_old_dn: bool,
        new_superior: str | None,
    ) -> None:
        """Двойник ``ldap3.Connection.modify_dn``: перемещение сохраняет RDN."""
        self.modify_dn_calls.append((dn, relative_dn, delete_old_dn, new_superior))
        self.result = self._next_result()


class _FakeExtend:
    def __init__(self, connection: _FakeLdapConnection) -> None:
        self.standard = _FakeStandard(connection)


class _FakeStandard:
    """Двойник ``ldap3.Connection.extend.standard``: пагинированный поиск и
    расширенная операция RFC 3062 Password Modify (OpenLDAP-механизм пароля)."""

    def __init__(self, connection: _FakeLdapConnection) -> None:
        self._connection = connection

    def modify_password(
        self,
        user: str,
        _old_password: str | None = None,
        new_password: str | None = None,
    ) -> None:
        self._connection.modify_password_calls.append((user, new_password))
        self._connection.result = self._connection._next_result()

    def paged_search(
        self,
        _search_base: str,
        search_filter: str,
        search_scope: str = ldap3.SUBTREE,
        attributes: object = None,
        paged_size: int = 100,
        _paged_criticality: bool = False,
        _generator: bool = True,
    ) -> Generator[dict[str, object]]:
        self._connection.seen_bases.append(_search_base)
        self._connection.seen_filters.append(search_filter)
        self._connection.seen_attributes.append(attributes)
        self._connection.seen_paged_sizes.append(paged_size)
        self._connection.seen_search_scopes.append(search_scope)
        if self._connection._call_sequence is not None:
            pages, result = self._connection._take_call()
            self._connection.result = result
            for page in pages:
                yield from page
            return
        for page in self._connection._pages:
            yield from page
        self._connection.result = self._connection._next_result()


def _valid_config_kwargs() -> dict[str, object]:
    return {
        "dialect": "openldap",
        "mode": "ldaps",
        "hosts": ["openldap.urm.test"],
        "base_dn": "dc=urm,dc=test",
        "bind_dn": "cn=svc-urm,dc=urm,dc=test",
        "bind_password_ref": "secret-ref:svc-urm",
    }


def test_ldaps_and_starttls_modes_are_accepted() -> None:
    LdapConfig.model_validate({**_valid_config_kwargs(), "mode": "ldaps"})
    LdapConfig.model_validate({**_valid_config_kwargs(), "mode": "starttls"})


def test_insecure_tls_is_explicit_and_keeps_encrypted_channel() -> None:
    secure = LdapConfig.model_validate(_valid_config_kwargs())
    assert _build_tls(secure).validate == ssl.CERT_REQUIRED
    insecure = LdapConfig.model_validate({**_valid_config_kwargs(), "allow_insecure_tls": True})
    tls = _build_tls(insecure)
    assert tls.validate == ssl.CERT_NONE
    assert tls.valid_names is None
    plain = LdapConfig.model_validate(
        {**_valid_config_kwargs(), "mode": "plain", "allow_insecure_tls": True}
    )
    with pytest.raises(DirectoryCleartextChannelError):
        _ensure_encrypted_channel(plain)


def test_an_unencrypted_mode_is_rejected_before_any_network_call() -> None:
    payload = {**_valid_config_kwargs(), "mode": "ldap"}
    with pytest.raises(ValidationError):
        LdapConfig.model_validate(payload)


def test_capabilities_report_the_read_and_write_actions() -> None:
    actions = LdapDirectory().capabilities().actions
    assert actions == (
        "directory.list_users",
        "directory.list_groups",
        "directory.create_user",
        "directory.check_user_create",
        "directory.update_profile",
        "directory.update_profile_observed",
        "directory.rename_user_managed",
        "directory.disable_user_managed",
        "directory.enable_user_managed",
        "directory.unlock_user_managed",
        "directory.reset_password_managed",
        "directory.move_managed",
        "directory.delete_object",
        "directory.create_ou",
        "directory.update_ou",
        "directory.rename_ou",
        "directory.create_group",
        "directory.update_group",
        "directory.rename_group",
    )
    removed = {
        f"directory.{name}"
        for name in (
            "move_user",
            "disable_user",
            "enable_user",
            "rename_user",
            "set_password",
            "reset_password",
            "unlock_user",
            "add_to_groups",
            "remove_from_groups",
            "write_attributes",
        )
    }
    manifest = load_manifest()
    actions_by_name = {spec.name: spec for spec in manifest.actions}
    assert removed.isdisjoint(actions_by_name)
    assert removed.isdisjoint(actions)
    for name in (
        "create_user",
        "update_profile",
        "update_profile_observed",
        "rename_user_managed",
        "reset_password_managed",
    ):
        spec = actions_by_name[f"directory.{name}"]
        assert issubclass(spec.inputs, ResourceActionInput)
        assert spec.outputs is ResourceOperationResult
    for name in ("list_users", "list_groups", "check_user_create"):
        assert f"directory.{name}" in actions_by_name
    operations = {
        op.name: op for typ in RESOURCE_SPEC.types if typ.name == "user" for op in typ.operations
    }
    assert operations["create"].guarantee == "create"
    assert operations["update_profile"].guarantee == "backend_atomic"
    assert operations["update_profile_observed"].guarantee == "observed_precondition"
    for name in (
        "rename_observed",
        "move_observed",
        "disable_observed",
        "enable_observed",
        "unlock_observed",
        "reset_password_observed",
        "delete_observed",
    ):
        assert operations[name].guarantee == "observed_write"


def test_shared_dn_helpers_preserve_escaped_values() -> None:
    assert plugin_module._first_rdn("uid=probe\\ ,ou=People,dc=test") == "uid=probe\\ "
    assert plugin_module._parent_dn("cn=Last\\, First,ou=People,dc=test") == "ou=People,dc=test"


def test_create_capability_does_not_expand_profile_writes() -> None:
    spec = RESOURCE_SPEC
    user = next(item for item in spec.types if item.name == "user")
    attributes = {item.name: item for item in user.attributes}
    assert attributes["password"].visibility == "secret"
    assert attributes["password"].mutation_class == "protected"
    assert attributes["login_names"].mutation_class == "protected"
    create = _write_action_input("create_user", _config_with())
    assert isinstance(create, plugin_module.LdapCreateInput)
    assert validate_operation(spec, create.request).guarantee == "create"
    for name in ("login_names", "password"):
        profile = _write_action_input("update_profile", _config_with())
        assert isinstance(profile, plugin_module.LdapProfileInput)
        request = profile.request.model_copy(update={"values": {name: ["forbidden"]}})
        with pytest.raises(ResourceError):
            validate_operation(spec, request)


def test_allow_writes_is_exposed_in_the_config_schema() -> None:
    """Поле обязано попасть в JSON-схему провайдера: по ней API валидирует
    конфигурацию источника, и без него записи нельзя разрешить."""
    allow_writes = LdapConfig.model_json_schema()["properties"]["allow_writes"]
    assert allow_writes["type"] == "boolean"
    assert allow_writes["default"] is False


def test_config_schema_annotates_the_account_report_metrics() -> None:
    """``x-urm-report-metrics`` — метаданные схемы, а не поле ввода: отчёт
    узнаёт состав метрик из неё, а валидация конфигурации не меняется."""
    schema = LdapConfig.model_json_schema()
    metrics = schema["x-urm-report-metrics"]

    assert set(_ACCOUNT_METRIC_KEYS) <= set(metrics)
    assert set(metrics).isdisjoint(schema["properties"])
    for name, meta in metrics.items():
        assert any("а" <= char.lower() <= "я" for char in meta["title"]), name
        assert any("а" <= char.lower() <= "я" for char in meta["description"]), name

    assert schema["required"] == [
        "dialect",
        "mode",
        "hosts",
        "base_dn",
        "bind_dn",
        "bind_password_ref",
    ]
    source = LdapConfig.model_validate({**_valid_config_kwargs(), "dialect": "active_directory"})
    assert source.dialect == "active_directory"
    assert "x-urm-report-metrics" not in source.model_dump()


def test_dialect_attributes_select_the_login_attribute_of_each_dialect() -> None:
    active_directory = LdapConfig.model_validate(
        {**_valid_config_kwargs(), "dialect": "active_directory"}
    )
    openldap = LdapConfig.model_validate({**_valid_config_kwargs(), "dialect": "openldap"})

    assert active_directory.dialect_attributes.user_login_attribute == "sAMAccountName"
    assert openldap.dialect_attributes.user_login_attribute == "uid"


def test_dialect_attributes_select_the_rdn_and_creation_object_classes() -> None:
    """DN учётки и цепочка ``objectClass`` — данные диалекта, а не ветки в коде
    создания: у AD RDN — ``cn`` и структурный класс ``user``, у OpenLDAP —
    ``uid`` и ``inetOrgPerson``."""
    active_directory = LdapConfig.model_validate(
        {**_valid_config_kwargs(), "dialect": "active_directory"}
    )
    openldap = LdapConfig.model_validate({**_valid_config_kwargs(), "dialect": "openldap"})

    assert active_directory.dialect_attributes.user_rdn_attribute == "cn"
    assert "user" in active_directory.dialect_attributes.user_create_object_classes
    assert openldap.dialect_attributes.user_rdn_attribute == "uid"
    assert "inetOrgPerson" in openldap.dialect_attributes.user_create_object_classes


def test_search_filter_escapes_the_value_but_not_the_attribute_name() -> None:
    ldap_filter = _build_filter("inetOrgPerson", "uid", "jdoe)(uid=*")

    assert ldap_filter == r"(&(objectClass=inetOrgPerson)(uid=jdoe\29\28uid=\2a))"


def test_search_filter_without_a_value_only_constrains_object_class() -> None:
    assert _build_filter("inetOrgPerson", None, None) == "(objectClass=inetOrgPerson)"


_DN = "uid=jdoe,ou=People,dc=urm,dc=test"


def test_display_name_prefers_displayname_when_present() -> None:
    entry = {
        "displayName": ["Jane Doe"],
        "cn": ["jdoe"],
        "givenName": ["Jane"],
        "sn": ["Doe"],
        "uid": ["jdoe"],
    }
    assert _display_name(_DN, entry, "uid") == "Jane Doe"


def test_display_name_falls_back_to_cn_when_there_is_no_displayname() -> None:
    """Настоящий ``inetOrgPerson`` OpenLDAP: ``cn``, но без ``displayName``."""
    entry = {"cn": ["Jane Doe"], "givenName": ["Jane"], "sn": ["Doe"], "uid": ["jdoe"]}
    assert _display_name(_DN, entry, "uid") == "Jane Doe"


def test_display_name_falls_back_to_given_name_and_surname_when_only_those_are_present() -> None:
    entry = {"givenName": ["Jane"], "sn": ["Doe"], "uid": ["jdoe"]}
    assert _display_name(_DN, entry, "uid") == "Jane Doe"


def test_display_name_falls_back_to_the_dialects_login_attribute() -> None:
    """Ни ``displayName``, ни ``cn``, ни полной пары ``givenName``+``sn``."""
    entry = {"givenName": ["Jane"], "uid": ["jdoe"]}
    assert _display_name(_DN, entry, "uid") == "jdoe"


def test_display_name_falls_back_to_the_dn_when_the_catalogue_gives_nothing_usable() -> None:
    entry: dict[str, list[str]] = {}
    assert _display_name(_DN, entry, "uid") == _DN


def _entry(dn: str, attributes: dict[str, object]) -> dict[str, object]:
    identifier = uuid.uuid5(uuid.NAMESPACE_OID, dn)
    return {
        "type": "searchResEntry",
        "dn": dn,
        "attributes": attributes,
        "raw_attributes": {
            "objectGUID": [identifier.bytes_le],
            "entryUUID": [str(identifier).encode()],
        },
    }


def _success_result() -> dict[str, object]:
    return {"result": 0, "description": "success", "dn": "", "message": ""}


def test_search_sync_raises_when_the_directory_reports_a_failure() -> None:
    """ldap3 по умолчанию не поднимает исключений: сбой поиска (неверная база,
    ACL, обрыв соединения) обязан стать громкой ошибкой, а не пустым списком,
    который API прочитал бы как «весь каталог исчез»."""
    failure = {
        "result": 32,
        "description": "noSuchObject",
        "dn": "",
        "message": "нет такого объекта",
    }
    connection = _FakeLdapConnection(
        pages=[[{"type": "searchResDone", "result": 32}]],
        result=failure,
    )

    with pytest.raises(ConnectionError, match="noSuchObject"):
        _search_sync(connection, "dc=urm,dc=test", "(objectClass=inetOrgPerson)", ["uid"])


def test_search_sync_concatenates_pages_until_the_cookie_ends() -> None:
    """Серверы режут список по sizelimit (OpenLDAP — 500, AD MaxPageSize — 1000):
    без пагинации хвост каталога теряется молча; две страницы обязаны склеиться
    в один список в порядке выдачи."""
    first = _entry("uid=jdoe,ou=People,dc=urm,dc=test", {"uid": "jdoe"})
    second = _entry("uid=asmith,ou=People,dc=urm,dc=test", {"uid": "asmith"})
    connection = _FakeLdapConnection(pages=[[first], [second]], result=_success_result())

    entries = _search_sync(connection, "dc=urm,dc=test", "(objectClass=inetOrgPerson)", ["uid"])

    assert [dn for dn, _attributes in entries] == [
        "uid=jdoe,ou=People,dc=urm,dc=test",
        "uid=asmith,ou=People,dc=urm,dc=test",
    ]
    assert connection.seen_paged_sizes == [500]


@pytest.mark.asyncio
async def test_list_users_skips_malformed_entries_and_syncs_the_rest(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    """Одна запись без login-атрибута не роняет синхронизацию: она
    пропускается с логом, остальные синхронизируются."""
    connection = _FakeLdapConnection(
        pages=[
            [
                _entry(
                    "uid=jdoe,ou=People,dc=urm,dc=test",
                    {
                        "uid": "jdoe",
                        "cn": "Jane Doe",
                        "givenName": "Jane",
                        "sn": "Doe",
                        "mail": "jdoe@urm.test",
                    },
                ),
                _entry("uid=broken,ou=People,dc=urm,dc=test", {"cn": "No Login"}),
            ]
        ],
        result=_success_result(),
    )
    monkeypatch.setattr(
        "urm_directory_ldap.plugin._bind_sync", lambda _config, _password, **_kwargs: connection
    )
    source = LdapConfig.model_validate({**_valid_config_kwargs(), "dialect": "openldap"})

    with caplog.at_level("WARNING", logger="urm_directory_ldap.plugin"):
        result = await _list_users(source, "secret", None)

    assert [user.login for user in result.users] == ["jdoe"]
    assert any("uid=broken" in record.message for record in caplog.records)


@pytest.mark.asyncio
async def test_user_filter_narrows_the_user_search_filter(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """``user_filter`` из конфигурации источника соединяется с фильтром
    диалекта через ``&`` и применяется только к поиску людей."""
    connection = _FakeLdapConnection(
        pages=[[_entry(_DN, {"uid": "jdoe"})]], result=_success_result()
    )
    monkeypatch.setattr(
        "urm_directory_ldap.plugin._bind_sync", lambda _config, _password, **_kwargs: connection
    )
    source = LdapConfig.model_validate(
        {**_valid_config_kwargs(), "dialect": "openldap", "user_filter": "(!(ou=Mail))"}
    )

    await _list_users(source, "secret", None)

    assert connection.seen_filters == ["(&(objectClass=inetOrgPerson)(!(ou=Mail)))"]


@pytest.mark.asyncio
async def test_list_users_fails_when_every_entry_is_malformed(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Если повреждены все записи батча, публикация
    останавливается, а не уходит пустой/обрезанный срез."""
    connection = _FakeLdapConnection(
        pages=[[_entry("uid=broken,ou=People,dc=urm,dc=test", {"cn": "No Login"})]],
        result=_success_result(),
    )
    monkeypatch.setattr(
        "urm_directory_ldap.plugin._bind_sync",
        lambda _config, _password, **_kwargs: connection,
    )
    source = LdapConfig.model_validate({**_valid_config_kwargs(), "dialect": "openldap"})

    with pytest.raises(ValueError, match="все записи людей повреждены"):
        await _list_users(source, "secret", None)


@pytest.mark.asyncio
async def test_list_users_requests_the_manager_attribute(monkeypatch: pytest.MonkeyPatch) -> None:
    """RFC 4519 / AD ``manager`` — DN-значение: без него в запросе API не
    сможет связать учётку с руководителем, даже если каталог его отдаёт."""
    connection = _FakeLdapConnection(
        pages=[[_entry(_DN, {"uid": "jdoe"})]], result=_success_result()
    )
    monkeypatch.setattr(
        "urm_directory_ldap.plugin._bind_sync", lambda _config, _password, **_kwargs: connection
    )
    source = LdapConfig.model_validate({**_valid_config_kwargs(), "dialect": "openldap"})

    await _list_users(source, "secret", None)

    assert connection.seen_attributes[-1] == [
        "uid",
        "pwdAccountLockedTime",
        "displayName",
        "cn",
        "givenName",
        "sn",
        "mail",
        "manager",
        "gidNumber",
        "entryUUID",
    ]


@pytest.mark.asyncio
async def test_list_users_parses_the_manager_dn(monkeypatch: pytest.MonkeyPatch) -> None:
    manager_dn = "uid=boss,ou=People,dc=urm,dc=test"
    connection = _FakeLdapConnection(
        pages=[[_entry(_DN, {"uid": "jdoe", "manager": [manager_dn]})]],
        result=_success_result(),
    )
    monkeypatch.setattr(
        "urm_directory_ldap.plugin._bind_sync", lambda _config, _password, **_kwargs: connection
    )
    source = LdapConfig.model_validate({**_valid_config_kwargs(), "dialect": "openldap"})

    result = await _list_users(source, "secret", None)

    assert result.users[0].manager == manager_dn


@pytest.mark.asyncio
async def test_list_users_leaves_manager_none_without_a_link(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    connection = _FakeLdapConnection(
        pages=[[_entry(_DN, {"uid": "jdoe"})]], result=_success_result()
    )
    monkeypatch.setattr(
        "urm_directory_ldap.plugin._bind_sync", lambda _config, _password, **_kwargs: connection
    )
    source = LdapConfig.model_validate({**_valid_config_kwargs(), "dialect": "openldap"})

    result = await _list_users(source, "secret", None)

    assert result.users[0].manager is None


def test_group_member_dns_merges_ad_ranged_fragments() -> None:
    """AD не отдаёт ``member`` групп больше 1500 членов одним атрибутом:
    диапазонный запрос приходит фрагментами ``member;range=N-M``, которые
    обязаны склеиться в один список членов."""
    entry: dict[str, list[str]] = {
        "cn": ["big-group"],
        "member;range=0-1499": ["cn=one,ou=URM,dc=urm,dc=test", "cn=two,ou=URM,dc=urm,dc=test"],
        "member;range=1500-2999": ["cn=three,ou=URM,dc=urm,dc=test"],
    }

    assert _group_member_dns(entry) == [
        "cn=one,ou=URM,dc=urm,dc=test",
        "cn=two,ou=URM,dc=urm,dc=test",
        "cn=three,ou=URM,dc=urm,dc=test",
    ]


@pytest.mark.asyncio
async def test_list_groups_requests_ranged_members_for_active_directory(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Для AD чтение групп запрашивает ``member;range=0-*`` вместо ``member`` —
    иначе членство больших групп молча обнулялось бы."""
    connection = _FakeLdapConnection(
        pages=[[_entry("cn=admins,ou=URM,dc=urm,dc=test", {"cn": ["admins"]})]],
        result=_success_result(),
    )
    monkeypatch.setattr(
        "urm_directory_ldap.plugin._bind_sync", lambda _config, _password, **_kwargs: connection
    )
    source = LdapConfig.model_validate({**_valid_config_kwargs(), "dialect": "active_directory"})

    await _list_groups(source, "secret", None)

    assert connection.seen_attributes[-1] == ["cn", "objectClass", "objectGUID", "member;range=0-*"]


_USER_DN = "uid=jdoe,ou=People,dc=urm,dc=test"
_GROUP_DN = "cn=urm-admin,ou=Groups,dc=urm,dc=test"
_OTHER_GROUP_DN = "cn=urm-operator,ou=Groups,dc=urm,dc=test"


@pytest.mark.asyncio
async def test_ad_group_dn_members_do_not_depend_on_user_enumeration(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    connection = _FakeLdapConnection(
        pages=[
            [
                _entry(
                    _GROUP_DN,
                    {
                        "cn": ["urm-admin"],
                        "objectClass": ["group"],
                        "member;range=0-1499": [_USER_DN],
                        "member;range=1500-*": ["cn=other,dc=urm,dc=test"],
                    },
                )
            ]
        ],
        result=_success_result(),
    )
    _bind_to(monkeypatch, connection)

    def forbidden_user_read(*_args: object) -> None:
        raise AssertionError("AD group DN members must not require user enumeration")

    monkeypatch.setattr("urm_directory_ldap.plugin._read_users_raw", forbidden_user_read)
    result = await _list_groups(_config_with(dialect="active_directory"), "secret", None)
    assert connection.seen_attributes == [["cn", "objectClass", "objectGUID", "member;range=0-*"]]
    assert len(result.groups) == 1
    assert result.groups[0].member_dns == [_USER_DN, "cn=other,dc=urm,dc=test"]
    assert result.groups[0].posix_members == []
    assert result.groups[0].unsupported_member_uids == []


def _config_with(**overrides: object) -> LdapConfig:
    return LdapConfig.model_validate({**_valid_config_kwargs(), **overrides})


def _bind_to(monkeypatch: pytest.MonkeyPatch, connection: _FakeLdapConnection) -> None:
    monkeypatch.setattr(
        "urm_directory_ldap.plugin._bind_sync", lambda _config, _password, **_kwargs: connection
    )


_FILETIME_EPOCH = datetime(1601, 1, 1, tzinfo=UTC)
_AD_USER_DN = "CN=jdoe,OU=URM,DC=urm,DC=test"

#: Канонические имена метрик отчётности — контракт с API, не имена атрибутов AD.
_ACCOUNT_METRIC_KEYS = (
    "last_login_at",
    "password_changed_at",
    "account_expires_at",
    "locked_at",
    "bad_password_count",
    "created_at",
    "changed_at",
    "password_must_change",
)

#: Наблюдённое число неудачных паролей в записи AD ниже.
_BAD_PASSWORD_COUNT = 3


def _filetime(moment: datetime) -> str:
    """FILETIME момента: 100-нс интервалы с 1601-01-01 UTC."""
    delta = moment - _FILETIME_EPOCH
    return str((delta.days * 86_400 + delta.seconds) * 10_000_000 + delta.microseconds * 10)


def test_filetime_conversion_produces_rfc3339_utc() -> None:
    moment = datetime(2024, 3, 1, 10, 30, 15, tzinfo=UTC)

    converted = _metric_datetime(_filetime(moment), filetime=True)
    assert converted is not None
    assert _rfc3339(converted) == "2024-03-01T10:30:15Z"


@pytest.mark.parametrize("value", [None, "", "0", "-1", "не число", str(0x7FFFFFFFFFFFFFFF)])
def test_filetime_conversion_ignores_unusable_values(value: str | None) -> None:
    """Ноль (никогда), мусор и значения вне диапазона ``datetime`` — не дата:
    отчёт не должен получить выдуманное время."""
    assert _metric_datetime(value, filetime=True) is None


def test_last_login_is_the_later_of_the_two_ad_logon_attributes() -> None:
    """``lastLogonTimestamp`` обновляется не чаще раза в 14 дней, ``lastLogon``
    точен только на контроллере входа: отчёт берёт более позднее наблюдение."""
    attrs = _config_with(dialect="active_directory").dialect_attributes
    earlier = _filetime(datetime(2024, 1, 10, 8, 0, 0, tzinfo=UTC))
    later = _filetime(datetime(2024, 3, 1, 10, 30, 15, tzinfo=UTC))

    users, _ = _parse_user_entries(
        [
            (
                _AD_USER_DN,
                {
                    "_external_id": ["00000000-0000-4000-8000-000000000001"],
                    "sAMAccountName": ["jdoe"],
                    "lastLogonTimestamp": [earlier],
                    "lastLogon": [later],
                },
            )
        ],
        attrs,
    )

    assert users[0].last_login_at == "2024-03-01T10:30:15Z"


def test_last_login_ignores_zero_logon_values_instead_of_the_1601_epoch() -> None:
    """``lastLogon*=0`` значит «входа не было»: ноль не превращается в 1601 год
    и не побеждает настоящее наблюдение во втором атрибуте."""
    attrs = _config_with(dialect="active_directory").dialect_attributes
    logged = _filetime(datetime(2024, 3, 1, 10, 30, 15, tzinfo=UTC))

    zero_and_logged, _ = _parse_user_entries(
        [
            (
                _AD_USER_DN,
                {
                    "_external_id": ["00000000-0000-4000-8000-000000000001"],
                    "sAMAccountName": ["jdoe"],
                    "lastLogonTimestamp": ["0"],
                    "lastLogon": [logged],
                },
            )
        ],
        attrs,
    )
    logged_and_zero, _ = _parse_user_entries(
        [
            (
                _AD_USER_DN,
                {
                    "_external_id": ["00000000-0000-4000-8000-000000000001"],
                    "sAMAccountName": ["jdoe"],
                    "lastLogonTimestamp": [logged],
                    "lastLogon": ["0"],
                },
            )
        ],
        attrs,
    )
    never, _ = _parse_user_entries(
        [
            (
                _AD_USER_DN,
                {
                    "_external_id": ["00000000-0000-4000-8000-000000000001"],
                    "sAMAccountName": ["jdoe"],
                    "lastLogonTimestamp": ["0"],
                    "lastLogon": ["0"],
                },
            )
        ],
        attrs,
    )

    assert zero_and_logged[0].last_login_at == "2024-03-01T10:30:15Z"
    assert logged_and_zero[0].last_login_at == "2024-03-01T10:30:15Z"
    assert never[0].last_login_at is None


@pytest.mark.asyncio
async def test_ad_user_entry_carries_the_account_report_metrics(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """AD отдаёт все канонические метрики одним чтением людей: запрос несёт их
    атрибуты, а запись — разобранные значения в RFC3339 UTC."""
    connection = _FakeLdapConnection(
        pages=[
            [
                _entry(
                    _AD_USER_DN,
                    {
                        "sAMAccountName": ["jdoe"],
                        "displayName": ["Jane Doe"],
                        "userAccountControl": ["512"],
                        "pwdLastSet": [_filetime(datetime(2024, 2, 1, 8, 0, 0, tzinfo=UTC))],
                        "accountExpires": [_filetime(datetime(2025, 1, 1, 0, 0, 0, tzinfo=UTC))],
                        "lockoutTime": [_filetime(datetime(2024, 3, 2, 9, 0, 0, tzinfo=UTC))],
                        "badPwdCount": [str(_BAD_PASSWORD_COUNT)],
                        "whenCreated": ["20200101120000.0Z"],
                        "whenChanged": ["20240302090000.0Z"],
                    },
                )
            ]
        ],
        result=_success_result(),
    )
    _bind_to(monkeypatch, connection)

    result = await _list_users(_config_with(dialect="active_directory"), "secret", None)
    user = result.users[0]

    assert user.password_changed_at == "2024-02-01T08:00:00Z"
    assert user.account_expires_at == "2025-01-01T00:00:00Z"
    assert user.locked_at == "2024-03-02T09:00:00Z"
    assert user.bad_password_count == _BAD_PASSWORD_COUNT
    assert user.created_at == "2020-01-01T12:00:00Z"
    assert user.changed_at == "2024-03-02T09:00:00Z"
    assert user.password_must_change is False
    requested = connection.seen_attributes[-1]
    assert isinstance(requested, list)
    assert set(_ACCOUNT_METRIC_ATTRIBUTES) <= set(requested)


def test_ad_dates_already_decoded_by_ldap3_are_kept() -> None:
    """ldap3 отдаёт ``lastLogon*``, ``pwdLastSet`` и ``whenCreated`` уже
    разобранными ``datetime``; это то же наблюдение, а не пропуск метрики."""
    metrics = plugin_module._ad_account_metrics(
        {
            "lastLogonTimestamp": [datetime(2026, 10, 10, 20, 39, 30, 833860, tzinfo=UTC)],
            "pwdLastSet": [datetime(2026, 6, 29, 7, 54, 8, 178446, tzinfo=UTC)],
            "whenCreated": [datetime(2025, 7, 4, 5, 8, 11, tzinfo=UTC)],
            "accountExpires": [datetime(9999, 12, 31, 23, 59, 59, 999999, tzinfo=UTC)],
            "lockoutTime": [datetime(1601, 1, 1, tzinfo=UTC)],
        }
    )
    assert metrics["last_login_at"] == "2026-10-10T20:39:30.833860Z"
    assert metrics["password_changed_at"] == "2026-06-29T07:54:08.178446Z"
    assert metrics["created_at"] == "2025-07-04T05:08:11Z"
    assert "account_expires_at" not in metrics
    assert "locked_at" not in metrics


def test_ad_ldap3_iso_datetime_strings_are_parsed() -> None:
    """ldap3 может вернуть дату строкой ``YYYY-MM-DD HH:MM:SS+00:00``, а не
    ``datetime``: обе формы — одно наблюдение."""
    attrs = _config_with(dialect="active_directory").dialect_attributes
    users, _ = _parse_user_entries(
        [
            (
                _AD_USER_DN,
                {
                    "_external_id": ["00000000-0000-4000-8000-000000000001"],
                    "sAMAccountName": ["jdoe"],
                    "lastLogonTimestamp": ["2026-10-10 20:39:30.833860+00:00"],
                    "pwdLastSet": ["2026-06-29 07:54:08.178446+00:00"],
                    "whenCreated": ["2025-07-04 05:08:11+00:00"],
                    "accountExpires": ["9999-12-31 23:59:59.999999+00:00"],
                    "lockoutTime": ["1601-01-01 00:00:00+00:00"],
                },
            )
        ],
        attrs,
    )
    user = users[0]
    assert user.last_login_at == "2026-10-10T20:39:30.833860Z"
    assert user.password_changed_at == "2026-06-29T07:54:08.178446Z"
    assert user.created_at == "2025-07-04T05:08:11Z"
    assert user.account_expires_at is None
    assert user.locked_at is None


def test_ad_account_expiry_is_absent_when_the_account_never_expires() -> None:
    """``accountExpires`` 0 и ``0x7FFFFFFFFFFFFFFF`` значат «никогда»: срока в
    ответе нет, а не дата в 1601 году или в 30828."""
    attrs = _config_with(dialect="active_directory").dialect_attributes

    for never in ("0", str(0x7FFFFFFFFFFFFFFF)):
        users, _ = _parse_user_entries(
            [
                (
                    _AD_USER_DN,
                    {
                        "_external_id": ["00000000-0000-4000-8000-000000000001"],
                        "sAMAccountName": ["jdoe"],
                        "accountExpires": [never],
                    },
                )
            ],
            attrs,
        )

        assert users[0].account_expires_at is None


def test_ad_pwd_last_set_zero_requires_a_password_change_without_a_change_date() -> None:
    """``pwdLastSet=0`` — требование сменить пароль, а не дата смены."""
    attrs = _config_with(dialect="active_directory").dialect_attributes

    users, _ = _parse_user_entries(
        [
            (
                _AD_USER_DN,
                {
                    "_external_id": ["00000000-0000-4000-8000-000000000001"],
                    "sAMAccountName": ["jdoe"],
                    "pwdLastSet": ["0"],
                },
            )
        ],
        attrs,
    )

    assert users[0].password_must_change is True
    assert users[0].password_changed_at is None


@pytest.mark.asyncio
async def test_openldap_users_request_and_carry_no_ad_account_metrics(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """OpenLDAP этих атрибутов не запрашивает и не разбирает: даже если запись
    несёт одноимённый атрибут, метрик в ней не появляется."""
    connection = _FakeLdapConnection(
        pages=[
            [
                _entry(
                    _DN,
                    {
                        "uid": ["jdoe"],
                        "pwdLastSet": ["133000000000000000"],
                        "badPwdCount": ["3"],
                    },
                )
            ]
        ],
        result=_success_result(),
    )
    _bind_to(monkeypatch, connection)

    result = await _list_users(_config_with(dialect="openldap"), "secret", None)
    user = result.users[0]
    requested = connection.seen_attributes[-1]

    assert isinstance(requested, list)
    assert set(requested).isdisjoint(_ACCOUNT_METRIC_ATTRIBUTES)
    assert all(getattr(user, name) is None for name in _ACCOUNT_METRIC_KEYS)


async def _no_secret_expected(_ref: SecretRef) -> Secret:
    message = "секрет не должен запрашиваться, пока записи в каталог запрещены"
    raise AssertionError(message)


def _write_action_input(  # noqa: PLR0911 - one explicit branch per mutating action
    action_name: str, source: LdapConfig
) -> object:
    """Вход для каждого мутирующего действия: забыть действие в этом
    соответствии — значит провалить общий гейт ``allow_writes`` с его именем.

    Набор действий приходит из ``pytest_generate_tests`` (``tests/conftest.py``)
    и выводится из ``capabilities()`` минус read-only allowlist, а не из
    рукописного списка здесь: новый гвард нельзя не заметить."""
    if action_name == "create_user":
        return plugin_module.LdapCreateInput.model_validate(
            {
                "config": source,
                "request": {
                    "target": {
                        "kind": "collection",
                        "ref": {
                            "source_id": "00000000-0000-4000-8000-000000000001",
                            "resource_type": "user",
                        },
                    },
                    "operation": "create",
                    "required_guarantee": "create",
                    "values": {
                        "login_names": ["probe.urm94"],
                        "given_names": ["Probe"],
                        "surnames": ["Person"],
                        "mail_addresses": ["probe.urm94@urm.test"],
                    },
                },
            }
        )
    if action_name in {"update_profile", "update_profile_observed"}:
        return plugin_module.LdapProfileInput.model_validate(
            {
                "config": source,
                "request": {
                    "target": {
                        "kind": "object",
                        "ref": {
                            "source_id": "00000000-0000-4000-8000-000000000001",
                            "resource_type": "user",
                            "external_id": "00000000-0000-4000-8000-000000000002",
                        },
                    },
                    "operation": action_name,
                    "required_guarantee": "backend_atomic"
                    if action_name == "update_profile"
                    else "observed_precondition",
                    "values": {"mail_addresses": ["probe.urm94@urm.test"]},
                    "preconditions": {
                        "version": "rev",
                        "expectations": {}
                        if action_name == "update_profile"
                        else {"mail_addresses": {"kind": "absent"}},
                    },
                },
            }
        )
    if action_name in {
        "create_ou",
        "update_ou",
        "rename_ou",
        "create_group",
        "update_group",
        "rename_group",
    }:
        resource_type, _, operation = action_name.partition("_")
        values: dict[str, object] = {"name": "Probe"}
        if operation == "update":
            values = {"description": ["probe"]}
        elif operation == "create" and resource_type == "group":
            values = {"name": "Probe", "sam_account_name": "probe", "group_type": 2}
        resource_ref: dict[str, object] = {
            "source_id": "00000000-0000-4000-8000-000000000001",
            "resource_type": resource_type,
        }
        target: dict[str, object] = (
            {"kind": "collection", "ref": resource_ref}
            if operation == "create"
            else {
                "kind": "object",
                "ref": {**resource_ref, "external_id": "00000000-0000-4000-8000-000000000002"},
            }
        )
        return plugin_module.LdapGroupOuInput.model_validate(
            {
                "config": source,
                "request": {
                    "target": target,
                    "operation": operation,
                    "required_guarantee": "create" if operation == "create" else "backend_atomic",
                    "values": values,
                    "preconditions": {} if operation == "create" else {"version": "rev"},
                },
            }
        )
    if action_name == "delete_object":
        return plugin_module.LdapDeleteInput.model_validate(
            {
                "config": source,
                "request": {
                    "target": {
                        "kind": "object",
                        "ref": {
                            "source_id": "00000000-0000-4000-8000-000000000001",
                            "resource_type": "user",
                            "external_id": "00000000-0000-4000-8000-000000000002",
                        },
                    },
                    "operation": "delete",
                    "required_guarantee": "backend_atomic",
                    "preconditions": {"version": "rev"},
                },
            }
        )
    if action_name == "rename_user_managed":
        return plugin_module.LdapRenameInput.model_validate(
            {
                "config": source,
                "request": {
                    "target": {
                        "kind": "object",
                        "ref": {
                            "source_id": "00000000-0000-4000-8000-000000000001",
                            "resource_type": "user",
                            "external_id": "00000000-0000-4000-8000-000000000002",
                        },
                    },
                    "operation": "rename",
                    "required_guarantee": "backend_atomic",
                    "values": {"name": "probe.urm94"},
                    "preconditions": {"version": "rev"},
                },
            }
        )
    if action_name in {"disable_user_managed", "enable_user_managed", "unlock_user_managed"}:
        state_operation, state_values = {
            "disable_user_managed": ("disable", {"enabled": False}),
            "enable_user_managed": ("enable", {"enabled": True}),
            "unlock_user_managed": ("unlock", {"locked": False}),
        }[action_name]
        return plugin_module.LdapStateInput.model_validate(
            {
                "config": source,
                "request": {
                    "target": {
                        "kind": "object",
                        "ref": {
                            "source_id": "00000000-0000-4000-8000-000000000001",
                            "resource_type": "user",
                            "external_id": "00000000-0000-4000-8000-000000000002",
                        },
                    },
                    "operation": state_operation,
                    "required_guarantee": "backend_atomic",
                    "values": state_values,
                    "preconditions": {"version": "rev"},
                },
            }
        )
    if action_name == "reset_password_managed":
        return plugin_module.LdapCredentialInput.model_validate(
            {
                "config": source,
                "request": {
                    "target": {
                        "kind": "object",
                        "ref": {
                            "source_id": "00000000-0000-4000-8000-000000000001",
                            "resource_type": "user",
                            "external_id": "00000000-0000-4000-8000-000000000002",
                        },
                    },
                    "operation": "reset_password",
                    "required_guarantee": "backend_atomic",
                    "values": {"password": "secret://new-password"},
                    "preconditions": {"version": "rev"},
                },
            }
        )
    if action_name == "move_managed":
        return plugin_module.LdapMoveInput.model_validate(
            {
                "config": source,
                "request": {
                    "target": {
                        "kind": "object",
                        "ref": {
                            "source_id": "00000000-0000-4000-8000-000000000001",
                            "resource_type": "user",
                            "external_id": "00000000-0000-4000-8000-000000000002",
                        },
                    },
                    "operation": "move",
                    "required_guarantee": "backend_atomic",
                    "preconditions": {"version": "rev"},
                    "destination": {
                        "parent": {
                            "source_id": "00000000-0000-4000-8000-000000000001",
                            "resource_type": "ou",
                            "external_id": "00000000-0000-4000-8000-000000000003",
                        },
                        "name": "moved",
                    },
                },
            }
        )
    message = f"нет входа для действия {action_name}"
    raise AssertionError(message)


def test_every_declared_non_read_only_action_has_a_gate_input(
    declared_directory_actions: frozenset[str],
    read_only_directory_actions: frozenset[str],
    mutating_directory_actions: frozenset[str],
) -> None:
    """Настоящая проверка гейта, а не тождество: каждое объявленное действие
    либо read-only и не пересекается с мутирующими, либо обязано иметь вход в
    ``_write_action_input``. Новое действие в ``capabilities()``, которое никто
    не классифицировал, роняет тест с его именем (``_write_action_input``
    поднимает ``AssertionError``)."""
    assert read_only_directory_actions.isdisjoint(mutating_directory_actions), (
        "read-only действия пересеклись с мутирующими: "
        f"{sorted(read_only_directory_actions & mutating_directory_actions)}"
    )
    for action in sorted(declared_directory_actions - read_only_directory_actions):
        # Незнакомое действие валит гейт здесь, называя себя.
        _write_action_input(action.removeprefix("directory."), _config_with())


@pytest.mark.asyncio
async def test_write_actions_refuse_a_source_that_does_not_allow_writes(
    mutating_action: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    """``allow_writes`` по умолчанию выключен: КАЖДОЕ действие, меняющее
    каталог, обязано отказать типизированной ошибкой с именем ключа, не
    разрешая секрет и не открывая соединение. Set действий приходит из
    ``capabilities()`` — забытый гвард валит гейт, а не проходит молча."""

    def _refuse_connection(*_args: object, **_kwargs: object) -> object:
        message = "соединение с каталогом не должно открываться: записи запрещены"
        raise AssertionError(message)

    monkeypatch.setattr(plugin_module, "_bind_sync", _refuse_connection)
    ctx = ActionContext(secret_resolver=_no_secret_expected)
    handler = getattr(plugin_module, mutating_action)
    action_input = _write_action_input(mutating_action, _config_with())

    managed_resource_actions = {
        "create_user",
        "rename_user_managed",
        "disable_user_managed",
        "enable_user_managed",
        "unlock_user_managed",
        "reset_password_managed",
        "move_managed",
        "delete_object",
        "create_ou",
        "update_ou",
        "rename_ou",
        "create_group",
        "update_group",
        "rename_group",
    }
    expected = (
        ResourceError
        if mutating_action.startswith("update_profile")
        or mutating_action in managed_resource_actions
        else plugin_module.DirectoryWritesDisabledError
    )
    with pytest.raises(expected):
        await handler(ctx, action_input)


#: Имя и OID защищённых атрибутов, парами (имя, OID). Явное перечисление —
#: чтобы добавление имени или OID в дескриптор без обновления гейта падало
#: (тест согласованности ниже). OID обязателен рядом с именем: ``2.5.4.35`` —
#: тот же ``userPassword``, и сравнение только по имени его пропускает.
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


def test_the_descriptor_protected_set_matches_the_gate() -> None:
    """Класс-широкий гейт: множество защищённых имён и их OID выводится из
    дескриптора диалекта, а не хардкодится в логике. Новое имя или смена OID
    обязаны появиться и здесь — тест называет расхождение."""
    for dialect, expected in _ENUMERATED_PROTECTED.items():
        actual = {
            (entry.name, entry.oid)
            for entry in plugin_module._DIALECT_ATTRIBUTES[dialect].protected_attributes
        }
        assert actual == set(expected), (
            f"{dialect}: защищённые атрибуты в дескрипторе {sorted(actual)} "
            f"не совпадают с гейтом {sorted(expected)}"
        )


# --- directory.create_user -------------------------------------------------

_CREATE_PARENT_DN = "ou=People,dc=urm,dc=test"
_CREATE_DN_OPENLDAP = "uid=jdoe,ou=People,dc=urm,dc=test"
_CREATE_DN_ACTIVE_DIRECTORY = "cn=Jane Doe,ou=People,dc=urm,dc=test"
_PASSWORD = "Probe-Password-1Aa!"


def _create_source(**overrides: object) -> LdapConfig:
    return _config_with(allow_writes=True, user_parent_dn=_CREATE_PARENT_DN, **overrides)


def _create_input(source: LdapConfig, **overrides: object) -> plugin_module._LdapUserCreateValues:
    values: dict[str, object] = {
        "source": source,
        "login": "jdoe",
        "given_name": "Jane",
        "surname": "Doe",
        "mail": "jdoe@urm.test",
    }
    values.update(overrides)
    return plugin_module._LdapUserCreateValues.model_validate(values)


@pytest.mark.parametrize("occupied", [None, "login", "mail", "dn", "denied", "ambiguous"])
def test_check_user_create_reads_all_classes_and_fails_closed(
    occupied: str | None, monkeypatch: pytest.MonkeyPatch
) -> None:
    source = _create_source(user_filter="(department=visible)")
    inp = plugin_module.LdapUserIdentityIn.model_validate(
        _create_input(source).model_dump(exclude={"password"})
    )
    reads = []
    connection = _FakeLdapConnection(pages=[], result=_success_result())

    def search(
        _connection: object, base: str, query: str, _attributes: list[str], **_kwargs: object
    ) -> list[tuple[str, dict[str, list[str]]]]:
        reads.append((base, query))
        if occupied == "denied":
            raise ConnectionError("private provider text")
        if base == source.user_parent_dn:
            return [(base, {"objectClass": ["organizationalUnit"]})]
        hit = (
            (
                occupied == "login"
                and query.startswith(f"({source.dialect_attributes.user_login_attribute}=")
            )
            or (occupied == "mail" and query.startswith("(mail="))
            or (occupied == "dn" and base == plugin_module._user_dn(source, inp))
        )
        if occupied == "ambiguous" and query.startswith("(mail="):
            return [("cn=a", {}), ("cn=b", {})]
        return [("cn=group", {"objectClass": ["group"]})] if hit else []

    monkeypatch.setattr(plugin_module, "_search_sync", search)
    if occupied == "denied":
        with pytest.raises(ConnectionError):
            plugin_module._check_user_create_sync(connection, inp)
    else:
        result = plugin_module._check_user_create_sync(connection, inp)
        assert result.valid == (occupied is None)
    assert all("department" not in query and "person" not in query for _, query in reads)


@pytest.mark.asyncio
async def test_check_user_create_registered_readonly_resolves_configured_secret(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    spec = action_spec(plugin_module.check_user_create)
    assert spec is not None
    assert spec.form_check
    assert spec.undo is None
    source = _config_with(allow_writes=False)
    connection = _FakeLdapConnection(pages=[], result=_success_result())
    _bind_to(monkeypatch, connection)
    monkeypatch.setattr(
        plugin_module,
        "_check_user_create_sync",
        lambda _connection, _inp: FormCheckResult(valid=True, issues=[]),
    )
    refs = []

    async def resolve(ref: SecretRef) -> Secret:
        refs.append(ref)
        return Secret("synthetic-credential")

    inp = plugin_module.LdapUserIdentityIn.model_validate(
        _create_input(source).model_dump(exclude={"password"})
    )
    result = await spec.invoke(ActionContext(secret_resolver=resolve), inp.model_dump())
    assert result == FormCheckResult(valid=True, issues=[])
    assert refs == [source.bind_password_ref]


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("field", "value"),
    [("login", "bad login"), ("mail", "not-an-address"), ("given_name", "bad\x00name")],
)
async def test_user_identity_check_invalid_candidate_is_correctable_but_create_is_strict(
    field: str,
    value: str,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    source = _config_with(allow_writes=False)
    candidate = _create_input(source).model_dump(exclude={"password"})
    candidate[field] = value
    resolve = AsyncMock(
        side_effect=AssertionError("invalid candidate must not read infrastructure")
    )
    bind = MagicMock(side_effect=AssertionError("invalid candidate must not bind"))
    monkeypatch.setattr(plugin_module, "_bind_sync", bind)
    spec = action_spec(plugin_module.check_user_create)
    assert spec is not None
    result = await spec.invoke(ActionContext(secret_resolver=resolve), candidate)
    assert result == FormCheckResult(
        valid=False, issues=[FormCheckIssue(input_path=f"/{field}", reason_code="invalid")]
    )
    resolve.assert_not_awaited()
    bind.assert_not_called()
    with pytest.raises(ValidationError):
        plugin_module._LdapUserCreateValues.model_validate(candidate)


@pytest.mark.asyncio
@pytest.mark.parametrize("invalid", ["sdk-type", "source-config", "secret-unavailable"])
async def test_user_identity_check_infrastructure_or_sdk_failure_is_not_a_candidate_diagnostic(
    invalid: str,
) -> None:
    source = _config_with(allow_writes=False)
    candidate = _create_input(source).model_dump(exclude={"password"})
    resolver = AsyncMock(side_effect=RuntimeError("synthetic unavailable secret"))
    if invalid == "sdk-type":
        candidate["login"] = 123
    elif invalid == "source-config":
        candidate["source"]["mode"] = "plaintext"
    spec = action_spec(plugin_module.check_user_create)
    assert spec is not None
    context = ActionContext(secret_resolver=resolver)
    with pytest.raises(ConnectionError if invalid == "secret-unavailable" else ValidationError):
        await spec.invoke(context, candidate)
    if invalid != "secret-unavailable":
        resolver.assert_not_awaited()


@pytest.mark.parametrize(
    "overrides",
    [
        {"login": ""},
        {"login": "   "},
        {"login": "jd oe"},
        {"login": "jdoe,x"},
        {"login": "jdoe=x"},
        {"login": "jdoe\\x"},
        {"login": "x" * 65},
        {"login": "логин"},
        {"given_name": ""},
        {"given_name": "  "},
        {"given_name": "Jane,Doe"},
        {"given_name": "Jane=Doe"},
        {"given_name": "Jane\nDoe"},
        {"surname": "Doe+"},
        {"surname": "Doe\\"},
        {"mail": "not-an-address"},
        {"mail": "jdoe@urm"},
        {"mail": "jdoe@urm."},
        {"mail": ""},
        {"mail": "jdoe@urm.test\n"},
    ],
)
def test_create_input_rejects_values_that_are_empty_malformed_or_dn_breaking(
    overrides: dict[str, object],
) -> None:
    """Граница действия: пустое, управляющие символы, символы синтаксиса DN
    (``, = + \\``) и заведомо неверная почта отвергаются до сети."""
    source = _config_with()
    with pytest.raises(ValidationError):
        _create_input(source, **overrides)


def test_create_input_accepts_a_valid_person_and_trims_the_edges() -> None:
    person = _create_input(_config_with(), login="  jdoe  ", given_name=" Jane ", surname=" Doe ")

    assert person.login == "jdoe"
    assert person.given_name == "Jane"
    assert person.surname == "Doe"
    assert person.mail == "jdoe@urm.test"
    assert person.password is None


@pytest.mark.parametrize("dialect", ["openldap", "active_directory"])
@pytest.mark.parametrize("with_password", [False, True])
def test_create_values_construct_exact_native_attributes(dialect: str, with_password: bool) -> None:
    source = _create_source(dialect=dialect)
    person = _create_input(source, password=Secret(_PASSWORD) if with_password else None)
    attrs = plugin_module._user_create_attributes(source.dialect_attributes, person)
    if dialect == "openldap":
        assert plugin_module._user_dn(source, person) == _CREATE_DN_OPENLDAP
        expected: dict[str, object] = {
            "uid": ["jdoe"],
            "givenName": ["Jane"],
            "sn": ["Doe"],
            "cn": ["Jane Doe"],
            "mail": ["jdoe@urm.test"],
        }
        password_attribute = "userPassword"
    else:
        assert plugin_module._user_dn(source, person) == _CREATE_DN_ACTIVE_DIRECTORY
        expected = {
            "sAMAccountName": ["jdoe"],
            "givenName": ["Jane"],
            "sn": ["Doe"],
            "displayName": ["Jane Doe"],
            "mail": ["jdoe@urm.test"],
        }
        password_attribute = "unicodePwd"
    if with_password:
        expected[password_attribute] = plugin_module._encoded_password(
            source.dialect_attributes.password_mechanism, _PASSWORD
        )
    assert attrs == expected


@pytest.mark.asyncio
@pytest.mark.parametrize("dialect", ["openldap", "active_directory"])
async def test_managed_create_refuses_plain_channel_before_secret(dialect: str) -> None:
    source = _create_source(dialect=dialect, mode="plain")
    inp = _write_action_input("create_user", source)
    assert isinstance(inp, plugin_module.LdapCreateInput)
    resolver = AsyncMock(side_effect=AssertionError("must not resolve secrets"))
    action_context = ActionContext(secret_resolver=resolver)
    with pytest.raises(ResourceError) as error:
        await plugin_module.create_user(action_context, inp)
    assert error.value.code == "conflict"
    resolver.assert_not_awaited()


@pytest.mark.asyncio
async def test_managed_create_refuses_disabled_writes_before_secret() -> None:
    inp = _write_action_input("create_user", _config_with())
    assert isinstance(inp, plugin_module.LdapCreateInput)
    resolver = AsyncMock(side_effect=AssertionError("must not resolve secrets"))
    action_context = ActionContext(secret_resolver=resolver)
    with pytest.raises(ResourceError) as error:
        await plugin_module.create_user(action_context, inp)
    assert error.value.code == "conflict"
    resolver.assert_not_awaited()


@pytest.mark.asyncio
async def test_ad_enabled_create_refuses_missing_password_reference_before_secret() -> None:
    source = _create_source(
        dialect="active_directory",
        adws_host="adws.example.test",
        adws_username="svc@example.test",
        user_create_enabled=True,
    )
    inp = _write_action_input("create_user", source)
    assert isinstance(inp, plugin_module.LdapCreateInput)
    resolver = AsyncMock(side_effect=AssertionError("must not resolve secrets"))
    action_context = ActionContext(secret_resolver=resolver)
    with pytest.raises(ResourceError):
        await plugin_module.create_user(action_context, inp)
    resolver.assert_not_awaited()


@pytest.mark.asyncio
@pytest.mark.parametrize("fails", [True, False])
async def test_ad_enabled_create_refuses_failed_or_empty_password_before_connection(
    monkeypatch: pytest.MonkeyPatch, fails: bool
) -> None:
    source = _create_source(
        dialect="active_directory",
        adws_host="adws.example.test",
        adws_username="svc@example.test",
        user_create_enabled=True,
    )
    inp = _write_action_input("create_user", source)
    assert isinstance(inp, plugin_module.LdapCreateInput)
    request = inp.request.model_copy(
        update={"values": {**inp.request.values, "password": "secret://initial"}}
    )
    inp = inp.model_copy(update={"request": request})
    resolver = AsyncMock(
        side_effect=[Secret("bind"), RuntimeError("failed") if fails else Secret("")]
    )
    monkeypatch.setattr(
        native_create, "_connect", lambda *_: (_ for _ in ()).throw(AssertionError("io"))
    )
    action_context = ActionContext(secret_resolver=resolver)
    with pytest.raises(ResourceError):
        await plugin_module.create_user(action_context, inp)
    expected_resolutions = 2
    assert resolver.await_count == expected_resolutions


@pytest.mark.asyncio
async def test_managed_create_failure_does_not_log_secrets(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    source = _create_source(dialect="openldap")
    inp = _write_action_input("create_user", source)
    assert isinstance(inp, plugin_module.LdapCreateInput)
    request = inp.request.model_copy(
        update={"values": {**inp.request.values, "password": "secret://initial"}}
    )
    inp = inp.model_copy(update={"request": request})
    resolver = AsyncMock(side_effect=[Secret("bind-private-canary"), Secret(_PASSWORD)])
    effect = AsyncMock(side_effect=ResourceError("effect_unknown"))
    monkeypatch.setattr(native_create, "create_user", effect)
    action_context = ActionContext(secret_resolver=resolver)
    with caplog.at_level(logging.DEBUG), pytest.raises(ResourceError) as error:
        await plugin_module.create_user(action_context, inp)
    assert error.value.code == "effect_unknown"
    assert _PASSWORD not in caplog.text
    assert "bind-private-canary" not in caplog.text
    assert _PASSWORD not in str(error.value)
    effect.assert_awaited_once()


# --- POSIX-наблюдение: groupOfNames ∪ posixGroup, uid→DN, первичный gid ----


def _group_entry(dn: str, **attributes: object) -> dict[str, object]:
    return _entry(dn, dict(attributes))


def _users_then_groups(
    users: list[dict[str, object]],
    groups: list[dict[str, object]],
) -> _FakeLdapConnection:
    """Соединение ``_list_groups``: первое чтение — срез людей, второе — группы."""
    connection = _FakeLdapConnection(pages=[], result=None)
    connection._call_sequence = [
        ([[*users]], _success_result()),
        ([[*groups]], _success_result()),
    ]
    return connection


def _posix_group(  # noqa: PLR0913 -- fixtures vary DN/uid/GID/class evidence independently
    dn: str,
    name: str,
    *,
    member_uids: list[str] | None = None,
    member_dns: list[str] | None = None,
    gid: str | None = None,
    extra_classes: list[str] | None = None,
) -> dict[str, object]:
    classes = ["top", "posixGroup", *(extra_classes or [])]
    attributes: dict[str, object] = {"objectClass": classes, "cn": name}
    if member_dns is not None:
        attributes["member"] = member_dns
    if member_uids is not None:
        attributes["memberUid"] = member_uids
    if gid is not None:
        attributes["gidNumber"] = gid
    return _entry(dn, attributes)


def _groupofnames_group(
    dn: str,
    name: str,
    *,
    member_dns: list[str],
    member_uids: list[str] | None = None,
    extra_classes: list[str] | None = None,
) -> dict[str, object]:
    classes = ["top", "groupOfNames", *(extra_classes or [])]
    attributes: dict[str, object] = {
        "objectClass": classes,
        "cn": name,
        "member": member_dns,
    }
    if member_uids is not None:
        attributes["memberUid"] = member_uids
    return _entry(dn, attributes)


def _alice() -> dict[str, object]:
    return _entry("uid=alice,ou=People,dc=urm,dc=test", {"uid": "alice", "gidNumber": "1000"})


def _bob() -> dict[str, object]:
    return _entry("uid=bob,ou=People,dc=urm,dc=test", {"uid": "bob", "gidNumber": "1001"})


@pytest.mark.asyncio
async def test_primary_gid_without_memberuid_is_observed(monkeypatch: pytest.MonkeyPatch) -> None:
    connection = _users_then_groups(
        [_alice()],
        [_posix_group(_GROUP_DN, "primary", gid="1000")],
    )
    _bind_to(monkeypatch, connection)
    group = (await _list_groups(_config_with(dialect="openldap"), "secret", None)).groups[0]
    assert group.member_dns == ["uid=alice,ou=People,dc=urm,dc=test"]
    assert group.posix_members[0].primary is True
    assert group.posix_members[0].secondary is False


@pytest.mark.asyncio
async def test_duplicate_gid_does_not_guess_primary_group(monkeypatch: pytest.MonkeyPatch) -> None:
    connection = _users_then_groups(
        [_alice()],
        [
            _posix_group(_GROUP_DN, "first", gid="1000"),
            _posix_group("cn=second,dc=urm,dc=test", "second", gid="1000"),
        ],
    )
    _bind_to(monkeypatch, connection)
    groups = (await _list_groups(_config_with(dialect="openldap"), "secret", None)).groups
    assert all(group.member_dns == [] and group.posix_members == [] for group in groups)


@pytest.mark.asyncio
async def test_memberuid_requires_exact_login(monkeypatch: pytest.MonkeyPatch) -> None:
    connection = _users_then_groups(
        [_alice()],
        [_posix_group(_GROUP_DN, "secondary", member_uids=["ALICE"])],
    )
    _bind_to(monkeypatch, connection)
    group = (await _list_groups(_config_with(dialect="openldap"), "secret", None)).groups[0]
    assert group.member_dns == []
    assert group.unsupported_member_uids == ["ALICE"]


@pytest.mark.asyncio
async def test_list_groups_reads_the_union_of_groupofnames_and_posixgroup(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Живой каталог держит `posixGroup` вне `groupOfNames`: без объединения
    классов эти группы не читаются вовсе (наблюдённый пробел)."""
    connection = _users_then_groups(
        [_alice()],
        [
            _groupofnames_group(
                _GROUP_DN, "urm-admin", member_dns=["uid=alice,ou=People,dc=urm,dc=test"]
            ),
            _posix_group(
                "cn=everybody,ou=Groups,dc=urm,dc=test", "everybody", member_uids=["alice"]
            ),
        ],
    )
    _bind_to(monkeypatch, connection)
    source = _config_with(dialect="openldap")

    result = await _list_groups(source, "secret", None)

    names = {group.name for group in result.groups}
    assert names == {"urm-admin", "everybody"}
    assert connection.seen_filters[-1] == ("(|(objectClass=groupOfNames)(objectClass=posixGroup))")


@pytest.mark.asyncio
async def test_posixgroup_member_uid_is_resolved_to_a_dn_from_the_user_snapshot(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    connection = _users_then_groups(
        [_alice(), _bob()],
        [
            _posix_group(
                "cn=everybody,ou=Groups,dc=urm,dc=test", "everybody", member_uids=["alice", "bob"]
            )
        ],
    )
    _bind_to(monkeypatch, connection)
    source = _config_with(dialect="openldap")

    result = await _list_groups(source, "secret", None)

    group = result.groups[0]
    assert group.membership_support == "posix_member_uid"
    assert group.member_dns == [
        "uid=alice,ou=People,dc=urm,dc=test",
        "uid=bob,ou=People,dc=urm,dc=test",
    ]


@pytest.mark.asyncio
async def test_posixgroup_with_both_member_and_memberuid_dedupes_the_pair(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Живой ``posixGroup``+``extensibleObject`` несёт и ``member`` (DN), и
    ``memberUid``; обе формы одной пары обязаны сойтись в одно членство."""
    alice_dn = "uid=alice,ou=People,dc=urm,dc=test"
    connection = _users_then_groups(
        [_alice()],
        [
            _posix_group(
                "cn=admins,ou=Groups,dc=urm,dc=test",
                "admins",
                member_dns=[alice_dn],
                member_uids=["alice"],
                gid="2002",
                extra_classes=["extensibleObject"],
            )
        ],
    )
    _bind_to(monkeypatch, connection)
    source = _config_with(dialect="openldap")

    result = await _list_groups(source, "secret", None)

    group = result.groups[0]
    assert group.member_dns == [alice_dn]
    # POSIX-класс остаётся readonly даже при наличии member(DN).
    assert group.membership_support == "posix_member_uid"


@pytest.mark.asyncio
async def test_posixgroup_primary_membership_is_flagged_and_not_a_secondary_member(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """`memberUid`, совпавший с первичным `gidNumber` учётки, — первичная
    группа (RFC 2307), а не выданное участие: помечается ``primary``."""
    connection = _users_then_groups(
        [_alice()],
        [
            _posix_group(
                "cn=users,ou=Groups,dc=urm,dc=test",
                "users",
                member_uids=["alice"],
                gid="1000",
            )
        ],
    )
    _bind_to(monkeypatch, connection)
    source = _config_with(dialect="openldap")

    result = await _list_groups(source, "secret", None)

    member = result.groups[0].posix_members[0]
    assert member.uid == "alice"
    assert member.primary is True
    assert member.gid_number == "1000"


@pytest.mark.asyncio
async def test_posixgroup_secondary_membership_is_not_flagged_primary(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    connection = _users_then_groups(
        [_alice()],
        [
            _posix_group(
                "cn=admins,ou=Groups,dc=urm,dc=test",
                "admins",
                member_uids=["alice"],
                gid="2002",
            )
        ],
    )
    _bind_to(monkeypatch, connection)
    source = _config_with(dialect="openldap")

    result = await _list_groups(source, "secret", None)

    member = result.groups[0].posix_members[0]
    assert member.primary is False


@pytest.mark.asyncio
async def test_mixed_object_class_posixgroup_is_readonly_and_not_member_dn(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    connection = _users_then_groups(
        [_alice()],
        [
            _groupofnames_group(
                "cn=both,ou=Groups,dc=urm,dc=test",
                "both",
                member_dns=["uid=alice,ou=People,dc=urm,dc=test"],
                extra_classes=["posixGroup"],
            )
        ],
    )
    _bind_to(monkeypatch, connection)
    source = _config_with(dialect="openldap")

    result = await _list_groups(source, "secret", None)

    assert result.groups[0].membership_support == "mixed"


@pytest.mark.asyncio
async def test_unknown_group_object_class_is_unsupported(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    connection = _users_then_groups(
        [_alice()],
        [
            _entry(
                "cn=weird,ou=Groups,dc=urm,dc=test",
                {"objectClass": ["top", "someFutureGroup"], "cn": "weird"},
            )
        ],
    )
    _bind_to(monkeypatch, connection)
    source = _config_with(dialect="openldap")

    result = await _list_groups(source, "secret", None)

    assert result.groups[0].membership_support == "unsupported"


@pytest.mark.asyncio
async def test_unknown_member_uid_is_not_guessed_and_is_reported(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """uid без учётки в срезе не угадывается: DN не выдуман, uid виден явно."""
    connection = _users_then_groups(
        [_alice()],
        [
            _posix_group(
                "cn=everybody,ou=Groups,dc=urm,dc=test", "everybody", member_uids=["alice", "ghost"]
            )
        ],
    )
    _bind_to(monkeypatch, connection)
    source = _config_with(dialect="openldap")

    result = await _list_groups(source, "secret", None)

    group = result.groups[0]
    assert group.member_dns == ["uid=alice,ou=People,dc=urm,dc=test"]
    assert group.unsupported_member_uids == ["ghost"]


@pytest.mark.asyncio
async def test_ambiguous_login_does_not_resolve_a_member_uid(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Два человека с одним логином — uid неоднозначен, DN не выбирается."""
    duplicate_first = _entry("uid=alice,ou=People,dc=urm,dc=test", {"uid": "alice"})
    duplicate_second = _entry("uid=alice,ou=Other,dc=urm,dc=test", {"uid": "alice"})
    connection = _users_then_groups(
        [duplicate_first, duplicate_second],
        [_posix_group("cn=everybody,ou=Groups,dc=urm,dc=test", "everybody", member_uids=["alice"])],
    )
    _bind_to(monkeypatch, connection)
    source = _config_with(dialect="openldap")

    result = await _list_groups(source, "secret", None)

    group = result.groups[0]
    assert group.member_dns == []
    assert group.unsupported_member_uids == ["alice"]


@pytest.mark.asyncio
async def test_active_directory_groups_stay_dn_managed(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """AD `group` — `member_dn`; объединение классов на диалект не влияет."""
    connection = _FakeLdapConnection(
        pages=[
            [
                _group_entry(
                    "CN=urm-admin,DC=urm,DC=test", objectClass=["top", "group"], cn=["urm-admin"]
                )
            ]
        ],
        result=_success_result(),
    )
    _bind_to(monkeypatch, connection)
    source = _config_with(dialect="active_directory")

    result = await _list_groups(source, "secret", None)

    assert result.groups[0].membership_support == "member_dn"
    assert connection.seen_attributes[-1] == ["cn", "objectClass", "objectGUID", "member;range=0-*"]


@pytest.mark.asyncio
async def test_named_posix_lookup_does_not_hide_duplicate_gid(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    connection = _users_then_groups(
        [_alice()],
        [
            _posix_group(_GROUP_DN, "first", gid="1000"),
            _posix_group(_OTHER_GROUP_DN, "second", gid="1000"),
        ],
    )
    _bind_to(monkeypatch, connection)
    groups = (await _list_groups(_config_with(dialect="openldap"), "secret", "first")).groups
    assert len(groups) == 1
    assert groups[0].name == "first"
    assert groups[0].member_dns == []
    assert groups[0].posix_members == []


# --- OpenLDAP transactional membership opt-in -------------------------------


def _transactional_config(**overrides: object) -> LdapConfig:
    payload: dict[str, object] = {
        "dialect": "openldap",
        "mode": "ldaps",
        "allow_writes": True,
        "user_parent_dn": "ou=People,dc=urm,dc=test",
        "group_parent_dn": "ou=Groups,dc=urm,dc=test",
        "openldap_transactional_memberships": True,
    }
    return _config_with(**{**payload, **overrides})


def test_openldap_transactional_memberships_schema_is_strict_false_by_default() -> None:
    schema = LdapConfig.model_json_schema()["properties"]["openldap_transactional_memberships"]
    assert schema["type"] == "boolean"
    assert schema["default"] is False

    assert _config_with().openldap_transactional_memberships is False
    for invalid in ("true", 1, "false"):
        with pytest.raises(ValidationError):
            _transactional_config(openldap_transactional_memberships=invalid)


@pytest.mark.parametrize("mode", ["ldaps", "starttls"])
def test_openldap_transactional_memberships_accepts_safe_openldap_config(mode: str) -> None:
    config = _transactional_config(mode=mode)
    assert config.openldap_transactional_memberships is True


@pytest.mark.parametrize(
    "overrides",
    [
        {"dialect": "active_directory"},
        {"mode": "plain"},
        {"allow_writes": False},
        {"user_parent_dn": None},
        {"user_parent_dn": "   "},
        {"group_parent_dn": None},
        {"group_parent_dn": "   "},
    ],
)
def test_openldap_transactional_memberships_requires_encryption_writes_and_parents(
    overrides: dict[str, object],
) -> None:
    with pytest.raises(ValidationError):
        _transactional_config(**overrides)


def test_openldap_transactional_memberships_requires_explicit_parent_keys() -> None:
    payload = {
        **_valid_config_kwargs(),
        "allow_writes": True,
        "openldap_transactional_memberships": True,
    }
    with pytest.raises(ValidationError):
        LdapConfig.model_validate(payload)
    for key in ("user_parent_dn", "group_parent_dn"):
        missing = {
            "user_parent_dn": "ou=People,dc=urm,dc=test",
            "group_parent_dn": "ou=Groups,dc=urm,dc=test",
        }
        missing.pop(key)
        with pytest.raises(ValidationError):
            LdapConfig.model_validate({**payload, **missing})


@pytest.mark.asyncio
async def test_transactional_dual_group_with_agreeing_identities_is_member_dn(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    alice = _alice()
    bob = _bob()
    alice_dn = "uid=alice,ou=People,dc=urm,dc=test"
    bob_dn = "uid=bob,ou=People,dc=urm,dc=test"
    outsider_dn = "uid=outsider,ou=People,dc=urm,dc=test"
    connection = _users_then_groups(
        [alice, bob],
        [
            _posix_group(
                _GROUP_DN,
                "admins",
                member_dns=[alice_dn, bob_dn.upper(), outsider_dn],
                member_uids=["alice", "bob", "ghost"],
                gid="2002",
                extra_classes=["extensibleObject"],
            )
        ],
    )
    _bind_to(monkeypatch, connection)

    group = (await _list_groups(_transactional_config(), "secret", None)).groups[0]

    assert group.membership_support == "member_dn"
    assert "extensibleObject" in group.object_classes
    assert group.member_dns == [alice_dn, bob_dn.upper(), outsider_dn]
    assert [member.uid for member in group.posix_members] == ["alice", "bob", "ghost"]
    assert all(not member.primary for member in group.posix_members)
    assert group.unsupported_member_uids == ["ghost"]


@pytest.mark.asyncio
async def test_transactional_dual_group_preserves_primary_posix_provenance(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    alice_dn = "uid=alice,ou=People,dc=urm,dc=test"
    connection = _users_then_groups(
        [_alice()],
        [
            _posix_group(
                _GROUP_DN,
                "primary",
                member_dns=[alice_dn],
                member_uids=["alice"],
                gid="1000",
                extra_classes=["extensibleObject"],
            )
        ],
    )
    _bind_to(monkeypatch, connection)

    group = (await _list_groups(_transactional_config(), "secret", None)).groups[0]

    assert group.membership_support == "member_dn"
    assert group.member_dns == [alice_dn]
    assert group.posix_members[0].uid == "alice"
    assert group.posix_members[0].primary is True
    assert group.posix_members[0].gid_number == "1000"


@pytest.mark.asyncio
async def test_transactional_dual_group_with_disagreeing_identities_is_readonly(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    alice_dn = "uid=alice,ou=People,dc=urm,dc=test"
    bob_dn = "uid=bob,ou=People,dc=urm,dc=test"
    connection = _users_then_groups(
        [_alice(), _bob()],
        [
            _posix_group(
                _GROUP_DN,
                "conflict",
                member_dns=[alice_dn],
                member_uids=["bob"],
                gid="2002",
                extra_classes=["extensibleObject"],
            )
        ],
    )
    _bind_to(monkeypatch, connection)

    group = (await _list_groups(_transactional_config(), "secret", None)).groups[0]

    assert group.membership_support == "mixed"
    assert group.member_dns == [alice_dn, bob_dn]
    assert group.posix_members[0].uid == "bob"
    assert group.posix_members[0].secondary is True


@pytest.mark.asyncio
async def test_transactional_groupofnames_mirror_mismatch_is_not_member_dn(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    alice_dn = "uid=alice,ou=People,dc=urm,dc=test"
    connection = _users_then_groups(
        [_alice(), _bob()],
        [
            _groupofnames_group(
                _GROUP_DN,
                "mirror-conflict",
                member_dns=[alice_dn],
                member_uids=["bob"],
                extra_classes=["extensibleObject"],
            )
        ],
    )
    _bind_to(monkeypatch, connection)

    group = (await _list_groups(_transactional_config(), "secret", None)).groups[0]

    assert group.membership_support == "mixed"


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("group", "expected"),
    [
        (
            _posix_group(_GROUP_DN, "pure", member_uids=["alice"], gid="2002"),
            "posix_member_uid",
        ),
        (
            _groupofnames_group(
                _GROUP_DN,
                "mixed",
                member_dns=["uid=alice,ou=People,dc=urm,dc=test"],
                extra_classes=["posixGroup"],
            ),
            "mixed",
        ),
        (
            _entry(_GROUP_DN, {"objectClass": ["top", "someFutureGroup"], "cn": "weird"}),
            "unsupported",
        ),
        (
            _groupofnames_group(
                _GROUP_DN,
                "mirror",
                member_dns=["uid=alice,ou=People,dc=urm,dc=test"],
                member_uids=["alice"],
                extra_classes=["extensibleObject"],
            ),
            "member_dn",
        ),
        (
            _groupofnames_group(
                _GROUP_DN,
                "classic",
                member_dns=["uid=alice,ou=People,dc=urm,dc=test"],
            ),
            "member_dn",
        ),
    ],
)
async def test_transactional_mode_does_not_misreport_non_dual_groups(
    monkeypatch: pytest.MonkeyPatch,
    group: dict[str, object],
    expected: str,
) -> None:
    connection = _users_then_groups([_alice()], [group])
    _bind_to(monkeypatch, connection)

    observed = (await _list_groups(_transactional_config(), "secret", None)).groups[0]

    assert observed.membership_support == expected

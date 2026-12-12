"""Контрактный набор: ``LdapDirectory`` против живого proof-harness.

Один набор тестов, параметризованный по диалекту фикстурой ``directory``
(``conftest.py``) — универсальность AD/OpenLDAP проверяется, а не
декларируется (D-6, ``docs/ru/architecture.md``). Набор проверяет: «читает
список людей и групп, совпадающий с сидами, и над Samba AD, и над OpenLDAP».

Запуск: ``make harness-up``, затем ``uv run pytest -m contract tests/contract``.
"""

from __future__ import annotations

import uuid
from collections.abc import Awaitable, Callable
from typing import Protocol, cast

import ldap3
import pytest
import urm_directory_ldap.plugin as plugin_module
from ldap3.core.exceptions import LDAPException
from pydantic import SecretStr
from urm_directory_ldap.plugin import (
    LdapDirectory,
    _bind_sync,
    _list_groups,
    _list_users,
)

from urm_worker.plugins import ActionContext, SecretRef
from urm_worker.plugins.capabilities import MembershipWriteRequest
from urm_worker.plugins.resources import ResourceError, ResourceRef

from .conftest import DirectoryFixture

pytestmark = pytest.mark.contract


class _FixtureWrites(Protocol):
    def add(self, dn: str, *, object_class: list[str], attributes: object) -> bool: ...
    def delete(self, dn: str) -> bool: ...


async def _assert_posix_membership_refused(
    request: MembershipWriteRequest,
    source: plugin_module.LdapConfig,
    resolve: Callable[[SecretRef], Awaitable[SecretStr]],
) -> None:
    """POSIX-группы только для чтения: провайдер отказывает кодом ``unsupported``."""
    provider = LdapDirectory()
    context = ActionContext(secret_resolver=resolve)
    with pytest.raises(ResourceError) as error:
        await provider.membership_write(context, source, request)
    assert error.value.code == "unsupported"


@pytest.mark.asyncio
async def test_posix_primary_and_secondary_are_readonly(
    directory: DirectoryFixture, monkeypatch: pytest.MonkeyPatch
) -> None:
    if directory.dialect != "openldap":
        pytest.skip("RFC2307 fixture belongs to OpenLDAP; AD DN contract is tested separately")
    suffix = uuid.uuid4().hex
    login = f"posix-{suffix}"
    user_dn = f"uid={login},{directory.source.base_dn}"
    primary_dn = f"cn=primary-{suffix},{directory.source.base_dn}"
    secondary_dn = f"cn=secondary-{suffix},{directory.source.base_dn}"
    connection = _bind_sync(directory.source, directory.password, valid_names=directory.valid_names)
    writes = cast(_FixtureWrites, connection)
    created: list[str] = []
    try:
        fixtures = [
            (
                user_dn,
                ["top", "person", "organizationalPerson", "inetOrgPerson", "posixAccount"],
                {
                    "uid": login,
                    "cn": login,
                    "sn": login,
                    "uidNumber": "2154154",
                    "gidNumber": "2154154",
                    "homeDirectory": f"/home/{login}",
                },
            ),
            (
                primary_dn,
                ["top", "posixGroup"],
                {"cn": f"primary-{suffix}", "gidNumber": "2154154"},
            ),
            (
                secondary_dn,
                ["top", "posixGroup", "extensibleObject"],
                {
                    "cn": f"secondary-{suffix}",
                    "gidNumber": "2154155",
                    "memberUid": [login],
                    "member": [user_dn],
                },
            ),
        ]
        for dn, classes, attributes in fixtures:
            assert writes.add(dn, object_class=classes, attributes=attributes)
            created.append(dn)
        result = await _list_groups(
            directory.source, directory.password, None, valid_names=directory.valid_names
        )
        groups = {group.dn.casefold(): group for group in result.groups}
        primary = groups[primary_dn.casefold()]
        secondary = groups[secondary_dn.casefold()]
        for group in [primary, secondary]:
            assert group.member_dns == [user_dn]
            assert group.membership_support == "posix_member_uid"
        assert primary.posix_members[0].primary
        assert not primary.posix_members[0].secondary
        assert secondary.posix_members[0].secondary
        assert not secondary.posix_members[0].primary
        source = directory.source.model_copy(update={"allow_writes": True})
        original_tls = plugin_module._build_tls

        def build_tls(
            config: plugin_module.LdapConfig, *, valid_names: list[str] | None = None
        ) -> ldap3.Tls:
            return original_tls(config, valid_names=directory.valid_names or valid_names)

        monkeypatch.setattr(plugin_module, "_build_tls", build_tls)

        async def resolve(_ref: SecretRef) -> SecretStr:
            return SecretStr(directory.password)

        users = await _list_users(
            source, directory.password, login, valid_names=directory.valid_names
        )
        assert len(users.users) == 1
        source_id = uuid.uuid4()
        user_ref = ResourceRef(
            source_id=source_id, resource_type="user", external_id=users.users[0].external_id
        )
        for group in (primary, secondary):
            for kind in ("apply", "remove"):
                request = MembershipWriteRequest.model_validate(
                    {
                        "kind": kind,
                        "member_ref": user_ref,
                        "group_ref": ResourceRef(
                            source_id=source_id,
                            resource_type="group",
                            external_id=group.external_id,
                        ),
                    }
                )
                await _assert_posix_membership_refused(request, source, resolve)
        # Actual directory attributes, not just the projection, remain unchanged.
        assert connection.search(
            primary_dn, "(objectClass=*)", ldap3.BASE, attributes=["memberUid"]
        )
        assert not connection.entries[0].entry_attributes_as_dict.get("memberUid")
        assert connection.search(
            secondary_dn, "(objectClass=*)", ldap3.BASE, attributes=["memberUid", "member"]
        )
        attributes = connection.entries[0].entry_attributes_as_dict
        assert attributes["memberUid"] == [login]
        assert [dn.casefold() for dn in attributes["member"]] == [user_dn.casefold()]
    finally:
        try:
            for dn in reversed(created):
                assert writes.delete(dn), "isolated fixture cleanup failed"
        finally:
            connection.unbind()


@pytest.mark.asyncio
async def test_list_users_returns_exactly_the_seeded_people(directory: DirectoryFixture) -> None:
    result = await _list_users(
        directory.source,
        directory.password,
        None,
        valid_names=directory.valid_names,
    )

    logins = {user.login for user in result.users}
    assert logins == directory.expected.people_logins
    assert all(user.email for user in result.users)


@pytest.mark.asyncio
async def test_list_users_reports_the_seeded_persons_full_name(
    directory: DirectoryFixture,
) -> None:
    """И AD (``displayName``), и OpenLDAP (только ``cn``/``givenName``+
    ``sn``, без ``displayName`` — настоящий ``inetOrgPerson``, как в
    продакшене) обязаны отдать одно и то же полное имя. Это тот самый пробел,
    из-за которого дефект дошёл до продакшена: контрактный набор проверял
    ``login``/``email``, но не ``display_name``, и регрессия по OpenLDAP
    (``display_name=None``) осталась незамеченной.
    """
    result = await _list_users(
        directory.source,
        directory.password,
        None,
        valid_names=directory.valid_names,
    )

    display_names = {user.login: user.display_name for user in result.users}
    assert display_names == directory.expected.display_names


@pytest.mark.asyncio
async def test_list_users_reports_the_seeded_manager_dn(
    directory: DirectoryFixture,
) -> None:
    """``manager`` — настоящий атрибут каталога (DN руководителя), а не вывод
    из OU. Для каждого человека с руководителем в сидах атрибут обязан
    равняться DN этого руководителя в том же диалекте; DN принадлежит другому
    человеку из сидов (``person_dns``), а не произвольной строке. У людей без
    руководителя атрибута нет — ``manager is None``.
    """
    result = await _list_users(
        directory.source,
        directory.password,
        None,
        valid_names=directory.valid_names,
    )

    users = {user.login: user for user in result.users}
    expected_managers = directory.expected.managers
    assert expected_managers, "сиды обязаны задавать хотя бы одного руководителя"
    for login, manager_login in expected_managers.items():
        assert manager_login in directory.expected.people_logins
        assert users[login].manager == directory.person_dns[manager_login]
    for login in directory.expected.people_logins - set(expected_managers):
        assert users[login].manager is None


@pytest.mark.asyncio
async def test_list_groups_returns_exactly_the_seeded_groups(directory: DirectoryFixture) -> None:
    result = await _list_groups(
        directory.source,
        directory.password,
        None,
        valid_names=directory.valid_names,
    )

    names = {group.name for group in result.groups}
    assert names == directory.expected.group_names
    assert all(group.member_dns for group in result.groups)


@pytest.mark.asyncio
async def test_list_users_filters_by_exact_login(directory: DirectoryFixture) -> None:
    one_login = next(iter(directory.expected.people_logins))

    result = await _list_users(
        directory.source,
        directory.password,
        one_login,
        valid_names=directory.valid_names,
    )

    assert [user.login for user in result.users] == [one_login]


@pytest.mark.asyncio
async def test_list_users_user_filter_excludes_a_subtree(directory: DirectoryFixture) -> None:
    """``user_filter`` сужает поиск людей (группы свой фильтр
    сохраняют) и соединяется с фильтром диалекта через ``&``. Исключение
    поддерева выражается фильтром по атрибуту, коррелирующему с OU: в
    харнессе это ``department`` (AD) / ``departmentNumber`` (OpenLDAP) —
    инженерное поддерево исключается, остальные люди остаются."""
    attribute = "department" if directory.dialect == "active_directory" else "departmentNumber"
    source = directory.source.model_copy(update={"user_filter": f"(!({attribute}=Engineering))"})

    result = await _list_users(
        source,
        directory.password,
        None,
        valid_names=directory.valid_names,
    )

    assert {user.login for user in result.users} == directory.expected.people_logins - {
        "ada.engine",
        "bram.compiler",
    }


@pytest.mark.asyncio
async def test_list_groups_filters_by_exact_name(directory: DirectoryFixture) -> None:
    one_name = next(iter(directory.expected.group_names))

    result = await _list_groups(
        directory.source,
        directory.password,
        one_name,
        valid_names=directory.valid_names,
    )

    assert [group.name for group in result.groups] == [one_name]


@pytest.mark.asyncio
async def test_connecting_without_the_harness_hostname_override_fails_closed(
    directory: DirectoryFixture,
) -> None:
    """Доказывает, что ``valid_names`` в conftest действительно нужен, а не
    no-op: без него TLS должен упасть на несовпадении hostname (CN каталога —
    ``<host>.<realm>``, соединение идёт на ``localhost``), а не тихо пройти.
    """
    if directory.valid_names is None:
        pytest.skip("SAN этого диалекта уже включает localhost — override не нужен")

    with pytest.raises(LDAPException):
        await _list_users(directory.source, directory.password, None, valid_names=None)

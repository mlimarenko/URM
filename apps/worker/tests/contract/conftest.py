"""Фикстура контрактного набора: одна фикстура, параметризованная по
диалекту (``active_directory``/``openldap``), не два файла тестов (D-6).

Требует живой proof-harness (``make harness-up``) на localhost — сами тесты
помечены ``@pytest.mark.contract`` и не входят в обычный ``pytest -q``
(``addopts = "-m 'not contract'"``, ``pyproject.toml``).

DN и ожидаемые сиды читаются из ``directory-seed.json`` — того же файла, из
которого сидируются оба каталога харнесса (``deploy/compose/README.md``),
чтобы тест не расходился со стендом при правке сидов.
"""

from __future__ import annotations

import json
import os
import socket
import subprocess
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import NotRequired, TypedDict, cast
from uuid import uuid4

import ldap3
import pytest
from pydantic import SecretStr
from urm_directory_ldap import plugin as ldap_plugin
from urm_directory_ldap.identity import decode_identity
from urm_directory_ldap.plugin import LdapConfig

from urm_worker.plugins import SecretRef

_REPO_ROOT = Path(__file__).resolve().parents[4]
_COMPOSE_FILE = _REPO_ROOT / "deploy/compose/docker-compose.yml"
_SEED_FILE = _REPO_ROOT / "deploy/compose/harness/directory-seed.json"


class ServiceAccountSeed(TypedDict):
    login: str
    ou: str


class PersonSeed(TypedDict):
    login: str
    given_name: str
    surname: str
    ou: str
    manager: NotRequired[str]


class GroupSeed(TypedDict):
    name: str


class DirectorySeed(TypedDict):
    realm: str
    base_ou: str
    service_account: ServiceAccountSeed
    people: list[PersonSeed]
    groups: list[GroupSeed]


@dataclass(frozen=True)
class ExpectedEntry:
    """То, что харнесс обязан отдать по сидам — независимо от диалекта."""

    people_logins: frozenset[str]
    group_names: frozenset[str]
    #: login → «Имя Фамилия»: AD берёт его из ``displayName``,
    #: OpenLDAP — из ``cn`` (``inetOrgPerson`` без ``displayName``, как в
    #: продакшене) — оба должны сойтись к одному и тому же полному имени.
    display_names: dict[str, str]
    #: login → login руководителя: подмножество ``people`` с полем ``manager``
    #: в сидах. Атрибут ``manager`` в каталоге — DN этого человека.
    managers: dict[str, str]


@dataclass(frozen=True)
class DirectoryFixture:
    dialect: str
    source: LdapConfig
    password: str
    valid_names: list[str] | None
    expected: ExpectedEntry
    #: login → DN записи в этом диалекте: им проверяется, что ``manager``
    #: ссылается на DN другого человека из сидов, а не на произвольное значение.
    person_dns: dict[str, str]


def _seed() -> DirectorySeed:
    return cast(DirectorySeed, json.loads(_SEED_FILE.read_text()))


def _docker_compose_exec(service: str, *command: str) -> str:
    result = subprocess.run(
        [
            "docker",
            "compose",
            "-f",
            str(_COMPOSE_FILE),
            "--profile",
            "harness",
            "exec",
            "-T",
            service,
            *command,
        ],
        check=True,
        capture_output=True,
        text=True,
    )
    return result.stdout


def _read_ca_and_fqdn(service: str, ca_path: str, realm: str) -> tuple[str, str]:
    """CA харнесса и FQDN, на который выписан сертификат контроллера.

    Совпадает с приёмом ``deploy/compose/harness/samba/verify.sh``: имя хоста
    режется до 15 символов и приписывается к realm. Если процесс уже исполняется
    внутри контейнера каталога (CI-джоба — тот же образ, тот же вызов
    ``hostname``, что видел provision при выпуске сертификата) — путь читается
    с локальной файловой системы напрямую; иначе (локальный ``make harness-up``,
    тест на хосте разработчика) — тем же ``docker compose exec``, что и харнесс
    сам использует в ``make harness-verify``.
    """
    local_ca = Path(ca_path)
    if local_ca.exists():
        hostname = socket.gethostname()
        ca_pem = local_ca.read_text()
    else:
        hostname = _docker_compose_exec(service, "hostname").strip()
        ca_pem = _docker_compose_exec(service, "cat", ca_path)
    fqdn = f"{hostname[:15].lower()}.{realm}"
    return ca_pem, fqdn


def _domain_dn(realm: str, dc_attr: str) -> str:
    return ",".join(f"{dc_attr}={part}" for part in realm.split("."))


def _display_names(seed: DirectorySeed) -> dict[str, str]:
    return {p["login"]: f"{p['given_name']} {p['surname']}" for p in seed["people"]}


def _managers(seed: DirectorySeed) -> dict[str, str]:
    return {p["login"]: p["manager"] for p in seed["people"] if p.get("manager")}


def _person_dns_ad(seed: DirectorySeed) -> dict[str, str]:
    base_ou = seed["base_ou"]
    domain_dn = _domain_dn(seed["realm"], "DC")
    dns: dict[str, str] = {}
    for person in seed["people"]:
        ou_dn = ",".join(f"OU={part}" for part in reversed([base_ou, *person["ou"].split("/")]))
        dns[person["login"]] = f"CN={person['given_name']} {person['surname']},{ou_dn},{domain_dn}"
    return dns


def _person_dns_openldap(seed: DirectorySeed) -> dict[str, str]:
    base_ou = seed["base_ou"]
    domain_dn = _domain_dn(seed["realm"], "dc")
    dns: dict[str, str] = {}
    for person in seed["people"]:
        ou_dn = ",".join(f"ou={part}" for part in reversed([base_ou, *person["ou"].split("/")]))
        dns[person["login"]] = f"uid={person['login']},{ou_dn},{domain_dn}"
    return dns


def _active_directory_fixture(seed: DirectorySeed) -> DirectoryFixture:
    realm = seed["realm"]
    base_ou = seed["base_ou"]
    svc = seed["service_account"]
    domain_dn = _domain_dn(realm, "DC")
    base_dn = f"OU={base_ou},{domain_dn}"
    bind_dn = f"CN={svc['login']},OU={svc['ou']},{base_dn}"
    ca_pem, fqdn = _read_ca_and_fqdn(
        "samba-ad",
        "/var/lib/samba/private/tls/ca.pem",
        realm,
    )
    people = {p["login"] for p in seed["people"]}
    groups = {g["name"] for g in seed["groups"]}
    return DirectoryFixture(
        dialect="active_directory",
        source=LdapConfig(
            dialect="active_directory",
            mode="ldaps",
            hosts=["localhost"],
            port=int(os.environ.get("SAMBA_LDAPS_HOST_PORT", "6636")),
            base_dn=base_dn,
            bind_dn=bind_dn,
            bind_password_ref=SecretRef("harness-samba-svc"),
            ca_certificate_pem=ca_pem,
        ),
        password=os.environ.get("HARNESS_DIRECTORY_SERVICE_PASSWORD", "Harness-Svc1!"),
        valid_names=[fqdn],
        expected=ExpectedEntry(
            people_logins=frozenset(people),
            group_names=frozenset(groups),
            display_names=_display_names(seed),
            managers=_managers(seed),
        ),
        person_dns=_person_dns_ad(seed),
    )


def _openldap_fixture(seed: DirectorySeed) -> DirectoryFixture:
    realm = seed["realm"]
    base_ou = seed["base_ou"]
    svc = seed["service_account"]
    domain_dn = _domain_dn(realm, "dc")
    base_dn = f"ou={base_ou},{domain_dn}"
    bind_dn = f"uid={svc['login']},ou={svc['ou']},{base_dn}"
    ca_pem, _fqdn = _read_ca_and_fqdn(
        "openldap",
        "/var/lib/harness-tls/ca.pem",
        realm,
    )
    people = {p["login"] for p in seed["people"]}
    groups = {g["name"] for g in seed["groups"]}
    return DirectoryFixture(
        dialect="openldap",
        source=LdapConfig(
            dialect="openldap",
            mode="ldaps",
            hosts=["localhost"],
            port=int(os.environ.get("OPENLDAP_LDAPS_HOST_PORT", "6637")),
            base_dn=base_dn,
            bind_dn=bind_dn,
            bind_password_ref=SecretRef("harness-openldap-svc"),
            ca_certificate_pem=ca_pem,
        ),
        password=os.environ.get("HARNESS_DIRECTORY_SERVICE_PASSWORD", "Harness-Svc1!"),
        # SAN сертификата openldap уже включает localhost (deploy/compose/README.md) —
        # override не нужен.
        valid_names=None,
        expected=ExpectedEntry(
            people_logins=frozenset(people),
            group_names=frozenset(groups),
            display_names=_display_names(seed),
            managers=_managers(seed),
        ),
        person_dns=_person_dns_openldap(seed),
    )


_BUILDERS = {
    "active_directory": _active_directory_fixture,
    "openldap": _openldap_fixture,
}


def _selected_dialects() -> list[str]:
    """Диалекты, против которых гоняется набор.

    Локально (``make harness-up``) доступны оба — по умолчанию оба. В CI
    ``e2e-temporal`` исполняет pytest внутри каждого каталога без Docker CLI
    и ограничивает набор через ``URM_CONTRACT_DIALECTS``.
    Неизвестное имя — ошибка сразу, а не тихий пустой прогон.
    """
    raw = os.environ.get("URM_CONTRACT_DIALECTS")
    if not raw:
        return list(_BUILDERS)
    selected = [name.strip() for name in raw.split(",") if name.strip()]
    unknown = sorted(set(selected) - set(_BUILDERS))
    if unknown or not selected:
        raise ValueError(
            f"URM_CONTRACT_DIALECTS: ожидаются имена из {sorted(_BUILDERS)}, получено {raw!r}"
        )
    return selected


@pytest.fixture(params=_selected_dialects())
def directory(request: pytest.FixtureRequest) -> DirectoryFixture:
    return _BUILDERS[request.param](_seed())


@dataclass(frozen=True)
class OwnedFixtureUser:
    dn: str
    login: str
    external_id: str


@pytest.fixture
def owned_user_factory(
    directory: DirectoryFixture, record_property: Callable[[str, object], None]
) -> Callable[[str, str | None], OwnedFixtureUser]:
    """Direct fixture Add, not managed product creation; retain exact test users."""

    def create(parent_dn: str, password: str | None = None) -> OwnedFixtureUser:
        suffix = uuid4().hex[:12]
        login = f"probe-{suffix}"
        source = directory.source.model_copy(update={"user_parent_dn": parent_dn})
        values = ldap_plugin._LdapUserCreateValues(
            source=source,
            login=login,
            given_name="Probe",
            surname=f"Person{suffix}",
            mail=f"{login}@urm.test",
            password=SecretStr(password) if password else None,
        )
        dn = ldap_plugin._user_dn(source, values)
        record_property("retained_fixture_user_dn_unconfirmed", dn)
        connection = ldap_plugin._bind_sync(
            source, directory.password, valid_names=directory.valid_names
        )
        try:
            add = cast(Callable[..., bool], connection.add)
            assert add(
                dn,
                object_class=list(source.dialect_attributes.user_create_object_classes),
                attributes=ldap_plugin._user_create_attributes(source.dialect_attributes, values),
            )
            assert connection.result["result"] == 0
            identity = "objectGUID" if directory.dialect == "active_directory" else "entryUUID"
            assert connection.search(
                dn, "(objectClass=*)", ldap3.BASE, attributes=[identity], size_limit=2
            )
            response = connection.response
            assert isinstance(response, list)
            assert len(response) == 1
            external_id = decode_identity(response[0]["raw_attributes"], directory.dialect)
            record_property("retained_fixture_user_dn", dn)
            record_property("retained_fixture_user_uuid", external_id)
            return OwnedFixtureUser(dn=dn, login=login, external_id=external_id)
        finally:
            connection.unbind()

    return create

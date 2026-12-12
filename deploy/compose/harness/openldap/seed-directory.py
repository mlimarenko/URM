#!/usr/bin/env python3
"""Сидирование OpenLDAP из единого источника фикстуры каталога.

Тот же harness/directory-seed.json, что у Samba AD-DC: люди, группы,
OU и сервисная учётка. Ходит через ldapi:// от имени rootdn командами
ldapadd/ldapmodify; идемпотентен — существующие записи пропускаются, а
manager у людей доезжает отдельным проходом на уже засеянном томе. Различия
диалектов: в OpenLDAP нет UPN-суффиксов (mail = login@realm), а ppolicy без
дополнительного модуля проверяет длину и историю пароля, но не сложность.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path
from typing import NotRequired, TypedDict

SEED_PATH = Path(os.environ.get("HARNESS_DIR", "/harness")) / "directory-seed.json"
BASE_DN = os.environ["HARNESS_BASE_DN"]
ADMIN_DN = f"cn=admin,{BASE_DN}"
ADMIN_PASSWORD = os.environ["HARNESS_OPENLDAP_ADMIN_PASSWORD"]
LDAPI = ["-H", "ldapi:///", "-x", "-D", ADMIN_DN, "-w", ADMIN_PASSWORD]


class PasswordPolicy(TypedDict):
    complexity: bool
    min_length: int
    history_length: int


class Group(TypedDict):
    name: str
    ou: str
    description: str


class Person(TypedDict):
    login: str
    given_name: str
    surname: str
    ou: str
    department: str
    upn_suffix: str
    groups: list[str]
    manager: NotRequired[str]


class ServiceAccount(TypedDict):
    login: str
    ou: str
    description: str


class Seed(TypedDict):
    realm: str
    netbios: str
    base_ou: str
    upn_suffixes: list[str]
    password_policy: PasswordPolicy
    organizational_units: list[str]
    groups: list[Group]
    people: list[Person]
    service_account: ServiceAccount


def run(*args: str, stdin: str | None = None) -> str:
    result = subprocess.run(
        list(args),
        input=stdin,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        sys.stderr.write(result.stdout)
        sys.stderr.write(result.stderr)
        message = f"seed: команда завершилась с {result.returncode}: {args[0]}"
        raise SystemExit(message)
    return result.stdout


def env_secret(name: str) -> str:
    value = os.environ.get(name, "")
    if not value:
        message = f"seed: переменная {name} обязательна"
        raise SystemExit(message)
    return value


def exists(dn: str) -> bool:
    result = subprocess.run(
        ["ldapsearch", *LDAPI, "-b", dn, "-s", "base", "-LLL", "dn"],
        capture_output=True,
        text=True,
        check=False,
    )
    return result.returncode == 0


def add(dn: str, attributes: dict[str, str | list[str]]) -> None:
    if exists(dn):
        return
    lines = [f"dn: {dn}"]
    for name, value in attributes.items():
        items = value if isinstance(value, list) else [value]
        lines.extend(f"{name}: {item}" for item in items)
    run("ldapadd", *LDAPI, stdin="\n".join(lines) + "\n")


def ou_dn(path: str, base_ou: str) -> str:
    parts = [base_ou, *path.split("/")] if path else [base_ou]
    return ",".join(f"ou={part}" for part in reversed(parts)) + "," + BASE_DN


def ensure_base(realm: str) -> None:
    add(
        BASE_DN,
        {
            "objectClass": ["dcObject", "organization"],
            "dc": realm.split(".")[0],
            "o": f"URM harness {realm}",
        },
    )


def ensure_ous(paths: list[str], base_ou: str) -> None:
    for path in ["", *paths]:
        name = path.split("/")[-1] if path else base_ou
        add(ou_dn(path, base_ou), {"objectClass": "organizationalUnit", "ou": name})


def ensure_attributes(dn: str, attributes: dict[str, str]) -> None:
    """Привести значения атрибутов существующей записи к посеянным.

    ``add()`` пропускает уже существующий DN, поэтому том, поднятый до
    появления новых полей политики, не получил бы их. Наличие значения
    проверяется по целой строке вывода ``ldapsearch``: иначе ``100`` считалось
    бы присутствующим в ``pwdMaxFailure: 1000``. ``replace`` (а не ``add``)
    заодно исправляет устаревшее значение, не падая на существующем атрибуте
    (``typeOrValueExists``/``constraintViolation``), и потому идемпотентен."""
    current = run("ldapsearch", *LDAPI, "-b", dn, "-s", "base", "-LLL", *attributes)
    current_lines = {line.strip() for line in current.splitlines()}
    missing = {
        name: value
        for name, value in attributes.items()
        if f"{name}: {value}" not in current_lines
    }
    if not missing:
        return
    ldif = f"dn: {dn}\nchangetype: modify\n" + "".join(
        f"replace: {name}\n{name}: {value}\n-\n" for name, value in missing.items()
    )
    run("ldapmodify", *LDAPI, stdin=ldif)


def ensure_policy(policy: PasswordPolicy) -> None:
    add(
        f"ou=Policies,{BASE_DN}",
        {"objectClass": "organizationalUnit", "ou": "Policies"},
    )
    dn = f"cn=default,ou=Policies,{BASE_DN}"
    attributes: dict[str, str | list[str]] = {
        "objectClass": ["pwdPolicy", "organizationalRole"],
        "cn": "default",
        "pwdAttribute": "userPassword",
        "pwdCheckQuality": "2",
        "pwdMinLength": str(policy["min_length"]),
        "pwdInHistory": str(policy["history_length"]),
        "pwdMinAge": "0",
        "pwdMaxAge": "0",
        # Административное выключение учётки (directory.disable_user) — это
        # запись pwdAccountLockedTime; ppolicy применяет её только при
        # pwdLockout: TRUE, иначе write был бы молчаливым no-op. pwdMaxFailure
        # намеренно высок (административная блокировка не должна наступать от
        # нескольких неудачных bind'ов тестов), pwdLockoutDuration=0 —
        # блокировка держится, пока её не снимут (directory.enable_user).
        "pwdLockout": "TRUE",
        "pwdMaxFailure": "100",
        "pwdLockoutDuration": "0",
    }
    add(dn, attributes)
    ensure_attributes(dn, {name: value for name, value in attributes.items() if isinstance(value, str)})


def person_dn(person: Person, base_ou: str) -> str:
    return f"uid={person['login']},{ou_dn(person['ou'], base_ou)}"


def ensure_people(
    people: list[Person],
    base_ou: str,
    realm: str,
    password: str,
) -> None:
    for person in people:
        add(
            person_dn(person, base_ou),
            {
                "objectClass": ["inetOrgPerson", "organizationalPerson", "person"],
                "uid": person["login"],
                "cn": f"{person['given_name']} {person['surname']}",
                "givenName": person["given_name"],
                "sn": person["surname"],
                "mail": f"{person['login']}@{realm}",
                "departmentNumber": person["department"],
                "userPassword": password,
            },
        )


def ensure_groups(groups: list[Group], people: list[Person], base_ou: str) -> None:
    members: dict[str, list[str]] = {group["name"]: [] for group in groups}
    for person in people:
        for name in person["groups"]:
            members[name].append(person_dn(person, base_ou))
    for group in groups:
        dn = f"cn={group['name']},{ou_dn(group['ou'], base_ou)}"
        if not members[group["name"]]:
            message = (
                f"seed: у группы {group['name']} нет членов, "
                "groupOfNames требует хотя бы одного"
            )
            raise SystemExit(message)
        add(
            dn,
            {
                "objectClass": "groupOfNames",
                "cn": group["name"],
                "description": group["description"],
                "member": members[group["name"]],
            },
        )
        current = run("ldapsearch", *LDAPI, "-b", dn, "-s", "base", "-LLL", "member")
        missing = [m for m in members[group["name"]] if f"member: {m}" not in current]
        if missing:
            ldif = f"dn: {dn}\nchangetype: modify\nadd: member\n" + "".join(
                f"member: {m}\n" for m in missing
            )
            run("ldapmodify", *LDAPI, stdin=ldif)


def ensure_managers(people: list[Person], base_ou: str) -> None:
    """Проставляет manager (DN руководителя) идемпотентно.

    Люди создаются без manager, поэтому на уже засеянном томе атрибут
    доезжает только этим проходом; на свежем — тем же. Логин руководителя
    обязан быть в сидах: иначе ссылка вела бы на человека вне фикстуры.
    """
    by_login = {person["login"]: person for person in people}
    for person in people:
        manager_login = person.get("manager")
        if not manager_login:
            continue
        if manager_login not in by_login:
            message = (
                f"seed: у {person['login']} manager={manager_login}, "
                "но такого человека нет в сидах"
            )
            raise SystemExit(message)
        dn = person_dn(person, base_ou)
        manager_dn = person_dn(by_login[manager_login], base_ou)
        current = run("ldapsearch", *LDAPI, "-b", dn, "-s", "base", "-LLL", "manager")
        if f"manager: {manager_dn}" in current:
            continue
        ldif = (
            f"dn: {dn}\nchangetype: modify\n"
            f"replace: manager\nmanager: {manager_dn}\n"
        )
        run("ldapmodify", *LDAPI, stdin=ldif)


def ensure_service_account(
    account: ServiceAccount,
    base_ou: str,
    password: str,
) -> None:
    add(
        f"uid={account['login']},{ou_dn(account['ou'], base_ou)}",
        {
            "objectClass": ["account", "simpleSecurityObject"],
            "uid": account["login"],
            "description": account["description"],
            "userPassword": password,
        },
    )


def main() -> None:
    seed: Seed = json.loads(SEED_PATH.read_text(encoding="utf-8"))
    base_ou = seed["base_ou"]
    people_password = env_secret("HARNESS_DIRECTORY_USER_PASSWORD")
    service_password = env_secret("HARNESS_DIRECTORY_SERVICE_PASSWORD")

    ensure_base(seed["realm"])
    ensure_ous(seed["organizational_units"], base_ou)
    ensure_policy(seed["password_policy"])
    ensure_people(seed["people"], base_ou, seed["realm"], people_password)
    ensure_groups(seed["groups"], seed["people"], base_ou)
    ensure_managers(seed["people"], base_ou)
    ensure_service_account(seed["service_account"], base_ou, service_password)
    print(
        f"seed: {len(seed['people'])} people, {len(seed['groups'])} groups, "
        f"{len(seed['organizational_units']) + 1} OUs under ou={base_ou},{BASE_DN}",
    )


if __name__ == "__main__":
    main()

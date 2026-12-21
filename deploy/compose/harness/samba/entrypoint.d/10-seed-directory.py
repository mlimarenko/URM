#!/usr/bin/env python3
"""Сидирование Samba AD-DC из единого источника фикстуры каталога.

Запускается образом smblds из /entrypoint.d до старта демона samba, поэтому
работает офлайн через samba-tool/ldbmodify прямо по sam.ldb. Идемпотентен:
каждый объект создаётся только если его ещё нет, чтобы рестарт контейнера с
сохранившимся томом не падал и не плодил дубли. Атрибут manager у людей
доезжает отдельным проходом — на уже засеянном томе тоже.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path
from typing import NotRequired, TypedDict

SEED_PATH = Path(os.environ.get("HARNESS_DIR", "/harness")) / "directory-seed.json"
SAM_DB = "/var/lib/samba/private/sam.ldb"


class PasswordPolicy(TypedDict):
    complexity: bool
    min_length: int
    history_length: int
    #: Порог блокировки по неудачным bind'ам. Без него ``lockoutTime`` на
    #: стенде недостижим, и контракт «снятие блокировки + идемпотентность»
    #: (URM-104) недоказуем. У OpenLDAP порог свой (``pwdMaxFailure``): там
    #: блокировка административная, и счётчик неудач его не подменяет.
    account_lockout_threshold: int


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


def run(*args: str, stdin: str | None = None, password: str | None = None) -> str:
    # Без управляющего терминала getpass читает пароль и подтверждение из stdin.
    result = subprocess.run(
        list(args),
        input=stdin if password is None else f"{password}\n{password}\n",
        start_new_session=password is not None,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        if password is not None:
            raise SystemExit(f"seed: samba-tool user create: код {result.returncode}")
        sys.stderr.write(result.stdout)
        sys.stderr.write(result.stderr)
        message = f"seed: команда завершилась с {result.returncode}: {' '.join(args)}"
        raise SystemExit(message)
    return result.stdout


def env_secret(name: str) -> str:
    value = os.environ.get(name, "")
    if not value:
        message = f"seed: переменная {name} обязательна"
        raise SystemExit(message)
    return value


def base_dn(realm: str) -> str:
    return ",".join(f"DC={part}" for part in realm.lower().split("."))


def ou_dn(path: str, base_ou: str, domain_dn: str) -> str:
    parts = [base_ou, *path.split("/")] if path else [base_ou]
    return ",".join(f"OU={part}" for part in reversed(parts)) + "," + domain_dn


def ou_relative(path: str, base_ou: str) -> str:
    parts = [base_ou, *path.split("/")] if path else [base_ou]
    return ",".join(f"OU={part}" for part in reversed(parts))


def ensure_password_policy(policy: PasswordPolicy) -> None:
    run(
        "samba-tool",
        "domain",
        "passwordsettings",
        "set",
        f"--complexity={'on' if policy['complexity'] else 'off'}",
        f"--min-pwd-length={policy['min_length']}",
        f"--history-length={policy['history_length']}",
        f"--account-lockout-threshold={policy['account_lockout_threshold']}",
        "--min-pwd-age=0",
        "--max-pwd-age=0",
    )


def ensure_old_password_period_zero() -> None:
    """Прежний пароль перестаёт пускать сразу после смены.

    Samba держит старый пароль рабочим ``old password allowed period`` минут
    (по умолчанию 60), поэтому контракт URM-95 «после ``set_password`` входит
    только новое значение» на стенде иначе недоказуем: пробный bind старым
    паролем проходил бы ещё час. Параметр пишется в ``smb.conf`` до старта
    демона (тот же том и приём, что у образа для ``server services``)."""
    conf = Path("/etc/samba/smb.conf")
    text = conf.read_text(encoding="utf-8")
    if "old password allowed period" in text:
        return
    conf.write_text(
        text.replace("[global]\n", "[global]\n\told password allowed period = 0\n", 1),
        encoding="utf-8",
    )


def ensure_upn_suffixes(suffixes: list[str], domain_dn: str) -> None:
    partitions = f"CN=Partitions,CN=Configuration,{domain_dn}"
    current = run(
        "ldbsearch",
        "-H",
        SAM_DB,
        "-b",
        partitions,
        "-s",
        "base",
        "uPNSuffixes",
    )
    for suffix in suffixes:
        if f"uPNSuffixes: {suffix}" in current:
            continue
        ldif = (
            f"dn: {partitions}\nchangetype: modify\n"
            f"add: uPNSuffixes\nuPNSuffixes: {suffix}\n"
        )
        run("ldbmodify", "-H", SAM_DB, stdin=ldif)


def listed(*args: str) -> set[str]:
    """Имена из вывода samba-tool … list — построчно: имена OU содержат пробелы."""
    return {line.strip() for line in run(*args).splitlines() if line.strip()}


def ensure_ous(paths: list[str], base_ou: str, domain_dn: str) -> None:
    existing = listed("samba-tool", "ou", "list", "--full-dn")
    for path in ["", *paths]:
        dn = ou_dn(path, base_ou, domain_dn)
        if dn not in existing:
            run("samba-tool", "ou", "create", dn)


def ensure_groups(groups: list[Group], base_ou: str) -> None:
    existing = listed("samba-tool", "group", "list")
    for group in groups:
        if group["name"] in existing:
            continue
        run(
            "samba-tool",
            "group",
            "add",
            group["name"],
            f"--groupou={ou_relative(group['ou'], base_ou)}",
            f"--description={group['description']}",
        )


def set_upn(login: str, upn: str) -> None:
    shown = run("samba-tool", "user", "show", login, "--attributes=userPrincipalName")
    if f"userPrincipalName: {upn}" in shown:
        return
    dn = next(
        line.split(": ", 1)[1] for line in shown.splitlines() if line.startswith("dn: ")
    )
    ldif = (
        f"dn: {dn}\nchangetype: modify\n"
        f"replace: userPrincipalName\nuserPrincipalName: {upn}\n"
    )
    run("ldbmodify", "-H", SAM_DB, stdin=ldif)


def set_manager(login: str, manager_dn: str) -> None:
    """Идемпотентно проставляет manager на записи пользователя.

    DN пользователя достаётся из вывода ``samba-tool user show`` — как в
    ``set_upn``: у ``samba-tool user create`` нет ``--manager``, поэтому
    атрибут пишется через ``ldbmodify``.
    """
    shown = run("samba-tool", "user", "show", login, "--attributes=manager")
    if f"manager: {manager_dn}" in shown:
        return
    dn = next(
        line.split(": ", 1)[1] for line in shown.splitlines() if line.startswith("dn: ")
    )
    ldif = (
        f"dn: {dn}\nchangetype: modify\n"
        f"replace: manager\nmanager: {manager_dn}\n"
    )
    run("ldbmodify", "-H", SAM_DB, stdin=ldif)


def user_dn(login: str) -> str:
    shown = run("samba-tool", "user", "show", login, "--attributes=dn")
    return next(
        line.split(": ", 1)[1] for line in shown.splitlines() if line.startswith("dn: ")
    )


def ensure_managers(people: list[Person]) -> None:
    """Проставляет manager (DN руководителя) из логина в сидах.

    Логин руководителя обязан быть среди людей фикстуры: иначе ссылка вела бы
    на человека вне её. На уже засеянном томе атрибут доезжает этим проходом.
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
        set_manager(person["login"], user_dn(manager_login))


def ensure_people(
    people: list[Person],
    base_ou: str,
    realm: str,
    password: str,
) -> None:
    existing = listed("samba-tool", "user", "list")
    for person in people:
        login = person["login"]
        if login not in existing:
            run(
                "samba-tool",
                "user",
                "create",
                login,
                f"--userou={ou_relative(person['ou'], base_ou)}",
                f"--given-name={person['given_name']}",
                f"--surname={person['surname']}",
                f"--department={person['department']}",
                f"--mail-address={login}@{realm}",
                password=password,
            )
            run("samba-tool", "user", "setexpiry", login, "--noexpiry")
        set_upn(login, f"{login}@{person['upn_suffix']}")
        for group in person["groups"]:
            if login not in listed("samba-tool", "group", "listmembers", group):
                run("samba-tool", "group", "addmembers", group, login)


def ensure_service_account(
    account: ServiceAccount,
    base_ou: str,
    domain_dn: str,
    password: str,
) -> None:
    login = account["login"]
    if login not in listed("samba-tool", "user", "list"):
        run(
            "samba-tool",
            "user",
            "create",
            login,
            f"--userou={ou_relative(account['ou'], base_ou)}",
            f"--description={account['description']}",
            password=password,
        )
        run("samba-tool", "user", "setexpiry", login, "--noexpiry")
    shown = run("samba-tool", "user", "show", login, "--attributes=objectSid")
    sid = next(
        line.split(": ", 1)[1]
        for line in shown.splitlines()
        if line.startswith("objectSid: ")
    )
    delegated = ou_dn("", base_ou, domain_dn)
    if sid not in run("samba-tool", "dsacl", "get", f"--objectdn={delegated}"):
        # Полный доступ, наследуемый на всё поддерево базовой OU, и ничего вне её:
        # то самое делегирование «на базовую OU», которое даёт пилотный клиент.
        run(
            "samba-tool",
            "dsacl",
            "set",
            f"--objectdn={delegated}",
            f"--sddl=(A;CI;GA;;;{sid})",
        )


def main() -> None:
    seed: Seed = json.loads(SEED_PATH.read_text(encoding="utf-8"))
    realm = seed["realm"]
    domain_dn = base_dn(realm)
    base_ou = seed["base_ou"]
    people_password = env_secret("HARNESS_DIRECTORY_USER_PASSWORD")
    service_password = env_secret("HARNESS_DIRECTORY_SERVICE_PASSWORD")

    ensure_password_policy(seed["password_policy"])
    ensure_old_password_period_zero()
    ensure_upn_suffixes(seed["upn_suffixes"], domain_dn)
    ensure_ous(seed["organizational_units"], base_ou, domain_dn)
    ensure_groups(seed["groups"], base_ou)
    ensure_people(seed["people"], base_ou, realm, people_password)
    ensure_managers(seed["people"])
    ensure_service_account(
        seed["service_account"],
        base_ou,
        domain_dn,
        service_password,
    )
    print(
        f"seed: {len(seed['people'])} people, {len(seed['groups'])} groups, "
        f"{len(seed['organizational_units']) + 1} OUs under OU={base_ou},{domain_dn}",
    )


if __name__ == "__main__":
    main()

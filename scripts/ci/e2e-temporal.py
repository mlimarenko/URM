#!/usr/bin/env python3
"""Клиент `make e2e-temporal`: гоняет сквозной прогон шаблона через API.

Живёт в контейнере сети compose (harness-tools), потому что вход в api — OIDC
authorization-code: api уводит на issuer по сетевому имени `keycloak`, а
callback приходит на `api:8080`. С хоста эти имена не разрешаются, поэтому
клиент — не curl на хосте, а тот же одноразовый контейнер стенда, что у
`make harness-up`.

Две фазы, между ними оркестратор `scripts/ci/e2e-temporal.sh` убивает и
возвращает воркер:

- ``setup``  — вход через Keycloak, секрет, источник, опубликованный шаблон,
  source sync, разрешение ID реестра, запуск опубликованного процесса и
  ожидание, что шаг ``hold`` уже ``running``;
- ``assert`` — ожидание терминального исхода, проверка отсутствия дублей шагов
  и отсутствия значения секрета в истории.

Стандартная библиотека: образ harness-tools ставит только её.
"""

from __future__ import annotations

import html
import http.cookiejar
import json
import os
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from http import HTTPStatus
from typing import NoReturn, cast
from uuid import UUID

API = os.environ["E2E_API_BASE"].rstrip("/")
KEYCLOAK = os.environ["E2E_KEYCLOAK_BASE"].rstrip("/")
OIDC_USER = os.environ["E2E_OIDC_USER"]
OIDC_PASSWORD = os.environ["E2E_OIDC_PASSWORD"]
#: Значение секрета источника. Оно не должно встретиться в истории шагов.
BIND_PASSWORD = os.environ["E2E_LDAP_BIND_PASSWORD"]
USER_DN = os.environ["E2E_USER_DN"]
GROUP_DN = os.environ["E2E_GROUP_DN"]
CA_PEM_PATH = os.environ.get("E2E_CA_PEM_PATH", "/state/ca.pem")
#: Админский пароль Stalwart: им же подписывается секрет источника
#: ``mail.stalwart``, который заводит onboarding-прогон.
STALWART_ADMIN_PASSWORD = os.environ["HARNESS_STALWART_ADMIN_PASSWORD"]
#: Адрес Mailpit-приёмника: письмо с учётными данными обязано до него дойти.
MAILPIT_URL = os.environ.get("HARNESS_MAILPIT_URL", "https://mailpit:8025").rstrip("/")
if urllib.parse.urlsplit(MAILPIT_URL).scheme != "https":
    raise ValueError("HARNESS_MAILPIT_URL must use HTTPS")
#: Получатель письма с учётными данными (``notify_email`` формы onboarding).
MANAGER_EMAIL = os.environ["E2E_MANAGER_EMAIL"]
#: Логин синтетической учётки: тело письма обязано его называть.
SYNTHETIC_LOGIN = os.environ["E2E_SYNTHETIC_LOGIN"]

SECRET_NAME = "e2e-temporal-bind"
SOURCE_NAME = "e2e-temporal-samba"
TEMPLATE_NAME = "e2e-temporal"
MAIL_SOURCE_NAME = "e2e-temporal-stalwart"
NOTIFY_SOURCE_NAME = "e2e-temporal-mailpit"
STALWART_ADMIN_SECRET = "e2e-temporal-stalwart-admin"
STALWART_URL = os.environ.get("E2E_STALWART_URL", "http://stalwart:8080").rstrip("/")
MAIL_DOMAIN = os.environ.get("E2E_MAIL_DOMAIN", "urm.qa")
CONFIRM_TIMEOUT_SECONDS = 60
TERMINAL_TIMEOUT_SECONDS = 420
#: SMTP sink receipt deadline, retained for the explicit final notification node.
TERMINAL_NOTIFICATION_TIMEOUT_SECONDS = 180
MAX_INVENTORY_OFFSET = 10000

#: Путь флага внутри воркера. Шаг держится, пока оркестратор его не создаст.
FLAG_PATH = "/tmp/e2e-hold.flag"

_JAR = http.cookiejar.CookieJar()
_OPENER = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(_JAR))


def _fail(message: str) -> NoReturn:
    print(f"FAIL: {message}")
    sys.exit(1)


def _api(method: str, path: str, body: object | None = None, *, missing_ok: bool = False) -> object:
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(
        API + path,
        data=data,
        method=method,
        headers={"Content-Type": "application/json"},
    )
    try:
        with _OPENER.open(request) as response:
            payload = response.read()
            return json.loads(payload) if payload else None
    except urllib.error.HTTPError as error:
        if missing_ok and error.code == HTTPStatus.NOT_FOUND:
            return None
        # API error bodies can echo secret-bearing inputs; report status only.
        _fail(f"{method} {path} -> {error.code}")
    raise AssertionError("unreachable")


def login() -> None:
    """OIDC authorization-code через форму Keycloak, как это делает браузер."""
    with _OPENER.open(API + "/api/auth/login") as page:
        markup = page.read().decode()
    match = re.search(r'action="([^"]+)"', markup)
    if match is None:
        _fail("на странице входа Keycloak нет формы")
    action = html.unescape(match.group(1))
    if action.startswith("/"):
        action = KEYCLOAK + action
    form = urllib.parse.urlencode(
        {"username": OIDC_USER, "password": OIDC_PASSWORD, "credentialId": ""}
    ).encode()
    try:
        _OPENER.open(urllib.request.Request(action, data=form))
    except urllib.error.HTTPError as error:
        _fail(f"вход не удался: HTTP {error.code}")
    me = _api("GET", "/api/auth/me")
    if not isinstance(me, dict):
        _fail("/api/auth/me вернул не объект")


def graph() -> dict[str, object]:
    return {
        "schema_version": 1,
        "launch_form": {
            "kind": "inline",
            "schema": {
                "type": "object",
                "title": "Temporal launch",
                "properties": {
                    key: {"type": "string", "title": title}
                    for key, title in (
                        ("person_id", "Person ID"),
                        ("account_id", "Account ID"),
                        ("group_id", "Group ID"),
                        ("notify_source", "SMTP sink source"),
                    )
                },
                "required": ["person_id", "account_id", "group_id", "notify_source"],
                "additionalProperties": False,
            },
        },
        "start": "hold",
        "nodes": [
            {
                "id": "hold",
                "name": "Дождаться контрольного сигнала",
                "type": "action",
                "action": "e2e.wait_for_flag",
                "inputs": {"flag": FLAG_PATH, "timeout_seconds": 600},
                # Убитый воркер Temporal обнаруживает по start_to_close_timeout
                # (5 мин) и повторяет activity с тем же node_id и phase. Без retry
                # узел без явного retry — maximum_attempts=1, и убийство
                # воркера сделало бы прогон failed, а не проверкой.
                "retry": {"attempts": 3},
            },
            {
                "id": "grant",
                "name": "Выдать тестовую группу доступа",
                "type": "action",
                "action": "access.grant",
                "inputs": {
                    "person_id": "{{ form.person_id }}",
                    "account_id": "{{ form.account_id }}",
                    "group_id": "{{ form.group_id }}",
                    "expires_at": None,
                    "notice_policy": {"stages": []},
                },
            },
            {
                "id": "notify",
                "name": "Подтвердить завершение письмом в SMTP sink",
                "type": "action",
                "action": "notify.send_message",
                "inputs": {
                    "source": "{{ form.notify_source }}",
                    "to": MANAGER_EMAIL,
                    "subject": "E2E run succeeded",
                    "body": f"The process completed for {SYNTHETIC_LOGIN}.",
                },
            },
        ],
        "edges": [
            {"from": "hold", "to": "grant"},
            {"from": "grant", "to": "notify"},
            {"from": "notify", "to": None},
        ],
    }


def _object(value: object) -> dict[str, object]:
    """Validate an API object before reading fixture identity or journal fields."""
    if not isinstance(value, dict) or not all(isinstance(key, str) for key in value):
        _fail("API response is not an object")
    return cast("dict[str, object]", value)


def _objects(value: object) -> list[dict[str, object]]:
    if not isinstance(value, list):
        _fail("API response is not an object list")
    return [_object(item) for item in value]


def _pages(path: str) -> list[dict[str, object]]:
    """Read every inventory page, including a 2000-row fixture; API limit is 100."""
    items: list[dict[str, object]] = []
    offset = 0
    while offset <= MAX_INVENTORY_OFFSET:
        page = _object(_api("GET", f"{path}{'&' if '?' in path else '?'}limit=100&offset={offset}"))
        batch = _objects(page["items"])
        total = page["total"]
        if not isinstance(total, int) or isinstance(total, bool) or total < 0:
            _fail("invalid inventory total")
        items.extend(batch)
        offset += len(batch)
        if offset >= total:
            return items
        if not batch:
            _fail("inventory pagination ended before total")
    _fail("inventory exceeds API pagination boundary")
    raise AssertionError("unreachable")


def _id(row: dict[str, object]) -> str:
    value = row["id"]
    if not isinstance(value, str):
        _fail("inventory ID is not a string")
    try:
        UUID(str(value))
    except ValueError:
        _fail("inventory ID is not a UUID")
    return str(value)


def _is_dn(value: object, expected: str) -> bool:
    """Личность в каталоге — ``external_id``, а DN лежит в ``locator_dn``."""
    return isinstance(value, str) and value.casefold() == expected.casefold()


def synced_targets() -> dict[str, str] | None:
    """Resolve one exact account/group from authoritative synced source inventory."""
    source = _object(_api("GET", f"/api/sources/{SOURCE_NAME}"))
    source_id = _id(source)
    groups = _pages(f"/api/sources/{SOURCE_NAME}/groups")
    matching_groups = [row for row in groups if _is_dn(row.get("locator_dn"), GROUP_DN)]
    accounts: list[tuple[str, str]] = []
    for person in _pages(f"/api/people?source_id={source_id}"):
        detail = _object(_api("GET", f"/api/people/{_id(person)}"))
        for account in _objects(detail["accounts"]):
            if (
                account["source_id"] == source_id
                and account["absent_since"] is None
                and _is_dn(account.get("locator_dn"), USER_DN)
            ):
                accounts.append((_id(detail), _id(account)))
    if len(accounts) > 1 or len(matching_groups) > 1:
        _fail("ambiguous synced fixture account/group")
    if not accounts or not matching_groups:
        return None
    # Форма запуска объявляет ``notify_source`` полем источника: значение —
    # идентичность источника, а не его имя (``form_schema::source_kind_constraints``).
    notify_source = _object(_api("GET", f"/api/sources/{NOTIFY_SOURCE_NAME}"))
    return {
        "person_id": accounts[0][0],
        "account_id": accounts[0][1],
        "group_id": _id(matching_groups[0]),
        "notify_source": _id(notify_source),
    }


def upsert_source(name: str, kind: str, config: dict[str, object]) -> None:
    """Создать источник или переписать его конфигурацию — идемпотентно."""
    payload = {"name": name, "kind": kind, "config": config}
    if _api("GET", f"/api/sources/{name}", missing_ok=True) is None:
        _api("POST", "/api/sources", payload)
    else:
        _api("PUT", f"/api/sources/{name}", payload)


def seed() -> None:
    """Seed isolated sources and request their authoritative inventory sync."""
    # Содержимое CA приходит переменной окружения: под DinD клиентский контейнер
    # не видит файловую систему сборочного контейнера, и bind-mount каталога с
    # ca.pem даёт пустой /state. Путь остаётся запасным для ручного прогона.
    ca_pem = os.environ.get("E2E_CA_PEM", "")
    if not ca_pem:
        with open(CA_PEM_PATH, encoding="utf-8") as ca_file:
            ca_pem = ca_file.read()
    secrets = _objects(_api("GET", "/api/secrets"))
    secret_names = {item["name"] for item in secrets}
    for name, value in (
        (SECRET_NAME, BIND_PASSWORD),
        (STALWART_ADMIN_SECRET, STALWART_ADMIN_PASSWORD),
    ):
        if name not in secret_names:
            _api("POST", "/api/secrets", {"name": name, "value": value})
    upsert_source(
        SOURCE_NAME,
        "directory.ldap",
        {
            "dialect": "active_directory",
            "mode": "ldaps",
            "hosts": ["samba-ad.urm.test"],
            "port": 636,
            "base_dn": "OU=URM,DC=urm,DC=test",
            "bind_dn": "CN=Administrator,CN=Users,DC=urm,DC=test",
            "bind_password_ref": SECRET_NAME,
            "ca_certificate_pem": ca_pem,
            "allow_writes": True,
        },
    )
    # Почтовый транспорт стенда: ``mail.stalwart`` администрирует ящики
    # каталога через admin JMAP API, ``notify.smtp`` шлёт письмо onboarding'а в
    # Mailpit. Обе формы запуска (onboarding/offboarding) ссылаются на эти
    # источники как ``mail_source``/``notify_source``.
    upsert_source(
        MAIL_SOURCE_NAME,
        "mail.stalwart",
        {
            "base_url": STALWART_URL,
            "admin_username": "admin",
            "admin_password_ref": STALWART_ADMIN_SECRET,
            # Открытый http внутри сети compose — только лабораторный стенд.
            "allow_insecure_http": True,
        },
    )
    upsert_source(
        NOTIFY_SOURCE_NAME,
        "notify.smtp",
        {
            "hosts": ["mailpit"],
            "port": 1025,
            "mode": "plain",
            "from_address": f"no-reply@{MAIL_DOMAIN}",
        },
    )
    _api("POST", f"/api/sources/{SOURCE_NAME}/sync")


def _resource_revision(resource: object) -> int:
    revision = _object(resource).get("revision")
    if type(revision) is not int or revision < 1:
        raise ValueError("current template must carry a positive revision")
    return revision


def publish_graph() -> int:
    """Publication pins the installed action catalog; the fixture supplies no pin."""
    graph_payload = graph()
    resource = f"/api/templates/{TEMPLATE_NAME}"
    current = _api("GET", resource, missing_ok=True)
    if current is not None:
        draft = _api(
            "PUT",
            resource,
            {"body": graph_payload, "expected_revision": _resource_revision(current)},
        )
    else:
        draft = _api("POST", "/api/templates", {"name": TEMPLATE_NAME, "body": graph_payload})
    published = _object(
        _api("POST", f"{resource}/publish", {"expected_revision": _resource_revision(draft)})
    )
    if published.get("published") is not True:
        raise ValueError("template publication did not install execution pins")
    return _resource_revision(published)


def runs() -> list[dict[str, object]]:
    payload = _object(_api("GET", "/api/runs?workflow_type=urm.run-template&limit=50"))
    items = _objects(payload["items"])
    return [
        item for item in items if item["template_name"] == TEMPLATE_NAME and not item["is_dry_run"]
    ]


def _latest_run_id() -> str:
    items = runs()
    if not items:
        _fail("прогон шаблона не появился")
    return str(items[0]["id"])


def _is_step(step: dict[str, object], node_id: str, phase: str = "execution") -> bool:
    """Шаг канонического журнала опознан по opaque ``node_id`` и фазе.

    ``name`` — только отображаемая подпись (имя действия узла, например
    ``e2e.wait_for_flag``), а не исторический ``<template>:<node_id>``.
    Идентичность задаёт ``node_id`` из графа; фаза отделяет компенсацию.
    """
    return step.get("node_id") == node_id and step.get("phase") == phase


def setup() -> None:
    login()
    seed()
    deadline = time.monotonic() + CONFIRM_TIMEOUT_SECONDS
    while time.monotonic() < deadline:
        targets = synced_targets()
        if targets is not None:
            break
        time.sleep(2)
    else:
        _fail("source sync did not expose the exact fixture account/group")
    # Only synchronized authoritative IDs reach process creation and launch.
    expected_revision = publish_graph()
    _api(
        "POST",
        f"/api/templates/{TEMPLATE_NAME}/run",
        {"expected_revision": expected_revision, "variables": targets},
    )
    deadline = time.monotonic() + CONFIRM_TIMEOUT_SECONDS
    while time.monotonic() < deadline:
        items = runs()
        for item in items:
            detail = _object(_api("GET", f"/api/runs/{item['id']}"))
            steps = _objects(detail["steps"])
            if any(_is_step(step, "hold") and step["status"] == "running" for step in steps):
                print(f"RUN_ID={item['id']}")
                print("OK: шаг hold выполняется, воркер можно убивать")
                return
        time.sleep(2)
    _fail("шаг hold не дошёл до running")


def assert_run() -> None:
    login()
    deadline = time.monotonic() + TERMINAL_TIMEOUT_SECONDS
    run_id = _latest_run_id()
    detail: dict[str, object] = {}
    while time.monotonic() < deadline:
        detail = _object(_api("GET", f"/api/runs/{run_id}"))
        status = _object(detail["run"])["status"]
        if status in ("succeeded", "failed", "canceled"):
            break
        time.sleep(3)
    else:
        _fail(f"прогон не завершился за {TERMINAL_TIMEOUT_SECONDS} с")

    run = _object(detail["run"])
    if run["status"] != "succeeded":
        _fail(f"прогон {run_id} в состоянии {run['status']}")
    steps = _objects(detail["steps"])
    # Один узел графа — один исполняющий шаг: опознаём по ``node_id``, а не по
    # отображаемой подписи (``name`` = имя действия). Компенсаций у прогона нет.
    executions = [step for step in steps if step["phase"] == "execution"]
    node_ids = sorted(str(step["node_id"]) for step in executions)
    if node_ids != ["grant", "hold", "notify"]:
        _fail(f"история шагов не совпала (потери или дубли): {node_ids}")
    if len({step["node_id"] for step in steps}) != len(steps):
        _fail(f"в истории дубли узлов шагов: {[step['node_id'] for step in steps]}")
    grant = next(step for step in steps if _is_step(step, "grant"))
    if grant["status"] != "succeeded":
        _fail(f"шаг grant не succeeded: {grant['status']}")
    receipt = _object(grant["outputs"])
    if receipt.get("action") != "access.grant" or receipt.get("command_state") != "complete":
        _fail("grant step has no complete managed-access command receipt")
    if not receipt.get("grant_ids"):
        _fail("grant step has no authoritative grant identity")
    notification = next(step for step in steps if _is_step(step, "notify"))
    if notification["status"] != "succeeded":
        _fail(f"шаг notify не succeeded: {notification['status']}")
    serialized = json.dumps(detail, ensure_ascii=False)
    if BIND_PASSWORD in serialized:
        _fail("значение секрета попало в историю шагов")
    print("OK: прогон succeeded, шаги hold+grant+notify без потерь и дублей")
    print("OK: значения секрета нет в истории шагов")


def revision() -> None:
    """Печатает ``GET /version``: ревизию рантайма кладут в артефакт джобы."""
    print(json.dumps(_api("GET", "/version"), ensure_ascii=False, sort_keys=True))


def assert_mail() -> None:
    """Письмо onboarding'а с учётными данными дошло до Mailpit.

    Синтетический ящик-получатель называет ``E2E_MANAGER_EMAIL``: тот же
    ``manager_email`` подставляет форма запуска в браузерной фазе.
    """
    with urllib.request.urlopen(f"{MAILPIT_URL}/api/v1/messages", timeout=30) as response:
        payload = json.loads(response.read())
    messages = payload.get("messages", [])
    received = [
        message
        for message in messages
        if any(recipient.get("Address") == MANAGER_EMAIL for recipient in message.get("To", []))
        and "Account credentials" in (message.get("Subject") or "")
    ]
    if not received:
        _fail(
            f"Mailpit не получил письмо с учётными данными на {MANAGER_EMAIL} "
            f"(всего писем: {len(messages)})"
        )
    message_id = received[0].get("ID")
    with urllib.request.urlopen(
        f"{MAILPIT_URL}/api/v1/message/{message_id}", timeout=30
    ) as response:
        detail = json.loads(response.read())
    body = f"{detail.get('Text') or ''}\n{detail.get('HTML') or ''}"
    if SYNTHETIC_LOGIN not in body:
        _fail(f"в письме на {MANAGER_EMAIL} нет логина {SYNTHETIC_LOGIN}")
    print(f"OK: Mailpit получил письмо с логином {SYNTHETIC_LOGIN} на {MANAGER_EMAIL}")

    # The final notify.send_message node must produce the same sink receipt,
    # not a removed top-level notification rule or a second delivery path.
    deadline = time.monotonic() + TERMINAL_NOTIFICATION_TIMEOUT_SECONDS
    terminal_received: list[dict[str, object]] = []
    terminal_messages: list[dict[str, object]] = []
    while time.monotonic() < deadline:
        with urllib.request.urlopen(f"{MAILPIT_URL}/api/v1/messages", timeout=30) as response:
            terminal_messages = json.loads(response.read()).get("messages", [])
        terminal_received = [
            message
            for message in terminal_messages
            if any(
                recipient.get("Address") == MANAGER_EMAIL
                for recipient in _objects(message.get("To", []))
            )
            and "E2E run succeeded" in str(message.get("Subject") or "")
        ]
        if terminal_received:
            break
        time.sleep(3)
    if not terminal_received:
        _fail(
            f"Mailpit не получил терминальное уведомление процесса на {MANAGER_EMAIL} "
            f"за {TERMINAL_NOTIFICATION_TIMEOUT_SECONDS} с "
            f"(всего писем: {len(terminal_messages)})"
        )
    terminal_id = terminal_received[0].get("ID")
    with urllib.request.urlopen(
        f"{MAILPIT_URL}/api/v1/message/{terminal_id}", timeout=30
    ) as response:
        terminal_detail = json.loads(response.read())
    terminal_body = f"{terminal_detail.get('Text') or ''}\n{terminal_detail.get('HTML') or ''}"
    expected_fragment = f"The process completed for {SYNTHETIC_LOGIN}."
    if expected_fragment not in terminal_body:
        _fail("в терминальном уведомлении нет ожидаемого текста завершения")
    print(f"OK: Mailpit получил терминальное SMTP-уведомление процесса на {MANAGER_EMAIL}")


def main() -> None:
    arguments = sys.argv[1:]
    if len(arguments) != 1 or arguments[0] not in (
        "setup",
        "assert",
        "revision",
        "assert-mail",
        "seed",
    ):
        _fail("использование: e2e-temporal.py setup|assert|revision|assert-mail|seed")
    phase = arguments[0]
    if phase == "seed":
        login()
        seed()
    elif phase == "setup":
        setup()
    elif phase == "assert":
        assert_run()
    elif phase == "revision":
        revision()
    else:
        assert_mail()


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Импорт realm-фикстуры URM в Keycloak через Admin REST.

Один путь для compose и CI: ждёт готовности сервера, берёт токен
bootstrap-администратора, подставляет в realm-urm.json DN из
harness/directory-seed.json и секреты из окружения, создаёт realm, если его
нет. Идемпотентен: существующий realm не трогает.

Окружение: HARNESS_KEYCLOAK_URL (default http://localhost:8080),
HARNESS_KEYCLOAK_ADMIN_PASSWORD, HARNESS_DIRECTORY_SERVICE_PASSWORD,
HARNESS_KEYCLOAK_URM_CLIENT_SECRET, HARNESS_KEYCLOAK_LDAP_URL
(default ldaps://samba-ad.urm.test:636), HARNESS_DIR (default /harness).
"""

from __future__ import annotations

import json
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

HARNESS_DIR = Path(os.environ.get("HARNESS_DIR", "/harness"))
KEYCLOAK_URL = os.environ.get("HARNESS_KEYCLOAK_URL", "http://localhost:8080").rstrip(
    "/",
)
READY_ATTEMPTS = 120
HTTP_NOT_FOUND = 404


def env_secret(name: str) -> str:
    value = os.environ.get(name, "")
    if not value:
        message = f"import-realm: переменная {name} обязательна"
        raise SystemExit(message)
    return value


def request(
    method: str,
    path: str,
    *,
    token: str | None = None,
    body: bytes | None = None,
    content_type: str = "application/json",
) -> tuple[int, bytes]:
    req = urllib.request.Request(KEYCLOAK_URL + path, data=body, method=method)
    req.add_header("Content-Type", content_type)
    if token:
        req.add_header("Authorization", f"Bearer {token}")
    try:
        with urllib.request.urlopen(req, timeout=30) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.read()


def wait_ready() -> None:
    for _ in range(READY_ATTEMPTS):
        try:
            status, _ = request("GET", "/realms/master")
        except (urllib.error.URLError, TimeoutError, ConnectionError):
            status = 0
        if status == 200:  # noqa: PLR2004
            return
        time.sleep(2)
    message = f"import-realm: Keycloak по адресу {KEYCLOAK_URL} не ответил"
    raise SystemExit(message)


def admin_token(password: str) -> str:
    form = urllib.parse.urlencode(
        {
            "grant_type": "password",
            "client_id": "admin-cli",
            "username": os.environ.get("HARNESS_KEYCLOAK_ADMIN_USER", "admin"),
            "password": password,
        },
    ).encode()
    status, payload = request(
        "POST",
        "/realms/master/protocol/openid-connect/token",
        body=form,
        content_type="application/x-www-form-urlencoded",
    )
    if status != 200:  # noqa: PLR2004
        message = f"import-realm: токен администратора не получен, HTTP {status}"
        raise SystemExit(message)
    token: str = json.loads(payload)["access_token"]
    return token


def dn_of(realm: str) -> str:
    return ",".join(f"DC={part}" for part in realm.split("."))


def render(template: str) -> str:
    seed = json.loads((HARNESS_DIR / "directory-seed.json").read_text(encoding="utf-8"))
    base_ou = f"OU={seed['base_ou']},{dn_of(seed['realm'])}"
    service = seed["service_account"]
    group_ou = {group["ou"] for group in seed["groups"]}
    if len(group_ou) != 1:
        message = "import-realm: у групп в сидах должна быть одна OU"
        raise SystemExit(message)
    values = {
        "@LDAP_URL@": os.environ.get(
            "HARNESS_KEYCLOAK_LDAP_URL",
            f"ldaps://samba-ad.{seed['realm']}:636",
        ),
        "@BIND_DN@": f"CN={service['login']},OU={service['ou']},{base_ou}",
        "@BIND_PASSWORD@": env_secret("HARNESS_DIRECTORY_SERVICE_PASSWORD"),
        "@USERS_DN@": f"OU=People,{base_ou}",
        "@GROUPS_DN@": f"OU={group_ou.pop()},{base_ou}",
        "@URM_CLIENT_SECRET@": env_secret("HARNESS_KEYCLOAK_URM_CLIENT_SECRET"),
    }
    for placeholder, value in values.items():
        template = template.replace(placeholder, json.dumps(value)[1:-1])
    return template


def main() -> None:
    admin_password = env_secret("HARNESS_KEYCLOAK_ADMIN_PASSWORD")
    realm_json = render(
        (HARNESS_DIR / "keycloak/realm-urm.json").read_text(encoding="utf-8"),
    )
    realm_name = json.loads(realm_json)["realm"]

    wait_ready()
    token = admin_token(admin_password)
    status, _ = request("GET", f"/admin/realms/{realm_name}", token=token)
    if status == 200:  # noqa: PLR2004
        print(f"import-realm: realm {realm_name} уже есть, импорт пропущен")
        return
    if status != HTTP_NOT_FOUND:
        message = f"import-realm: проверка realm {realm_name} вернула HTTP {status}"
        raise SystemExit(message)
    status, payload = request(
        "POST",
        "/admin/realms",
        token=token,
        body=realm_json.encode(),
    )
    if status != 201:  # noqa: PLR2004
        sys.stderr.write(payload.decode(errors="replace") + "\n")
        message = f"import-realm: создание realm {realm_name} вернуло HTTP {status}"
        raise SystemExit(message)
    print(f"import-realm: realm {realm_name} создан из realm-urm.json")


if __name__ == "__main__":
    main()

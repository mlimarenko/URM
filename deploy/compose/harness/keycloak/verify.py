#!/usr/bin/env python3
"""Проверка Keycloak-стенда от лица разработчика URM.

Тот же формат, что у verify.sh каталогов: каждое утверждение падает отдельно.
  1. OIDC discovery realm `urm` отвечает.
  2. Каждый человек из harness/directory-seed.json входит по password grant
     через клиент `urm` (федерация из Samba AD) и получает в access token
     claim `groups`, содержащий ровно его группы из сидов.
  3. Неверный пароль отвергается; клиент без секрета отвергается.

Окружение: HARNESS_KEYCLOAK_URL, HARNESS_DIRECTORY_USER_PASSWORD,
HARNESS_KEYCLOAK_URM_CLIENT_SECRET, HARNESS_DIR.
"""

from __future__ import annotations

import base64
import json
import os
import sys
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

HARNESS_DIR = Path(os.environ.get("HARNESS_DIR", "/harness"))
KEYCLOAK_URL = os.environ.get("HARNESS_KEYCLOAK_URL", "http://localhost:8080").rstrip(
    "/",
)
REALM = "urm"
CLIENT_ID = "urm"
HTTP_OK = 200


def fail(message: str) -> None:
    sys.stderr.write(f"FAIL: {message}\n")
    raise SystemExit(1)


def step(title: str) -> None:
    print(f"\n== {title}")


def env_secret(name: str) -> str:
    value = os.environ.get(name, "")
    if not value:
        fail(f"переменная {name} обязательна")
    return value


def token_request(form: dict[str, str]) -> tuple[int, dict[str, object]]:
    req = urllib.request.Request(
        f"{KEYCLOAK_URL}/realms/{REALM}/protocol/openid-connect/token",
        data=urllib.parse.urlencode(form).encode(),
        method="POST",
    )
    req.add_header("Content-Type", "application/x-www-form-urlencoded")
    try:
        with urllib.request.urlopen(req, timeout=30) as response:
            return response.status, json.loads(response.read())
    except urllib.error.HTTPError as error:
        payload = error.read()
        return error.code, json.loads(payload) if payload else {}


def jwt_payload(token: str) -> dict[str, object]:
    body = token.split(".")[1]
    body += "=" * (-len(body) % 4)
    payload: dict[str, object] = json.loads(base64.urlsafe_b64decode(body))
    return payload


def main() -> None:
    seed = json.loads((HARNESS_DIR / "directory-seed.json").read_text(encoding="utf-8"))
    user_password = env_secret("HARNESS_DIRECTORY_USER_PASSWORD")
    client_secret = env_secret("HARNESS_KEYCLOAK_URM_CLIENT_SECRET")

    step(f"1. OIDC discovery realm {REALM}")
    with urllib.request.urlopen(
        f"{KEYCLOAK_URL}/realms/{REALM}/.well-known/openid-configuration",
        timeout=30,
    ) as response:
        discovery = json.loads(response.read())
    print("issuer:", discovery["issuer"])

    step("2. Люди из сидов входят через федерацию и получают свои группы в токене")
    for person in seed["people"]:
        status, payload = token_request(
            {
                "grant_type": "password",
                "client_id": CLIENT_ID,
                "client_secret": client_secret,
                "username": person["login"],
                "password": user_password,
                "scope": "openid",
            },
        )
        if status != HTTP_OK:
            fail(f"{person['login']}: token endpoint вернул HTTP {status}: {payload}")
        claims = jwt_payload(str(payload["access_token"]))
        raw_groups = claims.get("groups", [])
        groups = {str(g) for g in raw_groups} if isinstance(raw_groups, list) else set()
        expected = set(person["groups"])
        if groups != expected:
            fail(
                f"{person['login']}: группы в токене {sorted(groups)} "
                f"!= сиды {sorted(expected)}",
            )
        username = claims.get("preferred_username")
        print(f"{person['login']}: {username} groups={sorted(groups)}")

    step("3. Неверный пароль и клиент без секрета отвергаются")
    probe = seed["people"][0]["login"]
    status, payload = token_request(
        {
            "grant_type": "password",
            "client_id": CLIENT_ID,
            "client_secret": client_secret,
            "username": probe,
            "password": user_password + "-wrong",
        },
    )
    if status == HTTP_OK or payload.get("error") != "invalid_grant":
        fail(f"неверный пароль: HTTP {status} {payload}")
    status, payload = token_request(
        {
            "grant_type": "password",
            "client_id": CLIENT_ID,
            "username": probe,
            "password": user_password,
        },
    )
    if status == HTTP_OK or "error" not in payload:
        fail(f"клиент без секрета: HTTP {status} {payload}")
    print(f"invalid_grant и {payload['error']} — как и должно быть")

    print(
        f"\nOK: Keycloak realm {REALM} федерирует {len(seed['people'])} людей из сидов",
    )


if __name__ == "__main__":
    main()

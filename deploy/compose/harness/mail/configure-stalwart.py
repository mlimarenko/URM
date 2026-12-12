#!/usr/bin/env python3
"""Конфигурация Stalwart-стенда через management API.

Stalwart стартует в нормальном режиме, если /etc/stalwart/config.json уже
содержит указатель на хранилище (см. docker-compose.yml и .gitlab-ci.yml),
а STALWART_RECOVERY_ADMIN даёт recovery-администратора. Скрипт идемпотентно
создаёт домен-фикстуру (realm из harness/directory-seed.json), по ящику на
каждого человека из сидов (login@realm, пароль людей из сидов), relay-маршрут
на Mailpit, правило «вся нелокальная почта — на этот relay», stdout-трейсер
и в конце перезагружает настройки действием ReloadSettings.

Окружение: HARNESS_STALWART_URL (default http://localhost:8080),
HARNESS_STALWART_ADMIN_PASSWORD, HARNESS_DIRECTORY_USER_PASSWORD,
HARNESS_MAILPIT_HOST (default mailpit), HARNESS_MAILPIT_SMTP_PORT (1025),
HARNESS_DIR (default /harness).
"""

from __future__ import annotations

import base64
import json
import os
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

HARNESS_DIR = Path(os.environ.get("HARNESS_DIR", "/harness"))
STALWART_URL = os.environ.get("HARNESS_STALWART_URL", "http://localhost:8080").rstrip(
    "/",
)
MAILPIT_HOST = os.environ.get("HARNESS_MAILPIT_HOST", "mailpit")
MAILPIT_SMTP_PORT = int(os.environ.get("HARNESS_MAILPIT_SMTP_PORT", "1025"))
RELAY_NAME = "mailpit"
READY_ATTEMPTS = 60
USING = ["urn:ietf:params:jmap:core", "urn:stalwart:jmap"]
# Ключ дискриминатора типа в объектах management API Stalwart.
TYPE_KEY = "@type"


def env_secret(name: str) -> str:
    value = os.environ.get(name, "")
    if not value:
        message = f"configure-stalwart: переменная {name} обязательна"
        raise SystemExit(message)
    return value


class Api:
    def __init__(self, password: str) -> None:
        self._auth = base64.b64encode(f"admin:{password}".encode()).decode()

    def call(self, method: str, args: dict[str, Any]) -> dict[str, Any]:
        body = json.dumps(
            {"methodCalls": [[method, args, "c1"]], "using": USING},
        ).encode()
        req = urllib.request.Request(f"{STALWART_URL}/jmap", data=body, method="POST")
        req.add_header("Content-Type", "application/json")
        req.add_header("Authorization", f"Basic {self._auth}")
        with urllib.request.urlopen(req, timeout=30) as response:
            payload = json.loads(response.read())
        name, result, _ = payload["methodResponses"][0]
        if name == "error":
            message = f"configure-stalwart: {method}: {result}"
            raise SystemExit(message)
        response_dict: dict[str, Any] = result
        return response_dict

    def set_one(self, method: str, item: dict[str, Any]) -> str:
        result = self.call(method, {"create": {"c": item}})
        if "created" not in result or "c" not in result["created"]:
            message = f"configure-stalwart: {method} не создал объект: {result}"
            raise SystemExit(message)
        created_id: str = result["created"]["c"]["id"]
        return created_id

    def wait_ready(self) -> None:
        for _ in range(READY_ATTEMPTS):
            try:
                self.call("x:Domain/query", {})
            except (urllib.error.URLError, TimeoutError, ConnectionError):
                time.sleep(2)
                continue
            return
        message = f"configure-stalwart: Stalwart по адресу {STALWART_URL} не ответил"
        raise SystemExit(message)


def ensure_domain(api: Api, name: str) -> str:
    for domain in api.call("x:Domain/get", {})["list"]:
        if domain["name"] == name:
            domain_id: str = domain["id"]
            return domain_id
    return api.set_one(
        "x:Domain/set",
        {
            "name": name,
            "certificateManagement": {TYPE_KEY: "Manual"},
            "dkimManagement": {TYPE_KEY: "Manual"},
            "dnsManagement": {TYPE_KEY: "Manual"},
            "subAddressing": {TYPE_KEY: "Enabled"},
        },
    )


def ensure_accounts(api: Api, domain_id: str, logins: list[str], password: str) -> int:
    existing = {
        account["name"]
        for account in api.call("x:Account/get", {})["list"]
        if account.get("domainId") == domain_id
    }
    created = 0
    for login in logins:
        if login in existing:
            continue
        api.set_one(
            "x:Account/set",
            {
                TYPE_KEY: "User",
                "name": login,
                "domainId": domain_id,
                "credentials": {"0": {TYPE_KEY: "Password", "secret": password}},
                "roles": {TYPE_KEY: "User"},
                "permissions": {TYPE_KEY: "Inherit"},
                "encryptionAtRest": {TYPE_KEY: "Disabled"},
                "quotas": {},
                "memberGroupIds": {},
                "aliases": {},
            },
        )
        created += 1
    return created


def ensure_relay(api: Api) -> None:
    routes = {route["name"] for route in api.call("x:MtaRoute/get", {})["list"]}
    if RELAY_NAME not in routes:
        api.set_one(
            "x:MtaRoute/set",
            {
                TYPE_KEY: "Relay",
                "name": RELAY_NAME,
                "address": MAILPIT_HOST,
                "port": MAILPIT_SMTP_PORT,
                "protocol": "smtp",
                "implicitTls": False,
                "allowInvalidCerts": True,
                "authSecret": {TYPE_KEY: "None"},
            },
        )
    result = api.call(
        "x:MtaOutboundStrategy/set",
        {
            "update": {
                "singleton": {
                    "route": {
                        "match": {
                            "0": {
                                "if": "is_local_domain(rcpt_domain)",
                                "then": "'local'",
                            },
                        },
                        "else": f"'{RELAY_NAME}'",
                    },
                },
            },
        },
    )
    if "singleton" not in result.get("updated", {}):
        message = f"configure-stalwart: стратегия маршрутизации не обновлена: {result}"
        raise SystemExit(message)


def ensure_stdout_tracer(api: Api) -> None:
    """Штатный трейсер пишет в /var/log/stalwart, которого в образе нет: без
    stdout-трейсера у стенда нет ни одной строки лога доставки."""
    tracers = api.call("x:Tracer/get", {})["list"]
    if any(tracer.get("@type") == "Stdout" for tracer in tracers):
        return
    api.set_one(
        "x:Tracer/set",
        {
            TYPE_KEY: "Stdout",
            "enable": True,
            "level": "info",
            "ansi": False,
            "multiline": False,
            "lossy": False,
            "events": {},
            "eventsPolicy": "exclude",
        },
    )


def reload_settings(api: Api) -> None:
    """Маршруты, стратегии и трейсеры Stalwart применяет только после
    ReloadSettings (или рестарта процесса); без этого письмо уходит по старой
    стратегии — на MX домена получателя — и в Mailpit не попадает."""
    dnsbl = api.call("x:SpamDnsblServer/get", {}).get("list", [])
    if dnsbl:
        destroy_ids = [s["id"] for s in dnsbl if "id" in s]
        if destroy_ids:
            api.call("x:SpamDnsblServer/set", {"destroy": destroy_ids})
    api.set_one("x:Action/set", {TYPE_KEY: "ReloadSettings"})


def main() -> None:
    seed = json.loads((HARNESS_DIR / "directory-seed.json").read_text(encoding="utf-8"))
    api = Api(env_secret("HARNESS_STALWART_ADMIN_PASSWORD"))
    user_password = env_secret("HARNESS_DIRECTORY_USER_PASSWORD")

    api.wait_ready()
    # Почтовый домен отделён от AD-realm: `EmailStr` в боевых действиях
    # `mail.*` отвергает зарезервированный `.test`, поэтому синтетические
    # адреса стенда живут в `mail_domain` (URM-136, URM-130).
    mail_domain = seed.get("mail_domain", seed["realm"])
    domain_id = ensure_domain(api, mail_domain)
    logins = [person["login"] for person in seed["people"]]
    created = ensure_accounts(api, domain_id, logins, user_password)
    ensure_relay(api)
    ensure_stdout_tracer(api)
    reload_settings(api)
    print(
        f"configure-stalwart: домен {mail_domain}, ящиков {len(logins)} "
        f"(новых {created}), relay {RELAY_NAME} -> {MAILPIT_HOST}:{MAILPIT_SMTP_PORT}, "
        "настройки перезагружены",
    )


if __name__ == "__main__":
    main()

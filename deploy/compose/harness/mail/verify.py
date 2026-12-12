#!/usr/bin/env python3
"""Проверка почтового стенда от лица разработчика URM.

  1. Ящик человека из сидов входит на SMTPS 465 Stalwart и отправляет письмо
     на внешний домен.
  2. Письмо появляется в API Mailpit (relay из Stalwart), с теми же
     From/To/Subject.
  3. Неверный пароль на submission отвергается.

Окружение: HARNESS_STALWART_SMTP_HOST (default localhost),
HARNESS_STALWART_SMTPS_PORT (465), HARNESS_MAILPIT_URL
(default https://localhost:8025), SSL_CERT_FILE (Mailpit CA),
HARNESS_DIRECTORY_USER_PASSWORD, HARNESS_DIR.
"""

from __future__ import annotations

import json
import os
import smtplib
import ssl
import sys
import time
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

HARNESS_DIR = Path(os.environ.get("HARNESS_DIR", "/harness"))
SMTP_HOST = os.environ.get("HARNESS_STALWART_SMTP_HOST", "localhost")
SMTPS_PORT = int(os.environ.get("HARNESS_STALWART_SMTPS_PORT", "465"))
MAILPIT_URL = os.environ.get("HARNESS_MAILPIT_URL", "https://localhost:8025").rstrip("/")
if urllib.parse.urlsplit(MAILPIT_URL).scheme != "https":
    raise ValueError("HARNESS_MAILPIT_URL must use HTTPS")
DELIVERY_ATTEMPTS = 30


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


def smtps() -> smtplib.SMTP_SSL:
    # Сертификат Stalwart в стенде самоподписанный и выписан на его hostname;
    # проверяется факт TLS, а не цепочка — так же, как у LDAPS-каталогов.
    context = ssl.create_default_context()
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE
    return smtplib.SMTP_SSL(SMTP_HOST, SMTPS_PORT, context=context, timeout=30)


def mailpit_search(subject: str) -> list[dict[str, Any]]:
    query = urllib.parse.urlencode({"query": f'subject:"{subject}"'})
    with urllib.request.urlopen(
        f"{MAILPIT_URL}/api/v1/search?{query}",
        timeout=30,
    ) as response:
        messages: list[dict[str, Any]] = json.loads(response.read())["messages"]
        return messages


def main() -> None:
    seed = json.loads((HARNESS_DIR / "directory-seed.json").read_text(encoding="utf-8"))
    password = env_secret("HARNESS_DIRECTORY_USER_PASSWORD")
    # Ящики живут в почтовом домене, а не в AD-realm: realm остаётся для DN,
    # почтовый домен — для адресов (EmailStr боевых действий отвергает .test).
    mail_domain = seed.get("mail_domain", seed["realm"])
    sender = f"{seed['people'][0]['login']}@{mail_domain}"
    recipient = "probe@example.test"
    subject = f"urm-harness-probe-{int(time.time())}"

    step(f"1. {sender} отправляет письмо через SMTPS {SMTP_HOST}:{SMTPS_PORT}")
    with smtps() as client:
        client.login(sender, password)
        headers = f"From: {sender}\r\nTo: {recipient}\r\nSubject: {subject}\r\n"
        client.sendmail(sender, [recipient], f"{headers}\r\nharness probe\r\n")
    print(f"принято, subject={subject}")

    step("2. Письмо видно в API Mailpit после relay из Stalwart")
    found: list[dict[str, Any]] = []
    for _ in range(DELIVERY_ATTEMPTS):
        found = mailpit_search(subject)
        if found:
            break
        time.sleep(2)
    if not found:
        fail(f"письмо {subject} не дошло до Mailpit за {DELIVERY_ATTEMPTS * 2} с")
    message = found[0]
    sender_seen = str(message["From"]["Address"])
    recipients_seen = [str(to["Address"]) for to in message["To"]]
    if sender_seen != sender or recipients_seen != [recipient]:
        fail(f"адреса в Mailpit: from={sender_seen} to={recipients_seen}")
    print(f"Mailpit: id={message['ID']} from={sender_seen} to={recipients_seen}")

    step("3. Неверный пароль на submission отвергается")
    try:
        with smtps() as client:
            client.login(sender, password + "-wrong")
    except smtplib.SMTPAuthenticationError as error:
        print(f"отказ {error.smtp_code} — как и должно быть")
    else:
        fail("неверный пароль принят")

    print(f"\nOK: Stalwart {mail_domain} доставляет наружу через Mailpit")


if __name__ == "__main__":
    main()

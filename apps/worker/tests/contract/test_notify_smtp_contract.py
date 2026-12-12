"""Контрактный набор: ``notify.send_message`` против живого proof-harness.

Отправляет письмо через настоящий Stalwart (SMTPS) и утверждает доставку,
опрашивая API Mailpit — оба адреса берутся так же, как в
``deploy/compose/harness/mail/verify.py``: SMTPS на
``HARNESS_STALWART_SMTP_HOST``:``HARNESS_STALWART_SMTPS_PORT``, API на
``HARNESS_MAILPIT_URL``. Адреса и пароль — из ``directory-seed.json`` и
``HARNESS_DIRECTORY_USER_PASSWORD``.

Запуск: ``make harness-up``, затем
``HARNESS_STALWART_SMTPS_PORT=2465 uv run pytest -m contract tests/contract``.

Два послабления — из-за самого стенда, не из-за кода провайдера:

* сертификат Stalwart самоподписанный, поэтому ``_tls_context`` подменяется
  на непроверяющий контекст ровно как в ``verify.py`` (проверяется факт
  доставки, а не цепочка);
* адреса берутся из ``mail_domain`` сида (``urm.qa``), а не из AD-realm:
  ``EmailStr`` боевых действий отвергает зарезервированный ``.test`` (URM-136).
"""

from __future__ import annotations

import json
import os
import ssl
import time
import urllib.parse
import urllib.request
from pathlib import Path
from typing import TypedDict, cast
from unittest.mock import MagicMock

import pytest
from urm_notify_smtp.plugin import (
    NotifySendMessageIn,
    NotifySendMessageOut,
    NotifySmtpConfig,
    send_notification,
)

from urm_worker.plugins import ActionContext, Secret, SecretRef

_REPO_ROOT = Path(__file__).resolve().parents[4]
_SEED_FILE = _REPO_ROOT / "deploy/compose/harness/directory-seed.json"
_DELIVERY_ATTEMPTS = 20
_DELIVERY_PAUSE_SECONDS = 2
_REMOTE_RECIPIENT = "probe@external.qa"


class _SeedPerson(TypedDict):
    login: str


class _Seed(TypedDict):
    realm: str
    mail_domain: str
    people: list[_SeedPerson]


class _MailpitAddress(TypedDict):
    Address: str


class _MailpitMessage(TypedDict):
    Subject: str
    From: _MailpitAddress
    To: list[_MailpitAddress]


def _seed() -> _Seed:
    return cast(_Seed, json.loads(_SEED_FILE.read_text(encoding="utf-8")))


def _smtps_host() -> str:
    return os.environ.get("HARNESS_STALWART_SMTP_HOST", "localhost")


def _smtps_port() -> int:
    return int(os.environ.get("HARNESS_STALWART_SMTPS_PORT", "465"))


def _mailpit_url() -> str:
    url = os.environ.get("HARNESS_MAILPIT_URL", "https://mailpit:8025").rstrip("/")
    if urllib.parse.urlsplit(url).scheme != "https":
        raise ValueError("HARNESS_MAILPIT_URL must use HTTPS")
    return url


def _user_password() -> str:
    # Дефолт — значение compose из deploy/compose/docker-compose.yml; в CI и
    # на стенде приходит переменной (как в tests/contract/conftest.py).
    return os.environ.get("HARNESS_DIRECTORY_USER_PASSWORD", "Harness-Us3r!")


def _unverified_tls_context() -> ssl.SSLContext:
    context = ssl.create_default_context()
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE
    return context


@pytest.fixture
def mail_transport(monkeypatch: pytest.MonkeyPatch) -> NotifySmtpConfig:
    """Провайдер ``notify.smtp`` против SMTPS Stalwart с ящиком человека из сидов."""
    person = _seed()["people"][0]
    sender = f"{person['login']}@{_seed()['mail_domain']}"
    monkeypatch.setattr("urm_notify_smtp.plugin._tls_context", _unverified_tls_context)
    return NotifySmtpConfig(
        hosts=[_smtps_host()],
        port=_smtps_port(),
        mode="smtps",
        from_address=sender,
        username=sender,
        password_ref=SecretRef("harness-directory-user"),
    )


def _mailpit_search(subject: str) -> list[_MailpitMessage]:
    query = urllib.parse.urlencode({"query": f'subject:"{subject}"'})
    with urllib.request.urlopen(f"{_mailpit_url()}/api/v1/search?{query}", timeout=30) as response:
        payload = json.loads(response.read())
    return cast(list[_MailpitMessage], payload["messages"])


@pytest.mark.parametrize("url", [None, "https://mail.example.qa:8025/"])
def test_mailpit_search_uses_verified_https(
    monkeypatch: pytest.MonkeyPatch, url: str | None
) -> None:
    if url is None:
        monkeypatch.delenv("HARNESS_MAILPIT_URL", raising=False)
        expected_origin = "https://mailpit:8025"
    else:
        monkeypatch.setenv("HARNESS_MAILPIT_URL", url)
        expected_origin = url.rstrip("/")
    response = MagicMock()
    response.__enter__.return_value.read.return_value = b'{"messages": []}'
    request = MagicMock(return_value=response)
    monkeypatch.setattr(urllib.request, "urlopen", request)

    assert _mailpit_search("configuration probe") == []

    query = urllib.parse.urlencode({"query": 'subject:"configuration probe"'})
    request.assert_called_once_with(f"{expected_origin}/api/v1/search?{query}", timeout=30)


@pytest.mark.parametrize("url", ["http://mailpit:8025", "ftp://mailpit:8025", "//mailpit:8025", ""])
def test_mailpit_search_rejects_non_https_before_request(
    monkeypatch: pytest.MonkeyPatch, url: str
) -> None:
    monkeypatch.setenv("HARNESS_MAILPIT_URL", url)
    request = MagicMock(side_effect=AssertionError("insecure request must not run"))
    monkeypatch.setattr(urllib.request, "urlopen", request)

    with pytest.raises(ValueError, match=r"^HARNESS_MAILPIT_URL must use HTTPS$"):
        _mailpit_search("configuration probe")

    request.assert_not_called()


def _wait_for_delivery(subject: str) -> list[_MailpitMessage]:
    found: list[_MailpitMessage] = []
    for _ in range(_DELIVERY_ATTEMPTS):
        found = _mailpit_search(subject)
        if found:
            return found
        time.sleep(_DELIVERY_PAUSE_SECONDS)
    return found


@pytest.mark.asyncio
@pytest.mark.contract
# Каталоговые прогоны tests/contract не имеют почтового стенда.
@pytest.mark.skipif(
    not os.environ.get("HARNESS_STALWART_SMTP_HOST"),
    reason="нужен живой почтовый стенд: задайте HARNESS_STALWART_SMTP_HOST (make harness-up)",
)
async def test_send_message_delivers_through_stalwart_to_mailpit(
    mail_transport: NotifySmtpConfig,
) -> None:
    subject = f"urm-notify-smtp-contract-{time.time_ns()}"
    password = _user_password()

    async def resolver(_ref: SecretRef) -> Secret:
        return Secret(password)

    ctx = ActionContext(secret_resolver=resolver)
    inp = NotifySendMessageIn(
        source=mail_transport,
        to=_REMOTE_RECIPIENT,
        subject=subject,
        body="Тело контрактного письма",
    )

    result = NotifySendMessageOut.model_validate(await send_notification(ctx, inp))

    assert result.accepted == [_REMOTE_RECIPIENT]
    delivered = _wait_for_delivery(subject)
    assert delivered, f"письмо {subject} не дошло до Mailpit"
    message = delivered[0]
    assert str(message["From"]["Address"]) == str(mail_transport.from_address)
    assert [str(to["Address"]) for to in message["To"]] == [_REMOTE_RECIPIENT]

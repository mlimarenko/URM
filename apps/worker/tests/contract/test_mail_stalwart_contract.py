"""Контрактный набор: действия ``mail.*`` провайдера ``mail.stalwart`` против
живого proof-harness.

Провайдер администрирует почтовые ящики через admin JMAP API Stalwart
(``HARNESS_STALWART_URL``), а вход ящика проверяется по SMTPS
(``HARNESS_STALWART_SMTP_HOST``:``HARNESS_STALWART_SMTPS_PORT``). Люди и realm
берутся из ``deploy/compose/harness/directory-seed.json`` — того же файла, из
которого сидируются ящики стенда (``deploy/compose/harness/mail/configure-stalwart.py``).

Запуск: ``make harness-up``, затем при заданном ``HARNESS_STALWART_URL``
``uv run pytest -v -m contract tests/contract/test_mail_stalwart_contract.py``.

Два послабления — из-за самого стенда, не из-за кода провайдера:

* сертификат SMTPS Stalwart самоподписанный, поэтому TLS-контекст не проверяет
  цепочку — как в ``deploy/compose/harness/mail/verify.py``; management API
  стенда слушает обычный HTTP, поэтому источник задаёт
  ``allow_insecure_http=True`` — явное послабление только для лаборатории;
* адреса берутся из ``mail_domain`` сида (``urm.qa``), а не из AD-realm:
  ``EmailStr`` боевых действий отвергает зарезервированный ``.test`` (URM-136),
  поэтому ящики стенда живут в настоящем домене без подмены валидатора.

Пароли ящиков и админский секрет только передаются действиям: набор их не
логирует и не утверждает их значение.
"""

from __future__ import annotations

import json
import os
import smtplib
import ssl
import uuid
from pathlib import Path
from typing import TypedDict, cast

import pytest
from urm_mail_stalwart import plugin
from urm_mail_stalwart.plugin import (
    MailboxesOut,
    MailboxOut,
    MailStalwartConfig,
    SetPasswordOut,
)

from urm_worker.plugins import ActionContext, FormCheckResult, Secret, SecretRef, find_action

# Набор гоняется только там, где есть почтовый стенд: e2e-temporal и
# локальный `make harness-up` задают HARNESS_STALWART_URL, а каталоговые джобы
# внутри Samba/OpenLDAP выполняют весь
# tests/contract и этого стенда не имеют — там набор обязан пропускаться, а не
# падать на connection refused.
pytestmark = [
    pytest.mark.contract,
    pytest.mark.skipif(
        not os.environ.get("HARNESS_STALWART_URL"),
        reason="нужен живой почтовый стенд: задайте HARNESS_STALWART_URL (make harness-up)",
    ),
]

_REPO_ROOT = Path(__file__).resolve().parents[4]
_SEED_FILE = _REPO_ROOT / "deploy/compose/harness/directory-seed.json"


class _SeedPerson(TypedDict):
    login: str


class _Seed(TypedDict):
    realm: str
    mail_domain: str
    people: list[_SeedPerson]


def _seed() -> _Seed:
    return cast(_Seed, json.loads(_SEED_FILE.read_text(encoding="utf-8")))


def _stalwart_url() -> str:
    return os.environ["HARNESS_STALWART_URL"].rstrip("/")


def _smtp_host() -> str:
    return os.environ.get("HARNESS_STALWART_SMTP_HOST", "localhost")


def _smtps_port() -> int:
    return int(os.environ.get("HARNESS_STALWART_SMTPS_PORT", "465"))


def _admin_password() -> str:
    return os.environ["HARNESS_STALWART_ADMIN_PASSWORD"]


def _unverified_tls_context() -> ssl.SSLContext:
    context = ssl.create_default_context()
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE
    return context


def _smtps() -> smtplib.SMTP_SSL:
    return smtplib.SMTP_SSL(
        _smtp_host(),
        _smtps_port(),
        context=_unverified_tls_context(),
        timeout=30,
    )


def _assert_login_succeeds(address: str, password: str) -> None:
    with _smtps() as client:
        client.login(address, password)


def _assert_login_is_rejected(address: str, password: str) -> None:
    with pytest.raises(smtplib.SMTPAuthenticationError), _smtps() as client:
        client.login(address, password)


@pytest.fixture
def mail_source() -> MailStalwartConfig:
    """Конфигурация источника так же, как её собрал бы оператор: admin JMAP по
    адресу стенда, пароль — только ссылкой на секрет. ``allow_insecure_http``
    явно разрешает открытый HTTP лабораторного стенда."""
    return MailStalwartConfig.model_validate(
        {
            "base_url": _stalwart_url(),
            "admin_username": "admin",
            "admin_password_ref": SecretRef("stalwart-admin"),
            "allow_insecure_http": True,
            "timeout_seconds": 30,
        }
    )


@pytest.fixture
def admin_ctx() -> ActionContext:
    """``ActionContext`` с резолвером секрета: админский пароль приходит тем же
    путём ``ctx.secret()``, что и в продакшене, а не подставлен в конфигурацию."""

    async def resolver(_ref: SecretRef) -> Secret:
        return Secret(_admin_password())

    return ActionContext(secret_resolver=resolver)


async def _list_mailboxes(ctx: ActionContext, source: MailStalwartConfig) -> MailboxesOut:
    return MailboxesOut.model_validate(
        await find_action("mail.list_mailboxes").invoke(ctx, {"source": source})
    )


@pytest.mark.asyncio
async def test_native_create_availability_schema_and_seed_collisions(  # noqa: PLR0915 — one native fixture lifecycle keeps alias/group cleanup paired with assertions
    admin_ctx: ActionContext, mail_source: MailStalwartConfig
) -> None:
    accounts = await plugin._call(
        mail_source, _admin_password(), "x:Account/get", {}, operation="contract"
    )
    rows = plugin._result_list(accounts, "contract")
    assert rows
    print(
        "Account/get keys/types:",
        sorted((key, type(value).__name__) for key, value in accounts.items()),
    )
    for row in rows[:1]:
        assert isinstance(row, dict)
        print(
            "account keys/types:", sorted((key, type(value).__name__) for key, value in row.items())
        )
    spec = find_action("mail.check_mailbox_create")
    assert spec.form_check
    domain = _seed()["mail_domain"]
    free = FormCheckResult.model_validate(
        await spec.invoke(
            admin_ctx, {"source": mail_source, "address": f"native-{uuid.uuid4().hex}@{domain}"}
        )
    )
    assert free.valid
    occupied = FormCheckResult.model_validate(
        await spec.invoke(
            admin_ctx,
            {"source": mail_source, "address": f"{_seed()['people'][0]['login'].upper()}@{domain}"},
        )
    )
    assert not occupied.valid
    assert occupied.issues[0].input_path == "/address"
    login = f"native-{uuid.uuid4().hex}"
    mailbox = MailboxOut.model_validate(
        await find_action("mail.create_mailbox").invoke(
            admin_ctx,
            {"source": mail_source, "address": f"{login}@{domain}", "password": uuid.uuid4().hex},
        )
    )
    try:
        domain_id = next(row["domainId"] for row in rows if isinstance(row, dict))
        updated = await plugin._call(
            mail_source,
            _admin_password(),
            "x:Account/set",
            {
                "update": {
                    mailbox.id: {
                        "aliases": {"0": {"name": login + "-alias", "domainId": domain_id}}
                    }
                }
            },
            operation="contract",
        )
        print(
            "alias update result keys/types:",
            sorted((key, type(value).__name__) for key, value in updated.items()),
        )
        updated_ids = updated.get("updated")
        assert isinstance(updated_ids, dict)
        assert mailbox.id in updated_ids
        reread = await plugin._call(
            mail_source,
            _admin_password(),
            "x:Account/get",
            {"ids": [mailbox.id]},
            operation="contract",
        )
        account = plugin._result_list(reread, "contract")[0]
        assert isinstance(account, dict)
        aliases = account["aliases"]
        assert isinstance(aliases, dict)
        print(
            "alias values keys/types:",
            [
                sorted((key, type(value).__name__) for key, value in alias.items())
                for alias in aliases.values()
                if isinstance(alias, dict)
            ],
        )
        alias_result = FormCheckResult.model_validate(
            await spec.invoke(
                admin_ctx, {"source": mail_source, "address": f"{login.upper()}-ALIAS@{domain}"}
            )
        )
        assert not alias_result.valid
        assert alias_result.issues[0].input_path == "/address"
        another = FormCheckResult.model_validate(
            await spec.invoke(
                admin_ctx,
                {"source": mail_source, "address": f"native-free-{uuid.uuid4().hex}@{domain}"},
            )
        )
        assert another.valid
        group_created = await plugin._call(
            mail_source,
            _admin_password(),
            "x:Account/set",
            {
                "create": {
                    "c": {
                        "@type": "Group",
                        "name": login + "-group",
                        "domainId": domain_id,
                        "aliases": {},
                    }
                }
            },
            operation="contract",
        )
        created_groups = group_created.get("created")
        assert isinstance(created_groups, dict)
        group = created_groups.get("c")
        assert isinstance(group, dict)
        group_id = group["id"]
        try:
            group_result = FormCheckResult.model_validate(
                await spec.invoke(
                    admin_ctx, {"source": mail_source, "address": f"{login.upper()}-GROUP@{domain}"}
                )
            )
            assert not group_result.valid
        finally:
            group_removed = await plugin._call(
                mail_source,
                _admin_password(),
                "x:Account/set",
                {"destroy": [group_id]},
                operation="contract",
            )
            assert isinstance(group_removed.get("destroyed"), list)
            assert group_id in cast(list[object], group_removed["destroyed"])
        with pytest.raises(plugin.MailStalwartError, match="could not be established"):
            await spec.invoke(
                admin_ctx, {"source": mail_source, "address": "native@missing-domain.qa"}
            )

        async def denied(_ref: SecretRef) -> Secret:
            return Secret(uuid.uuid4().hex)

        denied_context = ActionContext(secret_resolver=denied)
        with pytest.raises(plugin.MailStalwartError, match="could not be established"):
            await spec.invoke(
                denied_context,
                {"source": mail_source, "address": f"native@{domain}"},
            )
    finally:
        removed = await plugin._call(
            mail_source,
            _admin_password(),
            "x:Account/set",
            {"destroy": [mailbox.id]},
            operation="contract",
        )
        destroyed = removed.get("destroyed")
        assert isinstance(destroyed, list)
        assert mailbox.id in destroyed


async def _get_mailbox(ctx: ActionContext, source: MailStalwartConfig, address: str) -> MailboxOut:
    return MailboxOut.model_validate(
        await find_action("mail.get_mailbox").invoke(ctx, {"source": source, "address": address})
    )


async def _set_enabled(
    ctx: ActionContext,
    source: MailStalwartConfig,
    address: str,
    *,
    enabled: bool,
) -> MailboxOut:
    return MailboxOut.model_validate(
        await find_action("mail.set_enabled").invoke(
            ctx, {"source": source, "address": address, "enabled": enabled}
        )
    )


@pytest.mark.asyncio
async def test_list_mailboxes_returns_the_seeded_people(
    mail_source: MailStalwartConfig,
    admin_ctx: ActionContext,
) -> None:
    seed = _seed()
    expected = {f"{person['login']}@{seed['mail_domain']}" for person in seed["people"]}

    result = await _list_mailboxes(admin_ctx, mail_source)

    returned = {mailbox.address: mailbox for mailbox in result.mailboxes}
    assert expected <= set(returned)
    for address in expected:
        mailbox = returned[address]
        assert mailbox.enabled is True
        # used_bytes приходит с сервера: свежий стенд отдаёт число, а не None —
        # отсутствие поля значило бы, что провайдер его выдумал.
        assert isinstance(mailbox.used_bytes, int)


@pytest.mark.asyncio
async def test_mailbox_lifecycle_is_reflected_by_stalwart(
    mail_source: MailStalwartConfig,
    admin_ctx: ActionContext,
) -> None:
    seed = _seed()
    address = f"urm-contract-{uuid.uuid4().hex}@{seed['mail_domain']}"
    first_password = f"UrM-{uuid.uuid4().hex}"
    second_password = f"UrM-{uuid.uuid4().hex}"

    created = MailboxOut.model_validate(
        await find_action("mail.create_mailbox").invoke(
            admin_ctx,
            {"source": mail_source, "address": address, "password": first_password},
        )
    )
    assert created.address == address
    assert created.enabled is True

    fetched = await _get_mailbox(admin_ctx, mail_source, address)
    assert fetched.id == created.id
    assert fetched.address == address
    assert fetched.enabled is True

    _assert_login_succeeds(address, first_password)

    disabled = await _set_enabled(admin_ctx, mail_source, address, enabled=False)
    assert disabled.enabled is False
    _assert_login_is_rejected(address, first_password)

    enabled = await _set_enabled(admin_ctx, mail_source, address, enabled=True)
    assert enabled.enabled is True
    _assert_login_succeeds(address, first_password)

    changed = SetPasswordOut.model_validate(
        await find_action("mail.set_password").invoke(
            admin_ctx,
            {"source": mail_source, "address": address, "password": second_password},
        )
    )
    assert changed.address == address
    assert changed.credentials >= 1
    _assert_login_succeeds(address, second_password)
    _assert_login_is_rejected(address, first_password)

    final = await _get_mailbox(admin_ctx, mail_source, address)
    assert final.address == address
    assert final.enabled is True

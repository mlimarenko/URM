"""``mail.stalwart``: конфигурация, разбор admin JMAP API и действия над ящиками.

Проверяется на границе провайдера: ``base_url`` ограничен http(s), а открытый
``http`` требует явного ``allow_insecure_http``; ``admin_password_ref`` помечен
в схеме как ссылка на секрет, TLS проверяется всегда (настройки, отключающей
проверку, в схеме нет);
``mail.list_mailboxes`` пропускает не-``User`` и читает включённость из
``permissions``; создание, смена пароля и включение/выключение отправляют
только проверенные Stalwart поля и возвращают состояние, перечитанное с
сервера; включение/выключение меняет только собственный override
``authenticate``, не трогая остальную политику прав; ошибка JMAP и непустой
``notUpdated`` поднимают ``MailStalwartError``; ни пароль ящика, ни значение
админского секрета не попадают ни в возвращаемую модель, ни в лог.
"""

from __future__ import annotations

import json
import logging
import ssl

import pytest
from pydantic import SecretStr, ValidationError
from urm_mail_stalwart import plugin
from urm_mail_stalwart.plugin import (
    CreateMailboxIn,
    GetMailboxIn,
    ListMailboxesIn,
    MailboxesOut,
    MailboxOut,
    MailStalwart,
    MailStalwartConfig,
    MailStalwartError,
    SetEnabledIn,
    SetPasswordIn,
    SetPasswordOut,
)

from urm_worker.plugins import ActionContext, FormCheckResult, Secret, SecretRef, action_spec


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "mode",
    [
        "free",
        "user",
        "group",
        "alias",
        "native-alias",
        "missing-domain",
        "denied",
        "partial",
        "malformed",
    ],
)
async def test_check_mailbox_create_readonly_and_fail_closed(
    mode: str, monkeypatch: pytest.MonkeyPatch
) -> None:

    calls = []
    spec = action_spec(plugin.check_mailbox_create)
    assert spec is not None
    assert spec.form_check
    assert spec.undo is None

    async def call(*args: object, **_kwargs: object) -> dict[str, object]:
        method = args[2]
        calls.append(method)
        if mode == "denied":
            raise MailStalwartError("untrusted server text")
        if method == "x:Domain/get":
            return {
                "list": []
                if mode == "missing-domain"
                else [{"id": _DOMAIN_ID, "name": _DOMAIN_NAME}]
            }
        account = {
            **_user("occupied", "JDOE"),
            "@type": "Group" if mode == "group" else "User",
            "aliases": {},
        }
        if mode == "native-alias":
            return {
                "list": [
                    {
                        **account,
                        "name": "other",
                        "emailAddress": "other@example.com",
                        "aliases": {
                            "0": {
                                "name": "JDOE",
                                "domainId": _DOMAIN_ID,
                                "enabled": True,
                                "description": None,
                            }
                        },
                    }
                ]
            }
        return {
            "list": []
            if mode == "free"
            else [None]
            if mode == "malformed"
            else [{**account, "aliases": {"a": "alias"}}]
            if mode == "alias"
            else [account],
            "notFound": ["unknown"] if mode == "partial" else [],
        }

    monkeypatch.setattr(plugin, "_call", call)
    inp = GetMailboxIn(source=_config(), address="jdoe@example.com")
    context = _ctx()
    if mode in ("alias", "missing-domain", "denied", "partial", "malformed"):
        with pytest.raises(
            MailStalwartError, match=r"^Mailbox availability could not be established$"
        ):
            await plugin.check_mailbox_create(context, inp)
    else:
        result = await plugin.check_mailbox_create(_ctx(), inp)
        assert isinstance(result, FormCheckResult)
        assert result.valid == (mode == "free")
        assert [issue.input_path for issue in result.issues] == (
            [] if mode == "free" else ["/address"]
        )
    assert "x:Account/set" not in calls


_ADMIN_SECRET = "stalwart-admin-secret-that-must-not-leak"
_NEW_PASSWORD = "mailbox-password-that-must-not-leak"
_DOMAIN_ID = "dom-1"
_DOMAIN_NAME = "example.com"
_QUOTA_BYTES = 1073741824
_USED_BYTES = 4096
_PASSWORD_CREDENTIALS = 2


def _config(**overrides: object) -> MailStalwartConfig:
    payload: dict[str, object] = {
        "base_url": "https://mail.example.com",
        "admin_username": "admin",
        "admin_password_ref": "secret-ref:stalwart-admin",
        "timeout_seconds": 30,
    }
    payload.update(overrides)
    return MailStalwartConfig.model_validate(payload)


def _ctx(secret: str = _ADMIN_SECRET) -> ActionContext:
    async def resolver(_ref: SecretRef) -> Secret:
        return Secret(secret)

    return ActionContext(secret_resolver=resolver)


def _envelope(method: str, result: dict[str, object]) -> dict[str, object]:
    return {"methodResponses": [[method, result, "c1"]]}


def _user(
    account_id: str,
    name: str,
    *,
    enabled: bool = True,
    quota_bytes: int | None = None,
    used_bytes: int | None = None,
) -> dict[str, object]:
    permissions: dict[str, object] = {"@type": "Inherit"}
    if not enabled:
        permissions = {"@type": "Merge", "disabledPermissions": {"authenticate": True}}
    account: dict[str, object] = {
        "id": account_id,
        "name": name,
        "domainId": _DOMAIN_ID,
        "emailAddress": f"{name}@{_DOMAIN_NAME}",
        "@type": "User",
        "permissions": permissions,
    }
    if quota_bytes is not None:
        account["quotas"] = {"maxDiskQuota": quota_bytes}
    if used_bytes is not None:
        account["usedDiskQuota"] = used_bytes
    return account


def _user_with_permissions(
    account_id: str, name: str, permissions: dict[str, object]
) -> dict[str, object]:
    """Учётная запись с заданным ``permissions``: политику прав задаёт тест."""
    account = _user(account_id, name)
    account["permissions"] = permissions
    return account


def _group(name: str) -> dict[str, object]:
    return {
        "id": f"grp-{name}",
        "name": name,
        "domainId": _DOMAIN_ID,
        "emailAddress": f"{name}@{_DOMAIN_NAME}",
        "@type": "Group",
    }


def _domain_result() -> dict[str, object]:
    return {"list": [{"id": _DOMAIN_ID, "name": _DOMAIN_NAME}]}


def _accounts_result() -> dict[str, object]:
    return {
        "list": [
            _user("acc-jdoe", "jdoe", quota_bytes=_QUOTA_BYTES, used_bytes=_USED_BYTES),
            _user("acc-asmith", "asmith", enabled=False),
            _group("all-staff"),
        ]
    }


class _RecordingJmap:
    """Двойник блокирующего транспорта: пишет вызовы и отдаёт заготовленные
    конверты JMAP в порядке обращения."""

    def __init__(self, *envelopes: dict[str, object]) -> None:
        self._envelopes = list(envelopes)
        self.calls: list[tuple[str, dict[str, object]]] = []

    def __call__(
        self,
        _source: MailStalwartConfig,
        _admin_password: str,
        method: str,
        arguments: dict[str, object],
    ) -> dict[str, object]:
        self.calls.append((method, arguments))
        assert self._envelopes, f"неожиданный вызов {method}"
        return self._envelopes.pop(0)


def _install(monkeypatch: pytest.MonkeyPatch, double: _RecordingJmap) -> None:
    monkeypatch.setattr(plugin, "_http_jmap", double)


async def _get_mailbox(address: str) -> object:
    """Единственный вызов ``mail.get_mailbox``: тесту об ошибке нужен ровно
    один бросающий вызов внутри ``pytest.raises``."""
    return await plugin.get_mailbox(_ctx(), GetMailboxIn(source=_config(), address=address))


async def _set_password(address: str) -> object:
    """Единственный вызов ``mail.set_password`` — по той же причине."""
    return await plugin.set_password(
        _ctx(), SetPasswordIn(source=_config(), address=address, password=SecretStr(_NEW_PASSWORD))
    )


async def _set_enabled(address: str, *, enabled: bool) -> object:
    """Единственный вызов ``mail.set_enabled`` — по той же причине."""
    return await plugin.set_enabled(
        _ctx(), SetEnabledIn(source=_config(), address=address, enabled=enabled)
    )


def test_provider_declares_kind_schema_and_actions() -> None:
    assert MailStalwart.kind == "mail.stalwart"
    assert MailStalwart.config_schema is MailStalwartConfig
    assert MailStalwart().capabilities().actions == (
        "mail.list_mailboxes",
        "mail.get_mailbox",
        "mail.create_mailbox",
        "mail.check_mailbox_create",
        "mail.set_password",
        "mail.set_enabled",
    )
    check = action_spec(plugin.check_mailbox_create)
    assert check is not None
    assert check.form_check is True
    assert check.undo is None


def test_config_requires_an_http_url() -> None:
    with pytest.raises(ValidationError):
        _config(base_url="ftp://mail.example.com")


def test_config_marks_the_admin_password_as_a_secret_reference() -> None:
    schema = MailStalwartConfig.model_json_schema()

    assert schema["properties"]["admin_password_ref"]["format"] == "urm-secret-ref"


def test_config_rejects_a_non_positive_timeout() -> None:
    with pytest.raises(ValidationError):
        _config(timeout_seconds=0)


def test_config_exposes_no_way_to_disable_tls_verification() -> None:
    assert "verify_tls" not in MailStalwartConfig.model_json_schema()["properties"]


def test_tls_context_always_verifies_the_server() -> None:
    context = plugin._tls_context()

    assert context.check_hostname is True
    assert context.verify_mode is ssl.CERT_REQUIRED
    assert context.minimum_version is ssl.TLSVersion.TLSv1_2


@pytest.mark.asyncio
async def test_list_mailboxes_skips_groups_and_maps_quota_and_enabled(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    double = _RecordingJmap(_envelope("x:Account/get", _accounts_result()))
    _install(monkeypatch, double)

    result = MailboxesOut.model_validate(
        await plugin.list_mailboxes(_ctx(), ListMailboxesIn(source=_config()))
    )

    assert [mailbox.address for mailbox in result.mailboxes] == [
        "jdoe@example.com",
        "asmith@example.com",
    ]
    jdoe, asmith = result.mailboxes
    assert jdoe.id == "acc-jdoe"
    assert jdoe.enabled is True
    assert jdoe.quota_bytes == _QUOTA_BYTES
    assert jdoe.used_bytes == _USED_BYTES
    assert asmith.enabled is False
    assert asmith.quota_bytes is None
    assert asmith.used_bytes is None
    assert double.calls == [("x:Account/get", {})]


@pytest.mark.asyncio
async def test_get_mailbox_matches_the_address_case_insensitively(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    double = _RecordingJmap(
        _envelope("x:Domain/get", _domain_result()),
        _envelope("x:Account/get", _accounts_result()),
    )
    _install(monkeypatch, double)

    result = MailboxOut.model_validate(
        await plugin.get_mailbox(_ctx(), GetMailboxIn(source=_config(), address="JDOE@Example.COM"))
    )

    assert result.id == "acc-jdoe"
    assert result.address == "jdoe@example.com"
    assert [method for method, _ in double.calls] == ["x:Domain/get", "x:Account/get"]


@pytest.mark.asyncio
async def test_get_mailbox_raises_when_the_account_is_absent(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    double = _RecordingJmap(
        _envelope("x:Domain/get", _domain_result()),
        _envelope("x:Account/get", {"list": []}),
    )
    _install(monkeypatch, double)

    with pytest.raises(MailStalwartError, match=r"mail\.get_mailbox"):
        await _get_mailbox("nobody@example.com")


@pytest.mark.asyncio
async def test_set_enabled_disables_authenticate_through_permissions(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    double = _RecordingJmap(
        _envelope("x:Domain/get", _domain_result()),
        _envelope("x:Account/get", _accounts_result()),
        _envelope("x:Account/set", {"updated": {"acc-jdoe": {"id": "acc-jdoe"}}}),
        _envelope(
            "x:Account/get",
            {
                "list": [
                    _user(
                        "acc-jdoe",
                        "jdoe",
                        enabled=False,
                        quota_bytes=_QUOTA_BYTES,
                        used_bytes=_USED_BYTES,
                    )
                ]
            },
        ),
    )
    _install(monkeypatch, double)

    result = MailboxOut.model_validate(
        await plugin.set_enabled(
            _ctx(), SetEnabledIn(source=_config(), address="jdoe@example.com", enabled=False)
        )
    )

    assert double.calls[2] == (
        "x:Account/set",
        {
            "update": {
                "acc-jdoe": {
                    "permissions": {
                        "@type": "Merge",
                        "disabledPermissions": {"authenticate": True},
                    }
                }
            }
        },
    )
    assert result.enabled is False
    assert result.address == "jdoe@example.com"
    assert result.quota_bytes == _QUOTA_BYTES


@pytest.mark.asyncio
async def test_set_enabled_enables_through_inherited_permissions(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    double = _RecordingJmap(
        _envelope("x:Domain/get", _domain_result()),
        _envelope("x:Account/get", _accounts_result()),
        _envelope("x:Account/set", {"updated": {"acc-asmith": {"id": "acc-asmith"}}}),
        _envelope("x:Account/get", {"list": [_user("acc-asmith", "asmith")]}),
    )
    _install(monkeypatch, double)

    result = MailboxOut.model_validate(
        await plugin.set_enabled(
            _ctx(), SetEnabledIn(source=_config(), address="asmith@example.com", enabled=True)
        )
    )

    assert double.calls[2] == (
        "x:Account/set",
        {"update": {"acc-asmith": {"permissions": {"@type": "Inherit"}}}},
    )
    assert result.enabled is True


@pytest.mark.asyncio
async def test_set_enabled_disabling_keeps_unrelated_denials_and_replace_mode(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    current: dict[str, object] = {
        "@type": "Replace",
        "enabledPermissions": {"emailReceive": True},
        "disabledPermissions": {"emailSend": True},
    }
    disabled_permissions: dict[str, object] = {
        "@type": "Replace",
        "enabledPermissions": {"emailReceive": True},
        "disabledPermissions": {"emailSend": True, "authenticate": True},
    }
    double = _RecordingJmap(
        _envelope("x:Domain/get", _domain_result()),
        _envelope(
            "x:Account/get",
            {"list": [_user_with_permissions("acc-replace", "replace", current)]},
        ),
        _envelope("x:Account/set", {"updated": {"acc-replace": {"id": "acc-replace"}}}),
        _envelope(
            "x:Account/get",
            {"list": [_user_with_permissions("acc-replace", "replace", disabled_permissions)]},
        ),
    )
    _install(monkeypatch, double)

    result = MailboxOut.model_validate(
        await plugin.set_enabled(
            _ctx(), SetEnabledIn(source=_config(), address="replace@example.com", enabled=False)
        )
    )

    assert double.calls[2] == (
        "x:Account/set",
        {"update": {"acc-replace": {"permissions": disabled_permissions}}},
    )
    assert result.enabled is False


@pytest.mark.asyncio
async def test_set_enabled_enabling_grants_authenticate_under_replace_and_keeps_other_policy(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    current: dict[str, object] = {
        "@type": "Replace",
        "enabledPermissions": {"emailReceive": True},
        "disabledPermissions": {"emailSend": True, "authenticate": True},
    }
    enabled_permissions: dict[str, object] = {
        "@type": "Replace",
        "enabledPermissions": {"emailReceive": True, "authenticate": True},
        "disabledPermissions": {"emailSend": True},
    }
    double = _RecordingJmap(
        _envelope("x:Domain/get", _domain_result()),
        _envelope(
            "x:Account/get",
            {"list": [_user_with_permissions("acc-replace", "replace", current)]},
        ),
        _envelope("x:Account/set", {"updated": {"acc-replace": {"id": "acc-replace"}}}),
        _envelope(
            "x:Account/get",
            {"list": [_user_with_permissions("acc-replace", "replace", enabled_permissions)]},
        ),
    )
    _install(monkeypatch, double)

    result = MailboxOut.model_validate(
        await plugin.set_enabled(
            _ctx(), SetEnabledIn(source=_config(), address="replace@example.com", enabled=True)
        )
    )

    assert double.calls[2] == (
        "x:Account/set",
        {"update": {"acc-replace": {"permissions": enabled_permissions}}},
    )
    assert result.enabled is True


def test_permissions_helper_promotes_inherit_to_merge_and_back() -> None:
    disabled = plugin._permissions_for_enabled({"@type": "Inherit"}, enabled=False)

    assert disabled == {"@type": "Merge", "disabledPermissions": {"authenticate": True}}
    assert plugin._permissions_for_enabled(disabled, enabled=True) == {"@type": "Inherit"}


def test_is_enabled_requires_an_explicit_grant_under_replace() -> None:
    without_grant: dict[str, object] = {
        "permissions": {"@type": "Replace", "enabledPermissions": {"emailReceive": True}}
    }
    with_grant: dict[str, object] = {
        "permissions": {"@type": "Replace", "enabledPermissions": {"authenticate": True}}
    }
    denied: dict[str, object] = {
        "permissions": {
            "@type": "Replace",
            "enabledPermissions": {"authenticate": True},
            "disabledPermissions": {"authenticate": True},
        }
    }

    assert plugin._is_enabled(without_grant) is False
    assert plugin._is_enabled(with_grant) is True
    assert plugin._is_enabled(denied) is False
    assert plugin._is_enabled({"permissions": {"@type": "Merge"}}) is True


def test_config_rejects_plain_http_without_an_explicit_opt_in() -> None:
    with pytest.raises(ValidationError, match="allow_insecure_http"):
        _config(base_url="http://mail.example.com")

    insecure = _config(base_url="http://mail.example.com", allow_insecure_http=True)
    assert insecure.allow_insecure_http is True

    schema = MailStalwartConfig.model_json_schema()
    assert schema["properties"]["allow_insecure_http"]["default"] is False
    assert _config().allow_insecure_http is False


@pytest.mark.asyncio
async def test_create_mailbox_sends_a_user_with_a_password_and_returns_the_reread(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    double = _RecordingJmap(
        _envelope("x:Domain/get", _domain_result()),
        _envelope("x:Account/set", {"created": {"c": {"id": "acc-new"}}}),
        _envelope(
            "x:Account/get",
            {"list": [_user("acc-new", "newuser", quota_bytes=2048, used_bytes=0)]},
        ),
    )
    _install(monkeypatch, double)

    result = MailboxOut.model_validate(
        await plugin.create_mailbox(
            _ctx(),
            CreateMailboxIn(
                source=_config(), address="newuser@example.com", password=SecretStr(_NEW_PASSWORD)
            ),
        )
    )

    assert double.calls[1] == (
        "x:Account/set",
        {
            "create": {
                "c": {
                    "@type": "User",
                    "name": "newuser",
                    "domainId": _DOMAIN_ID,
                    "credentials": {"0": {"@type": "Password", "secret": _NEW_PASSWORD}},
                    "roles": {"@type": "User"},
                    "permissions": {"@type": "Inherit"},
                    "encryptionAtRest": {"@type": "Disabled"},
                    "quotas": {},
                    "memberGroupIds": {},
                    "aliases": {},
                }
            }
        },
    )
    assert result == MailboxOut(
        id="acc-new",
        address="newuser@example.com",
        enabled=True,
        quota_bytes=2048,
        used_bytes=0,
    )
    assert _NEW_PASSWORD not in result.model_dump_json()


@pytest.mark.asyncio
async def test_set_password_sends_the_secret_and_reports_the_password_credential_count(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    credentials: dict[str, object] = {
        "0": {"@type": "Password", "secret": "one"},
        "1": {"@type": "Password", "secret": "two"},
        "2": {"@type": "RecoveryCode", "secret": "three"},
    }
    account = _user("acc-jdoe", "jdoe")
    account["credentials"] = credentials
    double = _RecordingJmap(
        _envelope("x:Domain/get", _domain_result()),
        _envelope("x:Account/get", _accounts_result()),
        _envelope("x:Account/set", {"updated": {"acc-jdoe": {}}}),
        _envelope("x:Account/get", {"list": [account]}),
    )
    _install(monkeypatch, double)

    result = SetPasswordOut.model_validate(
        await plugin.set_password(
            _ctx(),
            SetPasswordIn(
                source=_config(), address="jdoe@example.com", password=SecretStr(_NEW_PASSWORD)
            ),
        )
    )

    assert double.calls[2] == (
        "x:Account/set",
        {
            "update": {
                "acc-jdoe": {"credentials": {"0": {"@type": "Password", "secret": _NEW_PASSWORD}}}
            }
        },
    )
    assert result.address == "jdoe@example.com"
    assert result.credentials == _PASSWORD_CREDENTIALS
    assert _NEW_PASSWORD not in result.model_dump_json()


@pytest.mark.asyncio
async def test_a_jmap_error_raises_without_leaking_the_password(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    double = _RecordingJmap(
        _envelope("x:Domain/get", _domain_result()),
        _envelope("x:Account/get", _accounts_result()),
        {
            "methodResponses": [
                [
                    "error",
                    {"type": "invalidPatch", "description": f"bad secret {_NEW_PASSWORD}"},
                    "c1",
                ]
            ]
        },
    )
    _install(monkeypatch, double)

    with pytest.raises(MailStalwartError) as error:
        await _set_password("jdoe@example.com")

    assert "mail.set_password" in str(error.value)
    assert _NEW_PASSWORD not in str(error.value)
    assert _ADMIN_SECRET not in str(error.value)


@pytest.mark.asyncio
async def test_a_non_empty_not_updated_raises_the_typed_error(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    double = _RecordingJmap(
        _envelope("x:Domain/get", _domain_result()),
        _envelope("x:Account/get", _accounts_result()),
        _envelope("x:Account/set", {"notUpdated": {"acc-jdoe": {"type": "invalidPatch"}}}),
    )
    _install(monkeypatch, double)

    with pytest.raises(MailStalwartError) as error:
        await _set_enabled("jdoe@example.com", enabled=False)

    assert "notUpdated" in str(error.value)
    assert "mail.set_enabled" in str(error.value)


@pytest.mark.asyncio
async def test_neither_the_password_nor_the_admin_secret_reaches_the_logs(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    double = _RecordingJmap(
        _envelope("x:Domain/get", _domain_result()),
        _envelope("x:Account/set", {"created": {"c": {"id": "acc-new"}}}),
        _envelope("x:Account/get", {"list": [_user("acc-new", "newuser")]}),
    )
    _install(monkeypatch, double)

    with caplog.at_level(logging.DEBUG, logger="urm_mail_stalwart.plugin"):
        await plugin.create_mailbox(
            _ctx(),
            CreateMailboxIn(
                source=_config(), address="newuser@example.com", password=SecretStr(_NEW_PASSWORD)
            ),
        )

    assert caplog.records
    assert _ADMIN_SECRET not in caplog.text
    assert _NEW_PASSWORD not in caplog.text
    logged = json.dumps([record.getMessage() for record in caplog.records])
    assert _ADMIN_SECRET not in logged
    assert _NEW_PASSWORD not in logged

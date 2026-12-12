"""Провайдер ``mail.stalwart``: ящики Stalwart через admin JMAP API.

Провайдер администрирует почтовые ящики Stalwart: читает их список, создаёт,
меняет пароль и включает/выключает по имени адреса. Транспорт — admin JMAP API
(``POST {base_url}/jmap``, методы ``x:Account/get``, ``x:Account/set``,
``x:Domain/get``) поверх стандартного ``urllib.request``; пароль
администратора резолвится через ``ctx.secret(...)`` и не попадает ни в лог, ни
в текст ошибки, ни в возвращаемые модели — сами пароли ящиков только
передаются на сервер и никогда не перечитываются.

Включённость — не отдельное поле, а собственный override ``authenticate`` в
``permissions`` учётной записи. ``mail.set_enabled`` меняет только этот ключ и
сохраняет остальную политику прав: текущий ``@type`` (``Inherit``/``Merge``/
``Replace``) и обе карты ``enabledPermissions``/``disabledPermissions``.
Выключение ставит ``authenticate`` в запрет, включение снимает запрет, а под
``Replace`` ещё и явно разрешает ``authenticate`` — иначе политика
``Replace`` без него оставляет вход запрещённым. ``Inherit`` повышается до
``Merge`` только когда после правки остаётся локальный override; когда не
остаётся ничего, пишется ``{_TYPE_KEY: "Inherit"}``. Состояние после изменения
всегда перечитывается с сервера, а не собирается из запроса.

Открытый ``http`` в ``base_url`` требует явного ``allow_insecure_http``:
иначе админский Basic-пароль ушёл бы по сети открытым текстом.
"""

from __future__ import annotations

import asyncio
import base64
import json
import logging
import ssl
import urllib.request
from typing import Self

from pydantic import BaseModel, EmailStr, Field, HttpUrl, SecretStr, model_validator

from urm_worker.plugins import (
    ActionContext,
    Capabilities,
    FormCheckIssue,
    FormCheckResult,
    Provider,
    SecretRef,
    action,
)

_LOGGER = logging.getLogger(__name__)
_CONNECTION_TITLE = "Параметры подключения к Stalwart"
_CONNECTION_DESCRIPTION = "Сервер Stalwart и учётные данные администратора."
_MAILBOX_ADDRESS_TITLE = "Адрес ящика"

#: Пространства имён JMAP, которые принимает admin API Stalwart.
_USING = ["urn:ietf:params:jmap:core", "urn:stalwart:jmap"]
#: Идентификатор единственного вызова в каждом запросе: ответ разбирается по нему.
_CALL_ID = "c1"
#: Длина одного элемента ``methodResponses``: метод, результат, идентификатор вызова.
_METHOD_RESPONSE_PARTS = 3
#: Режимы ``permissions.@type``, которые понимает провайдер.
_PERMISSION_MODES = ("Inherit", "Merge", "Replace")
#: Ключ JMAP-объекта, по которому различается его тип (``User``, ``Password``…).
_TYPE_KEY = "@type"
#: Методы admin API Stalwart, которые вызывает провайдер.
_ACCOUNT_GET = "x:Account/get"
_CHECK_MAILBOX_CREATE = "mail.check_mailbox_create"
_ACCOUNT_SET = "x:Account/set"


class MailStalwartError(RuntimeError):
    """Операция над ящиками Stalwart не выполнена: сеть, отказ сервера или разбор."""


class MailStalwartConfig(BaseModel):
    """``config_schema`` провайдера: транспорт и учётка admin API конкретного сервера.

    Открытый ``http`` в ``base_url`` допускается только с
    ``allow_insecure_http``: админский Basic-пароль иначе ушёл бы по сети
    открытым текстом.
    """

    base_url: HttpUrl = Field(
        title="Базовый URL",
        description="Например, https://mail.example.com.",
    )
    admin_username: str = Field(
        title="Имя администратора",
        description="Логин администратора Stalwart.",
    )
    admin_password_ref: SecretRef = Field(
        title="Секрет администратора",
        description="Имя секрета с паролем.",
    )
    allow_insecure_http: bool = Field(
        default=False,
        title="Разрешить http без шифрования",
        description="Только для тестового стенда.",
    )
    timeout_seconds: int = Field(
        default=30,
        gt=0,
        title="Таймаут, секунды",
        description="Предельное время ответа сервера.",
    )

    @model_validator(mode="after")
    def _http_needs_an_explicit_opt_in(self) -> Self:
        # Basic-пароль администратора уходит в каждом запросе; открытый http
        # отдал бы его по сети открытым текстом, поэтому такое допустимо только
        # явным решением для лабораторного стенда.
        if self.base_url.scheme == "http" and not self.allow_insecure_http:
            raise ValueError(
                "base_url с http:// передаёт админский пароль открытым текстом; "
                "включите allow_insecure_http только для лабораторного стенда"
            )
        return self


class MailStalwart(Provider):
    kind = "mail.stalwart"
    config_schema = MailStalwartConfig

    def capabilities(self) -> Capabilities:
        return Capabilities(
            actions=(
                "mail.list_mailboxes",
                "mail.get_mailbox",
                "mail.create_mailbox",
                _CHECK_MAILBOX_CREATE,
                "mail.set_password",
                "mail.set_enabled",
            )
        )


class MailboxOut(BaseModel):
    """Состояние одного ящика, прочитанное с сервера."""

    id: str
    address: str
    enabled: bool
    quota_bytes: int | None
    used_bytes: int | None


def _tls_context() -> ssl.SSLContext:
    """Контекст TLS с обязательной проверкой цепочки и hostname.

    Минимум задаётся явно: умолчание зависит от версии Python и настроек
    системы, а требование «не ниже TLS 1.2» должно быть видно в коде.
    Отказаться от проверки нельзя: у провайдера нет настройки, которая
    выключила бы её, — админский Basic-пароль уходит в каждом запросе.
    """
    context = ssl.create_default_context()
    context.minimum_version = ssl.TLSVersion.TLSv1_2
    return context


def _authorization(username: str, password: str) -> str:
    token = base64.b64encode(f"{username}:{password}".encode()).decode("ascii")
    return f"Basic {token}"


def _http_jmap(
    source: MailStalwartConfig,
    admin_password: str,
    method: str,
    arguments: dict[str, object],
) -> dict[str, object]:
    """Блокирующий вызов admin JMAP API: один метод, один ответ-конверт.

    Имя пароля здесь только параметр: в строку сбоя идут адрес сервера и метод,
    никогда не заголовок ``Authorization``.
    """
    url = f"{str(source.base_url).rstrip('/')}/jmap"
    payload = {"methodCalls": [[method, arguments, _CALL_ID]], "using": _USING}
    body = json.dumps(payload).encode("utf-8")
    request = urllib.request.Request(url, data=body, method="POST")
    request.add_header("Content-Type", "application/json")
    request.add_header("Authorization", _authorization(source.admin_username, admin_password))
    context = _tls_context()
    try:
        with urllib.request.urlopen(
            request, timeout=source.timeout_seconds, context=context
        ) as response:
            raw: bytes = response.read()
    except OSError as error:
        raise MailStalwartError(
            f"Stalwart {method}: запрос к {source.base_url} не удался: {error}"
        ) from error
    try:
        parsed: object = json.loads(raw)
    except (json.JSONDecodeError, UnicodeDecodeError) as error:
        raise MailStalwartError(f"Stalwart {method}: ответ {source.base_url} не JSON") from error
    if not isinstance(parsed, dict):
        raise MailStalwartError(f"Stalwart {method}: ответ {source.base_url} не объект JSON")
    return {str(key): value for key, value in parsed.items()}


def _unwrap(method: str, operation: str, envelope: dict[str, object]) -> dict[str, object]:
    """Проверить конверт JMAP и вернуть ``result`` первого вызова.

    Значения ``error``/``notCreated``/``notUpdated`` не печатаются целиком:
    сервер может вернуть в описании присланный патч, а в патче — пароль.
    Наружу идут только тип ошибки и идентификаторы отвергнутых объектов.
    """
    responses = envelope.get("methodResponses")
    if not isinstance(responses, list) or not responses:
        raise MailStalwartError(f"{operation}: пустой ответ Stalwart на {method}")
    first = responses[0]
    if not isinstance(first, list) or len(first) < _METHOD_RESPONSE_PARTS:
        raise MailStalwartError(f"{operation}: неожиданный ответ Stalwart на {method}")
    name, result = first[0], first[1]
    if name == "error":
        error_type = result.get("type") if isinstance(result, dict) else None
        raise MailStalwartError(f"{operation}: Stalwart вернул ошибку на {method}: {error_type}")
    if not isinstance(result, dict):
        raise MailStalwartError(f"{operation}: неожиданный результат Stalwart на {method}")
    for rejected_key in ("notCreated", "notUpdated"):
        rejected = result.get(rejected_key)
        if isinstance(rejected, dict) and rejected:
            raise MailStalwartError(
                f"{operation}: Stalwart отверг изменение ({rejected_key}: {sorted(rejected)})"
            )
    return result


async def _call(
    source: MailStalwartConfig,
    admin_password: str,
    method: str,
    arguments: dict[str, object],
    *,
    operation: str,
) -> dict[str, object]:
    # В лог идут операция (адрес) и метод; аргументы и секрет — никогда.
    _LOGGER.debug("Stalwart %s: %s", operation, method)
    envelope = await asyncio.to_thread(_http_jmap, source, admin_password, method, arguments)
    return _unwrap(method, operation, envelope)


async def _resolve_password(ctx: ActionContext, source: MailStalwartConfig) -> str:
    secret = await ctx.secret(source.admin_password_ref)
    return secret.get_secret_value()


def _split_address(operation: str, address: str) -> tuple[str, str]:
    local_part, separator, domain = address.rpartition("@")
    if not separator or not local_part or not domain:
        raise MailStalwartError(f"{operation}: адрес {address} не содержит домен")
    return local_part, domain.lower()


def _result_list(result: dict[str, object], operation: str) -> list[object]:
    value = result.get("list")
    if not isinstance(value, list):
        raise MailStalwartError(f"{operation}: ответ Stalwart без списка 'list'")
    return value


async def _domain_id(
    source: MailStalwartConfig,
    admin_password: str,
    domain: str,
    *,
    operation: str,
    address: str,
) -> str:
    result = await _call(source, admin_password, "x:Domain/get", {}, operation=operation)
    for entry in _result_list(result, operation):
        if isinstance(entry, dict) and str(entry.get("name", "")).lower() == domain:
            return str(entry["id"])
    raise MailStalwartError(f"{operation}: домен {domain} адреса {address} не найден")


def _permission_map(value: object) -> dict[str, object]:
    """Копия карты прав из ``permissions``; не-словарь — пустая карта."""
    if not isinstance(value, dict):
        return {}
    return {str(name): granted for name, granted in value.items()}


def _permissions_for_enabled(permissions: object, *, enabled: bool) -> dict[str, object]:
    """Собрать ``permissions`` учётной записи, сохранив её политику прав.

    Меняется только собственный override ``authenticate``. Режим
    (``@type``) сохраняется, ``Inherit`` повышается до ``Merge`` лишь при
    появлении локального override, пустые карты не пишутся, а когда не
    остаётся ничего, результатом снова ``Inherit``.
    """
    current = permissions if isinstance(permissions, dict) else {}
    raw_mode = current.get(_TYPE_KEY)
    mode = raw_mode if raw_mode in _PERMISSION_MODES else "Inherit"
    enabled_permissions = _permission_map(current.get("enabledPermissions"))
    disabled_permissions = _permission_map(current.get("disabledPermissions"))
    if enabled:
        disabled_permissions.pop("authenticate", None)
        # Replace не наследует права: без явного разрешения вход остаётся закрыт.
        if mode == "Replace":
            enabled_permissions["authenticate"] = True
    else:
        disabled_permissions["authenticate"] = True
    if not enabled_permissions and not disabled_permissions:
        return {_TYPE_KEY: "Inherit"}
    if mode == "Inherit":
        mode = "Merge"
    result: dict[str, object] = {_TYPE_KEY: mode}
    if enabled_permissions:
        result["enabledPermissions"] = enabled_permissions
    if disabled_permissions:
        result["disabledPermissions"] = disabled_permissions
    return result


def _is_enabled(account: dict[str, object]) -> bool:
    """Собственный override ``authenticate``, а не полная оценка прав.

    Это состояние учётной записи, а не результат вычисления унаследованных
    прав ролей и тенанта. ``False`` — когда ``authenticate`` стоит в
    ``disabledPermissions``. Под ``Replace`` собственная карта
    ``enabledPermissions`` исчерпывающая: без явного разрешения ``authenticate``
    вход запрещён, поэтому такого ящика тоже считаем выключенным. Во всех
    остальных режимах отсутствие запрета означает ``True``.
    """
    permissions = account.get("permissions")
    if not isinstance(permissions, dict):
        return True
    disabled = permissions.get("disabledPermissions")
    if isinstance(disabled, dict) and disabled.get("authenticate"):
        return False
    if permissions.get(_TYPE_KEY) == "Replace":
        enabled = permissions.get("enabledPermissions")
        return isinstance(enabled, dict) and bool(enabled.get("authenticate"))
    return True


def _quota_bytes(account: dict[str, object]) -> int | None:
    quotas = account.get("quotas")
    if not isinstance(quotas, dict):
        return None
    value = quotas.get("maxDiskQuota")
    return value if isinstance(value, int) else None


def _used_bytes(account: dict[str, object]) -> int | None:
    value = account.get("usedDiskQuota")
    return value if isinstance(value, int) else None


def _address_of(account: dict[str, object], fallback: str) -> str:
    email = account.get("emailAddress")
    if isinstance(email, str) and email:
        return email
    return fallback


def _parse_mailbox(account: dict[str, object]) -> MailboxOut:
    return MailboxOut(
        id=str(account["id"]),
        address=_address_of(account, str(account.get("name", ""))),
        enabled=_is_enabled(account),
        quota_bytes=_quota_bytes(account),
        used_bytes=_used_bytes(account),
    )


async def _resolve_account(
    source: MailStalwartConfig,
    admin_password: str,
    address: str,
    *,
    operation: str,
) -> dict[str, object]:
    local_part, domain = _split_address(operation, address)
    domain_id = await _domain_id(
        source, admin_password, domain, operation=operation, address=address
    )
    result = await _call(source, admin_password, _ACCOUNT_GET, {}, operation=operation)
    target = address.lower()
    for account in _result_list(result, operation):
        if not isinstance(account, dict) or account.get(_TYPE_KEY) != "User":
            continue
        email = account.get("emailAddress")
        matches_email = isinstance(email, str) and email.lower() == target
        matches_name = (
            str(account.get("name", "")).lower() == local_part.lower()
            and str(account.get("domainId", "")) == domain_id
        )
        if matches_email or matches_name:
            return account
    raise MailStalwartError(f"{operation}: ящик {address} не найден в Stalwart")


async def _reread_account(
    source: MailStalwartConfig,
    admin_password: str,
    account_id: str,
    *,
    operation: str,
    address: str,
) -> dict[str, object]:
    result = await _call(source, admin_password, _ACCOUNT_GET, {}, operation=operation)
    for account in _result_list(result, operation):
        if isinstance(account, dict) and str(account.get("id")) == account_id:
            return account
    raise MailStalwartError(f"{operation}: ящик {address} не найден после изменения")


class ListMailboxesIn(BaseModel):
    source: MailStalwartConfig = Field(
        title=_CONNECTION_TITLE,
        description=_CONNECTION_DESCRIPTION,
    )


class MailboxesOut(BaseModel):
    mailboxes: list[MailboxOut]


@action(
    "mail.list_mailboxes",
    inputs=ListMailboxesIn,
    outputs=MailboxesOut,
    example_output={
        "mailboxes": [
            {
                "id": "a1b2c3",
                "address": "jdoe@example.com",
                "enabled": True,
                "quota_bytes": 1073741824,
                "used_bytes": 1048576,
            }
        ]
    },
)
async def list_mailboxes(ctx: ActionContext, inp: ListMailboxesIn) -> MailboxesOut:
    admin_password = await _resolve_password(ctx, inp.source)
    operation = "mail.list_mailboxes"
    result = await _call(inp.source, admin_password, _ACCOUNT_GET, {}, operation=operation)
    mailboxes: list[MailboxOut] = []
    for account in _result_list(result, operation):
        if not isinstance(account, dict) or account.get(_TYPE_KEY) != "User":
            continue
        mailboxes.append(_parse_mailbox(account))
    return MailboxesOut(mailboxes=mailboxes)


class GetMailboxIn(BaseModel):
    source: MailStalwartConfig = Field(
        title=_CONNECTION_TITLE,
        description=_CONNECTION_DESCRIPTION,
    )
    address: EmailStr = Field(
        title=_MAILBOX_ADDRESS_TITLE,
        description="Адрес электронной почты ящика.",
    )


@action(
    "mail.get_mailbox",
    inputs=GetMailboxIn,
    outputs=MailboxOut,
    example_output={
        "id": "a1b2c3",
        "address": "jdoe@example.com",
        "enabled": True,
        "quota_bytes": 1073741824,
        "used_bytes": 1048576,
    },
)
async def get_mailbox(ctx: ActionContext, inp: GetMailboxIn) -> MailboxOut:
    admin_password = await _resolve_password(ctx, inp.source)
    account = await _resolve_account(
        inp.source, admin_password, str(inp.address), operation="mail.get_mailbox"
    )
    return _parse_mailbox(account)


class CreateMailboxIn(BaseModel):
    source: MailStalwartConfig = Field(
        title=_CONNECTION_TITLE,
        description=_CONNECTION_DESCRIPTION,
    )
    address: EmailStr = Field(
        title=_MAILBOX_ADDRESS_TITLE,
        description="Адрес электронной почты создаваемого ящика.",
    )
    password: SecretStr = Field(
        title="Пароль ящика",
        description="Начальный пароль ящика; в ответе и логах не появляется.",
    )


def _complete_lookup(result: dict[str, object]) -> list[dict[str, object]]:
    if "notFound" in result and not isinstance(result["notFound"], list):
        raise MailStalwartError("Availability lookup is malformed")
    if result.get("notFound", []) or result.get("notUpdated", {}) or result.get("hasMore", False):
        raise MailStalwartError("Availability lookup is incomplete")
    rows = _result_list(result, _CHECK_MAILBOX_CREATE)
    if any(not isinstance(row, dict) or not isinstance(row.get("id"), str) for row in rows):
        raise MailStalwartError("Availability lookup is malformed")
    if len({row["id"] for row in rows if isinstance(row, dict)}) != len(rows):
        raise MailStalwartError("Availability lookup is ambiguous")
    return [row for row in rows if isinstance(row, dict)]


def _alias_occupies_address(alias: object, local: str, domain_id: object) -> bool:
    if (
        not isinstance(alias, dict)
        or not isinstance(alias.get("name"), str)
        or not isinstance(alias.get("domainId"), str)
        or not isinstance(alias.get("enabled"), bool)
    ):
        raise MailStalwartError("Availability alias identity is malformed")
    return str(alias["name"]).casefold() == local.casefold() and alias["domainId"] == domain_id


def _account_occupies_address(
    account: dict[str, object], local: str, domain_id: object, address: str
) -> bool:
    if not isinstance(account.get("name"), str) or not isinstance(account.get("domainId"), str):
        raise MailStalwartError("Availability account identity is malformed")
    aliases = account.get("aliases")
    if not isinstance(aliases, dict):
        raise MailStalwartError("Availability alias ownership is not established")
    occupied = False
    for alias in aliases.values():
        occupied |= _alias_occupies_address(alias, local, domain_id)
    email = account.get("emailAddress")
    if email is not None and not isinstance(email, str):
        raise MailStalwartError("Availability address is malformed")
    return (
        occupied
        or (
            str(account["name"]).casefold() == local.casefold() and account["domainId"] == domain_id
        )
        or (isinstance(email, str) and email.casefold() == address.casefold())
    )


@action(_CHECK_MAILBOX_CREATE, inputs=GetMailboxIn, outputs=FormCheckResult, form_check=True)
async def check_mailbox_create(ctx: ActionContext, inp: GetMailboxIn) -> FormCheckResult:
    try:
        password = await _resolve_password(ctx, inp.source)
        local, domain = _split_address(_CHECK_MAILBOX_CREATE, str(inp.address))
        domains = _complete_lookup(
            await _call(inp.source, password, "x:Domain/get", {}, operation=_CHECK_MAILBOX_CREATE)
        )
        matches = [
            row
            for row in domains
            if isinstance(row.get("name"), str) and str(row["name"]).casefold() == domain.casefold()
        ]
        if len(matches) != 1 or any(not isinstance(row.get("name"), str) for row in domains):
            raise MailStalwartError("Availability domain is not authoritative")
        accounts = _complete_lookup(
            await _call(inp.source, password, _ACCOUNT_GET, {}, operation=_CHECK_MAILBOX_CREATE)
        )
        occupied = False
        for account in accounts:
            occupied |= _account_occupies_address(
                account, local, matches[0]["id"], str(inp.address)
            )
        issues = [FormCheckIssue(input_path="/address", reason_code="occupied")] if occupied else []
        return FormCheckResult(valid=not issues, issues=issues)
    except Exception:
        raise MailStalwartError("Mailbox availability could not be established") from None


@action(
    "mail.create_mailbox",
    inputs=CreateMailboxIn,
    outputs=MailboxOut,
    example_output={
        "id": "a1b2c3",
        "address": "jdoe@example.com",
        "enabled": True,
        "quota_bytes": None,
        "used_bytes": 0,
    },
)
async def create_mailbox(ctx: ActionContext, inp: CreateMailboxIn) -> MailboxOut:
    operation = "mail.create_mailbox"
    admin_password = await _resolve_password(ctx, inp.source)
    address = str(inp.address)
    local_part, domain = _split_address(operation, address)
    domain_id = await _domain_id(
        inp.source, admin_password, domain, operation=operation, address=address
    )
    arguments: dict[str, object] = {
        "create": {
            "c": {
                _TYPE_KEY: "User",
                "name": local_part,
                "domainId": domain_id,
                "credentials": {
                    "0": {_TYPE_KEY: "Password", "secret": inp.password.get_secret_value()}
                },
                "roles": {_TYPE_KEY: "User"},
                "permissions": {_TYPE_KEY: "Inherit"},
                "encryptionAtRest": {_TYPE_KEY: "Disabled"},
                "quotas": {},
                "memberGroupIds": {},
                "aliases": {},
            }
        }
    }
    result = await _call(inp.source, admin_password, _ACCOUNT_SET, arguments, operation=operation)
    created = result.get("created")
    entry = created.get("c") if isinstance(created, dict) else None
    created_id = entry.get("id") if isinstance(entry, dict) else None
    if not isinstance(created_id, str):
        raise MailStalwartError(f"{operation}: Stalwart не подтвердил создание ящика {address}")
    account = await _reread_account(
        inp.source, admin_password, created_id, operation=operation, address=address
    )
    return _parse_mailbox(account)


class SetPasswordIn(BaseModel):
    source: MailStalwartConfig = Field(
        title=_CONNECTION_TITLE,
        description=_CONNECTION_DESCRIPTION,
    )
    address: EmailStr = Field(
        title=_MAILBOX_ADDRESS_TITLE,
        description="Адрес электронной почты ящика, которому меняют пароль.",
    )
    password: SecretStr = Field(
        title="Новый пароль",
        description="Новый пароль ящика; в ответе и логах не появляется.",
    )


class SetPasswordOut(BaseModel):
    address: str
    credentials: int


def _password_credential_count(account: dict[str, object]) -> int:
    credentials = account.get("credentials")
    if not isinstance(credentials, dict):
        return 0
    return sum(
        1
        for credential in credentials.values()
        if isinstance(credential, dict) and credential.get(_TYPE_KEY) == "Password"
    )


@action(
    "mail.set_password",
    inputs=SetPasswordIn,
    outputs=SetPasswordOut,
    example_output={"address": "jdoe@example.com", "credentials": 1},
)
async def set_password(ctx: ActionContext, inp: SetPasswordIn) -> SetPasswordOut:
    operation = "mail.set_password"
    admin_password = await _resolve_password(ctx, inp.source)
    address = str(inp.address)
    account = await _resolve_account(inp.source, admin_password, address, operation=operation)
    account_id = str(account["id"])
    arguments: dict[str, object] = {
        "update": {
            account_id: {
                "credentials": {
                    "0": {_TYPE_KEY: "Password", "secret": inp.password.get_secret_value()}
                }
            }
        }
    }
    await _call(inp.source, admin_password, _ACCOUNT_SET, arguments, operation=operation)
    refreshed = await _reread_account(
        inp.source, admin_password, account_id, operation=operation, address=address
    )
    return SetPasswordOut(
        address=_address_of(refreshed, address),
        credentials=_password_credential_count(refreshed),
    )


class SetEnabledIn(BaseModel):
    source: MailStalwartConfig = Field(
        title=_CONNECTION_TITLE,
        description=_CONNECTION_DESCRIPTION,
    )
    address: EmailStr = Field(
        title=_MAILBOX_ADDRESS_TITLE,
        description="Адрес электронной почты ящика, которому меняют доступ.",
    )
    enabled: bool = Field(
        title="Включить ящик",
        description="True — разрешить вход в ящик, False — запретить.",
    )


@action(
    "mail.set_enabled",
    inputs=SetEnabledIn,
    outputs=MailboxOut,
    example_output={
        "id": "a1b2c3",
        "address": "jdoe@example.com",
        "enabled": False,
        "quota_bytes": 1073741824,
        "used_bytes": 1048576,
    },
)
async def set_enabled(ctx: ActionContext, inp: SetEnabledIn) -> MailboxOut:
    operation = "mail.set_enabled"
    admin_password = await _resolve_password(ctx, inp.source)
    address = str(inp.address)
    account = await _resolve_account(inp.source, admin_password, address, operation=operation)
    account_id = str(account["id"])
    permissions = _permissions_for_enabled(account.get("permissions"), enabled=inp.enabled)
    arguments: dict[str, object] = {"update": {account_id: {"permissions": permissions}}}
    await _call(inp.source, admin_password, _ACCOUNT_SET, arguments, operation=operation)
    refreshed = await _reread_account(
        inp.source, admin_password, account_id, operation=operation, address=address
    )
    return _parse_mailbox(refreshed)

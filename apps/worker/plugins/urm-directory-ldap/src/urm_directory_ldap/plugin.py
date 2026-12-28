"""Провайдер ``directory.ldap``: диалекты AD/OpenLDAP как данные (D-6).

Контракт провайдера и действий описан в ``docs/ru/connectors.md``. Кроме
чтения людей и групп здесь есть действия, меняющие каталог:
``directory.create_user`` (создание человека с начальным паролем),
``directory.update_profile``, ``directory.update_profile_observed`` и
``directory.rename_user_managed`` (смена RDN в текущем parent с critical
assertion и чтением той же immutable identity) и ``directory.delete_object``
(одно условное Delete учётки, группы или пустого OU по immutable UUID).
Жизненный цикл групп и OU ведут ``directory.create_ou``, ``directory.update_ou``,
``directory.rename_ou`` и одноимённые ``*_group``: создание доказывает
provider-assigned immutable identity, а update/rename выполняются только при
critical assertion RFC 4528. Все они выключены по умолчанию и выполняются,
только если источник явно разрешил записи ключом ``allow_writes``.

Managed create требует immutable identity из подтверждения своей операции:
critical post-read для OpenLDAP или ADWS ResourceCreated (objectGUID) для AD.
DN остается locator, а совпадение логина или атрибутов не доказывает владение.
Потерянное подтверждение оставляет unknown и не разрешает повтор Add.
Preflight исключает видимые коллизии; глобальная уникальность при скрытых ACL
записях остается политикой каталога.

Чтение каталога проверяет код результата каждого поиска и
пагинируется (``paged_size=500``) — иначе обрыв/ACL/sizelimit молча отдали бы
пустой список и API пометил бы весь каталог исчезнувшим, а серверы режут
список по sizelimit (OpenLDAP — 500, AD MaxPageSize — 1000). Повреждённая
запись пропускается со счётчиком, батч останавливается только если повреждено
больше половины. Конфиг ``user_filter`` сужает поиск людей (к группам не
применяется). Для AD членство групп запрашивается диапазонно
(``member;range=0-*``) и склеивается обратно в ``member``.
"""

from __future__ import annotations

import asyncio
import logging
import re
import ssl
from collections.abc import Mapping, Sequence
from datetime import UTC, datetime, timedelta
from typing import Any, Literal, NamedTuple, Protocol, Self, TypedDict

import ldap3
from ldap3.utils.conv import escape_filter_chars
from pydantic import (
    BaseModel,
    ConfigDict,
    Field,
    SecretStr,
    ValidationError,
    ValidationInfo,
    field_validator,
    model_validator,
)

from urm_directory_ldap.effect_phase import EffectPhase, run_effect_async
from urm_directory_ldap.identity import decode_identity
from urm_directory_ldap.resource_read import RESOURCE_SPEC, resource_read
from urm_worker.plugins import (
    ActionContext,
    Capabilities,
    DirectoryProvider,
    FormCheckIssue,
    FormCheckResult,
    SecretRef,
    action,
)
from urm_worker.plugins.capabilities import MembershipWriteOutcome, MembershipWriteRequest
from urm_worker.plugins.resources import (
    ResourceActionInput,
    ResourceCollectionTarget,
    ResourceError,
    ResourceGetRequest,
    ResourceListRequest,
    ResourceObject,
    ResourceObjectTarget,
    ResourceOperationResult,
    ResourcePage,
    ResourceProbeRequest,
    ResourceProbeResult,
    validate_operation,
)

_LOGGER = logging.getLogger(__name__)
_CONNECTION_TITLE = "Параметры подключения к LDAP"
_CONNECTION_DESCRIPTION = "Каталог LDAP и учётные данные для подключения."


class ProtectedAttribute(NamedTuple):
    """Атрибут учётных данных/состояния учётки и его OID — данные диалекта.

    Поля ``name``/``oid`` нейтральны: имя LDAP-атрибута хранится значением, а
    не ключом словаря, иначе сканер секретов принимает его за учётные данные
    (``userPassword`` — это имя атрибута, а не пароль). Сам OID нужен рядом с
    именем, потому что сравнение только по имени обходится записью того же
    атрибута в числовой форме (``2.5.4.35``)."""

    name: str
    oid: str


class DisableMechanism(NamedTuple):
    """Признак выключенности учётки — данные диалекта (D-6).

    ``kind`` выбирает форму записи, а не имя диалекта: ``bitmask`` — бит в
    числовом атрибуте (AD ``userAccountControl``: ``disabled_bit`` ставится при
    выключении и снимается при включении); ``attribute`` — присутствие
    атрибута со значением ``disabled_value`` (OpenLDAP ppolicy
    ``pwdAccountLockedTime``: запись в прошлом, удаление — включение)."""

    kind: Literal["bitmask", "attribute"]
    attribute: str
    disabled_bit: int = 0
    disabled_value: str = ""


class PasswordMechanism(NamedTuple):
    """Как диалект записывает пароль — данные, а не ветка по имени (D-6).

    ``kind="modify_unicode_pwd"`` — ``modify`` атрибута ``attribute``:
    ``unicodePwd`` в UTF-16LE в кавычках, как его требует AD; RFC 3062 AD не
    реализует. ``kind="password_modify"`` — расширенная операция RFC 3062
    Password Modify над ``attribute`` (OpenLDAP, в том числе под ppolicy).
    ``attribute`` — сам атрибут пароля: он же защищённый (см.
    ``protected_attributes``), он же цель записи."""

    kind: Literal["modify_unicode_pwd", "password_modify"]
    attribute: str


class DialectAttributes(BaseModel):
    """Один диалект LDAP как данные: карта атрибутов, объектных классов и
    правил создания записи.

    ``user_rdn_attribute`` — атрибут RDN для DN учётки человека, а
    ``user_create_object_classes`` — цепочка ``objectClass`` (от ``top`` к
    структурному классу), с которой учётка создаётся, кроме AD, где сервер
    разворачивает ``user`` сам. ``protected_attributes`` — перечень
    ``ProtectedAttribute`` (имя + OID) для учётных данных и состояния учётки,
    которые профиль не меняет. ``disable_mechanism`` описывает наблюдение
    состояния учётки при чтении. Все поля выбраны диалектом.
    """

    user_object_class: str
    user_login_attribute: str
    #: OpenLDAP: groupOfNames+posixGroup; AD: group.
    group_object_classes: tuple[str, ...]
    protected_attributes: tuple[ProtectedAttribute, ...]
    disable_mechanism: DisableMechanism
    user_required_attribute: str | None = None
    #: objectClass, отправляемые при создании: AD разворачивает ``user`` до
    #: ``top``/``person``/``organizationalPerson`` сам, OpenLDAP superiors не
    #: достраивает — там их надо перечислить явно.
    user_create_object_classes: tuple[str, ...] = ()
    #: Атрибут RDN новой записи и то, чем он заполняется: OpenLDAP — ``uid``
    #: логином, AD — ``cn`` полным именем (сервер сам копирует RDN в ``cn``;
    #: поэтому код 68 при создании может значить коллизию имён).
    user_rdn_attribute: str = "cn"
    user_rdn_uses_login: bool = False
    #: Атрибут, которому отдаётся полное имя: OpenLDAP — ``cn``, AD —
    #: ``displayName``.
    user_full_name_attribute: str = "cn"
    #: Куда кладётся пароль и как он кодируется: OpenLDAP — ``userPassword``
    #: открытым текстом под ppolicy через RFC 3062 (slapd хеширует сам), AD —
    #: ``unicodePwd`` в UTF-16LE в кавычках через ``modify`` (обычный
    #: ``userPassword`` в AD сообщает об успехе, но NT-хеш не ставит).
    password_mechanism: PasswordMechanism
    #: Метрики учётной записи, которых требует отчётность: атрибуты, которые
    #: диалект запрашивает и умеет разбирать. Пустая цепочка — у диалекта таких
    #: метрик нет (OpenLDAP), и выдумывать их из других атрибутов нельзя.
    account_metric_attributes: tuple[str, ...] = ()


# Атрибут членства группы одинаков у AD `group` и OpenLDAP `groupOfNames`
# (deploy/compose/README.md) — дialект-независимая часть контракта.
_GROUP_MEMBER_ATTRIBUTE = "member"

# Атрибут членства `posixGroup` — uid, не DN (RFC 2307). POSIX-группа не
# называет членство DN-значением, поэтому `memberUid` нельзя писать как
# `member`: разрешение uid→DN делает reader по полному срезу людей.
_POSIX_MEMBER_ATTRIBUTE = "memberUid"

# Первичная GID пользователя (`gidNumber`): отдельное наблюдение, НЕ
# удаляемое дополнительное членство. Если `posixGroup.memberUid` совпадает с
# `gidNumber` учётки, это первичная группа, а не выданное участие.
_GID_NUMBER_ATTRIBUTE = "gidNumber"

#: Атрибуты метрик учётной записи, которые читает диалект, где они есть (AD):
#: ``lastLogonTimestamp``/``lastLogon`` — вход, ``pwdLastSet`` — смена пароля,
#: ``accountExpires`` — срок, ``lockoutTime`` — блокировка, ``badPwdCount`` —
#: неудачные пароли, ``whenCreated``/``whenChanged`` — создание и изменение.
#: OpenLDAP их не запрашивает и не отдаёт: метрик там нет, а не «нет данных».
_ACCOUNT_METRIC_ATTRIBUTES = (
    "lastLogonTimestamp",
    "lastLogon",
    "pwdLastSet",
    "accountExpires",
    "lockoutTime",
    "badPwdCount",
    "whenCreated",
    "whenChanged",
)

#: Объектные классы групп, которые читатель считает каноническими в OpenLDAP.
#: `groupOfNames` (DN-членство, `member`) и `posixGroup` (uid-членство,
#: `memberUid`) — две формы одной сущности «группа», объединяются одним
#: поиском, а не ветвлением по диалекту.
_OPENLDAP_GROUP_OBJECT_CLASSES = ("groupOfNames", "posixGroup")

#: Дополнительный класс OpenLDAP, разрешающий двойной членство-набор:
#: ``member`` (DN) и ``memberUid`` (uid) в одной группе ``posixGroup``.
_EXTENSIBLE_OBJECT_CLASS = "extensibleObject"

#: Поддержка управления членством по наблюдаемому объектному классу группы.
#: Типизированное значение провенанса: UI/API не угадывают по имени группы.
GroupMembershipSupport = Literal["member_dn", "posix_member_uid", "mixed", "unsupported"]

#: Как писать членство: `member` DN-значением. AD `group` и OpenLDAP
#: `groupOfNames` — поддержаны; `posixGroup`/смешанные/неизвестные — нет.

_MEMBERSHIP_PROTECTED_ATTRIBUTES = (
    ProtectedAttribute(name="member", oid="2.5.4.31"),
    ProtectedAttribute(name="memberUid", oid="1.3.6.1.1.1.1.12"),
    ProtectedAttribute(name="gidNumber", oid="1.3.6.1.1.1.1.1"),
    ProtectedAttribute(name="objectClass", oid="2.5.4.0"),
)


_ADWS_HOST = re.compile(r"^[A-Za-z0-9]([A-Za-z0-9.-]{0,251}[A-Za-z0-9])?$")
_ADWS_SERVICE = re.compile(r"^[a-z][a-z0-9-]{0,62}$")

_DIALECT_ATTRIBUTES: dict[str, DialectAttributes] = {
    "active_directory": DialectAttributes(
        user_object_class="user",
        user_login_attribute="sAMAccountName",
        # OID подтверждены схемой живого AD: ldbsearch -b
        # "CN=Schema,CN=Configuration,..." (unicodePwd 1.2.840.113556.1.4.90,
        # userAccountControl 1.2.840.113556.1.4.8, lockoutTime 1.2.840.113556.1.4.662).
        # ``userPassword`` в AD не несёт смысла, но имя и OID обязаны быть
        # отвергнуты и здесь: иначе атрибут прошёл бы на диалекте, где его нет.
        protected_attributes=(
            *_MEMBERSHIP_PROTECTED_ATTRIBUTES,
            ProtectedAttribute(name="userPassword", oid="2.5.4.35"),
            ProtectedAttribute(name="unicodePwd", oid="1.2.840.113556.1.4.90"),
            ProtectedAttribute(name="userAccountControl", oid="1.2.840.113556.1.4.8"),
            ProtectedAttribute(name="lockoutTime", oid="1.2.840.113556.1.4.662"),
        ),
        # ACCOUNTDISABLE (0x2) используется при чтении состояния учётки.
        disable_mechanism=DisableMechanism(
            kind="bitmask",
            attribute="userAccountControl",
            disabled_bit=0x2,
        ),
        group_object_classes=("group",),
        # В AD у людей и служебных/bind-учёток один objectClass=user — схема
        # их не различает. Харнесс (и типовая практика AD) проставляет mail
        # только людям (seed-directory.py: ensure_people задаёт
        # --mail-address, ensure_service_account — нет), это же нужно
        # дальше для mail.*/notify.* — используем как признак «это человек».
        user_required_attribute="mail",
        user_create_object_classes=("user",),
        user_rdn_attribute="cn",
        user_rdn_uses_login=False,
        user_full_name_attribute="displayName",
        password_mechanism=PasswordMechanism(kind="modify_unicode_pwd", attribute="unicodePwd"),
        account_metric_attributes=_ACCOUNT_METRIC_ATTRIBUTES,
    ),
    "openldap": DialectAttributes(
        user_object_class="inetOrgPerson",
        user_login_attribute="uid",
        # userPassword — RFC 4519 (2.5.4.35); pwdAccountLockedTime — OID
        # ppolicy OpenLDAP. Подтверждены живым сервером в пробе FIX 8: modify
        # по каждому OID принят, а неизвестный числовой OID сервер отвергает.
        protected_attributes=(
            *_MEMBERSHIP_PROTECTED_ATTRIBUTES,
            ProtectedAttribute(name="userPassword", oid="2.5.4.35"),
            ProtectedAttribute(name="pwdAccountLockedTime", oid="1.3.6.1.4.1.42.2.27.8.1.23"),
        ),
        # pwdAccountLockedTime в прошлом (обобщённое время 0000-01-01) — учётка
        # выключена только при действующей ppolicy с ``pwdLockout: TRUE``.
        # Managed state доказывает это по ``pwdPolicySubentry`` цели и объекту
        # политики; без доказанного enforcement запись атрибута — молчаливый
        # no-op, поэтому state не рекламируется и отклоняется до Modify.
        # Включение и unlock — удаление атрибута.
        disable_mechanism=DisableMechanism(
            kind="attribute",
            attribute="pwdAccountLockedTime",
            disabled_value="000001010000Z",
        ),
        group_object_classes=_OPENLDAP_GROUP_OBJECT_CLASSES,
        user_create_object_classes=("inetOrgPerson", "organizationalPerson", "person"),
        user_rdn_attribute="uid",
        user_rdn_uses_login=True,
        user_full_name_attribute="cn",
        password_mechanism=PasswordMechanism(kind="password_modify", attribute="userPassword"),
    ),
}


#: Метаданные отчётности в схеме конфигурации: какие канонические метрики
#: учётной записи отдаёт источник этого типа. Это не поля ввода — значения
#: приходят из каталога при синхронизации, а подписи нужны порталу, чтобы
#: показать состав метрик без словаря по именам ключей. Значение — JSON-словарь
#: аннотации: pydantic принимает его как ``JsonDict`` схемы.
_ACCOUNT_REPORT_METRICS: dict[str, Any] = {
    "last_login_at": {
        "title": "Последний вход",
        "description": "Время последнего входа в домен (AD lastLogonTimestamp/lastLogon).",
    },
    "password_changed_at": {
        "title": "Смена пароля",
        "description": "Когда пароль был изменён (AD pwdLastSet).",
    },
    "account_expires_at": {
        "title": "Срок действия учётной записи",
        "description": "Когда учётная запись истекает (AD accountExpires); пусто — без срока.",
    },
    "locked_at": {
        "title": "Блокировка",
        "description": "Когда учётная запись заблокирована (AD lockoutTime).",
    },
    "bad_password_count": {
        "title": "Неудачные пароли",
        "description": "Число неудачных попыток ввода пароля (AD badPwdCount).",
    },
    "password_must_change": {
        "title": "Требуется смена пароля",
        "description": "Пароль обязан быть сменён при следующем входе (AD pwdLastSet=0).",
    },
    "created_at": {
        "title": "Создание учётной записи",
        "description": "Когда запись создана в каталоге (AD whenCreated).",
    },
    "changed_at": {
        "title": "Изменение учётной записи",
        "description": "Когда запись последний раз изменена (AD whenChanged).",
    },
}


class LdapConfig(BaseModel):
    """``config_schema`` провайдера — используется и как тип поля ``source`` во входах действий."""

    #: ``x-urm-report-metrics`` — аннотация схемы, а не поле ввода: конфиг
    #: валидируется по ``properties``/``required``, которые она не трогает.
    model_config = ConfigDict(
        json_schema_extra={"x-urm-report-metrics": _ACCOUNT_REPORT_METRICS},
    )

    dialect: Literal["active_directory", "openldap"] = Field(
        title="Диалект LDAP",
        description="Тип сервера: Active Directory или OpenLDAP.",
    )
    user_create_enabled: bool | None = Field(
        default=None,
        strict=True,
        title="Начальное состояние учётной записи AD",
        description=(
            "Для AD явно выберите включённую или отключённую учётную запись; "
            "включённой необходим начальный пароль."
        ),
    )

    @field_validator("user_create_enabled")
    @classmethod
    def _ad_create_policy_only(cls, value: bool | None, info: ValidationInfo) -> bool | None:
        if value is not None and info.data.get("dialect") != "active_directory":
            raise ValueError("initial account state is supported only for Active Directory")
        return value

    mode: Literal["ldaps", "starttls", "plain"] = Field(
        title="Режим шифрования",
        description="Защита канала: LDAPS (TLS сразу), STARTTLS или без шифрования (plain).",
    )
    hosts: list[str] = Field(
        min_length=1,
        title="Адреса серверов",
        description="Список адресов контроллеров домена или LDAP-серверов.",
    )
    port: int = Field(
        default=636,
        title="Порт",
        description="TCP-порт сервера (обычно 636 для LDAPS или 389 для STARTTLS).",
    )
    base_dn: str = Field(
        title="Базовый DN",
        description="Корень поиска в каталоге, например dc=example,dc=com.",
    )
    user_parent_dn: str | None = Field(
        default=None,
        title="Родительский DN людей",
        description="Контейнер для новых записей людей (если пусто — Базовый DN).",
    )
    ou_parent_dn: str | None = Field(
        default=None,
        title="Родительский DN подразделений",
        description="Контейнер для новых OU (если пусто — Базовый DN).",
    )
    group_parent_dn: str | None = Field(
        default=None,
        title="Родительский DN групп",
        description="Контейнер для новых групп (если пусто — Базовый DN).",
    )
    bind_dn: str = Field(
        title="DN учётной записи подключения",
        description="DN служебной учётной записи для чтения и изменения каталога.",
    )
    bind_password_ref: SecretRef = Field(
        title="Секрет для подключения",
        description="Секрет с паролем служебной учётной записи.",
    )
    ca_certificate_pem: str | None = Field(
        default=None,
        title="Корневой CA (PEM)",
        description="Сертификат корневого УЦ в формате PEM (если не в системном хранилище).",
    )
    allow_insecure_tls: bool = Field(
        default=False,
        title="Не проверять сертификат TLS",
        description=(
            "Аварийный режим для источника с недоступной цепочкой CA: отключает "
            "проверку сертификата, но не шифрование. Включайте только если "
            "администратор источника принял риск перехвата bind-пароля и данных."
        ),
    )
    user_filter: str | None = Field(
        default=None,
        title="Фильтр поиска людей",
        description="Дополнительный LDAP-фильтр людей в скобках, например (!(ou=Service)).",
    )
    allow_writes: bool = Field(
        default=False,
        title="Разрешить запись в каталог",
        description=(
            "Разрешить создание и изменение учетных записей. Изменение членства в группах "
            "доступно только в Active Directory с GUID-адресацией; OpenLDAP требует "
            "отдельного opt-in openldap_transactional_memberships и остается только для "
            "чтения членств по умолчанию."
        ),
    )
    openldap_transactional_memberships: bool = Field(
        default=False,
        strict=True,
        title="Транзакционное управление членством OpenLDAP",
        description=(
            "Разрешить управление членством OpenLDAP только для двойных групп "
            "posixGroup+extensibleObject с согласованными member и memberUid. "
            "Требует OpenLDAP, LDAPS или StartTLS, allow_writes и явные "
            "user_parent_dn и group_parent_dn."
        ),
    )
    allow_observed_writes: bool = Field(
        default=False,
        title="Разрешить негарантированные записи AD",
        description=(
            "Разрешить AD-операции move/rename/delete/password/state без native conditional "
            "write. Перед эффектом читаются objectGUID и версия, после эффекта — readback; "
            "гонка с внешним писателем остается возможной и отмечается в плане как "
            "external_writer_race. Включайте только для тестового или контролируемого AD."
        ),
    )
    adws_host: str | None = Field(
        default=None,
        title="Хост ADWS",
        description=(
            "Каноническое DNS-имя DC для managed create через ADWS (Kerberos SPN). Без него "
            "AD create возвращает unsupported до эффекта: LDAP Add не доказывает identity."
        ),
    )
    adws_username: str | None = Field(
        default=None,
        title="Учётная запись ADWS",
        description=(
            "Kerberos principal клиента (UPN или service account). Пароль берётся из "
            "bind_password_ref; поле не содержит секрета."
        ),
    )
    adws_service: str = Field(
        default="host",
        title="Сервис Kerberos ADWS",
        description="Класс сервиса SPN ADWS; SPN выводится как <сервис>/<хост ADWS>.",
    )
    adws_port: int = Field(
        default=9389,
        ge=1,
        le=65535,
        title="Порт ADWS",
        description="Порт endpoint ADWS (по умолчанию 9389).",
    )
    adws_connect_host: str | None = Field(
        default=None,
        title="Хост подключения ADWS",
        description="Необязательный адрес сокета для проброса; identity остаётся adws_host.",
    )
    adws_connect_port: int | None = Field(
        default=None,
        ge=1,
        le=65535,
        title="Порт подключения ADWS",
        description="Необязательный порт сокета для проброса; identity остаётся adws_host.",
    )
    sync_disabled_users: bool = Field(
        default=True,
        title="Синхронизировать отключённые учётные записи",
        description="Импортировать ли отключённые в каталоге учётные записи в URM.",
    )

    @field_validator("user_filter")
    @classmethod
    def _user_filter_must_be_a_parenthesized_filter(cls, value: str | None) -> str | None:
        # Синтаксис LDAP-фильтра всегда требует скобок по краям; без них фильтр
        # соберётся в мусор, который сервер отклонит — лучше отвергнуть на границе
        # конфигурации, где ошибку видно сразу.
        if value is None:
            return None
        stripped = value.strip()
        if not (stripped.startswith("(") and stripped.endswith(")")):
            raise ValueError("ожидается LDAP-фильтр в скобках, например '(!(ou=Service))'")
        return stripped

    @field_validator("adws_host", "adws_connect_host")
    @classmethod
    def _adws_host_must_be_a_hostname(cls, value: str | None) -> str | None:
        if value is None:
            return None
        if "/" in value or ":" in value or not _ADWS_HOST.fullmatch(value):
            raise ValueError("adws_host: ожидается DNS-имя без scheme, порта и пути")
        return value

    @field_validator("adws_service")
    @classmethod
    def _adws_service_must_be_a_label(cls, value: str) -> str:
        if not _ADWS_SERVICE.fullmatch(value):
            raise ValueError("adws_service: ожидается сервисный label в нижнем регистре")
        return value

    @model_validator(mode="after")
    def _openldap_transactional_memberships_require_safe_config(self) -> Self:
        if not self.openldap_transactional_memberships:
            return self
        if self.dialect != "openldap":
            raise ValueError("openldap_transactional_memberships is supported only for OpenLDAP")
        if self.mode not in ("ldaps", "starttls"):
            raise ValueError("openldap_transactional_memberships requires LDAPS or StartTLS")
        if not self.allow_writes:
            raise ValueError("openldap_transactional_memberships requires allow_writes")
        if self.user_parent_dn is None or not self.user_parent_dn.strip():
            raise ValueError("openldap_transactional_memberships requires explicit user_parent_dn")
        if self.group_parent_dn is None or not self.group_parent_dn.strip():
            raise ValueError("openldap_transactional_memberships requires explicit group_parent_dn")
        return self

    @property
    def dialect_attributes(self) -> DialectAttributes:
        return _DIALECT_ATTRIBUTES[self.dialect]


class LdapDirectory(DirectoryProvider):
    kind = "directory.ldap"
    config_schema = LdapConfig
    resources = RESOURCE_SPEC

    async def membership_write(
        self, ctx: ActionContext, config: BaseModel, request: MembershipWriteRequest
    ) -> MembershipWriteOutcome:
        from urm_directory_ldap.membership import membership_write  # noqa: PLC0415 - avoid cycle

        if not isinstance(config, LdapConfig):
            raise ResourceError("invalid_request")
        return await membership_write(ctx, config, request)

    async def resource_list(
        self, ctx: ActionContext, config: BaseModel, request: ResourceListRequest
    ) -> ResourcePage:
        if not isinstance(config, LdapConfig):
            raise ResourceError("invalid_request")
        result = await resource_read(ctx, config, request)
        assert isinstance(result, ResourcePage)
        return result

    async def resource_get(
        self, ctx: ActionContext, config: BaseModel, request: ResourceGetRequest
    ) -> ResourceObject:
        if not isinstance(config, LdapConfig):
            raise ResourceError("invalid_request")
        result = await resource_read(ctx, config, request)
        assert isinstance(result, ResourceObject)
        return result

    async def resource_probe(
        self, ctx: ActionContext, config: BaseModel, request: ResourceProbeRequest
    ) -> ResourceProbeResult:
        if not isinstance(config, LdapConfig):
            raise ResourceError("invalid_request")
        result = await resource_read(ctx, config, request)
        assert isinstance(result, ResourceProbeResult)
        return result

    def capabilities(self) -> Capabilities:
        return Capabilities(
            actions=(
                "directory.list_users",
                "directory.list_groups",
                "directory.create_user",
                "directory.check_user_create",
                "directory.update_profile",
                "directory.update_profile_observed",
                "directory.rename_user_managed",
                "directory.disable_user_managed",
                "directory.enable_user_managed",
                "directory.unlock_user_managed",
                "directory.reset_password_managed",
                "directory.move_managed",
                "directory.delete_object",
                "directory.create_ou",
                "directory.update_ou",
                "directory.rename_ou",
                "directory.create_group",
                "directory.update_group",
                "directory.rename_group",
            )
        )


class DirectoryWritesDisabledError(RuntimeError):
    """Действие меняет каталог, а источник не разрешает записи."""


class DirectoryCleartextChannelError(RuntimeError):
    """Операция с паролем запрошена по нешифрованному каналу.

    Отдельный тип, а не ``ConnectionError``: это отказ до сети, по
    конфигурации источника, и повторять его бессмысленно — надо включить
    LDAPS или StartTLS."""


class DirectoryLoginAlreadyExistsError(ValueError):
    """Новый логин уже занят другой записью — переименование остановлено.

    Отдельный тип: это отказ до любой записи, а не сбой каталога, и вызывающий
    не должен повторять действие, пока не выберет другой логин."""


class DirectoryAttributeProtectedError(ValueError):
    """Атрибут относится к учётным данным или состоянию учётки.

    Свободная запись этих имён обошла бы типизированные действия и утекла бы
    значением в payload: включённость и пароль требуют отдельного владельца
    (URM-95), блокировка — ``unlock``. Сюда же попадает числовая форма (OID)
    защищённого атрибута: ``2.5.4.35`` — тот же ``userPassword``."""


class DirectoryAttributeDescriptionError(ValueError):
    """Описание атрибута нельзя проверить как безопасное.

    Числовой OID (``2.5.4.3``) или суффикс опций (``mail;lang-en``) нельзя
    сопоставить с именем без схемы, а значит нельзя доказать, что это не
    защищённый атрибут в замаскированной форме. Принимаются только имена
    атрибутов."""


def _build_tls(config: LdapConfig, *, valid_names: list[str] | None = None) -> ldap3.Tls:
    # version=PROTOCOL_TLS_CLIENT уводит ldap3.Tls.wrap_socket в ветку голого
    # ssl.SSLContext + load_verify_locations вместо ssl.create_default_context(),
    # которая с Python 3.13/OpenSSL 3 включает VERIFY_X509_STRICT и отвергает CA
    # харнесса Samba (провижен без Authority Key Identifier). Проверка цепочки
    # и hostname остаются полными — ослабляется только эта строгая форма CA,
    # один и тот же путь для обоих диалектов.
    if config.allow_insecure_tls:
        return ldap3.Tls(
            validate=ssl.CERT_NONE,
            version=ssl.PROTOCOL_TLS_CLIENT,
            ca_certs_data=config.ca_certificate_pem,
            valid_names=None,
        )
    return ldap3.Tls(
        validate=ssl.CERT_REQUIRED,
        version=ssl.PROTOCOL_TLS_CLIENT,
        ca_certs_data=config.ca_certificate_pem,
        valid_names=valid_names,
    )


def _build_server(config: LdapConfig, *, valid_names: list[str] | None = None) -> ldap3.Server:
    if config.mode == "plain":
        return ldap3.Server(config.hosts[0], port=config.port, use_ssl=False)
    return ldap3.Server(
        config.hosts[0],
        port=config.port,
        use_ssl=config.mode == "ldaps",
        tls=_build_tls(config, valid_names=valid_names),
    )


def _bind_sync(
    config: LdapConfig,
    password: str,
    *,
    valid_names: list[str] | None = None,
) -> ldap3.Connection:
    connection = ldap3.Connection(
        _build_server(config, valid_names=valid_names),
        user=config.bind_dn,
        password=password,
    )
    if config.mode == "starttls":
        connection.open()
        connection.start_tls()
    connection.bind()
    if not connection.bound:
        raise ConnectionError(f"LDAP-бинд не удался: {connection.result}")
    return connection


def _optional(values: list[str] | None) -> str | None:
    return values[0] if values else None


def _entry_values(entry: dict[str, list[str]], name: str) -> list[str]:
    """Значения атрибута записи без учёта регистра имени: серверы нормализуют
    регистр по-разному (AD отдаёт ``sAMAccountName``, OpenLDAP — как записано),
    а код ищет контрактное имя."""
    for key, values in entry.items():
        if key.casefold() == name.casefold():
            return values
    return []


def _entry_value(entry: dict[str, list[str]], name: str) -> str | None:
    return _optional(_entry_values(entry, name))


#: Атрибуты ФИО, из которых складывается отображаемое имя (см. `_display_name`)
#: — дialект-независимая часть контракта, запрашиваются для обоих диалектов.
_DISPLAY_NAME_ATTRIBUTES = ("displayName", "cn", "givenName", "sn")


def _display_name(dn: str, entry: dict[str, list[str]], login_attribute: str) -> str:
    """Отображаемое имя учётки — часть контракта диалекта LDAP, не
    особенность конкретного каталога: AD-стиль (``displayName``) и
    OpenLDAP-стиль (``inetOrgPerson`` без ``displayName``, но с ``cn`` или
    раздельными ``givenName``/``sn``) — оба формы одного и того же
    ``inetOrgPerson``-подобного контракта, поэтому очередь одна для обоих
    диалектов, а не список атрибутов конкретного сайта.

    Порядок предпочтения: ``displayName`` → ``cn`` → ``givenName``+``sn`` →
    login-атрибут диалекта → DN, если каталог не отдал вообще ничего
    осмысленного.
    """
    display_name = _optional(entry.get("displayName"))
    if display_name:
        return display_name
    common_name = _optional(entry.get("cn"))
    if common_name:
        return common_name
    given_name = _optional(entry.get("givenName"))
    surname = _optional(entry.get("sn"))
    if given_name and surname:
        return f"{given_name} {surname}"
    login = _optional(entry.get(login_attribute))
    if login:
        return login
    return dn


#: Эпоха AD FILETIME: 100-нс интервалы с 1601-01-01 UTC (``lastLogon*``,
#: ``pwdLastSet``, ``accountExpires``, ``lockoutTime``).
_FILETIME_EPOCH = datetime(1601, 1, 1, tzinfo=UTC)
_FILETIME_EPOCH_YEAR = 1601
_NEVER_EXPIRES_YEAR = 9999

_FILETIME_TICKS_PER_MICROSECOND = 10
#: Обобщённое время LDAP (``whenCreated``/``whenChanged``): ``YYYYMMDDHHMMSS``
#: с необязательной долей секунды и обязательным ``Z``.
_GENERALIZED_TIME_RE = re.compile(r"^(\d{14})(?:\.(\d+))?Z$")


class AccountMetrics(TypedDict, total=False):
    """Канонические метрики учётной записи — только наблюдённые значения.

    Ключи совпадают с полями ``LdapUserEntry``: это одна форма для разбора
    каталога и для атрибутов учётки в API."""

    last_login_at: str
    password_changed_at: str
    account_expires_at: str
    locked_at: str
    bad_password_count: int
    created_at: str
    changed_at: str
    password_must_change: bool


def _rfc3339(moment: datetime) -> str:
    """RFC3339 в UTC с завершающим ``Z`` — форма, которую читает API."""
    return moment.astimezone(UTC).isoformat().replace("+00:00", "Z")


def _filetime_to_datetime(value: str | None) -> datetime | None:
    """AD FILETIME → ``datetime`` UTC или ``None``.

    Ноль (никогда), пустое, нечисловое и выходящее за пределы ``datetime``
    значение — отсутствие наблюдения: дата не угадывается."""
    if value is None:
        return None
    text = value.strip()
    if not text.isdecimal():
        return None
    ticks = int(text)
    if ticks <= 0:
        return None
    try:
        return _FILETIME_EPOCH + timedelta(microseconds=ticks // _FILETIME_TICKS_PER_MICROSECOND)
    except OverflowError:
        return None


def _iso_datetime(text: str) -> datetime | None:
    """Обобщённое время LDAP и ISO-строка ldap3 → ``datetime`` UTC."""
    match = _GENERALIZED_TIME_RE.match(text)
    if match is not None:
        seconds, fraction = match.groups()
        microseconds = int((fraction or "").ljust(6, "0")[:6] or 0)
        try:
            return datetime.strptime(seconds, "%Y%m%d%H%M%S").replace(
                tzinfo=UTC, microsecond=microseconds
            )
        except ValueError:
            return None
    try:
        moment = datetime.fromisoformat(text)
    except ValueError:
        return None
    return moment if moment.tzinfo is not None else moment.replace(tzinfo=UTC)


def _metric_datetime(value: object, *, filetime: bool) -> datetime | None:
    """Метрика AD как ``datetime`` независимо от формы, которую вернул ldap3:
    разобранная дата, FILETIME числом или строка ``YYYY-MM-DD HH:MM:SS+00:00``.
    ``1601-01-01`` — это ноль FILETIME, а не наблюдённая дата."""
    if isinstance(value, datetime):
        return value if value.year > _FILETIME_EPOCH_YEAR else None
    if not isinstance(value, str):
        return None
    text = value.strip()
    if filetime and text.isdecimal():
        return _filetime_to_datetime(text)
    moment = _iso_datetime(text)
    return moment if moment is not None and moment.year > _FILETIME_EPOCH_YEAR else None


def _metric_is_zero(value: object) -> bool:
    """Ноль FILETIME приходит числом, ``datetime(1601-01-01)`` или строкой."""
    if isinstance(value, datetime):
        return value.year <= _FILETIME_EPOCH_YEAR
    if isinstance(value, str):
        if value.strip() in ("0", "1601-01-01 00:00:00+00:00"):
            return True
        try:
            return datetime.fromisoformat(value.strip()).year <= _FILETIME_EPOCH_YEAR
        except ValueError:
            return False
    return value == 0


def _single_metric_value(entry: Mapping[str, Sequence[object]], name: str) -> object | None:
    """Одно значение атрибута метрики: пусто или несколько — не наблюдение."""
    values = next(
        (values for key, values in entry.items() if key.casefold() == name.casefold()), ()
    )
    if len(values) != 1:
        return None
    return values[0] or None


def _last_login_metric(entry: Mapping[str, Sequence[object]]) -> str | None:
    moments = [
        moment
        for moment in (
            _metric_datetime(_single_metric_value(entry, "lastLogonTimestamp"), filetime=True),
            _metric_datetime(_single_metric_value(entry, "lastLogon"), filetime=True),
        )
        if moment is not None
    ]
    return _rfc3339(max(moments)) if moments else None


def _password_metric(entry: Mapping[str, Sequence[object]]) -> tuple[str | None, bool | None]:
    value = _single_metric_value(entry, "pwdLastSet")
    if value is None:
        return None, None
    if _metric_is_zero(value):
        return None, True
    moment = _metric_datetime(value, filetime=True)
    return (None, None) if moment is None else (_rfc3339(moment), False)


def _expiry_metric(entry: Mapping[str, Sequence[object]]) -> str | None:
    value = _single_metric_value(entry, "accountExpires")
    if value is None or _metric_is_zero(value):
        return None
    moment = _metric_datetime(value, filetime=True)
    return _rfc3339(moment) if moment is not None and moment.year < _NEVER_EXPIRES_YEAR else None


def _locked_metric(entry: Mapping[str, Sequence[object]]) -> str | None:
    value = _single_metric_value(entry, "lockoutTime")
    if value is None or _metric_is_zero(value):
        return None
    moment = _metric_datetime(value, filetime=True)
    return None if moment is None else _rfc3339(moment)


def _bad_password_metric(entry: Mapping[str, Sequence[object]]) -> int | None:
    value = _single_metric_value(entry, "badPwdCount")
    if isinstance(value, int):
        return value
    return int(value) if isinstance(value, str) and value.isdecimal() else None


def _observed_time_metric(entry: Mapping[str, Sequence[object]], name: str) -> str | None:
    moment = _metric_datetime(_single_metric_value(entry, name), filetime=False)
    return None if moment is None else _rfc3339(moment)


def _ad_account_metrics(entry: Mapping[str, Sequence[object]]) -> AccountMetrics:
    """Канонические метрики учётной записи AD: только наблюдённое.

    ``ldap3`` отдаёт часть атрибутов уже разобранными ``datetime``, а часть
    строками FILETIME. Обе формы означают одно наблюдение и не угадываются:
    ``last_login_at`` — более позднее из ``lastLogonTimestamp`` (реплицируется,
    но обновляется не чаще раза в 14 дней) и ``lastLogon`` (точен, но живёт
    на контроллере, где был вход). ``pwdLastSet=0`` значит «сменить при
    следующем входе», а не дату смены. ``accountExpires`` 0 и
    ``0x7FFFFFFFFFFFFFFF`` значат «никогда» — срока в ответе нет."""
    metrics: AccountMetrics = {}
    last_login = _last_login_metric(entry)
    if last_login is not None:
        metrics["last_login_at"] = last_login
    changed_at, must_change = _password_metric(entry)
    if changed_at is not None:
        metrics["password_changed_at"] = changed_at
    if must_change is not None:
        metrics["password_must_change"] = must_change
    expires_at = _expiry_metric(entry)
    if expires_at is not None:
        metrics["account_expires_at"] = expires_at
    locked_at = _locked_metric(entry)
    if locked_at is not None:
        metrics["locked_at"] = locked_at
    bad_password_count = _bad_password_metric(entry)
    if bad_password_count is not None:
        metrics["bad_password_count"] = bad_password_count
    created_at = _observed_time_metric(entry, "whenCreated")
    if created_at is not None:
        metrics["created_at"] = created_at
    changed_at = _observed_time_metric(entry, "whenChanged")
    if changed_at is not None:
        metrics["changed_at"] = changed_at
    return metrics


def _build_filter(
    object_class: str | tuple[str, ...],
    attribute: str | None,
    value: str | None,
    *,
    required_attribute: str | None = None,
    extra_filter: str | None = None,
) -> str:
    """Фильтр поиска диалекта: ``objectClass`` плюс опциональные термы.

    ``object_class`` — одиночный класс или объединение классов (OpenLDAP:
    ``groupOfNames``+``posixGroup`` читаются одним поиском через ``|``).
    ``extra_filter`` — ``user_filter`` из конфигурации источника: это
    явный LDAP-фильтр, который не экранируется (в отличие от ``value`` —
    произвольного ввода от вызывающего) и соединяется через ``&`` с остальными
    термами."""
    if isinstance(object_class, str):
        class_term = f"(objectClass={object_class})"
    elif len(object_class) == 1:
        class_term = f"(objectClass={object_class[0]})"
    else:
        class_term = "(|" + "".join(f"(objectClass={name})" for name in object_class) + ")"
    terms = [class_term]
    if required_attribute:
        terms.append(f"({required_attribute}=*)")
    if attribute and value:
        terms.append(f"({attribute}={escape_filter_chars(value)})")
    if extra_filter:
        terms.append(extra_filter)
    if len(terms) == 1:
        return terms[0]
    return f"(&{''.join(terms)})"


def _normalized_values(value: object) -> list[str]:
    # ldap3 форматирует атрибут по известной ему схеме: для однозначных
    # атрибутов (AD-схема считает sAMAccountName/displayName/mail
    # single-value) отдаёт голый str вместо списка из одного элемента;
    # для OpenLDAP (схема которого single-value не помечает) — список.
    # Приводим к списку единообразно вне зависимости от диалекта.
    if value is None:
        return []
    if isinstance(value, list):
        return [str(item) for item in value]
    return [str(value)]


#: Размер страницы пагинации. Серверы режут список по sizelimit (OpenLDAP —
#: 500 по умолчанию, AD MaxPageSize — 1000): без пагинации хвост каталога
#: терялся бы молча и API пометил бы его исчезнувшим.
_PAGED_SIZE = 500

#: Доля повреждённых записей батча, выше которой синхронизация останавливается.
#: Редкий мусор в каталоге не должен ронять синхронизацию, но массовая порча
#: (схема изменилась, атрибут переименован) обязана быть слышимой, а не тихо
#: публиковать обрезанный срез.
_MALFORMED_BATCH_THRESHOLD = 0.5


#: ``noSuchObject``: ожидаемый ответ при чтении конкретного DN, которого нет
#: (чтение состояния учётки и запись атрибутов). Резервируется в
#: одном месте, чтобы код поиска не разбрасывал голые числа.
_NO_SUCH_OBJECT = 32


class _LdapSearchError(ConnectionError):
    """Поиск завершился ненулевым кодом. Код сохранён, чтобы вызывающий мог
    точечно отличить ожидаемый ``noSuchObject`` от настоящего сбоя."""

    def __init__(self, code: object, message: str) -> None:
        super().__init__(message)
        self.code = code


def _raise_for_search_result(result: dict[str, object] | None) -> None:
    """Проверить код результата поиска: ldap3 по умолчанию работает с
    ``raise_exceptions=False``, поэтому сбой (неверная база, ACL, обрыв
    соединения, ``sizeLimitExceeded``) молча отдал бы пустой список — API
    пометил бы весь каталог исчезнувшим."""
    if result is None:
        raise ConnectionError("LDAP-поиск не вернул результата")
    code = result.get("result")
    if code != 0:
        description = result.get("description")
        message = result.get("message")
        detail = f": {message}" if message else ""
        raise _LdapSearchError(
            code, f"LDAP-поиск завершился ошибкой {description} (код {code}){detail}"
        )


class _SearchConnection(Protocol):
    """Минимальный контракт соединения для ``_search_sync``: пагинированный
    поиск (``extend.standard.paged_search``) и код последнего результата.
    Стабы ldap3 не типизируют ``extend``/``result`` — сужаем до того, что
    реально используем, и тесты мокают ровно этот контракт. unbind
    остаётся у полного соединения, которое возвращает ``_bind_sync``."""

    extend: Any
    result: dict[str, object] | None


def _search_sync(
    connection: _SearchConnection,
    base_dn: str,
    ldap_filter: str,
    result_attributes: list[str],
    *,
    search_scope: str = ldap3.SUBTREE,
) -> list[tuple[str, dict[str, list[str]]]]:
    """Поиск с проверкой результата и пагинацией по ``_PAGED_SIZE``.

    ``paged_search`` сама крутит страницы, пока сервер отдаёт cookie; сбой
    страницы (``raise_exceptions=False``) оставляет последний код в
    ``connection.result`` — проверяем его после цикла и поднимаем ошибку, а не
    возвращаем обрезанный список.

    ``search_scope=ldap3.BASE`` — чтение конкретного DN (см.
    ``_read_entry_sync``)."""
    entries: list[tuple[str, dict[str, list[str]]]] = []
    for entry in connection.extend.standard.paged_search(
        base_dn,
        ldap_filter,
        search_scope=search_scope,
        attributes=result_attributes,
        paged_size=_PAGED_SIZE,
    ):
        if entry["type"] != "searchResEntry":
            continue
        attributes = {key: _normalized_values(value) for key, value in entry["attributes"].items()}
        if "objectGUID" in result_attributes or "entryUUID" in result_attributes:
            raw = entry.get("raw_attributes")
            if not isinstance(raw, Mapping) or any(not isinstance(key, str) for key in raw):
                raise ValueError("missing LDAP identity attributes")
            dialect = "active_directory" if "objectGUID" in result_attributes else "openldap"
            attributes["_external_id"] = [decode_identity(raw, dialect)]
        entries.append(
            (
                entry["dn"],
                attributes,
            )
        )
    _raise_for_search_result(connection.result)
    return entries


def _reject_overly_malformed(total: int, malformed: int, what: str) -> None:
    """Скип-энд-лог повреждённых записей: одна плохая запись не роняет
    батч, но если повреждены все или больше половины — каталог читается не так,
    как ожидалось, публиковать обрезанный срез нельзя."""
    if malformed == 0 or total == 0:
        return
    if malformed == total:
        raise ValueError(
            f"все записи {what} повреждены — каталог читается не так, как ожидалось, "
            "публикация среза остановлена"
        )
    if malformed / total > _MALFORMED_BATCH_THRESHOLD:
        raise ValueError(
            f"повреждено {malformed} из {total} записей {what} (больше половины) — "
            "публикация среза остановлена"
        )


def _group_member_dns(entry: dict[str, list[str]]) -> list[str]:
    """Члены группы DN-значением. AD не отдаёт ``member`` групп больше 1500
    членов одним атрибутом: запрошенный ``member;range=0-*`` приходит
    фрагментами ``member;range=N-M`` — фрагменты склеиваются в один список."""
    members: list[str] = []
    for key, values in entry.items():
        if key == _GROUP_MEMBER_ATTRIBUTE or key.startswith(f"{_GROUP_MEMBER_ATTRIBUTE};range="):
            members.extend(values)
    return members


def _group_posix_member_uids(entry: dict[str, list[str]]) -> list[str]:
    """Значения ``memberUid`` группы (RFC 2307): uid, не DN."""
    return list(_entry_values(entry, _POSIX_MEMBER_ATTRIBUTE))


def _classify_group_object_classes(entry: dict[str, list[str]]) -> list[str]:
    """Присутствующие объектные классы записи без учёта регистра.

    Класс группы — единственное доказательство поддержки управления: наличие
    атрибута ``member`` у ``posixGroup`` (живой каталог) НЕ делает его
    DN-управляемым. ``extensibleObject`` сохраняется рядом с классами группы:
    без него ``posixGroup`` не допускает ``member`` и не может быть двойной
    моделью ``member`` + ``memberUid``.
    """
    present = {value.casefold() for value in _entry_values(entry, "objectClass")}
    return [
        name
        for name in ("group", *_OPENLDAP_GROUP_OBJECT_CLASSES, _EXTENSIBLE_OBJECT_CLASS)
        if name.casefold() in present
    ]


def _transactional_openldap_membership_support(
    object_classes: list[str],
    *,
    identities_agree: bool | None,
    member_forms: tuple[bool, bool],
) -> GroupMembershipSupport:
    has_group_of_names = any(name.casefold() == "groupofnames" for name in object_classes)
    has_posix_group = any(name.casefold() == "posixgroup" for name in object_classes)
    has_extensible = any(
        name.casefold() == _EXTENSIBLE_OBJECT_CLASS.casefold() for name in object_classes
    )
    has_member_dns, has_member_uids = member_forms
    if has_group_of_names:
        if has_posix_group:
            return "mixed"
        # Зеркало memberUid у groupOfNames тоже обязано сходиться с member,
        # иначе группа не должна выглядеть записываемой.
        mirror_mismatch = has_member_uids and identities_agree is not True
        return "mixed" if mirror_mismatch else "member_dn"
    if not has_posix_group:
        return "unsupported"
    if not has_extensible:
        return "posix_member_uid"
    if identities_agree is True:
        return "member_dn"
    return "mixed" if has_member_dns else "posix_member_uid"


def _group_membership_support(
    object_classes: list[str],
    *,
    dialect: str,
    transactional: bool = False,
    identities_agree: bool | None = None,
    member_forms: tuple[bool, bool] = (False, False),
) -> GroupMembershipSupport:
    """Поддержка управления членством по наблюдаемому классу группы.

    AD `group` — `member_dn`. OpenLDAP по умолчанию: только `groupOfNames` —
    `member_dn` (DN-запись `member`); только `posixGroup` — `posix_member_uid`
    (READONLY, `memberUid` uid-значением, запись не поддержана); оба класса —
    `mixed` (консервативно readonly); класс не распознан — `unsupported`.

    В явно включённом транзакционном режиме OpenLDAP `member_dn` получает
    только двойная модель: `posixGroup` + `extensibleObject` без
    `groupOfNames`, где `member` (DN) и `memberUid` (uid) согласованы для
    всех учёток среза. Зеркало `groupOfNames` с `memberUid` и несогласованная
    двойная группа остаются `mixed`, чистая POSIX-группа — `posix_member_uid`.
    """
    if dialect == "active_directory":
        return (
            "unsupported"
            if "group" not in object_classes
            else "mixed"
            if "posixGroup" in object_classes
            else "member_dn"
        )
    if transactional:
        return _transactional_openldap_membership_support(
            object_classes,
            identities_agree=identities_agree,
            member_forms=member_forms,
        )
    has_group_of_names = any(name.casefold() == "groupofnames" for name in object_classes)
    has_posix_group = any(name.casefold() == "posixgroup" for name in object_classes)
    if has_group_of_names and has_posix_group:
        return "mixed"
    if has_posix_group:
        return "posix_member_uid"
    if has_group_of_names:
        return "member_dn"
    return "unsupported"


def _is_entry_disabled(entry: dict[str, list[str]], mechanism: DisableMechanism) -> bool:
    values = _entry_values(entry, mechanism.attribute)
    if not values or not values[0]:
        return False
    if mechanism.kind == "bitmask" and mechanism.disabled_bit is not None:
        try:
            return bool(int(values[0]) & mechanism.disabled_bit)
        except (ValueError, TypeError):
            return False
    return True


def _parse_user_entries(
    raw: list[tuple[str, dict[str, list[str]]]],
    attrs: DialectAttributes,
    source: LdapConfig | None = None,
) -> tuple[list[LdapUserEntry], int]:
    entries: list[LdapUserEntry] = []
    malformed = 0
    for dn, entry in raw:
        external_id = entry["_external_id"][0]
        logins = _entry_values(entry, attrs.user_login_attribute)
        login = logins[0] if len(logins) == 1 and logins[0] else None
        if login is None:
            malformed += 1
            _LOGGER.warning(
                "запись %s без атрибута %s пропущена (повреждённых: %d)",
                dn,
                attrs.user_login_attribute,
                malformed,
            )
            continue
        is_disabled = _is_entry_disabled(entry, attrs.disable_mechanism)
        if source is not None and not source.sync_disabled_users and is_disabled:
            continue
        gids = _entry_values(entry, _GID_NUMBER_ATTRIBUTE)
        metrics: AccountMetrics = (
            _ad_account_metrics(entry) if attrs.account_metric_attributes else {}
        )
        entries.append(
            LdapUserEntry(
                external_id=external_id,
                dn=dn,
                login=login,
                display_name=_display_name(dn, entry, attrs.user_login_attribute),
                email=_optional(entry.get("mail")),
                manager=_optional(entry.get("manager")),
                gid_number=gids[0] if len(gids) == 1 else None,
                disabled=is_disabled,
                **metrics,
            )
        )
    return entries, malformed


def _user_dn_index(users: list[LdapUserEntry]) -> dict[str, str]:
    """uid → DN по полному срезу людей.

    Неоднозначный uid (два человека с одним логином — OpenLDAP без overlay
    ``unique``) в индекс не попадает: угадывать DN по uid нельзя, а такой
    ``memberUid`` становится неразрешимым (``unsupported_member_uids``).
    """
    index: dict[str, str] = {}
    ambiguous: set[str] = set()
    for user in users:
        key = user.login
        if key in index:
            ambiguous.add(key)
        else:
            index[key] = user.dn
    for key in ambiguous:
        index.pop(key, None)
    return index


def _primary_gid_index(users: list[LdapUserEntry]) -> dict[str, set[str]]:
    """uid → множество первичных `gidNumber` учётки (обычно один)."""
    index: dict[str, set[str]] = {}
    for user in users:
        if user.gid_number is not None:
            index.setdefault(user.login, set()).add(user.gid_number)
    return index


def _posix_gid_counts(raw: list[tuple[str, dict[str, list[str]]]]) -> dict[str, int]:
    """Считать GID по полному снимку, включая группы без отображаемого имени."""
    counts: dict[str, int] = {}
    for _, entry in raw:
        if "posixGroup" not in _classify_group_object_classes(entry):
            continue
        gids = _entry_values(entry, _GID_NUMBER_ATTRIBUTE)
        if len(gids) == 1:
            counts[gids[0]] = counts.get(gids[0], 0) + 1
    return counts


def _posix_group_members(
    entry: dict[str, list[str]],
    *,
    user_dns: dict[str, str],
    primary_gids: dict[str, set[str]],
    gid_counts: dict[str, int],
) -> list[LdapPosixMember]:
    """Разрешить uid и уникальный primary GID без вывода прав из DN-атрибутов."""
    if "posixGroup" not in _classify_group_object_classes(entry):
        return []
    gids = _entry_values(entry, _GID_NUMBER_ATTRIBUTE)
    group_gid = gids[0] if len(gids) == 1 else None
    secondary_uids = list(dict.fromkeys(_group_posix_member_uids(entry)))
    primary_uids = []
    if group_gid is not None and gid_counts.get(group_gid) == 1:
        primary_uids = [
            uid
            for uid, user_gids in primary_gids.items()
            if user_gids == {group_gid} and uid in user_dns
        ]
    return [
        LdapPosixMember(
            uid=uid,
            gid_number=group_gid,
            primary=uid in primary_uids,
            secondary=uid in secondary_uids,
            dn=user_dns.get(uid),
        )
        for uid in dict.fromkeys([*secondary_uids, *primary_uids])
    ]


def _group_identities_agree(
    entry: dict[str, list[str]],
    *,
    user_dns: Mapping[str, str],
    users: Sequence[LdapUserEntry],
) -> bool:
    """Согласованы ли DN (`member`) и uid (`memberUid`) для учёток среза.

    Сравниваются только учётки, попавшие в срез: неизвестные/вне области
    значения не доказывают и не опровергают двойную модель. Неоднозначный
    логин в срезе не разрешается и считается несогласованным.
    """
    canonical_by_dn: dict[str, str] = {}
    logins: set[str] = set()
    for user in users:
        canonical_by_dn[user.dn.casefold()] = user.dn.casefold()
        logins.add(user.login)
    dn_identities = {
        canonical_by_dn[member_dn.casefold()]
        for member_dn in _group_member_dns(entry)
        if member_dn.casefold() in canonical_by_dn
    }
    uid_identities: set[str] = set()
    for uid in _group_posix_member_uids(entry):
        dn = user_dns.get(uid)
        if dn is None:
            if uid in logins:
                return False
            continue
        canonical = canonical_by_dn.get(dn.casefold())
        if canonical is not None:
            uid_identities.add(canonical)
    return dn_identities == uid_identities


def _observed_group_member_dns(
    entry: dict[str, list[str]],
    posix_members: list[LdapPosixMember],
) -> list[str]:
    """Слить DN/member и разрешённые POSIX наблюдения, сохраняя порядок снимка."""
    member_dns = list(dict.fromkeys(_group_member_dns(entry)))
    seen = {dn.casefold() for dn in member_dns}
    for member in posix_members:
        if member.dn is not None and member.dn.casefold() not in seen:
            seen.add(member.dn.casefold())
            member_dns.append(member.dn)
    return member_dns


def _parse_group_entries(  # noqa: PLR0913 — снимок и режим модели задают контекст
    raw: list[tuple[str, dict[str, list[str]]]],
    *,
    dialect: str,
    user_dns: dict[str, str],
    primary_gids: dict[str, set[str]],
    transactional: bool = False,
    users: Sequence[LdapUserEntry] = (),
) -> tuple[list[LdapGroupEntry], int]:
    """Проецировать классы, DN-членства и POSIX provenance из полного снимка.

    Неизвестный или неоднозначный uid остаётся неразрешённым; primary membership
    определяется уникальным GID независимо от supplemental memberUid. В
    транзакционном режиме OpenLDAP двойная модель требует согласия `member` и
    `memberUid` для учёток среза.
    """
    entries: list[LdapGroupEntry] = []
    malformed = 0
    gid_counts = _posix_gid_counts(raw)
    transactional_openldap = transactional and dialect == "openldap"
    for dn, entry in raw:
        external_id = entry["_external_id"][0]
        name = _optional(entry.get("cn"))
        if name is None:
            malformed += 1
            _LOGGER.warning("запись %s без атрибута cn пропущена (повреждённых: %d)", dn, malformed)
            continue
        object_classes = _classify_group_object_classes(entry)
        posix_members = _posix_group_members(
            entry,
            user_dns=user_dns,
            primary_gids=primary_gids,
            gid_counts=gid_counts,
        )
        identities_agree = (
            _group_identities_agree(entry, user_dns=user_dns, users=users)
            if transactional_openldap
            else None
        )
        entries.append(
            LdapGroupEntry(
                external_id=external_id,
                dn=dn,
                name=name,
                object_classes=object_classes,
                membership_support=_group_membership_support(
                    object_classes,
                    dialect=dialect,
                    transactional=transactional_openldap,
                    identities_agree=identities_agree,
                    member_forms=(
                        bool(_group_member_dns(entry)),
                        bool(_group_posix_member_uids(entry)),
                    ),
                ),
                member_dns=_observed_group_member_dns(entry, posix_members),
                posix_members=posix_members,
                unsupported_member_uids=[
                    member.uid for member in posix_members if member.dn is None
                ],
            )
        )
    return entries, malformed


class LdapUserSearchIn(BaseModel):
    source: LdapConfig = Field(
        title=_CONNECTION_TITLE,
        description=_CONNECTION_DESCRIPTION,
    )
    login: str | None = Field(
        default=None,
        title="Логин",
        description="Точное совпадение по login-атрибуту диалекта; без него — полный список",
    )


class LdapUserEntry(BaseModel):
    """Наблюдённая учётная запись каталога.

    Поля-метрики заполняет только диалект, который их объявил
    (``DialectAttributes.account_metric_attributes``): у OpenLDAP их нет и
    остаётся ``None``, а не выдуманное значение. ``password_must_change`` —
    отдельное наблюдение ``pwdLastSet=0``: пароль обязан быть сменён, а даты
    смены в этом случае нет.
    """

    external_id: str
    dn: str
    login: str
    display_name: str
    email: str | None = None
    manager: str | None = None
    #: Первичный `gidNumber` учётки (RFC 2307), если каталог его отдаёт:
    #: отличает первичную POSIX-группу человека от выданного участия.
    gid_number: str | None = None
    disabled: bool = False
    #: RFC3339 UTC: последний вход, смена пароля, срок действия, блокировка,
    #: создание и изменение записи (AD).
    last_login_at: str | None = None
    password_changed_at: str | None = None
    account_expires_at: str | None = None
    locked_at: str | None = None
    bad_password_count: int | None = None
    created_at: str | None = None
    changed_at: str | None = None
    password_must_change: bool | None = None


class LdapUsersOut(BaseModel):
    users: list[LdapUserEntry]


class LdapGroupSearchIn(BaseModel):
    source: LdapConfig = Field(
        title=_CONNECTION_TITLE,
        description=_CONNECTION_DESCRIPTION,
    )
    name: str | None = Field(
        default=None,
        title="Название группы",
        description="Точное совпадение по cn; без него — полный список",
    )


class LdapGroupEntry(BaseModel):
    """Наблюдаемая группа: каноническое объединение `groupOfNames`/`posixGroup`.

    ``member_dns`` — наблюдаемое DN-членство (`member`, включая AD-фрагменты) и
    для POSIX-класса — однозначно разрешённые `memberUid` и primary `gidNumber`.
    `memberUid` без POSIX-класса не определяет членство DN-группы. Учётка,
    которую разрешить нельзя (нет в срезе), в ``member_dns`` не попадает — она
    не угадывается и отражается в ``unsupported_member_uids``.
    ``membership_support`` — явный провенанс класса группы: `member_dn`
    (AD `group`/OpenLDAP `groupOfNames`, запись поддержана), `posix_member_uid`
    (только `memberUid`, POSIX readonly), `mixed` (оба класса/атрибута),
    `unsupported` (класс неизвестен). ``posix_members`` — наблюдённые записи
    `memberUid` с признаком первичности: первичная (`gidNumber` учётки равен
    gid группы) НЕ является удаляемым дополнительным членством.
    """

    external_id: str
    dn: str
    name: str
    member_dns: list[str] = Field(default_factory=list)
    object_classes: list[str] = Field(default_factory=list)
    membership_support: GroupMembershipSupport = "unsupported"
    posix_members: list[LdapPosixMember] = Field(default_factory=list)
    #: uid `memberUid`, которые не разрешились в DN: нет учётки в срезе или
    #: логин неоднозначен. Значения только uid (публичный идентификатор).
    unsupported_member_uids: list[str] = Field(default_factory=list)


class LdapPosixMember(BaseModel):
    """Одно наблюдение `posixGroup.memberUid`.

    ``primary`` — `memberUid` совпал с `gidNumber` учётки (первичная группа
    пользователя, RFC 2307): она читается, но НЕ является выдачей URM и не
    подлежит снятию; ``gid_number`` — наблюдаемый `gidNumber` группы, если он
    есть. ``dn`` — разрешённый DN учётки, иначе ``None`` (не угадывается).
    """

    uid: str
    gid_number: str | None = None
    primary: bool = False
    secondary: bool = False
    dn: str | None = None


class LdapGroupsOut(BaseModel):
    groups: list[LdapGroupEntry]


def _user_search_filter(source: LdapConfig, attrs: DialectAttributes, login: str | None) -> str:
    return _build_filter(
        attrs.user_object_class,
        attrs.user_login_attribute if login else None,
        login,
        required_attribute=attrs.user_required_attribute,
        extra_filter=source.user_filter,
    )


#: Атрибуты людей, читаемые для среза: логин, ФИО, почта, руководитель и
#: первичный `gidNumber` (последний — для различения первичной POSIX-группы).
_USER_RESULT_ATTRIBUTES = (*_DISPLAY_NAME_ATTRIBUTES, "mail", "manager", _GID_NUMBER_ATTRIBUTE)


def _user_result_attributes(attrs: DialectAttributes) -> list[str]:
    """Атрибуты людей для запроса: общие поля учётки плюс метрики диалекта.

    Метрики отчётности запрашивает только тот диалект, который их объявил
    (AD): OpenLDAP их не читает и не отдаёт, поэтому его список не меняется.
    """
    return [
        attrs.user_login_attribute,
        attrs.disable_mechanism.attribute,
        *_USER_RESULT_ATTRIBUTES,
        *attrs.account_metric_attributes,
        "objectGUID" if attrs.account_metric_attributes else "entryUUID",
    ]


def _group_search_filter(attrs: DialectAttributes, name: str | None) -> str:
    return _build_filter(
        attrs.group_object_classes,
        "cn" if name else None,
        name,
    )


def _group_result_attributes(source: LdapConfig) -> list[str]:
    if source.dialect == "active_directory":
        # AD не отдаёт member группы >1500 членов без диапазонного запроса;
        # фрагменты member;range=N-M склеивает _group_member_dns.
        return ["cn", "objectClass", "objectGUID", f"{_GROUP_MEMBER_ATTRIBUTE};range=0-*"]
    # OpenLDAP читает объединение groupOfNames/posixGroup: класс группы —
    # доказательство поддержки, member/memberUid/gidNumber — наблюдения.
    return [
        "cn",
        "objectClass",
        "entryUUID",
        _GROUP_MEMBER_ATTRIBUTE,
        _POSIX_MEMBER_ATTRIBUTE,
        _GID_NUMBER_ATTRIBUTE,
    ]


def _read_users_raw(
    connection: _SearchConnection,
    source: LdapConfig,
    attrs: DialectAttributes,
) -> list[tuple[str, dict[str, list[str]]]]:
    return _search_sync(
        connection,
        source.base_dn,
        _user_search_filter(source, attrs, None),
        _user_result_attributes(attrs),
    )


async def _list_users(
    source: LdapConfig,
    password: str,
    login: str | None,
    *,
    valid_names: list[str] | None = None,
) -> LdapUsersOut:
    attrs = source.dialect_attributes
    connection = await asyncio.to_thread(_bind_sync, source, password, valid_names=valid_names)
    ldap_filter = _user_search_filter(source, attrs, login)
    result_attributes = _user_result_attributes(attrs)
    try:
        raw = await asyncio.to_thread(
            _search_sync,
            connection,
            source.base_dn,
            ldap_filter,
            result_attributes,
        )
    finally:
        connection.unbind()
    users, malformed = _parse_user_entries(raw, attrs, source)
    _reject_overly_malformed(len(raw), malformed, "людей")
    return LdapUsersOut(users=users)


@action(
    "directory.list_users",
    inputs=LdapUserSearchIn,
    outputs=LdapUsersOut,
    example_output={
        "users": [
            {
                "dn": "CN=jdoe,OU=URM,DC=urm,DC=test",
                "external_id": "00000000-0000-4000-8000-000000000001",
                "login": "jdoe",
                "display_name": "Jane Doe",
                "email": "jdoe@urm.test",
            }
        ]
    },
)
async def list_users(ctx: ActionContext, inp: LdapUserSearchIn) -> LdapUsersOut:
    secret = await ctx.secret(inp.source.bind_password_ref)
    return await _list_users(inp.source, secret.get_secret_value(), inp.login)


async def _list_groups(
    source: LdapConfig,
    password: str,
    name: str | None,
    *,
    valid_names: list[str] | None = None,
) -> LdapGroupsOut:
    attrs = source.dialect_attributes
    connection = await asyncio.to_thread(_bind_sync, source, password, valid_names=valid_names)
    try:
        # OpenLDAP memberUid/primary GID требуют полного среза людей на том же
        # соединении. AD отдаёт готовые DN в member;range и не читает POSIX-поля.
        users_raw = (
            await asyncio.to_thread(_read_users_raw, connection, source, attrs)
            if source.dialect == "openldap"
            else []
        )
        raw = await asyncio.to_thread(
            _search_sync,
            connection,
            source.base_dn,
            _group_search_filter(attrs, None if source.dialect == "openldap" else name),
            _group_result_attributes(source),
        )
    finally:
        connection.unbind()
    users, _ = _parse_user_entries(users_raw, attrs, source)
    user_dns = _user_dn_index(users)
    primary_gids = _primary_gid_index(users)
    groups, malformed = _parse_group_entries(
        raw,
        dialect=source.dialect,
        user_dns=user_dns,
        primary_gids=primary_gids,
        transactional=source.openldap_transactional_memberships,
        users=users,
    )
    _reject_overly_malformed(len(raw), malformed, "групп")
    # Primary gid uniqueness requires the full OpenLDAP group snapshot even for
    # a named lookup. Filter after resolving membership, not before that proof.
    if name is not None and source.dialect == "openldap":
        groups = [group for group in groups if group.name.casefold() == name.casefold()]
    return LdapGroupsOut(groups=groups)


@action(
    "directory.list_groups",
    inputs=LdapGroupSearchIn,
    outputs=LdapGroupsOut,
    example_output={
        "groups": [
            {
                "dn": "CN=urm-admin,OU=URM,DC=urm,DC=test",
                "external_id": "00000000-0000-4000-8000-000000000002",
                "name": "urm-admin",
                "member_dns": ["CN=jdoe,OU=URM,DC=urm,DC=test"],
            }
        ]
    },
)
async def list_groups(ctx: ActionContext, inp: LdapGroupSearchIn) -> LdapGroupsOut:
    secret = await ctx.secret(inp.source.bind_password_ref)
    return await _list_groups(inp.source, secret.get_secret_value(), inp.name)


def _ensure_writes_allowed(config: LdapConfig) -> None:
    """Действия, меняющие каталог, выключены по умолчанию: источник обязан
    явно разрешить их ключом ``allow_writes``, иначе отказ называет ключ, а не
    падает где-то в сети."""
    if not config.allow_writes:
        raise DirectoryWritesDisabledError(
            "источник не разрешает записи в каталог: включите allow_writes в конфигурации источника"
        )


def _ensure_encrypted_channel(config: LdapConfig) -> None:
    """Пароль нельзя отправлять по незашифрованному каналу.

    Источник допускает ``plain`` для операций без пароля, поэтому обработчик
    операции с паролем проверяет канал до разрешения секрета и любого
    сетевого вызова. Отказ, а не предупреждение: серверная сторона AD
    отвергла бы ``unicodePwd`` по plaintext (код 8), но полагаться на это
    нельзя — значение утекло бы до отказа."""
    if config.mode not in ("ldaps", "starttls"):
        raise DirectoryCleartextChannelError(
            "операция с паролем требует LDAPS или StartTLS, "
            f"а источник настроен на mode={config.mode!r}"
        )


def _is_numeric_oid(description: str) -> bool:
    """Похоже ли описание на числовой OID (``2.5.4.35``): цифры и точки."""
    return "." in description and all(char.isdigit() or char == "." for char in description)


def _ensure_attributes_allowed(source: LdapConfig, attributes: Mapping[str, object]) -> None:
    """Отвергнуть учётные данные и состояние учётки из свободных атрибутов.

    Защита работает с обеих сторон описания атрибута: имя сравнивается без
    учёта регистра (``UserPassword``), а OID берётся из дескриптора диалекта,
    потому что ``2.5.4.35`` — тот же ``userPassword``, и сравнение только по
    имени не знало бы этого. Любое описание с суффиксом опций (``;``) или
    чисто числовое отвергается отдельно: без схемы нельзя доказать, что это не
    защищённый атрибут в другой форме, — принимаются только имена."""
    attrs = source.dialect_attributes
    names = {entry.name.casefold(): entry.name for entry in attrs.protected_attributes}
    oids = {entry.oid.casefold(): entry.name for entry in attrs.protected_attributes}
    for description in attributes:
        attribute, _separator, options = description.partition(";")
        key = attribute.strip().casefold()
        if options:
            raise DirectoryAttributeDescriptionError(
                f"описание атрибута {description} несёт суффикс опций; его нельзя проверить "
                "как безопасное — принимаются только имена атрибутов"
            )
        if key in names:
            raise DirectoryAttributeProtectedError(
                f"атрибут {description} относится к защищённому состоянию каталога "
                f"({names[key]}) и не принимается здесь: им управляют отдельные действия "
                "(set_password/reset_password/unlock_user и disable_user/enable_user); "
                "DN-членством управляют процессы доступа; POSIX и классы read-only"
            )
        if key in oids:
            raise DirectoryAttributeProtectedError(
                f"атрибут {description} — OID защищённого атрибута {oids[key]} и не "
                "принимается здесь: им управляют отдельные действия "
                "(set_password/reset_password/unlock_user и disable_user/enable_user); "
                "DN-членством управляют процессы доступа; POSIX и классы read-only"
            )
        if _is_numeric_oid(key):
            raise DirectoryAttributeDescriptionError(
                f"описание атрибута {description} — числовой OID; по нему нельзя доказать, "
                "что это не защищённый атрибут, а имена обязательны — укажите имя атрибута"
            )


def _split_unescaped_on(text: str, separator: str) -> list[str]:
    parts: list[str] = []
    current = ""
    escaped = False
    for char in text:
        if escaped:
            current += char
            escaped = False
        elif char == "\\":
            current += char
            escaped = True
        elif char == separator:
            parts.append(current)
            current = ""
        else:
            current += char
    parts.append(current)
    return parts


def _split_unescaped(dn: str) -> list[str]:
    return _split_unescaped_on(dn, ",")


def _first_rdn(dn: str) -> str:
    rdn = _split_unescaped(dn)[0]
    attribute, separator, value = rdn.partition("=")
    if not separator:
        return rdn.lstrip()
    return f"{attribute.strip()}={value}"


def _parent_dn(dn: str) -> str:
    parts = _split_unescaped(dn)
    return ",".join(parts[1:]) if len(parts) > 1 else ""


class LdapProfileInput(ResourceActionInput):
    config: LdapConfig


class LdapRenameInput(ResourceActionInput):
    config: LdapConfig


class LdapStateInput(ResourceActionInput):
    config: LdapConfig


class LdapCredentialInput(ResourceActionInput):
    config: LdapConfig


class LdapMoveInput(ResourceActionInput):
    config: LdapConfig


class LdapCreateInput(ResourceActionInput):
    config: LdapConfig


class LdapGroupOuInput(ResourceActionInput):
    """One managed group/OU operation; the request carries target and values."""

    config: LdapConfig


class LdapDeleteInput(ResourceActionInput):
    config: LdapConfig


#: Логин нового человека: латиница, цифры и ``. _ -`` — консервативный набор,
#: из которого нельзя собрать некорректный DN (запятая, равенство, обратный
#: слэш и перевод строки отсекаются самим набором).
_LOGIN_PATTERN = re.compile(r"[A-Za-z0-9._-]{1,64}")
#: Консервативная форма ``local@domain``: без экзотики RFC 5322 и без
#: зависимости email-validator (её нет в зависимостях плагина).
_MAIL_PATTERN = re.compile(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}")
_LDAP_NO_SUCH_OBJECT = 32
#: Символы, значимые для синтаксиса DN (RFC 4514): имя и логин попадают в RDN
#: новой записи, поэтому отвергаются на границе, а не экранируются задним
#: числом.
_DN_FORBIDDEN_CHARACTERS = frozenset(',+"\\<>;=')
_CONTROL_CHARACTERS = re.compile(r"[\x00-\x1f\x7f]")


def _validated_text(value: str, field: str) -> str:
    """Обрезать края, отвергнуть пустое и управляющие символы."""
    if _CONTROL_CHARACTERS.search(value):
        raise ValueError(f"{field}: управляющие символы недопустимы")
    stripped = value.strip()
    if not stripped:
        raise ValueError(f"{field}: значение не может быть пустым")
    return stripped


def _dn_safe_text(value: str, field: str) -> str:
    """Текст, попадающий в RDN: без символов, значимых для синтаксиса DN."""
    stripped = _validated_text(value, field)
    forbidden = _DN_FORBIDDEN_CHARACTERS.intersection(stripped)
    if forbidden:
        raise ValueError(f"{field}: символы {''.join(sorted(forbidden))!r} недопустимы в DN")
    return stripped


class LdapUserCandidateIn(BaseModel):
    source: LdapConfig = Field(
        title=_CONNECTION_TITLE,
        description=_CONNECTION_DESCRIPTION,
    )
    login: str = Field(
        title="Логин",
        description="Логин: login-атрибут диалекта и (в OpenLDAP) RDN записи",
    )
    given_name: str = Field(title="Имя", description="Имя человека.")
    surname: str = Field(title="Фамилия", description="Фамилия человека.")
    mail: str = Field(title="Адрес почты", description="Адрес электронной почты человека.")


class LdapUserIdentityIn(LdapUserCandidateIn):
    @field_validator("login")
    @classmethod
    def _login_must_be_a_safe_identifier(cls, value: str) -> str:
        stripped = _validated_text(value, "login")
        if not _LOGIN_PATTERN.fullmatch(stripped):
            raise ValueError(
                "login: допустимы латинские буквы, цифры, '.', '_' и '-', не длиннее 64 символов"
            )
        return stripped

    @field_validator("given_name", "surname")
    @classmethod
    def _name_must_be_dn_safe(cls, value: str) -> str:
        return _dn_safe_text(value, "имя")

    @field_validator("mail")
    @classmethod
    def _mail_must_be_a_conservative_address(cls, value: str) -> str:
        stripped = _validated_text(value, "mail")
        if not _MAIL_PATTERN.fullmatch(stripped):
            raise ValueError("mail: ожидается адрес вида local@domain")
        return stripped


class _LdapUserCreateValues(LdapUserIdentityIn):
    password: SecretStr | None = Field(
        default=None,
        title="Начальный пароль",
        description="Начальный пароль; не возвращается и не логируется.",
    )


def _find_entry_dn_sync(
    connection: _SearchConnection,
    source: LdapConfig,
    attribute: str,
    value: str,
) -> str | None:
    """DN записи со значением ``value`` в ``attribute`` или ``None``.

    Поиск идёт по всей базе источника (``base_dn``), а не по родителю нового
    человека. Ни класс записи, ни фильтр видимости не должны скрывать занятую
    идентичность; неоднозначный результат не доказывает единственного владельца.
    Имена атрибутов задаёт диалект, значения экранируются для LDAP-фильтра."""
    ldap_filter = f"({attribute}={escape_filter_chars(value)})"
    entries = _search_sync(connection, source.base_dn, ldap_filter, [attribute])
    if not entries:
        return None
    if len(entries) != 1:
        raise DirectoryLoginAlreadyExistsError(
            f"LDAP-идентичность {attribute}={value!r} принадлежит нескольким записям"
        )
    return entries[0][0]


def _find_user_dn_sync(connection: _SearchConnection, source: LdapConfig, login: str) -> str | None:
    """DN существующей записи с данным логином или ``None``.

    Поиск идёт по всей базе источника (``base_dn``), а не по родителю нового
    человека: логин должен быть уникален в каталоге."""
    attrs = source.dialect_attributes
    return _find_entry_dn_sync(
        connection,
        source,
        attrs.user_login_attribute,
        login,
    )


def _full_name(given_name: str, surname: str) -> str:
    return f"{given_name} {surname}"


def _user_dn(source: LdapConfig, create: LdapUserIdentityIn) -> str:
    attrs = source.dialect_attributes
    parent = source.user_parent_dn or source.base_dn
    rdn_value = (
        create.login if attrs.user_rdn_uses_login else _full_name(create.given_name, create.surname)
    )
    return f"{attrs.user_rdn_attribute}={rdn_value},{parent}"


def _encoded_password(mechanism: PasswordMechanism, password: str) -> str | bytes:
    """Значение атрибута пароля для ``add``/``modify``: AD — UTF-16LE в
    кавычках, OpenLDAP — открытый текст (slapd хеширует сам)."""
    if mechanism.kind == "modify_unicode_pwd":
        return f'"{password}"'.encode("utf-16-le")
    return password


def _user_create_attributes(
    attrs: DialectAttributes,
    create: _LdapUserCreateValues,
) -> dict[str, list[str] | str | bytes]:
    """Атрибуты записи ровно по входам вызывающего — без выдуманных полей:
    ни ``department``, ни ``userPrincipalName`` здесь не появляются, пока
    вызывающий их не попросит."""
    full_name = _full_name(create.given_name, create.surname)
    attributes: dict[str, list[str] | str | bytes] = {
        attrs.user_login_attribute: [create.login],
        "givenName": [create.given_name],
        "sn": [create.surname],
        attrs.user_full_name_attribute: [full_name],
        "mail": [create.mail],
    }
    password = create.password.get_secret_value() if create.password is not None else None
    if password is not None:
        attributes[attrs.password_mechanism.attribute] = _encoded_password(
            attrs.password_mechanism, password
        )
    return attributes


_ALL_OBJECTS_FILTER = "(objectClass=*)"


def _check_target_dn_occupied(connection: _SearchConnection, inp: LdapUserIdentityIn) -> bool:
    source = inp.source
    parent = source.user_parent_dn or source.base_dn
    entries = _search_sync(
        connection, parent, _ALL_OBJECTS_FILTER, ["objectClass"], search_scope=ldap3.BASE
    )
    if len(entries) != 1:
        raise ConnectionError("LDAP target parent read is not authoritative")
    try:
        target = _search_sync(
            connection,
            _user_dn(source, inp),
            _ALL_OBJECTS_FILTER,
            ["objectClass"],
            search_scope=ldap3.BASE,
        )
    except _LdapSearchError as error:
        if error.code != _LDAP_NO_SUCH_OBJECT:
            raise
        # Parent read succeeded; noSuchObject is absence, not an empty failed search.
        target = []
    return bool(target)


def _check_user_create_sync(
    connection: _SearchConnection, inp: LdapUserIdentityIn
) -> FormCheckResult:
    source = inp.source
    attrs = source.dialect_attributes
    issues = []
    for attribute, value, path in (
        (attrs.user_login_attribute, inp.login, "/login"),
        ("mail", inp.mail, "/mail"),
    ):
        try:
            occupied = _find_entry_dn_sync(connection, source, attribute, value) is not None
        except DirectoryLoginAlreadyExistsError:
            occupied = True
        if occupied:
            issues.append(FormCheckIssue(input_path=path, reason_code="occupied"))
    if _check_target_dn_occupied(connection, inp):
        path = "/login" if attrs.user_rdn_uses_login else "/given_name"
        issue = FormCheckIssue(input_path=path, reason_code="occupied")
        if issue not in issues:
            issues.append(issue)
    return FormCheckResult(valid=not issues, issues=issues)


@action(
    "directory.check_user_create",
    inputs=LdapUserCandidateIn,
    outputs=FormCheckResult,
    form_check=True,
)
async def check_user_create(ctx: ActionContext, inp: LdapUserCandidateIn) -> FormCheckResult:
    # Candidate strings are user-editable; source/SDK structure was validated at
    # invocation. Reuse the actual-create identity rules, mapping only direct
    # domain fields to fixed diagnostics, never provider/configuration failures.
    try:
        identity = LdapUserIdentityIn.model_validate(inp.model_dump())
    except ValidationError as error:
        fields = []
        for detail in error.errors(include_input=False, include_context=False):
            location = detail["loc"]
            if len(location) != 1 or location[0] not in {"login", "given_name", "surname", "mail"}:
                raise
            if location[0] not in fields:
                fields.append(location[0])
        return FormCheckResult(
            valid=False,
            issues=[
                FormCheckIssue(input_path=f"/{field}", reason_code="invalid") for field in fields
            ],
        )
    try:
        secret = await ctx.secret(inp.source.bind_password_ref)

        def read() -> FormCheckResult:
            connection = _bind_sync(inp.source, secret.get_secret_value())
            try:
                return _check_user_create_sync(connection, identity)
            finally:
                connection.unbind()

        return await asyncio.to_thread(read)
    except Exception:
        raise ConnectionError("LDAP identity availability could not be established") from None


@action("directory.create_user", inputs=LdapCreateInput, outputs=ResourceOperationResult)
async def create_user(ctx: ActionContext, inp: LdapCreateInput) -> ResourceOperationResult:
    from urm_directory_ldap.user_create import _prepare  # noqa: PLC0415 - avoid cycle
    from urm_directory_ldap.user_create import (  # noqa: PLC0415 - avoid cycle
        create_user as create_native,
    )

    request = inp.request
    validate_operation(RESOURCE_SPEC, request)
    if (
        request.operation != "create"
        or not isinstance(request.target, ResourceCollectionTarget)
        or request.target.ref.resource_type != "user"
    ):
        raise ResourceError("invalid_request")
    values = {name: value for name, value in request.values.items() if name != "password"}

    async def attempt(phase: EffectPhase) -> ResourceObject:
        _prepare(inp.config, values, None)
        password_ref = request.values.get("password")
        if (
            inp.config.dialect == "active_directory"
            and inp.config.user_create_enabled is True
            and (not isinstance(password_ref, str) or not password_ref)
        ):
            raise ResourceError("invalid_request")
        try:
            bind_password = await ctx.secret(inp.config.bind_password_ref)
            password = (
                await ctx.secret(SecretRef(password_ref)) if isinstance(password_ref, str) else None
            )
        except Exception:
            raise ResourceError("invalid_secret") from None
        return await create_native(
            inp.config,
            request.target.ref.source_id,
            values,
            bind_password,
            password,
            phase=phase,
        )

    resource = await run_effect_async(attempt)
    return ResourceOperationResult(
        status="applied", resource=resource, changed_attributes=tuple(request.values)
    )


@action(
    "directory.update_profile",
    inputs=LdapProfileInput,
    outputs=ResourceOperationResult,
)
async def update_profile(ctx: ActionContext, inp: LdapProfileInput) -> ResourceOperationResult:
    return await _profile_action(ctx, inp, "update_profile")


@action(
    "directory.update_profile_observed", inputs=LdapProfileInput, outputs=ResourceOperationResult
)
async def update_profile_observed(
    ctx: ActionContext, inp: LdapProfileInput
) -> ResourceOperationResult:
    return await _profile_action(ctx, inp, "update_profile_observed")


async def _profile_action(
    ctx: ActionContext, inp: LdapProfileInput, operation: str
) -> ResourceOperationResult:
    from urm_directory_ldap.user_profile import (  # noqa: PLC0415 - avoid cycle
        write_profile,
        write_profile_observed,
    )

    request = inp.request
    validate_operation(RESOURCE_SPEC, request)
    if (
        request.operation != operation
        or not isinstance(request.target, ResourceObjectTarget)
        or request.target.ref.resource_type != "user"
    ):
        raise ResourceError("invalid_request")
    if operation == "update_profile":
        resource, changed = await write_profile(
            ctx, inp.config, request.target.ref, request.preconditions.version, request.values
        )
    else:
        resource, changed = await write_profile_observed(
            ctx,
            inp.config,
            request.target.ref,
            request.preconditions.version,
            request.values,
            request=request,
        )
    return ResourceOperationResult(
        status="applied" if changed else "unchanged", resource=resource, changed_attributes=changed
    )


@action(
    "directory.delete_object",
    inputs=LdapDeleteInput,
    outputs=ResourceOperationResult,
)
async def delete_object(ctx: ActionContext, inp: LdapDeleteInput) -> ResourceOperationResult:
    from urm_directory_ldap.directory_delete import delete_object as delete_native  # noqa: PLC0415

    request = inp.request
    validate_operation(RESOURCE_SPEC, request)
    expected = "delete_observed" if inp.config.dialect == "active_directory" else "delete"
    if request.operation != expected:
        raise ResourceError("unsupported")
    if not isinstance(
        request.target, ResourceObjectTarget
    ) or request.target.ref.resource_type not in {"user", "group", "ou"}:
        raise ResourceError("invalid_request")
    await delete_native(ctx, inp.config, request.target.ref, request.preconditions.version)
    return ResourceOperationResult(status="applied")


@action("directory.create_ou", inputs=LdapGroupOuInput, outputs=ResourceOperationResult)
async def create_ou(ctx: ActionContext, inp: LdapGroupOuInput) -> ResourceOperationResult:
    from urm_directory_ldap.group_managed import create_ou as create_native  # noqa: PLC0415

    request = inp.request
    validate_operation(RESOURCE_SPEC, request)
    return await create_native(ctx, inp.config, request)


@action("directory.update_ou", inputs=LdapGroupOuInput, outputs=ResourceOperationResult)
async def update_ou(ctx: ActionContext, inp: LdapGroupOuInput) -> ResourceOperationResult:
    from urm_directory_ldap.group_managed import update_ou as update_native  # noqa: PLC0415

    request = inp.request
    validate_operation(RESOURCE_SPEC, request)
    return await update_native(ctx, inp.config, request)


@action("directory.rename_ou", inputs=LdapGroupOuInput, outputs=ResourceOperationResult)
async def rename_ou(ctx: ActionContext, inp: LdapGroupOuInput) -> ResourceOperationResult:
    from urm_directory_ldap.group_managed import rename_ou as rename_native  # noqa: PLC0415

    request = inp.request
    validate_operation(RESOURCE_SPEC, request)
    return await rename_native(ctx, inp.config, request)


@action("directory.create_group", inputs=LdapGroupOuInput, outputs=ResourceOperationResult)
async def create_group(ctx: ActionContext, inp: LdapGroupOuInput) -> ResourceOperationResult:
    from urm_directory_ldap.group_managed import create_group as create_native  # noqa: PLC0415

    request = inp.request
    validate_operation(RESOURCE_SPEC, request)
    return await create_native(ctx, inp.config, request)


@action("directory.update_group", inputs=LdapGroupOuInput, outputs=ResourceOperationResult)
async def update_group(ctx: ActionContext, inp: LdapGroupOuInput) -> ResourceOperationResult:
    from urm_directory_ldap.group_managed import update_group as update_native  # noqa: PLC0415

    request = inp.request
    validate_operation(RESOURCE_SPEC, request)
    return await update_native(ctx, inp.config, request)


@action("directory.rename_group", inputs=LdapGroupOuInput, outputs=ResourceOperationResult)
async def rename_group(ctx: ActionContext, inp: LdapGroupOuInput) -> ResourceOperationResult:
    from urm_directory_ldap.group_managed import rename_group as rename_native  # noqa: PLC0415

    request = inp.request
    validate_operation(RESOURCE_SPEC, request)
    return await rename_native(ctx, inp.config, request)


@action(
    "directory.rename_user_managed",
    inputs=LdapRenameInput,
    outputs=ResourceOperationResult,
)
async def rename_user_managed(ctx: ActionContext, inp: LdapRenameInput) -> ResourceOperationResult:
    from urm_directory_ldap.user_rename import rename_user  # noqa: PLC0415 - avoid cycle

    request = inp.request
    validate_operation(RESOURCE_SPEC, request)
    expected = "rename_observed" if inp.config.dialect == "active_directory" else "rename"
    if request.operation != expected:
        raise ResourceError("unsupported")
    if (
        not isinstance(request.target, ResourceObjectTarget)
        or request.target.ref.resource_type != "user"
    ):
        raise ResourceError("invalid_request")
    resource, changed = await rename_user(
        ctx,
        inp.config,
        request.target.ref,
        request.preconditions.version,
        request.values,
    )
    return ResourceOperationResult(
        status="applied" if changed else "unchanged", resource=resource, changed_attributes=changed
    )


@action("directory.disable_user_managed", inputs=LdapStateInput, outputs=ResourceOperationResult)
async def disable_user_managed(ctx: ActionContext, inp: LdapStateInput) -> ResourceOperationResult:
    return await _state_action(ctx, inp, "disable")


@action("directory.enable_user_managed", inputs=LdapStateInput, outputs=ResourceOperationResult)
async def enable_user_managed(ctx: ActionContext, inp: LdapStateInput) -> ResourceOperationResult:
    return await _state_action(ctx, inp, "enable")


@action("directory.unlock_user_managed", inputs=LdapStateInput, outputs=ResourceOperationResult)
async def unlock_user_managed(ctx: ActionContext, inp: LdapStateInput) -> ResourceOperationResult:
    return await _state_action(ctx, inp, "unlock")


async def _state_action(
    ctx: ActionContext, inp: LdapStateInput, operation: str
) -> ResourceOperationResult:
    from urm_directory_ldap.user_state import apply_state  # noqa: PLC0415 - avoid cycle

    request = inp.request
    validate_operation(RESOURCE_SPEC, request)
    expected = f"{operation}_observed" if inp.config.dialect == "active_directory" else operation
    if request.operation != expected:
        raise ResourceError("unsupported")
    if (
        not isinstance(request.target, ResourceObjectTarget)
        or request.target.ref.resource_type != "user"
    ):
        raise ResourceError("invalid_request")
    resource, changed = await apply_state(
        ctx,
        inp.config,
        request.target.ref,
        request.preconditions.version,
        operation,
        request.values,
    )
    return ResourceOperationResult(
        status="applied" if changed else "unchanged", resource=resource, changed_attributes=changed
    )


@action(
    "directory.reset_password_managed",
    inputs=LdapCredentialInput,
    outputs=ResourceOperationResult,
)
async def reset_password_managed(
    ctx: ActionContext, inp: LdapCredentialInput
) -> ResourceOperationResult:
    from urm_directory_ldap.user_credentials import set_password  # noqa: PLC0415 - avoid cycle

    request = inp.request
    validate_operation(RESOURCE_SPEC, request)
    expected = (
        "reset_password_observed" if inp.config.dialect == "active_directory" else "reset_password"
    )
    if request.operation != expected:
        raise ResourceError("unsupported")
    if (
        not isinstance(request.target, ResourceObjectTarget)
        or request.target.ref.resource_type != "user"
    ):
        raise ResourceError("invalid_request")
    resource, changed = await set_password(
        ctx,
        inp.config,
        request.target.ref,
        request.preconditions.version,
        request.values,
    )
    return ResourceOperationResult(
        status="applied" if changed else "unchanged", resource=resource, changed_attributes=changed
    )


@action("directory.move_managed", inputs=LdapMoveInput, outputs=ResourceOperationResult)
async def move_managed(ctx: ActionContext, inp: LdapMoveInput) -> ResourceOperationResult:
    from urm_directory_ldap.managed_move import move  # noqa: PLC0415 - avoid cycle

    request = inp.request
    validate_operation(RESOURCE_SPEC, request)
    return await move(ctx, inp.config, request)

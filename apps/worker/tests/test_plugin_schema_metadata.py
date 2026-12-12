"""Человекочитаемые русские подписи полей публичных схем плагинов.

Форма провайдера и входов действий рендерит ``schema.title`` и
``schema.description`` напрямую (``apps/web/src/components/forms/schema-form.tsx``),
поэтому подписи живут в pydantic-моделях — источнике правды схемы, — а не в
словаре фронтенда по именам ключей. Тест закрывает класс механически: он
перебирает все публичные ``config_schema`` и ``inputs_schema`` установленных
плагинов и требует у каждого поля непустой русский ``title`` и ``description``.
``outputs_schema`` не проверяется: формы строятся по конфигу и входу, а
выходы — результат выполнения, а не редактируемые поля.
"""

from __future__ import annotations

from collections.abc import Mapping

from pydantic import BaseModel
from urm_directory_ldap.plugin import (
    LdapConfig,
    LdapGroupSearchIn,
    LdapUserCandidateIn,
    LdapUserSearchIn,
)
from urm_mail_stalwart.plugin import (
    CreateMailboxIn,
    GetMailboxIn,
    ListMailboxesIn,
    MailStalwartConfig,
    SetEnabledIn,
    SetPasswordIn,
)
from urm_notify_smtp.plugin import NotifySendMessageIn, NotifySmtpConfig

from urm_worker.plugins.loader import load_manifest
from urm_worker.plugins.resources import ResourceActionInput

#: Плагины продукта в манифесте (тестовые фикстуры сюда не входят).
_PRODUCTION_PACKAGES = frozenset({"directory-ldap", "mail-stalwart", "notify-smtp"})

_MODELS: dict[str, type[BaseModel]] = {
    "LdapConfig": LdapConfig,
    "LdapUserSearchIn": LdapUserSearchIn,
    "LdapGroupSearchIn": LdapGroupSearchIn,
    "LdapUserCandidateIn": LdapUserCandidateIn,
    "MailStalwartConfig": MailStalwartConfig,
    "ListMailboxesIn": ListMailboxesIn,
    "GetMailboxIn": GetMailboxIn,
    "CreateMailboxIn": CreateMailboxIn,
    "SetPasswordIn": SetPasswordIn,
    "SetEnabledIn": SetEnabledIn,
    "NotifySmtpConfig": NotifySmtpConfig,
    "NotifySendMessageIn": NotifySendMessageIn,
}


def _properties(model: type[BaseModel]) -> Mapping[str, object]:
    schema = model.model_json_schema()
    properties = schema.get("properties")
    assert isinstance(properties, Mapping), f"{model.__name__}: нет properties"
    return properties


def _prop(model: type[BaseModel], field: str) -> Mapping[str, object]:
    value = _properties(model)[field]
    assert isinstance(value, Mapping), f"{model.__name__}.{field}: не объект схемы"
    return value


def _has_cyrillic(text: str) -> bool:
    return any("а" <= char.lower() <= "я" for char in text)


def test_every_public_config_and_input_model_is_covered() -> None:
    """Манифест установленных плагинов не заводит модель мимо этой проверки."""
    manifest = load_manifest()
    found: set[str] = set()
    for plugin in manifest.plugins:
        if plugin.package not in _PRODUCTION_PACKAGES:
            continue
        found.update(provider.config_schema.__name__ for provider in plugin.providers)
        # Managed resource requests are rendered by the resource owner, not the
        # ordinary action input form checked by this module.
        found.update(
            spec.inputs.__name__
            for spec in plugin.actions
            if not issubclass(spec.inputs, ResourceActionInput)
        )

    assert found == set(_MODELS)


def test_every_field_has_a_human_readable_russian_title_and_description() -> None:
    for name, model in _MODELS.items():
        for field in _properties(model):
            prop = _prop(model, field)
            title = prop.get("title")
            assert isinstance(title, str), f"{name}.{field}: title не строка"
            assert title.strip(), f"{name}.{field}: пустой title"
            assert _has_cyrillic(title), f"{name}.{field}: title не на русском: {title!r}"
            assert title != field, f"{name}.{field}: title повторяет имя ключа"

            description = prop.get("description")
            assert isinstance(description, str), f"{name}.{field}: description не строка"
            assert description.strip(), f"{name}.{field}: пустое description"
            assert _has_cyrillic(description), (
                f"{name}.{field}: description не на русском: {description!r}"
            )


def test_no_field_uses_a_schema_composition_the_form_cannot_render() -> None:
    """Форма не умеет ``allOf``/``oneOf``; метаданные не должны их вводить."""
    for name, model in _MODELS.items():
        for field in _properties(model):
            prop = _prop(model, field)
            assert "allOf" not in prop, f"{name}.{field}: allOf сломал бы форму"
            assert "oneOf" not in prop, f"{name}.{field}: oneOf сломал бы форму"

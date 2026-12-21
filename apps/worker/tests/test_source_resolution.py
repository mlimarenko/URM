"""Канонический резолвинг источника на worker-границе перед вызовом действия.

Каталожная форма передает UUID настроенного источника строкой
(``source``), а вход действия требует типизированную конфигурацию
(``LdapConfig``/``MailStalwartConfig``/``NotifySmtpConfig``). UUID резолвится в
конфигурацию на единственной worker-side границе
(``template_activities.resolve_action_inputs``), общей для боевого вызова и
пробного прогона; конфигурация несёт ссылки на секреты, а значения секретов
резолвятся только в момент использования.

Проверки здесь отвечают на два вопроса по каждому каталожному шаблону:
доезжает ли UUID источника до резолвера и типизированной схемы действия, и
скрывает ли трасса строковый UUID, не соответствующий объектной схеме входа.
"""

from __future__ import annotations

from collections.abc import Mapping
from typing import Any
from unittest.mock import AsyncMock, Mock

import httpx
import pytest
from _catalog import catalog_source_id, load_catalog
from execution_fixtures import manifest_from_registered
from pydantic import BaseModel
from urm_access_github.plugin import GitHubConfig
from urm_access_google_workspace import plugin as google_plugin
from urm_access_google_workspace.plugin import GoogleWorkspaceConfig
from urm_access_miro import plugin as miro_plugin
from urm_access_miro.plugin import MiroConfig
from urm_access_yandex_cloud import plugin as yandex_plugin
from urm_access_yandex_cloud.plugin import YandexCloudConfig
from urm_idp_keycloak.plugin import KeycloakConfig
from urm_mail_stalwart.plugin import MailStalwartConfig
from urm_notify_smtp.plugin import NotifySmtpConfig

from urm_worker.dry_run import run_dry_run
from urm_worker.graph import ActionNode, FormNode, Graph
from urm_worker.plugins import ActionContext, ActionSpec, Secret, SecretRef, find_action, secret_ref
from urm_worker.plugins.loader import load_manifest
from urm_worker.template_activities import build_snapshot, resolve_action_inputs
from urm_worker.template_contract import (
    PinnedExecutionManifest,
    RunTemplateInput,
)

#: Общие поля формы запуска каталожных шаблонов. Ключи — контракт
#: шаблона, значения — организация.
_CATALOG_FORM: dict[str, Any] = {
    "account_id": "33333333-3333-4333-8333-333333333333",
    "group_id": "44444444-4444-4444-8444-444444444444",
    "expires_at": "2030-01-01T00:00:00Z",
    "accept_management": True,
    "person_id": "11111111-1111-4111-8111-111111111111",
    "grant_id": "22222222-2222-4222-8222-222222222222",
    "source": "corp-directory",
    "keycloak_group_id": "keycloak-group-1",
    "directory_source": "corp-directory",
    "mail_source": "corp-mail",
    "notify_source": "corp-smtp",
    "github_source": "corp-github",
    "miro_source": "corp-miro",
    "google_workspace_source": "corp-google-workspace",
    "yandex_cloud_source": "corp-yandex-cloud",
    "subject_type": "userAccount",
    "subject_id": "user-1",
    "role_id": "example.role",
    "team_id": "team-1",
    "member_id": "user-1",
    "organization": "corp-org",
    "username": "jdoe",
    "role": "member",
    "operation": "grant",
    "login": "jdoe",
    "given_name": "Jane",
    "surname": "Doe",
    "mail": "jdoe@example.com",
    "email": "jdoe@example.com",
    "first_name": "Jane",
    "last_name": "Doe",
    "role_name": "realm-role-1",
    "enabled": True,
    "temporary": True,
    "initial_password": "not-a-real-secret",
    "manager_email": "manager@example.com",
    "user_dn": "uid=jdoe,ou=People,dc=example,dc=com",
    "group_dns": ["cn=all_staff,ou=Groups,dc=example,dc=com"],
    "quarantine_ou": "ou=Quarantine,dc=example,dc=com",
    "new_password": "not-a-real-secret",
    "delivery_to": "jdoe@example.com",
}

#: Конфигурации источников, которые вернул бы ``GET /internal/sources``: только
#: ссылки на секреты (``*_ref``), значений секретов здесь нет.
_SOURCE_CONFIGS: dict[str, dict[str, Any]] = {
    "corp-yandex-cloud": {"organization_id": "org-1", "service_account_ref": "corp-yandex-key"},
    "corp-directory": {
        "dialect": "openldap",
        "mode": "ldaps",
        "hosts": ["ldap.example.com"],
        "base_dn": "dc=example,dc=com",
        "bind_dn": "cn=svc,dc=example,dc=com",
        "bind_password_ref": "corp-directory-bind",
    },
    "corp-mail": {
        "base_url": "https://mail.example.com",
        "admin_username": "admin",
        "admin_password_ref": "corp-mail-admin",
    },
    "corp-smtp": {
        "hosts": ["smtp.example.com"],
        "port": 465,
        "mode": "smtps",
        "from_address": "noreply@example.com",
        "username": "noreply",
        "password_ref": "corp-smtp-password",
    },
    "corp-github": {
        "base_url": "https://api.github.com",
        "token_ref": "corp-github-token",
        "organization": "corp-org",
    },
    "corp-keycloak": {
        "base_url": "https://sso.example.com",
        "realm": "example",
        "client_id": "urm",
        "client_secret_ref": "corp-keycloak-secret",
    },
    "corp-miro": {"org_id": "org-1", "token_ref": "corp-miro-token"},
    "corp-google-workspace": {
        "domain": "example.test",
        "delegated_admin": "admin@example.test",
        "service_account_ref": "corp-google-service-account",
    },
}

#: Какие имена источников называет каждый каталожный шаблон.
_EXPECTED_SOURCES: dict[str, set[str]] = {
    "ad-offboarding": set(),
    # Увольнение в Keycloak сначала сверяет account registry, а форма
    # подтверждения останавливает предпросмотр до действий с источником.
    "keycloak-offboarding": set(),
    "access-adopt": set(),
    "access-grant": set(),
    "access-renew": set(),
    "access-revoke": set(),
    "access-github": {"corp-github"},
    "access-miro": {"corp-miro"},
    "access-google-workspace": {"corp-google-workspace"},
    "access-yandex-cloud": {"corp-yandex-cloud"},
    "onboarding": set(),
    "password-reset": {"corp-mail", "corp-smtp"},
    **{
        name: {"corp-keycloak"}
        for name in (
            "keycloak-user-inspect",
            "keycloak-user-state",
            "keycloak-password-reset",
            "keycloak-otp-reset",
            "keycloak-sessions-logout",
            "keycloak-user-unlock",
            "keycloak-group-membership",
            "keycloak-realm-role",
            "keycloak-onboarding",
        )
    },
    # Создание учетной записи идет только через resource.plan/resource.execute:
    # источник едет UUID внутри target.ref плана, а не полем ``source`` шага,
    # поэтому worker-side резолвер источника его не получает. Провайдер
    # закрепляется на планировании в API (см. отдельную проверку ниже).
    "keycloak-user-create": set(),
    # Обновление начинается с чтения keycloak.find_user, а он называет источник
    # полем ``source`` — резолвер получает и его, и план операции ниже.
    "keycloak-user-update": {"corp-keycloak"},
}

#: Шаблон -> узел, который называет источник только идентичностью в плане
#: операции; каталог обязан сохранить эту идентичность в target.ref.
_RESOURCE_INTENT_TEMPLATES = {
    "keycloak-user-create": "plan_create",
    "keycloak-user-update": "plan_update",
}


_CATALOG_FORM = {
    key: catalog_source_id(value) if key == "source" or key.endswith("_source") else value
    for key, value in _CATALOG_FORM.items()
}
_SOURCE_CONFIGS = {catalog_source_id(name): config for name, config in _SOURCE_CONFIGS.items()}
_EXPECTED_SOURCES = {
    template: {catalog_source_id(name) for name in names}
    for template, names in _EXPECTED_SOURCES.items()
}


class _RecordingResolver:
    """Резолвер источника, записывающий каждый полученный UUID."""

    def __init__(self, configs: Mapping[str, Mapping[str, Any]]) -> None:
        self.configs = configs
        self.calls: list[str] = []

    async def __call__(self, source_id: str) -> Mapping[str, Any]:
        self.calls.append(source_id)
        return self.configs[source_id]


async def _resolver(source_id: str) -> Mapping[str, Any]:
    return _SOURCE_CONFIGS[source_id]


def _catalog_action(name: str, **_kwargs: object) -> ActionSpec:
    # Dev dependencies install example_plugin too; it declares the same
    # directory.create_user name with a different input schema. Catalog tests
    # must use the production plugins regardless of entry-point discovery order.
    production = {
        "directory-ldap",
        "mail-stalwart",
        "notify-smtp",
        "urm-access",
        "access-github",
        "access-miro",
        "access-google-workspace",
        "idp-keycloak",
        "access-yandex-cloud",
        "urm-resource-operations",
    }
    matches = [
        spec
        for plugin in load_manifest().plugins
        if plugin.package in production
        for spec in plugin.actions
        if spec.name == name
    ]
    assert len(matches) == 1, name
    return matches[0]


def _request(name: str, operation: str = "grant") -> RunTemplateInput:
    graph: Graph = load_catalog()[name]
    return RunTemplateInput(
        id=f"run-{name}",
        template_name=name,
        template_revision=1,
        snapshot=build_snapshot(
            graph,
            template_run_request_id=f"run-{name}",
            execution_manifest=manifest_from_registered(graph),
        ),
        variables={
            **_CATALOG_FORM,
            **(
                {"group_id": "group-1", "role": "MANAGER"}
                if name == "access-google-workspace"
                else {}
            ),
            **({"mail": "jdoe@urm.qa", "role": "employee"} if name == "onboarding" else {}),
            **(
                {"source": catalog_source_id("corp-keycloak")}
                if name.startswith("keycloak-")
                else {}
            ),
            "operation": operation,
            "mail_domain": "urm.qa",
            "create_mailbox": True,
        },
    )


@pytest.mark.asyncio
@pytest.mark.parametrize("template", sorted(_EXPECTED_SOURCES))
@pytest.mark.parametrize("operation", ["grant", "revoke"])
async def test_catalog_source_names_resolve_in_dry_run(
    template: str, operation: str, blocked_preview_effects: tuple[Mock, ...]
) -> None:
    """Каждый каталожный шаблон проходит пробный прогон с реальными плагинами.

    До URM-109 dry-run отдавал строку ``source`` прямо в ``ActionSpec.invoke``,
    и узел падал ``Input should be a valid dictionary or instance of LdapConfig``
    до первого шага. Здесь тот же путь, что у кнопки «Пробный прогон».
    """
    resolver = _RecordingResolver(_SOURCE_CONFIGS)
    request = _request(template, operation)

    outcome = await run_dry_run(
        request,
        find_action=find_action
        if template in {"access-miro", "access-google-workspace", "access-yandex-cloud"}
        else _catalog_action,
        resolve_source=resolver,
    )

    assert outcome.status == "succeeded", (template, outcome.error)
    assert all(effect.call_count == 0 for effect in blocked_preview_effects)
    if template in {"access-miro", "access-google-workspace", "access-yandex-cloud"}:
        action = next(
            node
            for node in request.snapshot.graph.nodes
            if isinstance(node, ActionNode)
            and node.id
            == (
                f"{operation}_role"
                if template == "access-yandex-cloud"
                else f"{operation}_membership"
            )
        )
        manifest = request.snapshot.execution_manifest
        assert isinstance(manifest, PinnedExecutionManifest)
        pin = next(pin for pin in manifest.actions if pin.name == action.action)
        spec = find_action(action.action, expected=pin)
        output = spec.outputs.model_validate(outcome.trace[-1].outputs).model_dump(mode="json")
        assert output == spec.example_output
        identity = "subject_id" if template == "access-yandex-cloud" else "member_id"
        assert output[identity] != _CATALOG_FORM[identity]
        assert output[identity].startswith("example-")
        assert output["presence"] == ("present" if operation == "grant" else "absent")
        assert resolver.calls == list(_EXPECTED_SOURCES[template])
    assert set(resolver.calls) == _EXPECTED_SOURCES[template], template
    intent_node = _RESOURCE_INTENT_TEMPLATES.get(template)
    if intent_node is not None:
        plan_step = next(step for step in outcome.trace if step.node_id == intent_node)
        assert plan_step.status == "succeeded"
        assert plan_step.inputs is not None
        target = plan_step.inputs["target"]
        assert isinstance(target, dict)
        assert target["ref"]["source_id"] == catalog_source_id("corp-keycloak"), template
    if template == "onboarding":
        assert len(outcome.trace) == 1
        assert outcome.trace[0].node_id == "confirm_identity"
        assert outcome.trace[0].status == "planned"
        assert outcome.trace[0].inputs
        assert str(outcome.trace[0].inputs["mail"]).endswith("@urm.qa")
    # Resolver выше получил реальные имена. В trace действия строка не
    # соответствует объектной схеме source и маскируется: ни имя, ни конфигурация
    # не выдаются. Предложение формы (``node_type == "form"``) объявляет своё
    # строковое поле ``source`` по схеме формы и маскированию не подлежит.
    source_steps = 0
    for step in outcome.trace:
        if step.node_type == "action" and step.inputs and "source" in step.inputs:
            source_steps += 1
            assert step.inputs["source"] == "[redacted]"
    assert bool(source_steps) is bool(_EXPECTED_SOURCES[template])


@pytest.fixture
def blocked_preview_effects(monkeypatch: pytest.MonkeyPatch) -> tuple[Mock, ...]:
    google_entry = Mock(side_effect=AssertionError("Preview entered Google handler"))
    miro_entry = Mock(side_effect=AssertionError("Preview entered Miro handler"))
    yandex_entry = Mock(side_effect=AssertionError("Preview entered Yandex handler"))
    secret = AsyncMock(side_effect=AssertionError("Preview resolved a secret"))
    oauth = Mock(side_effect=AssertionError("Preview exchanged OAuth credentials"))
    vendor = AsyncMock(side_effect=AssertionError("Preview queried vendor HTTP"))
    monkeypatch.setattr(google_plugin, "_directory", google_entry)
    monkeypatch.setattr(miro_plugin, "_client", miro_entry)
    monkeypatch.setattr(yandex_plugin, "_organization", yandex_entry)
    monkeypatch.setattr(ActionContext, "secret", secret)
    monkeypatch.setattr(httpx.Client, "request", oauth)
    monkeypatch.setattr(httpx.AsyncClient, "request", vendor)
    return google_entry, miro_entry, yandex_entry, secret, oauth, vendor


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "template", ["access-miro", "access-google-workspace", "access-yandex-cloud"]
)
@pytest.mark.parametrize("operation", ["grant", "revoke"])
@pytest.mark.parametrize("source_state", ["missing", "invalid"])
async def test_catalog_preview_rejects_ineligible_source_before_examples(
    template: str,
    operation: str,
    source_state: str,
    blocked_preview_effects: tuple[Mock, ...],
) -> None:
    request = _request(template, operation)
    name = next(iter(_EXPECTED_SOURCES[template]))
    resolver = _RecordingResolver({} if source_state == "missing" else {name: {}})
    outcome = await run_dry_run(request, resolve_source=resolver)
    assert outcome.status == "failed"
    assert outcome.error is not None
    assert resolver.calls == [name]
    assert outcome.trace[-1].node_id == (
        f"{operation}_role" if template == "access-yandex-cloud" else f"{operation}_membership"
    )
    assert outcome.trace[-1].inputs is not None
    assert outcome.trace[-1].inputs["source"] == "[redacted]"
    assert outcome.trace[-1].outputs is None
    assert all(effect.call_count == 0 for effect in blocked_preview_effects)


@pytest.mark.asyncio
async def test_catalog_sources_reach_registered_actions_as_typed_configs() -> None:
    """Имя источника доезжает до реальной схемы действия типизированной конфигурацией.

    Действия берутся из установленного манифеста плагинов, а не из заглушек:
    проверяется, что ``model_validate`` получает словарь и даёт экземпляр
    ``LdapConfig``/``MailStalwartConfig``/``NotifySmtpConfig``.
    """
    cases: list[tuple[str, str, type[BaseModel], dict[str, Any]]] = [
        (
            "yandex_cloud.grant_role",
            "corp-yandex-cloud",
            YandexCloudConfig,
            {"subject_type": "userAccount", "subject_id": "user-1", "role_id": "example.role"},
        ),
        (
            "miro.grant_team_membership",
            "corp-miro",
            MiroConfig,
            {"team_id": "team-1", "member_id": "user-1", "role": "admin"},
        ),
        (
            "google_workspace.grant_group_membership",
            "corp-google-workspace",
            GoogleWorkspaceConfig,
            {"group_id": "group-1", "member_id": "user-1", "role": "MANAGER"},
        ),
        (
            "github.grant_membership",
            "corp-github",
            GitHubConfig,
            {"organization": "corp-org", "username": "example-user", "role": "member"},
        ),
        (
            "keycloak.find_user",
            "corp-keycloak",
            KeycloakConfig,
            {"username": "example-user"},
        ),
        (
            "mail.set_enabled",
            "corp-mail",
            MailStalwartConfig,
            {"address": "jdoe@example.com", "enabled": False},
        ),
        (
            "notify.send_message",
            "corp-smtp",
            NotifySmtpConfig,
            {"to": "jdoe@example.com", "subject": "s", "body": "b"},
        ),
    ]

    for action, source_name, model, extra in cases:
        source_id = catalog_source_id(source_name)
        spec = find_action(action)
        resolved = await resolve_action_inputs(
            {"source": source_id, **extra}, resolve_source=_resolver, secret_resolver=None
        )

        assert resolved["source"] == _SOURCE_CONFIGS[source_id], action
        parsed = spec.inputs.model_validate(resolved)
        typed_source = getattr(parsed, "source", None)
        assert isinstance(typed_source, model), action


@pytest.mark.asyncio
async def test_unconfigured_catalog_source_fails_before_the_action() -> None:
    """Неизвестный UUID приводит к отказу, а не к пустой конфигурации."""

    async def missing(name: str) -> Mapping[str, Any]:
        message = f"источник '{name}' не найден среди настроенных"
        raise RuntimeError(message)

    outcome = await run_dry_run(
        _request("keycloak-user-inspect"), find_action=find_action, resolve_source=missing
    )

    assert outcome.status == "failed"
    assert outcome.error is not None
    assert catalog_source_id("corp-keycloak") in outcome.error
    assert "не найден" in outcome.error
    assert [step.status for step in outcome.trace] == ["failed"]
    assert outcome.trace[-1].outputs is None


@pytest.mark.asyncio
async def test_resolve_action_inputs_is_the_single_boundary() -> None:
    """Семантика границы: объект не трогаем, строку резолвим, секрет — по флагу."""
    # Уже разрешённый объект проходит без изменений.
    already = {"dialect": "openldap", "hosts": ["ldap.example.com"]}
    passed = await resolve_action_inputs(
        {"source": already, "user_dn": "uid=jdoe"}, resolve_source=_resolver, secret_resolver=None
    )
    assert passed == {"source": already, "user_dn": "uid=jdoe"}

    # Строка резолвится, исходный вход не мутируется.
    original: dict[str, Any] = {"source": catalog_source_id("corp-directory")}
    resolved = await resolve_action_inputs(original, resolve_source=_resolver, secret_resolver=None)
    assert original == {"source": catalog_source_id("corp-directory")}
    assert resolved["source"] == _SOURCE_CONFIGS[catalog_source_id("corp-directory")]

    # Строка без резолвера — отказ: граница не отдаёт строку в схему действия.
    unnamed: dict[str, Any] = {"source": catalog_source_id("corp-directory")}
    with pytest.raises(RuntimeError, match="резолвер источника не передан"):
        await resolve_action_inputs(
            unnamed,
            resolve_source=None,
            secret_resolver=None,
        )

    # Ссылка на секрет входа не разрешается без резолвера секретов (dry-run)…
    reference = secret_ref("svc")
    untracked = await resolve_action_inputs(
        {"password": reference}, resolve_source=_resolver, secret_resolver=None
    )
    assert untracked["password"] == reference

    # …и разрешается ровно тогда, когда передан резолвер (боевой вызов).
    async def secrets(ref: SecretRef) -> Secret:
        assert ref == SecretRef("svc")
        return Secret("canary")

    tracked = await resolve_action_inputs(
        {"password": reference}, resolve_source=None, secret_resolver=secrets
    )
    assert tracked["password"] == "canary"


def test_catalog_source_inputs_are_fully_enumerated() -> None:
    """Класс дефекта перебран: все поля формы, питающие вход ``source``.

    Новый каталожный шаблон с ещё одним source-полем обязан упасть здесь, а не
    тихо остаться без интеграционной проверки.
    """
    named: set[str] = set()
    for graph in load_catalog().values():
        for node in graph.nodes:
            if isinstance(node, ActionNode) and "source" in node.inputs:
                named.add(str(node.inputs["source"]))
            # Preflight-проверка узла ``form`` объявляет свои входы отдельно от
            # узлов действий, но питается тем же полем формы.
            if isinstance(node, FormNode):
                for check in node.checks:
                    if "source" in check.inputs:
                        named.add(str(check.inputs["source"]))

    assert named == {
        "{{ form.directory_source }}",
        "{{ form.mail_source }}",
        "{{ form.notify_source }}",
        "{{ form.github_source }}",
        "{{ form.miro_source }}",
        "{{ form.google_workspace_source }}",
        "{{ form.source }}",
        "{{ form.yandex_cloud_source }}",
    }

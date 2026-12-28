"""Прогон шаблона по графу: разбор заявок, воркфлоу ``urm.run-template`` и
идемпотентность узла действия.

Разбор заявок проверяется над фиктивным клиентом Temporal и подменённым
транспортом API: важно решение — детерминированный id воркфлоу, что тело
заявки становится снимком графа, что невалидное тело не стартует и не
гасится, что повторный старт не ошибка и что сбой одной заявки не
останавливает остальные.

Воркфлоу проверяется на time-skipping test server: узлы идут в порядке рёбер,
ветки условия выбираются по ``when``, ``set`` публикует переменные, ``wait``
переживает пропуск времени, падение действия и ошибка выражения вне действия
завершают прогон ``failed``. Граф берётся из входа, а не по имени шаблона —
поиска шаблона в ``run_template.py`` нет.

Идемпотентность узла действия — отдельная проверка: ключ повтора задаётся
``temporal_run_id``, ``node_id`` и фазой, поэтому повтор сохраняет один эффект.
Секрет, объявленный в схеме выхода, не покидает activity.
"""

from __future__ import annotations

import asyncio
import json
import uuid
from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any, cast
from unittest.mock import AsyncMock

import httpx
import pytest
import test_plugin_access_google_workspace as google_proof
import test_plugin_access_yandex_cloud as yandex_proof
from _catalog import CATALOG_DIR, catalog_source_id, load_catalog, load_template
from execution_fixtures import manifest_from_registered, manifest_from_test_specs, pin_for_spec
from pydantic import BaseModel, Field, SecretStr
from temporalio import activity, workflow
from temporalio.client import Client
from temporalio.exceptions import ApplicationError, CancelledError, WorkflowAlreadyStartedError
from temporalio.testing import WorkflowEnvironment
from temporalio.worker import Replayer, Worker

from urm_worker import run_template, template_activities
from urm_worker.config import WorkerConfig
from urm_worker.dry_run import DryRunOutcome, run_dry_run
from urm_worker.expressions import ExpressionEngine
from urm_worker.graph import (
    ActionNode,
    ConditionNode,
    Edge,
    FormNode,
    Graph,
    RetrySpec,
)
from urm_worker.internal_api import StepSecretWrite
from urm_worker.plugins import ActionContext, ActionSpec, SecretRef, find_action, load_manifest
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceOperationIntent,
    validate_resource_intent,
)
from urm_worker.run_contract import REPORT_RUN_ACTIVITY, RunReport, RunStatus
from urm_worker.run_template import RunTemplate
from urm_worker.template_activities import start_pending_template_runs
from urm_worker.template_contract import (
    APPLY_TEMPLATE_RUN_REQUESTS_ACTIVITY,
    COMPLETE_RUN_FORM_ACTIVITY,
    EXECUTE_ACTION_ACTIVITY,
    FINISH_TEMPLATE_RUN_ACTIVITY,
    GET_RUN_FORM_ACTIVITY,
    OPEN_RUN_FORM_ACTIVITY,
    RUN_TEMPLATE_WORKFLOW,
    CompleteRunForm,
    ExecuteActionInput,
    ExecuteActionResult,
    FinishTemplateRun,
    LaunchFormSchema,
    OpenRunForm,
    RunTemplateInput,
    RunTemplateResult,
    RunTemplateSnapshot,
    TemplateRunRequest,
    TemplateRunStartResult,
    step_idempotency_token,
)
from urm_worker.temporal import DATA_CONVERTER
from urm_worker.temporal import activities as registered_activities

_TOKEN = "token"
_API_URL = "http://127.0.0.1:9"
_WORKFLOW_TIMEOUT_SECONDS = 20
_RETRY_ATTEMPTS = 2
_SECRET_VALUE = "not-a-real-secret-value"
google_signing = google_proof.signing
yandex_signing = yandex_proof.signing
_SAAS_TEMPLATES = frozenset(
    {"access-github", "access-miro", "access-google-workspace", "access-yandex-cloud"}
)

#: Каталог шаблонов в корне дерева: ``start``, порядок узлов, порядок рёбер и
#: отсортированный набор имён действий, которые эти узлы называют.

_CATALOG: dict[str, tuple[str, list[str], list[tuple[str, str | None]], list[str]]] = {
    "ad-offboarding": (
        "resolve",
        ["resolve", "confirm", "plan_disable", "revoke_access", "execute_disable"],
        [
            ("resolve", "confirm"),
            ("confirm", "plan_disable"),
            ("confirm", None),
            ("plan_disable", "revoke_access"),
            ("revoke_access", "execute_disable"),
            ("execute_disable", None),
        ],
        ["access.resolve_account", "access.revoke", "resource.execute", "resource.plan"],
    ),
    "access-yandex-cloud": (
        "choose_operation",
        ["choose_operation", "grant_role", "revoke_role"],
        [
            ("choose_operation", "revoke_role"),
            ("choose_operation", "grant_role"),
            ("grant_role", None),
            ("revoke_role", None),
        ],
        ["yandex_cloud.grant_role", "yandex_cloud.revoke_role"],
    ),
    "access-google-workspace": (
        "choose_operation",
        ["choose_operation", "grant_membership", "revoke_membership"],
        [
            ("choose_operation", "revoke_membership"),
            ("choose_operation", "grant_membership"),
            ("grant_membership", None),
            ("revoke_membership", None),
        ],
        ["google_workspace.grant_group_membership", "google_workspace.revoke_group_membership"],
    ),
    "access-miro": (
        "choose_operation",
        ["choose_operation", "grant_membership", "revoke_membership"],
        [
            ("choose_operation", "revoke_membership"),
            ("choose_operation", "grant_membership"),
            ("grant_membership", None),
            ("revoke_membership", None),
        ],
        ["miro.grant_team_membership", "miro.revoke_team_membership"],
    ),
    "access-github": (
        "choose_operation",
        ["choose_operation", "grant_membership", "revoke_membership"],
        [
            ("choose_operation", "revoke_membership"),
            ("choose_operation", "grant_membership"),
            ("grant_membership", None),
            ("revoke_membership", None),
        ],
        ["github.grant_membership", "github.revoke_membership"],
    ),
    "access-adopt": (
        "adopt_access",
        ["adopt_access"],
        [("adopt_access", None)],
        ["access.adopt"],
    ),
    "access-remove-observed": (
        "adopt_access",
        ["adopt_access", "revoke_access"],
        [("adopt_access", "revoke_access"), ("revoke_access", None)],
        ["access.adopt", "access.revoke"],
    ),
    "access-grant": (
        "grant_access",
        ["grant_access"],
        [("grant_access", None)],
        ["access.grant"],
    ),
    "access-renew": (
        "renew_access",
        ["renew_access"],
        [("renew_access", None)],
        ["access.renew"],
    ),
    "onboarding": (
        "confirm_identity",
        [
            "confirm_identity",
            "plan_create_account",
            "create_account",
            "resolve_account",
            "grant_access",
            "create_mailbox",
            "send_credentials",
        ],
        [
            ("confirm_identity", "plan_create_account"),
            ("plan_create_account", "create_account"),
            ("create_account", "resolve_account"),
            ("resolve_account", "grant_access"),
            ("grant_access", "create_mailbox"),
            ("grant_access", "send_credentials"),
            ("grant_access", None),
            ("create_mailbox", "send_credentials"),
            ("create_mailbox", None),
            ("send_credentials", None),
        ],
        [
            "access.grant",
            "access.resolve_account",
            "directory.check_user_create",
            "mail.check_mailbox_create",
            "mail.create_mailbox",
            "notify.send_message",
            "resource.execute",
            "resource.plan",
        ],
    ),
    "password-reset": (
        "reset_password",
        ["reset_password", "deliver_password"],
        [("reset_password", "deliver_password"), ("deliver_password", None)],
        ["mail.set_password", "notify.send_message"],
    ),
    "access-revoke": (
        "revoke_groups",
        ["revoke_groups"],
        [("revoke_groups", None)],
        ["access.revoke"],
    ),
}


def _keycloak_process(
    middle: list[tuple[str, str | None]], actions: list[str]
) -> tuple[str, list[str], list[tuple[str, str | None]], list[str]]:
    """Профиль Keycloak с поздним подтверждением: найти, подтвердить, изменить."""
    nodes = [
        "find_user",
        "confirm",
        *dict.fromkeys(node for node, _ in middle if node != "confirm"),
    ]
    edges = [("find_user", "confirm"), *middle]
    return "find_user", nodes, edges, sorted(["keycloak.find_user", *actions])


_PROFILE_FIELDS = (
    "description",
    "telephone_numbers",
    "given_names",
    "surnames",
    "display_names",
    "mail_addresses",
)

_CATALOG.update(
    {
        **{
            name: (
                "confirm",
                [
                    "confirm",
                    *[f"plan_{field}" for field in _PROFILE_FIELDS],
                    *[f"execute_{field}" for field in _PROFILE_FIELDS],
                ],
                [
                    *[("confirm", f"plan_{field}") for field in _PROFILE_FIELDS],
                    ("confirm", None),
                    *[
                        edge
                        for field in _PROFILE_FIELDS
                        for edge in [
                            (f"plan_{field}", f"execute_{field}"),
                            (f"execute_{field}", None),
                        ]
                    ],
                ],
                sorted(["resource.execute", "resource.plan"] * len(_PROFILE_FIELDS)),
            )
            for name in ("directory-profile-atomic", "directory-profile-observed")
        },
        "directory-rename": (
            "confirm",
            ["confirm", "plan_rename", "execute_rename"],
            [
                ("confirm", "plan_rename"),
                ("confirm", None),
                ("plan_rename", "execute_rename"),
                ("execute_rename", None),
            ],
            ["resource.execute", "resource.plan"],
        ),
        "keycloak-user-inspect": (
            "find_user",
            ["find_user"],
            [("find_user", None)],
            ["keycloak.find_user"],
        ),
        "keycloak-user-create": (
            "plan_create",
            ["plan_create", "create_user"],
            [("plan_create", "create_user"), ("create_user", None)],
            ["resource.execute", "resource.plan"],
        ),
        "keycloak-onboarding": (
            "plan_create",
            [
                "plan_create",
                "create_user",
                "resolve_account",
                "grant_access",
                "grant_second",
                "enable_user",
            ],
            [
                ("plan_create", "create_user"),
                ("create_user", "resolve_account"),
                ("resolve_account", "grant_access"),
                ("grant_access", "grant_second"),
                ("grant_access", "enable_user"),
                ("grant_second", "enable_user"),
                ("enable_user", None),
            ],
            [
                "access.grant",
                "access.grant",
                "access.resolve_account",
                "keycloak.set_user_enabled",
                "resource.execute",
                "resource.plan",
            ],
        ),
        "keycloak-offboarding": (
            "resolve",
            ["resolve", "confirm", "disable_user", "logout_sessions", "revoke_access"],
            [
                ("resolve", "confirm"),
                ("confirm", "disable_user"),
                ("confirm", None),
                ("disable_user", "logout_sessions"),
                ("logout_sessions", "revoke_access"),
                ("revoke_access", None),
            ],
            [
                "access.resolve_account",
                "access.revoke",
                "keycloak.logout_sessions",
                "keycloak.set_user_enabled",
            ],
        ),
        "keycloak-user-update": (
            "find_user",
            ["find_user", "confirm", "plan_update", "update_user"],
            [
                ("find_user", "plan_update"),
                ("plan_update", "confirm"),
                ("confirm", "update_user"),
                ("confirm", None),
                ("update_user", None),
            ],
            ["keycloak.find_user", "resource.execute", "resource.plan"],
        ),
        "keycloak-user-state": _keycloak_process(
            [
                ("confirm", "set_enabled"),
                ("confirm", None),
                ("set_enabled", "logout_sessions"),
                ("set_enabled", None),
                ("logout_sessions", None),
            ],
            ["keycloak.set_user_enabled", "keycloak.logout_sessions"],
        ),
        "keycloak-password-reset": _keycloak_process(
            [
                ("confirm", "reset_password"),
                ("confirm", None),
                ("reset_password", "logout_sessions"),
                ("logout_sessions", None),
            ],
            ["keycloak.reset_password", "keycloak.logout_sessions"],
        ),
        "keycloak-otp-reset": _keycloak_process(
            [
                ("confirm", "reset_otp"),
                ("confirm", None),
                ("reset_otp", "logout_sessions"),
                ("logout_sessions", None),
            ],
            ["keycloak.reset_otp", "keycloak.logout_sessions"],
        ),
        "keycloak-sessions-logout": _keycloak_process(
            [("confirm", "logout_sessions"), ("confirm", None), ("logout_sessions", None)],
            ["keycloak.logout_sessions"],
        ),
        "keycloak-user-unlock": _keycloak_process(
            [("confirm", "unlock_user"), ("confirm", None), ("unlock_user", None)],
            ["keycloak.unlock_user"],
        ),
        "keycloak-group-membership": _keycloak_process(
            [
                ("confirm", "join_group"),
                ("confirm", "leave_group"),
                ("confirm", None),
                ("join_group", None),
                ("leave_group", None),
            ],
            ["keycloak.join_group", "keycloak.leave_group"],
        ),
        "keycloak-realm-role": _keycloak_process(
            [
                ("confirm", "grant_role"),
                ("confirm", "revoke_role"),
                ("confirm", None),
                ("grant_role", None),
                ("revoke_role", None),
            ],
            ["keycloak.grant_realm_role", "keycloak.revoke_realm_role"],
        ),
    }
)

#: Форма запуска, которая закрывает каталожные шаблоны целиком. Ключи — контракт
#: шаблона, значения — организация: «кого и куда» задаёт конфигурация запуска, а
#: не значение по умолчанию в шаблоне. Настроек инсталляции и объекта ``person``
#: в контексте воркфлоу нет (их владельцы — установка и URM-6), поэтому шаблоны
#: читают субъекта и адреса только из ``form``.
_CATALOG_FORM: dict[str, Any] = {
    "github_source": catalog_source_id("corp-github"),
    "miro_source": catalog_source_id("configured-miro"),
    "google_workspace_source": catalog_source_id("configured-google-workspace"),
    "yandex_cloud_source": catalog_source_id("configured-yandex-cloud"),
    "subject_type": "userAccount",
    "subject_id": "user-1",
    "role_id": "example.role",
    "team_id": "team-1",
    "member_id": "member-1",
    "organization": "example-org",
    "username": "jdoe",
    "role": "member",
    "operation": "grant",
    "account_id": "33333333-3333-4333-8333-333333333333",
    "group_id": "44444444-4444-4444-8444-444444444444",
    "expires_at": "2030-01-01T00:00:00Z",
    "accept_management": True,
    "person_id": "11111111-1111-4111-8111-111111111111",
    "grant_id": "22222222-2222-4222-8222-222222222222",
    "directory_source": catalog_source_id("corp-directory"),
    "mail_source": catalog_source_id("corp-mail"),
    "notify_source": catalog_source_id("corp-smtp"),
    "source": catalog_source_id("corp-directory"),
    "keycloak_source": catalog_source_id("corp-keycloak"),
    "keycloak_group_id": "keycloak-group-1",
    "login": "jdoe",
    "given_name": "Jane",
    "surname": "Doe",
    "mail": "jdoe@example.test",
    "email": "jdoe@example.test",
    "first_name": "Jane",
    "last_name": "Doe",
    "role_name": "realm-role-1",
    "enabled": True,
    "temporary": True,
    "initial_password": "initial-password",
    "manager_email": "manager@example.test",
    "user_dn": "uid=jdoe,ou=People,dc=example,dc=test",
    "group_dns": ["cn=all_staff,ou=Groups,dc=example,dc=test"],
    "quarantine_ou": "ou=Quarantine,dc=example,dc=test",
    "new_password": "temporary-password",
    "delivery_to": "jdoe@example.test",
}

#: UUID источника приходит из формы запуска, а не из шаблона. Ключ ``source``
#: — не суффикс ``_source``, а то самое имя входа действия, которым его зовёт
#: ``access-revoke.json``, поэтому он входит в набор отдельной ветвью.
_CATALOG_FORM_SOURCES = frozenset(
    value for key, value in _CATALOG_FORM.items() if key == "source" or key.endswith("_source")
)

#: Тело заявки — снимок графа из одного действия и ``end``; используется для
#: проверок разбора заявок без запуска воркфлоу.
_VALID_BODY: dict[str, Any] = {
    "schema_version": 1,
    "launch_form": {
        "kind": "inline",
        "schema": {
            "type": "object",
            "title": "Launch",
            "properties": {"login": {"type": "string", "title": "Login"}},
            "required": ["login"],
            "additionalProperties": False,
        },
    },
    "start": "first",
    "nodes": [
        {"id": "first", "type": "action", "action": "tests.first", "inputs": {}},
    ],
    "edges": [{"from": "first", "to": None}],
}


def _graph(
    *,
    start: str,
    nodes: list[dict[str, Any]],
    edges: list[dict[str, Any]],
) -> Graph:
    return Graph.model_validate(
        {"schema_version": 1, "start": start, "nodes": nodes, "edges": edges}
    )


def _action(
    node_id: str, *, inputs: dict[str, Any] | None = None, retry: int | None = None
) -> dict[str, Any]:
    node: dict[str, Any] = {"id": node_id, "type": "action", "action": f"tests.{node_id}"}
    node["inputs"] = inputs if inputs is not None else {}
    if retry is not None:
        node["retry"] = {"attempts": retry}
    return node


class _StubInput(BaseModel):
    pass


class _StubOutput(BaseModel):
    pass


async def _stub_handler(_ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
    return _StubOutput()


def _stub_action(name: str) -> ActionSpec:
    """Действие-заглушка: снимок фиксирует манифест любого названного действия."""
    if name in {"directory.check_user_create", "mail.check_mailbox_create"}:
        return find_action(name)
    return ActionSpec(name=name, inputs=_StubInput, outputs=_StubOutput, handler=_stub_handler)


def _stub_finder(name: str, *, expected: object = None) -> ActionSpec:
    """``find_action``-заглушка, принимающая ``expected`` из закреплённого пути.

    Боевой ``find_action`` сверяет ``expected`` с замороженной идентичностью;
    заглушка обязана принять тот же keyword, иначе activity падает ``TypeError``
    до вызова обработчика. Здесь ожидание намеренно не сверяется — тест про
    поведение activity, а не про идентичность (её проверяет боевой поиск).
    """
    del expected
    return _stub_action(name)


def _snapshot(graph: Graph, run_id: str = "run-1") -> RunTemplateSnapshot:
    return template_activities.build_snapshot(
        graph,
        template_run_request_id=run_id,
        execution_manifest=manifest_from_test_specs(graph, _stub_action),
    )


def _request(
    graph: Graph,
    *,
    run_id: str = "run-1",
    variables: dict[str, str] | None = None,
    template_name: str = "deploy",
) -> RunTemplateInput:
    return RunTemplateInput(
        id=run_id,
        template_name=template_name,
        template_revision=1,
        snapshot=_snapshot(graph, run_id),
        variables=variables if variables is not None else {},
    )


def _config(monkeypatch: pytest.MonkeyPatch) -> WorkerConfig:
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", _TOKEN)
    return WorkerConfig(health_listen="127.0.0.1:0")


@pytest.fixture(autouse=True)
def _stub_plugin_registry(monkeypatch: pytest.MonkeyPatch) -> None:
    """Снимок резолвит действия через манифест; тест подменяет его заглушкой."""
    monkeypatch.setattr(template_activities, "find_action", _stub_finder)


def _pending(run_id: str, *, body: dict[str, Any] | None = None) -> TemplateRunRequest:
    return TemplateRunRequest(
        id=run_id,
        template_name="deploy",
        template_revision=1,
        body=body if body is not None else _VALID_BODY,
        variables={"login": "jdoe"},
        install_vars={},
        execution_manifest=manifest_from_test_specs(
            Graph.model_validate(_VALID_BODY), _stub_action
        ),
    )


class _Handle:
    def __init__(self, run_id: str) -> None:
        self.result_run_id: str | None = run_id


class _RecordingClient:
    """Клиент Temporal в объёме старта воркфлоу."""

    def __init__(self) -> None:
        self.started: list[tuple[str, RunTemplateInput]] = []

    async def start_workflow(
        self,
        workflow_type: str,
        request: RunTemplateInput,
        *,
        id: str,
        task_queue: str,
    ) -> _Handle:
        del workflow_type, task_queue
        self.started.append((id, request))
        return _Handle(f"run-{request.id}")


class _AlreadyStartedClient:
    def __init__(self, run_id: str | None) -> None:
        self._run_id = run_id

    async def start_workflow(
        self,
        workflow_type: str,
        request: RunTemplateInput,
        *,
        id: str,
        task_queue: str,
    ) -> _Handle:
        del request, task_queue
        raise WorkflowAlreadyStartedError(id, workflow_type, run_id=self._run_id)


@dataclass
class _Recorder:
    """Состояние одного прогона: узлы, входы, отчёты и фиксации."""

    executed: list[str] = field(default_factory=list)
    action_inputs: list[dict[str, Any]] = field(default_factory=list)
    activity_attempts: list[tuple[int, int]] = field(default_factory=list)
    reports: list[RunReport] = field(default_factory=list)
    finishes: list[FinishTemplateRun] = field(default_factory=list)
    form_answers: dict[str, Any] | None = None


async def _default_execute(request: ExecuteActionInput) -> ExecuteActionResult:
    return ExecuteActionResult(detail=f"{request.action}: ok", outputs={})


async def _run(
    temporal_env: WorkflowEnvironment,
    request: RunTemplateInput,
    recorder: _Recorder,
    execute: Callable[[ExecuteActionInput], Awaitable[ExecuteActionResult]] = _default_execute,
    history_out: list[Any] | None = None,
) -> RunTemplateResult:
    """Исполнить прогон на тестовом сервере с фиктивными activities.

    Ограничение по времени — чтобы сломанный воркфлоу был красным тестом, а
    не вечным ожиданием: тот же приём, что в ``test_temporal.py``.
    """
    task_queue = f"urm-run-template-{uuid.uuid4()}"
    form_state: dict[str, Any] = {}

    @activity.defn(name=OPEN_RUN_FORM_ACTIVITY)
    async def open_form(opening: OpenRunForm) -> dict[str, Any]:
        form_state.update(
            wait_id="catalog-confirm",
            revision=2,
            status="submitted",
            outcome=None,
            values={
                **opening.initial_values,
                **(
                    recorder.form_answers
                    if recorder.form_answers is not None
                    else {"mail": "confirmed@urm.qa"}
                ),
            },
        )
        return form_state

    @activity.defn(name=GET_RUN_FORM_ACTIVITY)
    async def get_form(_wait_id: str) -> dict[str, Any]:
        return form_state

    @activity.defn(name=COMPLETE_RUN_FORM_ACTIVITY)
    async def complete_form(completion: CompleteRunForm) -> dict[str, Any]:
        assert completion.wait_id == form_state["wait_id"]
        form_state.update(status="cleared", outcome="completed", revision=3)
        return form_state

    @activity.defn(name=EXECUTE_ACTION_ACTIVITY)
    async def execute_action(request_: ExecuteActionInput) -> ExecuteActionResult:
        recorder.executed.append(request_.node_id or "")
        recorder.action_inputs.append(dict(request_.inputs))
        info = activity.info()
        recorder.activity_attempts.append(
            (request_.attempt_offset + info.attempt, request_.max_attempts or 0)
        )
        result = await execute(request_)
        # Настоящая activity берёт номер попытки у Temporal; заглушка повторяет
        # это, иначе отчёт о шаге не отличит повтор от первого прохода.
        return result.model_copy(
            update={"attempt": request_.attempt_offset + activity.info().attempt}
        )

    @activity.defn(name=REPORT_RUN_ACTIVITY)
    async def report_run(report: RunReport) -> None:
        recorder.reports.append(report)

    @activity.defn(name=FINISH_TEMPLATE_RUN_ACTIVITY)
    async def finish_run(finish: FinishTemplateRun) -> None:
        recorder.finishes.append(finish)

    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[RunTemplate],
        activities=[
            execute_action,
            report_run,
            finish_run,
            open_form,
            get_form,
            complete_form,
        ],
    ):
        handle = await temporal_env.client.start_workflow(
            RunTemplate.run,
            request,
            id=f"template-run-{uuid.uuid4()}",
            task_queue=task_queue,
        )
        raw = await asyncio.wait_for(handle.result(), timeout=_WORKFLOW_TIMEOUT_SECONDS)
        if history_out is not None:
            history_out.append(await handle.fetch_history())
    return RunTemplateResult.model_validate(raw)


def test_template_run_activities_are_registered() -> None:
    """Класс дефекта: activity, запланированная воркфлоу и не обслуживаемая
    воркером, роняет прогон первым workflow task'ом."""
    registered = {
        function.__temporal_activity_definition.name  # type: ignore[attr-defined]
        for function in registered_activities(WorkerConfig(health_listen="127.0.0.1:0"))
    }

    assert registered >= {
        EXECUTE_ACTION_ACTIVITY,
        APPLY_TEMPLATE_RUN_REQUESTS_ACTIVITY,
        FINISH_TEMPLATE_RUN_ACTIVITY,
    }


@pytest.mark.asyncio(loop_scope="session")
async def test_pending_request_starts_a_workflow_from_the_body_snapshot(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    config = _config(monkeypatch)
    request = _pending("11111111-1111-4111-8111-111111111111")
    marked: list[tuple[str, str]] = []

    async def pending(**_kwargs: object) -> list[TemplateRunRequest]:
        return [request]

    async def mark(run_id: str, *, temporal_run_id: str, **_kwargs: object) -> None:
        marked.append((run_id, temporal_run_id))

    monkeypatch.setattr(template_activities, "list_pending_template_runs", pending)
    monkeypatch.setattr(template_activities, "mark_template_run_started", mark)
    client = _RecordingClient()

    result = await start_pending_template_runs(cast("Client", client), config)

    assert result == TemplateRunStartResult(started=1, already_started=0, failed=0)
    assert len(client.started) == 1
    workflow_id, started_input = client.started[0]
    assert workflow_id == f"template-run-{request.id}"
    assert started_input.id == request.id
    assert started_input.snapshot.graph == Graph.model_validate(_VALID_BODY)
    assert started_input.snapshot.template_run_request_id == request.id
    assert started_input.variables == {"login": "jdoe"}
    assert marked == [(request.id, f"run-{request.id}")]


@pytest.mark.asyncio
@pytest.mark.parametrize("status", ["succeeded", "failed"])
async def test_dry_run_reports_the_api_run_and_request_identity(
    monkeypatch: pytest.MonkeyPatch, status: str
) -> None:
    config = _config(monkeypatch)
    request = _pending("11111111-1111-4111-8111-111111111111").model_copy(
        update={
            "dry_run": True,
            "temporal_run_id": "22222222-2222-4222-8222-222222222222",
        }
    )
    monkeypatch.setattr(
        template_activities, "list_pending_template_runs", AsyncMock(return_value=[request])
    )
    outcome = DryRunOutcome(status="succeeded" if status == "succeeded" else "failed", trace=[])
    dry_run = AsyncMock(return_value=outcome)
    freeze = AsyncMock(side_effect=lambda _id, proposal, **_kwargs: proposal.model_copy(deep=True))
    monkeypatch.setattr(template_activities, "freeze_dry_run_result", freeze)
    report = AsyncMock()
    steps = AsyncMock()
    finish = AsyncMock()
    monkeypatch.setattr(template_activities, "run_dry_run", dry_run)
    monkeypatch.setattr(template_activities, "report_run", report)
    monkeypatch.setattr(template_activities, "report_run_steps", steps)
    monkeypatch.setattr(template_activities, "mark_template_run_finished", finish)
    client = _RecordingClient()

    result = await start_pending_template_runs(cast("Client", client), config)

    assert result.started == (1 if status == "succeeded" else 0)
    assert result.failed == (1 if status == "failed" else 0)
    assert client.started == []
    assert report.await_args is not None
    saved = RunReport.model_validate(report.await_args.args[0])
    assert saved.temporal_workflow_id == f"dry-run/{request.temporal_run_id}"
    assert saved.temporal_run_id == request.temporal_run_id
    assert saved.template_run_request_id == request.id
    assert saved.template_revision == request.template_revision
    assert saved.status == status
    assert saved.is_dry_run
    assert dry_run.await_args is not None
    planned = RunTemplateInput.model_validate(dry_run.await_args.args[0])
    assert planned.id == request.id
    assert planned.snapshot.template_run_request_id == request.id
    steps.assert_awaited_once()
    finish.assert_awaited_once()


@pytest.mark.asyncio(loop_scope="session")
async def test_invalid_body_is_failed_and_not_marked(monkeypatch: pytest.MonkeyPatch) -> None:
    config = _config(monkeypatch)
    request = _pending("22222222-2222-4222-8222-222222222222", body={"not": "a graph"})
    marked: list[str] = []

    async def pending(**_kwargs: object) -> list[TemplateRunRequest]:
        return [request]

    async def mark(run_id: str, **_kwargs: object) -> None:
        marked.append(run_id)

    monkeypatch.setattr(template_activities, "list_pending_template_runs", pending)
    monkeypatch.setattr(template_activities, "mark_template_run_started", mark)
    client = _RecordingClient()

    result = await start_pending_template_runs(cast("Client", client), config)

    assert result == TemplateRunStartResult(started=0, already_started=0, failed=1)
    assert client.started == []
    assert marked == []


@pytest.mark.asyncio(loop_scope="session")
async def test_an_already_started_request_is_counted_and_marked(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    config = _config(monkeypatch)
    request = _pending("33333333-3333-4333-8333-333333333333")
    marked: list[tuple[str, str]] = []

    async def pending(**_kwargs: object) -> list[TemplateRunRequest]:
        return [request]

    async def mark(run_id: str, *, temporal_run_id: str, **_kwargs: object) -> None:
        marked.append((run_id, temporal_run_id))

    monkeypatch.setattr(template_activities, "list_pending_template_runs", pending)
    monkeypatch.setattr(template_activities, "mark_template_run_started", mark)

    result = await start_pending_template_runs(
        cast("Client", _AlreadyStartedClient(run_id="existing-run")), config
    )

    assert result == TemplateRunStartResult(started=0, already_started=1, failed=0)
    assert marked == [(request.id, "existing-run")]


@pytest.mark.asyncio(loop_scope="session")
async def test_one_failing_request_does_not_stop_the_batch(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    config = _config(monkeypatch)
    first = _pending("44444444-4444-4444-8444-444444444444")
    second = _pending("55555555-5555-4555-8555-555555555555")
    marked: list[str] = []

    class _FailFirstClient(_RecordingClient):
        async def start_workflow(
            self,
            workflow_type: str,
            request: RunTemplateInput,
            *,
            id: str,
            task_queue: str,
        ) -> _Handle:
            if request.id == first.id:
                message = "temporal refused"
                raise RuntimeError(message)
            return await super().start_workflow(
                workflow_type, request, id=id, task_queue=task_queue
            )

    async def pending(**_kwargs: object) -> list[TemplateRunRequest]:
        return [first, second]

    async def mark(run_id: str, **_kwargs: object) -> None:
        marked.append(run_id)

    monkeypatch.setattr(template_activities, "list_pending_template_runs", pending)
    monkeypatch.setattr(template_activities, "mark_template_run_started", mark)
    client = _FailFirstClient()

    result = await start_pending_template_runs(cast("Client", client), config)

    assert result == TemplateRunStartResult(started=1, already_started=0, failed=1)
    assert marked == [second.id]
    assert [started_input.id for _, started_input in client.started] == [second.id]


@pytest.mark.asyncio(loop_scope="session")
async def test_without_an_internal_token_nothing_is_read(monkeypatch: pytest.MonkeyPatch) -> None:
    async def must_not_be_called(**_kwargs: object) -> list[TemplateRunRequest]:
        message = "no token means no API call"
        raise AssertionError(message)

    monkeypatch.setattr(template_activities, "list_pending_template_runs", must_not_be_called)
    client = _RecordingClient()

    result = await start_pending_template_runs(
        cast("Client", client), WorkerConfig(health_listen="127.0.0.1:0")
    )

    assert result == TemplateRunStartResult()
    assert client.started == []


@pytest.mark.asyncio(loop_scope="session")
async def test_action_nodes_run_in_declaration_order(temporal_env: WorkflowEnvironment) -> None:
    graph = _graph(
        start="first",
        nodes=[
            _action("first", inputs={"login": "{{ form.login }}"}),
            _action("second"),
        ],
        edges=[
            {"from": "first", "to": "second"},
            {"from": "second", "to": None},
        ],
    )
    recorder = _Recorder()

    result = await _run(temporal_env, _request(graph, variables={"login": "jdoe"}), recorder)

    assert recorder.executed == ["first", "second"]
    assert recorder.action_inputs[0] == {"login": "jdoe"}
    assert [trace.node_id for trace in result.trace] == ["first", "second"]
    assert [trace.node_type for trace in result.trace] == ["action", "action"]
    assert [trace.status for trace in result.trace] == ["succeeded", "succeeded"]
    assert [report.status for report in recorder.reports] == ["running", "succeeded"]
    assert result.status == "succeeded"
    assert recorder.finishes == [FinishTemplateRun(run_id="run-1", status="succeeded")]


@pytest.mark.parametrize("status", ["running", "succeeded", "failed", "canceled"])
def test_every_template_run_status_uses_the_request_and_revision(
    monkeypatch: pytest.MonkeyPatch, status: RunStatus
) -> None:
    now = datetime(2026, 1, 1, tzinfo=UTC)
    monkeypatch.setattr(workflow, "now", lambda: now)
    request = _request(
        Graph.model_validate(_VALID_BODY), run_id="11111111-1111-4111-8111-111111111111"
    )

    report = run_template._run_report(
        request,
        status=status,
        started_at=now,
        temporal_workflow_id=f"template-run-{request.id}",
        temporal_run_id="33333333-3333-4333-8333-333333333333",
    )

    assert report.template_run_request_id == request.id
    assert report.template_run_request_id == request.snapshot.template_run_request_id
    assert report.template_revision == request.template_revision
    assert report.finished_at == (None if status == "running" else now)


@pytest.mark.asyncio(loop_scope="session")
async def test_action_payload_and_trace_carry_inputs_and_outputs_without_a_second_writer(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Activity получает входы; вывод идёт в trace, не в дублирующую запись шага."""
    graph = _graph(
        start="account",
        nodes=[
            _action("account", inputs={"login": "{{ form.login }}"}),
        ],
        edges=[{"from": "account", "to": None}],
    )
    recorder = _Recorder()

    async def execute(_request: ExecuteActionInput) -> ExecuteActionResult:
        return ExecuteActionResult(detail="ok", outputs={"account": "jdoe"})

    result = await _run(
        temporal_env, _request(graph, variables={"login": "jdoe"}), recorder, execute
    )

    assert result.status == "succeeded"
    assert recorder.action_inputs == [{"login": "jdoe"}]
    assert result.trace[0].outputs == {"account": "jdoe"}


@pytest.mark.asyncio(loop_scope="session")
async def test_graph_comes_from_the_input_snapshot(temporal_env: WorkflowEnvironment) -> None:
    """Один и тот же ``id`` прогона с разными снимками ведёт по разным узлам:
    поиска шаблона по имени в ``run_template.py`` нет."""
    graph_a = _graph(
        start="a1",
        nodes=[_action("a1"), _action("a2")],
        edges=[{"from": "a1", "to": "a2"}, {"from": "a2", "to": None}],
    )
    graph_b = _graph(
        start="b1",
        nodes=[_action("b1"), _action("b2")],
        edges=[{"from": "b1", "to": "b2"}, {"from": "b2", "to": None}],
    )
    recorder_a = _Recorder()
    recorder_b = _Recorder()

    result_a = await _run(
        temporal_env, _request(graph_a, run_id="same-run", template_name="alpha"), recorder_a
    )
    result_b = await _run(
        temporal_env, _request(graph_b, run_id="same-run", template_name="beta"), recorder_b
    )

    assert [trace.node_id for trace in result_a.trace] == ["a1", "a2"]
    assert [trace.node_id for trace in result_b.trace] == ["b1", "b2"]
    assert recorder_a.executed == ["a1", "a2"]
    assert recorder_b.executed == ["b1", "b2"]


def _condition_graph() -> Graph:
    return _graph(
        start="gate",
        nodes=[
            {"id": "gate", "type": "condition"},
            _action("yes"),
            _action("no"),
        ],
        edges=[
            {"from": "gate", "to": "yes", "when": "form.is_manager == 'yes'"},
            {"from": "gate", "to": "no"},
            {"from": "yes", "to": None},
            {"from": "no", "to": None},
        ],
    )


@pytest.mark.asyncio(loop_scope="session")
async def test_condition_picks_the_when_edge_when_true(
    temporal_env: WorkflowEnvironment,
) -> None:
    recorder = _Recorder()

    result = await _run(
        temporal_env, _request(_condition_graph(), variables={"is_manager": "yes"}), recorder
    )

    assert {trace.node_id for trace in result.trace} == {"gate", "yes"}
    assert recorder.executed == ["yes"]
    assert result.status == "succeeded"


@pytest.mark.asyncio(loop_scope="session")
async def test_condition_falls_back_to_the_default_edge_when_false(
    temporal_env: WorkflowEnvironment,
) -> None:
    recorder = _Recorder()

    result = await _run(
        temporal_env, _request(_condition_graph(), variables={"is_manager": "no"}), recorder
    )

    assert {trace.node_id for trace in result.trace} == {"gate", "no"}
    assert recorder.executed == ["no"]
    assert result.status == "succeeded"


#: Форма с ролью и двумя наборами настроенных групп: роль выбирает ветку,
#: конкретные группы задаёт автор запуска, а не значение по умолчанию в шаблоне.
_ROLE_GRAPH_BODY: dict[str, Any] = {
    "schema_version": 1,
    "launch_form": {
        "kind": "inline",
        "schema": {
            "type": "object",
            "title": "Роли и группы",
            "additionalProperties": False,
            "required": ["role", "source", "user_dn", "basic_groups", "extended_groups"],
            "x-urm-order": ["role", "source", "user_dn", "basic_groups", "extended_groups"],
            "properties": {
                "role": {
                    "type": "string",
                    "title": "Роль",
                    "enum": ["basic", "extended"],
                    "x-urm-enum-labels": ["Базовый", "Расширенный"],
                },
                "source": {"type": "string", "title": "Источник"},
                "user_dn": {"type": "string", "title": "DN учётной записи"},
                "basic_groups": {
                    "type": "array",
                    "title": "Базовые группы",
                    "items": {"type": "string"},
                    "uniqueItems": True,
                    "minItems": 1,
                    "maxItems": 100,
                },
                "extended_groups": {
                    "type": "array",
                    "title": "Расширенные группы",
                    "items": {"type": "string"},
                    "uniqueItems": True,
                    "minItems": 1,
                    "maxItems": 100,
                },
            },
        },
    },
    "start": "gate",
    "nodes": [
        {"id": "gate", "type": "condition"},
        {
            "id": "grant_extended",
            "type": "action",
            "action": "directory.add_to_groups",
            "inputs": {
                "source": "{{ form.source }}",
                "user_dn": "{{ form.user_dn }}",
                "group_dns": "{{ form.extended_groups }}",
            },
        },
        {
            "id": "grant_basic",
            "type": "action",
            "action": "directory.add_to_groups",
            "inputs": {
                "source": "{{ form.source }}",
                "user_dn": "{{ form.user_dn }}",
                "group_dns": "{{ form.basic_groups }}",
            },
        },
    ],
    "edges": [
        {"from": "gate", "to": "grant_extended", "when": "form.role == 'extended'"},
        {"from": "gate", "to": "grant_basic"},
        {"from": "grant_extended", "to": None},
        {"from": "grant_basic", "to": None},
    ],
}

_ROLE_BRANCH_COUNT = 2

_ROLE_VARIABLES: dict[str, Any] = {
    "role": "extended",
    "source": catalog_source_id("corp-directory"),
    "user_dn": "uid=jdoe,ou=People,dc=example,dc=test",
    "basic_groups": ["cn=all_staff,ou=Groups,dc=example,dc=test"],
    "extended_groups": [
        "cn=all_staff,ou=Groups,dc=example,dc=test",
        "cn=vpn,ou=Groups,dc=example,dc=test",
    ],
}


def _role_graph() -> Graph:
    return Graph.model_validate(_ROLE_GRAPH_BODY)


def _role_request(graph: Graph, role: str) -> RunTemplateInput:
    return RunTemplateInput(
        id=f"run-role-{role}",
        template_name="roles",
        template_revision=1,
        snapshot=_snapshot(graph, f"run-role-{role}"),
        variables={**_ROLE_VARIABLES, "role": role},
    )


def test_role_form_is_a_labeled_enum_with_root_order() -> None:
    """Форма роли — строковый enum с русскими подписями и корневым порядком."""
    schema = LaunchFormSchema.model_validate(_ROLE_GRAPH_BODY["launch_form"]["schema"])

    assert schema.properties["role"].enum == ["basic", "extended"]
    assert schema.properties["role"].enum_labels == ["Базовый", "Расширенный"]
    assert schema.order == ["role", "source", "user_dn", "basic_groups", "extended_groups"]
    validated = schema.validate_variables(
        {k: v for k, v in _ROLE_VARIABLES.items() if k != "role"} | {"role": "basic"}
    )
    assert validated["basic_groups"] == _ROLE_VARIABLES["basic_groups"]


def test_role_branch_selects_the_configured_group_action() -> None:
    """Предикат роли выбирает ветку; невыбранная ветка не исполняется."""
    graph = _role_graph()
    engine = ExpressionEngine(salt="role-branch")
    context = {"vars": {}, "form": _ROLE_VARIABLES, "steps": {}, "run": {}}

    assert run_template._next_node_id(graph, "gate", engine, context) == "grant_extended"
    assert (
        run_template._next_node_id(
            graph, "gate", engine, {**context, "form": {**_ROLE_VARIABLES, "role": "basic"}}
        )
        == "grant_basic"
    )


@pytest.mark.asyncio(loop_scope="session")
async def test_role_branch_invokes_only_the_selected_group_action(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Обе роли: исполняется ровно выбранная ветка с её настроенными группами."""
    graph = _role_graph()
    extended = _Recorder()
    basic = _Recorder()
    histories: list[Any] = []

    extended_result = await _run(
        temporal_env, _role_request(graph, "extended"), extended, history_out=histories
    )
    basic_result = await _run(
        temporal_env, _role_request(graph, "basic"), basic, history_out=histories
    )

    assert extended_result.status == basic_result.status == "succeeded"
    assert extended.executed == ["grant_extended"]
    assert basic.executed == ["grant_basic"]
    assert extended.action_inputs == [
        {
            "source": _ROLE_VARIABLES["source"],
            "user_dn": _ROLE_VARIABLES["user_dn"],
            "group_dns": _ROLE_VARIABLES["extended_groups"],
        }
    ]
    assert basic.action_inputs == [
        {
            "source": _ROLE_VARIABLES["source"],
            "user_dn": _ROLE_VARIABLES["user_dn"],
            "group_dns": _ROLE_VARIABLES["basic_groups"],
        }
    ]
    assert len(histories) == _ROLE_BRANCH_COUNT
    for history in histories:
        await Replayer(workflows=[RunTemplate], data_converter=DATA_CONVERTER).replay_workflow(
            history
        )


@pytest.mark.asyncio(loop_scope="session")
async def test_set_node_publishes_variables_to_later_actions(
    temporal_env: WorkflowEnvironment,
) -> None:
    graph = _graph(
        start="assign",
        nodes=[
            {"id": "assign", "type": "set", "values": {"x": "{{ form.login | upper }}"}},
            _action("after", inputs={"name": "{{ vars.x }}"}),
        ],
        edges=[{"from": "assign", "to": "after"}, {"from": "after", "to": None}],
    )
    recorder = _Recorder()

    result = await _run(temporal_env, _request(graph, variables={"login": "jdoe"}), recorder)

    assert recorder.action_inputs == [{"name": "JDOE"}]
    assert [trace.node_id for trace in result.trace] == ["assign", "after"]


@pytest.mark.asyncio(loop_scope="session")
async def test_wait_node_sleeps_and_continues(temporal_env: WorkflowEnvironment) -> None:
    graph = _graph(
        start="pause",
        nodes=[
            {"id": "pause", "type": "wait", "until": "PT1H"},
            _action("after"),
        ],
        edges=[{"from": "pause", "to": "after"}, {"from": "after", "to": None}],
    )
    recorder = _Recorder()

    result = await _run(temporal_env, _request(graph), recorder)

    assert recorder.executed == ["after"]
    assert [trace.node_id for trace in result.trace] == ["pause", "after"]
    assert result.trace[0].node_type == "wait"
    assert result.trace[0].status == "succeeded"


@pytest.mark.asyncio(loop_scope="session")
async def test_failed_action_ends_the_run(temporal_env: WorkflowEnvironment) -> None:
    graph = _graph(
        start="n1",
        nodes=[
            _action("n1"),
            _action("n2"),
            _action("n3"),
        ],
        edges=[
            {"from": "n1", "to": "n2"},
            {"from": "n2", "to": "n3"},
            {"from": "n3", "to": None},
        ],
    )
    recorder = _Recorder()

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        if request.node_id == "n2":
            message = "boom"
            raise RuntimeError(message)
        return ExecuteActionResult(detail="ok", outputs={})

    result = await _run(temporal_env, _request(graph), recorder, execute)

    assert recorder.executed == ["n1", "n2"]
    assert result.status == "failed"
    assert [trace.node_id for trace in result.trace] == ["n1", "n2"]
    assert result.trace[-1].status == "failed"
    assert [report.status for report in recorder.reports] == ["running", "failed"]
    assert recorder.reports[-1].error is not None
    assert "n2" in recorder.reports[-1].error
    assert recorder.finishes == [
        FinishTemplateRun(run_id="run-1", status="failed", error=recorder.reports[-1].error)
    ]


@pytest.mark.asyncio(loop_scope="session")
async def test_expression_error_outside_an_action_fails_terminally(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Неизвестная переменная в условии — терминальный ``failed``, а не вечный
    ``running``: ошибка выражения не должна оставлять прогон без исхода."""
    graph = _graph(
        start="gate",
        nodes=[
            {"id": "gate", "type": "condition"},
            _action("yes"),
        ],
        edges=[
            {"from": "gate", "to": "yes", "when": "form.missing | lower"},
            {"from": "gate", "to": None},
            {"from": "yes", "to": None},
        ],
    )
    recorder = _Recorder()

    result = await _run(temporal_env, _request(graph), recorder)

    assert result.status == "failed"
    assert recorder.executed == []
    assert [report.status for report in recorder.reports] == ["running", "failed"]
    assert recorder.reports[-1].error is not None
    assert "gate" in recorder.reports[-1].error
    assert len(recorder.finishes) == 1
    assert recorder.finishes[0].status == "failed"
    assert [trace.node_id for trace in result.trace] == ["gate"]
    assert result.trace[-1].status == "failed"


class _EchoInput(BaseModel):
    pass


class _EchoOutput(BaseModel):
    effect: str


@pytest.mark.asyncio(loop_scope="session")
async def test_run_action_keys_the_effect_by_canonical_identity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    invocations: list[str] = []
    effects: dict[str, str] = {}

    async def handler(ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
        invocations.append(ctx.idempotency_key)
        effects.setdefault(ctx.idempotency_key, "effect")
        return _EchoOutput(effect=ctx.idempotency_key)

    spec = ActionSpec(name="tests.echo", inputs=_EchoInput, outputs=_EchoOutput, handler=handler)

    def find(_name: str, *, expected: object = None) -> ActionSpec:
        del expected
        return spec

    monkeypatch.setattr(template_activities, "find_action", find)
    pin = pin_for_spec(spec)
    request = ExecuteActionInput(
        occurrence=1, node_id="node-1", action="tests.echo", inputs={}, pin=pin, max_attempts=1
    )
    token = step_idempotency_token(temporal_run_id="run-1", node_id="node-1", phase="execution")
    other_token = step_idempotency_token(
        temporal_run_id="run-1", node_id="node-2", phase="execution"
    )

    first = await template_activities.run_action(
        request, api_url=_API_URL, internal_token=_TOKEN, token=token
    )
    second = await template_activities.run_action(
        request, api_url=_API_URL, internal_token=_TOKEN, token=token
    )
    other = await template_activities.run_action(
        ExecuteActionInput(
            occurrence=1, node_id="node-2", action="tests.echo", inputs={}, pin=pin, max_attempts=1
        ),
        api_url=_API_URL,
        internal_token=_TOKEN,
        token=other_token,
    )

    assert invocations == [token, token, other_token]
    assert list(effects) == [token, other_token]
    assert first == second
    assert other.detail != first.detail


@pytest.mark.asyncio(loop_scope="session")
async def test_activity_retry_keeps_a_single_effect(temporal_env: WorkflowEnvironment) -> None:
    graph = _graph(
        start="once",
        nodes=[_action("once", retry=_RETRY_ATTEMPTS)],
        edges=[{"from": "once", "to": None}],
    )
    recorder = _Recorder()
    attempts = 0
    seen: list[str] = []
    effects: dict[str, int] = {}

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        nonlocal attempts
        attempts += 1
        seen.append(request.node_id or "")
        if attempts == 1:
            message = "transient failure"
            raise RuntimeError(message)
        effects[request.node_id or ""] = effects.get(request.node_id or "", 0) + 1
        return ExecuteActionResult(detail="ok", outputs={})

    result = await _run(temporal_env, _request(graph), recorder, execute)

    assert attempts == _RETRY_ATTEMPTS
    assert seen == ["once", "once"]
    assert list(effects) == ["once"]
    assert sum(effects.values()) == 1
    assert [report.status for report in recorder.reports] == ["running", "succeeded"]
    assert result.status == "succeeded"


class _SecretInput(BaseModel):
    login: str
    password: SecretStr


class _SecretOutput(BaseModel):
    account: str
    password: SecretStr


class _NestedSecret(BaseModel):
    """Вложенный секрет объявлен схемой, а не именем: ``note`` не содержит
    маркера, поэтому распознать поле можно только по ``writeOnly``."""

    password: str = Field(json_schema_extra={"writeOnly": True})
    note: str = "note"


class _NestedSecretOutput(BaseModel):
    account: str
    inner: _NestedSecret
    items: list[_NestedSecret] = Field(default_factory=list)
    maybe: _NestedSecret | None = None


class _NestedNonMarkerSecret(BaseModel):
    value: str = Field(json_schema_extra={"writeOnly": True})


class _NestedSecretInput(BaseModel):
    login: str
    inner: _NestedNonMarkerSecret


class _PlainSecretOutput(BaseModel):
    account: str
    password: str = Field(json_schema_extra={"writeOnly": True})


@pytest.mark.asyncio(loop_scope="session")
async def test_secrets_never_leave_the_action_activity(monkeypatch: pytest.MonkeyPatch) -> None:
    async def handler(_ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
        return _SecretOutput(account="jdoe", password=SecretStr(_SECRET_VALUE))

    spec = ActionSpec(
        name="tests.account", inputs=_SecretInput, outputs=_SecretOutput, handler=handler
    )

    def find(_name: str, *, expected: object = None) -> ActionSpec:
        del expected
        return spec

    monkeypatch.setattr(template_activities, "find_action", find)
    stored: dict[str, str] = {}

    async def store(step_id: str, write: StepSecretWrite, **_kwargs: object) -> None:
        assert step_id == "recorded-output-step"
        assert write.attempt == 1
        stored[write.name] = write.value.get_secret_value()

    monkeypatch.setattr(template_activities, "store_step_secret", store)

    identity = step_idempotency_token(temporal_run_id="run-1", node_id="node-1", phase="execution")
    result = await template_activities.run_action(
        ExecuteActionInput(
            occurrence=1,
            node_id="node-1",
            max_attempts=1,
            action="tests.account",
            pin=pin_for_spec(spec),
            inputs={"login": "jdoe", "password": _SECRET_VALUE},
        ),
        api_url=_API_URL,
        step_id="recorded-output-step",
        token=identity,
        internal_token=_TOKEN,
    )

    assert result.outputs == {
        "account": "jdoe",
        "password": "secret://" + template_activities._secret_store_name(identity, "password"),
    }
    assert _SECRET_VALUE not in json.dumps(result.outputs)
    assert _SECRET_VALUE not in result.detail
    assert result.outputs["password"] == "secret://" + template_activities._secret_store_name(
        identity, "password"
    )
    assert stored == {template_activities._secret_store_name(identity, "password"): _SECRET_VALUE}


@pytest.mark.asyncio(loop_scope="session")
async def test_a_nested_write_only_output_is_sanitized_at_every_depth(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Вложенный секрет выхода (``$ref``, список, ``anyOf``) заменён
    плейсхолдером: фильтр верхнего уровня его не видел, и канарейка доезжала до
    тела отчёта шага."""

    async def handler(_ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
        return _NestedSecretOutput(
            account="jdoe",
            inner=_NestedSecret(password=_SECRET_VALUE, note="kept"),
            items=[_NestedSecret(password=_SECRET_VALUE, note="kept")],
            maybe=_NestedSecret(password=_SECRET_VALUE, note="kept"),
        )

    spec = ActionSpec(
        name="tests.nested", inputs=_EchoInput, outputs=_NestedSecretOutput, handler=handler
    )

    def find(_name: str, *, expected: object = None) -> ActionSpec:
        del expected
        return spec

    monkeypatch.setattr(template_activities, "find_action", find)
    stored: dict[str, str] = {}

    async def store(step_id: str, write: StepSecretWrite, **_kwargs: object) -> None:
        assert step_id == "recorded-output-step"
        assert write.attempt == 1
        stored[write.name] = write.value.get_secret_value()

    monkeypatch.setattr(template_activities, "store_step_secret", store)

    identity = step_idempotency_token(temporal_run_id="run-1", node_id="nested", phase="execution")
    result = await template_activities.run_action(
        ExecuteActionInput(
            occurrence=1,
            node_id="nested",
            action="tests.nested",
            inputs={},
            pin=pin_for_spec(spec),
            max_attempts=1,
        ),
        api_url=_API_URL,
        step_id="recorded-output-step",
        internal_token=_TOKEN,
        token=identity,
    )

    serialized = json.dumps(result.outputs)
    assert _SECRET_VALUE not in serialized
    assert "jdoe" in serialized
    outputs = result.outputs
    assert outputs["inner"]["password"] == "secret://" + template_activities._secret_store_name(
        identity, "inner.password"
    )
    assert outputs["inner"]["note"] == "kept"
    assert outputs["items"][0]["password"] == "secret://" + template_activities._secret_store_name(
        identity, "items.0.password"
    )
    assert outputs["maybe"] == template_activities._REDACTED
    assert set(stored) == {
        template_activities._secret_store_name(identity, "inner.password"),
        template_activities._secret_store_name(identity, "items.0.password"),
    }


@pytest.mark.asyncio
async def test_a_nested_write_only_input_is_sanitized_at_every_depth() -> None:
    """Секрет во вложенном поле входа распознан по схеме, а не по имени ключа:
    ``value`` маркера не содержит, но объявлен ``writeOnly``."""

    sanitized = template_activities.sanitize_schema_inputs(
        _NestedSecretInput.model_json_schema(),
        {"login": "jdoe", "inner": {"value": _SECRET_VALUE, "note": "kept"}},
    )

    assert sanitized == {
        "login": "jdoe",
        "inner": {"value": template_activities._REDACTED, "note": template_activities._REDACTED},
    }
    assert _SECRET_VALUE not in json.dumps(sanitized)


@pytest.mark.asyncio(loop_scope="session")
async def test_step_report_body_never_carries_the_secret(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Входы шага, которые activity закрытия шлёт в API, не несут секрет.

    Проверяется настоящий путь: секрет во входах заменяется плейсхолдером по
    схеме действия каноническим ``_masked_step_inputs``, а выходы вычистил
    ``run_action``. Канарейка здесь — обычная строка, помеченная ``writeOnly``:
    ``SecretStr`` маскировался бы и без фильтра, поэтому только такая канарейка
    отличает работающий фильтр от его отсутствия.
    """

    async def handler(_ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
        return _PlainSecretOutput(account="jdoe", password=_SECRET_VALUE)

    spec = ActionSpec(
        name="tests.account", inputs=_SecretInput, outputs=_PlainSecretOutput, handler=handler
    )

    def find(_name: str, *, expected: object = None) -> ActionSpec:
        del expected
        return spec

    monkeypatch.setattr(template_activities, "find_action", find)
    stored: dict[str, str] = {}

    async def store(step_id: str, write: StepSecretWrite, **_kwargs: object) -> None:
        assert step_id == "recorded-output-step"
        assert write.attempt == 1
        stored[write.name] = write.value.get_secret_value()

    monkeypatch.setattr(template_activities, "store_step_secret", store)

    identity = step_idempotency_token(temporal_run_id="run-1", node_id="account", phase="execution")
    request = ExecuteActionInput(
        occurrence=1,
        node_id="account",
        max_attempts=1,
        action="tests.account",
        pin=pin_for_spec(spec),
        inputs={"login": "jdoe", "password": _SECRET_VALUE},
    )
    result = await template_activities.run_action(
        request,
        api_url=_API_URL,
        step_id="recorded-output-step",
        internal_token=_TOKEN,
        token=identity,
    )

    masked = template_activities._masked_step_inputs(request)
    assert masked == {"login": "jdoe", "password": template_activities._REDACTED}
    assert _SECRET_VALUE not in json.dumps(masked)
    assert result.outputs == {
        "account": "jdoe",
        "password": "secret://" + template_activities._secret_store_name(identity, "password"),
    }
    assert stored == {template_activities._secret_store_name(identity, "password"): _SECRET_VALUE}


@pytest.mark.asyncio(loop_scope="session")
async def test_action_input_render_error_fails_terminally(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Ошибка выражения во входах действия — терминальный ``failed`` без записи
    ``running``: шаг, который не начал исполняться, не должен висеть вечно."""
    graph = _graph(
        start="broken",
        nodes=[
            _action("broken", inputs={"name": "{{ form.missing | lower }}"}),
        ],
        edges=[{"from": "broken", "to": None}],
    )
    recorder = _Recorder()

    result = await _run(temporal_env, _request(graph), recorder)

    assert result.status == "failed"
    assert recorder.executed == []
    assert [report.status for report in recorder.reports] == ["running", "failed"]
    assert result.trace[-1].node_id == "broken"
    assert result.trace[-1].status == "failed"


def test_condition_without_a_matching_edge_names_the_cause() -> None:
    """Ни одно ``when`` не истинно и ветки по умолчанию нет — ошибка называет
    причину, а не «нет исходящего ребра» (ребро есть, не совпало условие).

    Граф собран ``model_construct``: граница Temporal повторно валидирует payload
    и не пропускает такой граф в workflow. Unit-тест обходит входную границу и
    сохраняет точную диагностику чистого помощника выбора ребра.
    """
    graph = Graph.model_construct(
        schema_version=1,
        start="gate",
        nodes=[
            ConditionNode(id="gate"),
            ActionNode(id="never", action="tests.never", inputs={}),
        ],
        edges=[
            Edge.model_validate({"from": "gate", "to": "never", "when": "false"}),
            Edge.model_validate({"from": "never", "to": None}),
        ],
    )
    engine = ExpressionEngine(salt="run-1")
    with pytest.raises(
        RuntimeError,
        match="узел 'gate': ни одно when не истинно и нет ребра по умолчанию",
    ):
        run_template._next_node_id(
            graph,
            "gate",
            engine,
            {"form": {}, "vars": {}, "steps": {}},
        )


@pytest.mark.asyncio(loop_scope="session")
async def test_wait_until_accepts_a_date_without_a_zone(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Дата без зоны (форма из §3.4 ``{{ form.start_date }}``) читается как UTC,
    а не роняет прогон вычитанием наивного и осведомлённого времени."""
    graph = _graph(
        start="wait",
        nodes=[
            {"id": "wait", "type": "wait", "until": "{{ form.start_date }}"},
            _action("after"),
        ],
        edges=[
            {"from": "wait", "to": "after"},
            {"from": "after", "to": None},
        ],
    )
    recorder = _Recorder()

    result = await _run(
        temporal_env, _request(graph, variables={"start_date": "2000-01-01"}), recorder
    )

    assert result.status == "succeeded"
    assert recorder.executed == ["after"]
    assert [trace.node_id for trace in result.trace] == ["wait", "after"]


@pytest.mark.asyncio(loop_scope="session")
async def test_retry_backoff_shorthand_is_applied(temporal_env: WorkflowEnvironment) -> None:
    """``backoff: "10s"`` из примера §3.4 — пауза между повторами, а не молча
    потерянное значение."""
    graph = _graph(
        start="once",
        nodes=[
            {
                "id": "once",
                "type": "action",
                "action": "tests.once",
                "inputs": {},
                "retry": {"attempts": _RETRY_ATTEMPTS, "backoff": "10s"},
            },
        ],
        edges=[{"from": "once", "to": None}],
    )
    recorder = _Recorder()
    attempts = 0

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        nonlocal attempts
        del request
        attempts += 1
        if attempts == 1:
            message = "transient failure"
            raise RuntimeError(message)
        return ExecuteActionResult(detail="ok", outputs={})

    result = await _run(temporal_env, _request(graph), recorder, execute)

    assert attempts == _RETRY_ATTEMPTS
    assert result.status == "succeeded"


@pytest.mark.asyncio(loop_scope="session")
async def test_activity_receives_the_temporal_attempt_and_the_node_limit(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Journal activity получает реальные номера и предел политики узла."""
    graph = _graph(
        start="once",
        nodes=[
            {
                "id": "once",
                "type": "action",
                "action": "tests.once",
                "inputs": {},
                "retry": {"attempts": _RETRY_ATTEMPTS},
            },
        ],
        edges=[{"from": "once", "to": None}],
    )
    recorder = _Recorder()
    attempts = 0

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        nonlocal attempts
        del request
        attempts += 1
        if attempts == 1:
            message = "transient failure"
            raise RuntimeError(message)
        return ExecuteActionResult(detail="ok", outputs={})

    result = await _run(temporal_env, _request(graph), recorder, execute)

    assert result.status == "succeeded"
    # Журнал попытки ведёт activity: воркфлоу отчётов шага узла действия не шлёт.
    # Предел передаёт workflow: activity.info может не содержать retry_policy.
    assert recorder.activity_attempts == [(1, _RETRY_ATTEMPTS), (2, _RETRY_ATTEMPTS)]


@pytest.mark.asyncio(loop_scope="session")
async def test_failure_report_does_not_guess_the_last_possible_attempt(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Номер обновляет activity; терминальный отчёт не угадывает предел как номер."""
    graph = _graph(
        start="once",
        nodes=[
            {
                "id": "once",
                "type": "action",
                "action": "tests.once",
                "inputs": {},
                "retry": {"attempts": _RETRY_ATTEMPTS},
            },
        ],
        edges=[{"from": "once", "to": None}],
    )
    recorder = _Recorder()

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        del request
        message = "permanent failure"
        raise RuntimeError(message)

    result = await _run(temporal_env, _request(graph), recorder, execute)

    assert result.status == "failed"
    # Терминальный отчёт ведёт activity и не выводит предел из номера попытки;
    # воркфлоу отчётов шага узла действия не шлёт.
    assert recorder.activity_attempts == [(1, _RETRY_ATTEMPTS), (2, _RETRY_ATTEMPTS)]


@pytest.mark.asyncio(loop_scope="session")
async def test_an_unparseable_retry_backoff_fails_the_run(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Неразобранный ``backoff`` — ошибка узла, а не тихий повтор без паузы."""
    graph = _graph(
        start="once",
        nodes=[
            {
                "id": "once",
                "type": "action",
                "action": "tests.once",
                "inputs": {},
                "retry": {"attempts": _RETRY_ATTEMPTS, "backoff": "soon"},
            },
        ],
        edges=[{"from": "once", "to": None}],
    )
    recorder = _Recorder()

    result = await _run(temporal_env, _request(graph), recorder)

    assert result.status == "failed"
    assert recorder.executed == []
    assert recorder.reports[-1].error is not None
    assert "backoff" in recorder.reports[-1].error


async def _raise_cancelled(*_args: object, **_kwargs: object) -> None:
    """Подмена ``execute_activity``: отмена воркфлоу, а не сбой activity."""
    raise CancelledError("workflow cancelled")


class _SilentWorkflowLogger:
    """Заглушка ``workflow.logger``: ветка проглатывания логирует, а тест
    исполняется вне event loop воркфлоу, где настоящий логгер не работает."""

    def warning(self, *_args: object, **_kwargs: object) -> None:
        pass


def _cancel_activities(monkeypatch: pytest.MonkeyPatch) -> None:
    """``execute_activity`` отменяет воркфлоу; логгер не мешает проверке.

    Патчится модуль ``temporalio.workflow`` — тот же объект, что импортирует
    ``run_template``, поэтому подмена действует внутри помощника.
    """
    monkeypatch.setattr(workflow, "execute_activity", _raise_cancelled)
    monkeypatch.setattr(workflow, "logger", _SilentWorkflowLogger())


@pytest.mark.asyncio
async def test_report_run_does_not_swallow_cancellation(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Отмена воркфлоу — не «недоступный API»: телеметрия её не глотает."""
    _cancel_activities(monkeypatch)
    report = RunReport(
        temporal_workflow_id="workflow-1",
        temporal_run_id="run-1",
        workflow_type=RUN_TEMPLATE_WORKFLOW,
        template_run_request_id="request-1",
        template_name="deploy",
        template_revision=1,
        status="running",
        started_at=datetime(2026, 1, 1, tzinfo=UTC),
    )

    with pytest.raises(CancelledError):
        await run_template._report_run(report)


@pytest.mark.asyncio
async def test_finish_run_does_not_swallow_cancellation(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Отменённая фиксация исхода не превращается в «прогон продолжается»."""
    _cancel_activities(monkeypatch)

    finish = FinishTemplateRun(run_id="run-1", status="succeeded")
    with pytest.raises(CancelledError):
        await run_template._finish_run(finish)


def test_action_retry_policy_applies_the_short_backoff() -> None:
    """``backoff: "10s"`` — пауза 10 секунд в политике повторов, а не тихо
    потерянное значение."""
    policy = run_template._action_retry_policy(
        RetrySpec(attempts=_RETRY_ATTEMPTS, backoff="10s"), node_id="once"
    )

    assert policy.maximum_attempts == _RETRY_ATTEMPTS
    assert policy.initial_interval == timedelta(seconds=10)


def test_action_retry_policy_without_backoff_keeps_the_default() -> None:
    """Без ``backoff`` политика сохраняет паузу по умолчанию, а не ноль."""
    policy = run_template._action_retry_policy(RetrySpec(attempts=_RETRY_ATTEMPTS), node_id="once")

    assert policy.maximum_attempts == _RETRY_ATTEMPTS
    assert policy.initial_interval == timedelta(seconds=1)


def test_catalog_templates_parse_and_name_contract_actions() -> None:
    """Каталог шаблонов разбирается и называет контрактные действия.

    Все документы каталога называют только действия, зарегистрированные
    манифестом плагинов, и каждый проходит интерпретатор до терминального ребра
    (это доказывает
    ``test_catalog_templates_execute_through_the_interpreter``). Здесь
    проверяются структура и имена: ``start``, порядок узлов, порядок рёбер и
    отсортированный набор названных действий. Тест не подменяет доступность
    плагинов и не запускает воркфлоу.
    """
    expected = set(_CATALOG)
    # ``load_catalog`` по отсутствующему каталогу отдаёт пустой словарь, а не
    # ошибку, поэтому каждый ожидаемый документ читается явно: пропавший шаблон
    # должен падать ``FileNotFoundError`` с путём, а не молча пустым каталогом.
    for name in sorted(expected):
        load_template(name)
    graphs = load_catalog()

    assert set(graphs) == expected

    for name, (start, node_ids, edges, actions) in _CATALOG.items():
        graph = graphs[name]

        assert graph.start == start, f"{name}: start"
        assert [node.id for node in graph.nodes] == node_ids, f"{name}: node ids"
        assert [(edge.from_, edge.to) for edge in graph.edges] == edges, f"{name}: edges"
        assert any(edge.to is None for edge in graph.edges), f"{name}: terminal edge"
        action_names = sorted(node.action for node in graph.nodes if isinstance(node, ActionNode))
        action_names = sorted(
            [
                *action_names,
                *(
                    check.action
                    for node in graph.nodes
                    if isinstance(node, FormNode)
                    for check in node.checks
                ),
            ]
        )
        assert action_names == actions, f"{name}: action names"


def test_catalog_actions_are_registered() -> None:
    """Каталожный шаблон называет только действия манифеста плагинов.

    Каталог — то, что инсталляция запускает без редактора, поэтому шаблон,
    назвавший действие, которого не регистрирует ни один плагин, не должен
    поставляться: прогон такого узла падает ``LookupError`` у activity, а не
    даёт видимый эффект. Гейт машинный, а не памятка в README.
    """
    registered = {spec.name for spec in load_manifest().actions}
    named = {
        node.action
        for graph in load_catalog().values()
        for node in graph.nodes
        if isinstance(node, ActionNode)
    }

    assert named <= registered, (
        f"каталожные шаблоны называют неизвестные действия: {sorted(named - registered)}"
    )


#: Полные наборы значений форм запуска — без ``expires_at``.
_STOCK_TIME_BOUND_VARIABLES: dict[str, dict[str, Any]] = {
    "access-grant": {
        "person_id": _CATALOG_FORM["person_id"],
        "account_id": _CATALOG_FORM["account_id"],
        "group_id": _CATALOG_FORM["group_id"],
    },
    "access-adopt": {
        "person_id": _CATALOG_FORM["person_id"],
        "account_id": _CATALOG_FORM["account_id"],
        "group_id": _CATALOG_FORM["group_id"],
        "accept_management": True,
    },
    "onboarding": {
        "directory_source": catalog_source_id("corp-directory"),
        "given_name": "Jane",
        "surname": "Doe",
        "login": "jdoe",
        "mail_domain": "urm.qa",
        "mail": "jdoe@example.test",
        "create_mailbox": True,
        "initial_password": "secret://test-onboarding-password",
        "group_id": _CATALOG_FORM["group_id"],
        "mail_source": catalog_source_id("corp-mail"),
        "notify_source": catalog_source_id("corp-smtp"),
    },
    "keycloak-onboarding": {
        "source": catalog_source_id("corp-keycloak"),
        "username": _CATALOG_FORM["username"],
        "email": _CATALOG_FORM["email"],
        "first_name": _CATALOG_FORM["first_name"],
        "last_name": _CATALOG_FORM["last_name"],
        "group_id": _CATALOG_FORM["group_id"],
    },
}


@pytest.mark.parametrize("name", sorted(_STOCK_TIME_BOUND_VARIABLES))
def test_stock_grant_intake_expiry(name: str) -> None:
    """A missing term must produce a native null, not an empty date string."""
    graph = load_template(name)
    manifest = manifest_from_registered(graph)
    variables = _STOCK_TIME_BOUND_VARIABLES[name]
    request = TemplateRunRequest(
        id=f"run-{name}",
        template_name=name,
        template_revision=1,
        body=json.loads((CATALOG_DIR / f"{name}.json").read_bytes()),
        variables=variables,
        install_vars={},
        execution_manifest=manifest,
    )

    form = template_activities.validate_launch_variables(request, graph)
    terms = [
        node["inputs"]["expires_at"]
        for node in request.body["nodes"]
        if node.get("action") in {"access.grant", "access.adopt"}
    ]
    assert terms
    engine = ExpressionEngine(salt=name)
    for term in terms:
        assert engine.render(term, {"form": form}) is None
        assert engine.render(term, {"form": {**form, "expires_at": ""}}) is None
    if name == "access-adopt":
        consent = request.body["nodes"][0]["inputs"]["accept_management"]
        assert engine.render(consent, {"form": form}) is True

    accepted = TemplateRunRequest(
        id=f"run-{name}-finite",
        template_name=name,
        template_revision=1,
        body=request.body,
        variables={**variables, "expires_at": _CATALOG_FORM["expires_at"]},
        install_vars={},
        execution_manifest=manifest,
    )
    resolved = template_activities.validate_launch_variables(accepted, graph)
    assert resolved["expires_at"] == _CATALOG_FORM["expires_at"]
    for term in terms:
        assert engine.render(term, {"form": resolved}) == resolved["expires_at"]


#: Узлы действий Keycloak при подтверждённой форме и ``operation=grant``,
#: ``enabled=True``: ветки выбирает запуск, а не порядок массива узлов.
_KEYCLOAK_DEFAULT_ORDER = {
    "keycloak-user-update": ["find_user", "plan_update", "update_user"],
    "keycloak-user-state": ["find_user", "set_enabled"],
    "keycloak-group-membership": ["find_user", "join_group"],
    "keycloak-realm-role": ["find_user", "grant_role"],
    "keycloak-onboarding": [
        "plan_create",
        "create_user",
        "resolve_account",
        "grant_access",
        "enable_user",
    ],
    "keycloak-offboarding": ["resolve", "disable_user", "logout_sessions", "revoke_access"],
}


_KEYCLOAK_SOURCE_UUID = catalog_source_id("corp-keycloak")
_KEYCLOAK_EXTERNAL_UUID = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb"
_RESOURCE_OPERATION_UUID = "11111111-1111-4111-8111-111111111111"
_DIRECTORY_EXTERNAL_UUID = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
_ONBOARDING_FORM = {**_CATALOG_FORM, "initial_password": "secret://test-onboarding-password"}


def _execute_onboarding_create(request: ExecuteActionInput) -> ExecuteActionResult:
    if request.action == "resource.plan":
        intent = ResourceOperationIntent.model_validate(request.inputs)
        assert str(intent.target.ref.source_id) == catalog_source_id("corp-directory")
        assert intent.target.kind == "collection"
        assert intent.target.ref.resource_type == "user"
        assert intent.operation == "create"
        assert intent.required_guarantee == "create"
        assert intent.version is None
        assert set(intent.values) == {"login_names", "given_names", "surnames", "mail_addresses"}
        assert all(value.kind == "string_list" for value in intent.values.values())
        assert intent.secret_refs["password"] == _ONBOARDING_FORM["initial_password"]
        return ExecuteActionResult(
            detail="planned", outputs={"operation_id": _RESOURCE_OPERATION_UUID}
        )
    assert request.action == "resource.execute"
    assert request.inputs == {"operation_id": _RESOURCE_OPERATION_UUID}
    return ExecuteActionResult(
        detail="applied",
        outputs={
            "status": "applied",
            "ref": {
                "source_id": catalog_source_id("corp-directory"),
                "resource_type": "user",
                "external_id": _DIRECTORY_EXTERNAL_UUID,
            },
        },
    )


@pytest.mark.parametrize(
    ("name", "operation", "guarantee"),
    [
        ("directory-profile-atomic", "update_profile", "backend_atomic"),
        ("directory-profile-observed", "update_profile_observed", "observed_precondition"),
    ],
)
@pytest.mark.parametrize("field", _PROFILE_FIELDS)
@pytest.mark.parametrize("values", [["Alice Example", "Second"], []])
def test_directory_profile_catalog_binding(
    name: str, operation: str, guarantee: str, field: str, values: list[str]
) -> None:
    graph = load_template(name)
    snapshot = template_activities.build_snapshot(
        graph,
        template_run_request_id="profile-proof",
        execution_manifest=manifest_from_registered(graph),
    )
    assert snapshot.graph.start == "confirm"
    nodes = {node.id: node for node in graph.nodes if isinstance(node, ActionNode)}
    engine = ExpressionEngine(salt="run")
    context: dict[str, Any] = {
        "form": {
            "source": catalog_source_id("corp-directory"),
            "external_id": _DIRECTORY_EXTERNAL_UUID,
            "field": field,
            "values": values,
        },
        "steps": {f"plan_{field}": {"output": {"operation_id": _RESOURCE_OPERATION_UUID}}},
    }
    rendered = engine.render(nodes[f"plan_{field}"].inputs, context)
    intent = ResourceOperationIntent.model_validate(rendered)
    provider = next(item for item in load_manifest().providers if item.kind == "directory.ldap")
    assert provider.resources is not None
    validate_resource_intent(provider.resources, intent)
    assert intent.operation == operation
    assert intent.required_guarantee == guarantee
    assert set(intent.values) == {field}
    assert intent.values[field].value == values
    incompatible = intent.model_dump(mode="json")
    incompatible["values"] = {"login_names": {"kind": "string_list", "value": ["other"]}}
    mismatched_intent = ResourceOperationIntent.model_validate(incompatible)
    with pytest.raises(ResourceError):
        validate_resource_intent(provider.resources, mismatched_intent)
    incompatible["values"] = {"display_names": {"kind": "string", "value": "wrong type"}}
    mistyped_intent = ResourceOperationIntent.model_validate(incompatible)
    with pytest.raises(ResourceError):
        validate_resource_intent(provider.resources, mistyped_intent)
    assert engine.render(nodes[f"execute_{field}"].inputs, context) == {
        "operation_id": _RESOURCE_OPERATION_UUID
    }
    for confirmed, expected in ((True, f"plan_{field}"), (False, None)):
        branch = {
            **context,
            "steps": {**context["steps"], "confirm": {"output": {"confirm": confirmed}}},
        }
        assert run_template._next_node_id(graph, "confirm", engine, branch) == expected


@pytest.mark.parametrize("name", ["directory-profile-atomic", "directory-profile-observed"])
def test_directory_profile_form_rejects_invalid_selection_and_lists(name: str) -> None:
    graph = load_template(name)
    assert graph.launch_form is not None
    assert graph.launch_form.kind == "inline"
    schema = LaunchFormSchema.model_validate(graph.launch_form.schema_)
    for selected_field in _PROFILE_FIELDS:
        schema.properties["field"].validate_value(selected_field)
    with pytest.raises(ValueError, match="outside schema"):
        schema.properties["field"].validate_value("login_names")
    for value in ("not a list", [1], ["duplicate", "duplicate"]):
        with pytest.raises(ValueError, match="list form"):
            schema.properties["values"].validate_value(value)
    schema.properties["values"].validate_value([])


def test_managed_offboarding_example_resolution_gate() -> None:
    """Отказ сверки стоит до эффектов, а черновик формы не выдумывает варианты."""
    example = CATALOG_DIR / "examples" / "offboarding" / "offboarding.json"
    graph = Graph.model_validate_json(example.read_bytes())
    nodes = {node.id: node for node in graph.nodes if isinstance(node, ActionNode)}
    assert graph.start == "resolve"
    assert [edge.from_ for edge in graph.edges] == [
        "resolve",
        "revoke_access",
        "plan_disable",
        "execute_disable",
        "plan_move",
        "execute_move",
        "disable_mailbox",
    ]
    effects = [
        "revoke_access",
        "plan_disable",
        "execute_disable",
        "plan_move",
        "execute_move",
        "disable_mailbox",
    ]
    for node_id in effects:
        assert nodes[node_id].on_fail == "fail", node_id
    assert nodes["resolve"].on_fail == "fail"
    assert all(edge.to != "resolve" for edge in graph.edges)

    schema = json.loads(example.read_text(encoding="utf-8"))["launch_form"]["schema"]
    assert "account_external_id" not in schema["properties"]
    assert "destination_parent_id" not in schema["properties"]
    assert schema["properties"]["account"]["format"] == "urm-account-id"
    assert schema["properties"]["person"]["format"] == "urm-person-id"
    # Черновик не содержит вариантов подразделения: их выбирает автор.
    destination_field = schema["properties"]["destination"]
    assert "enum" not in destination_field
    assert "x-urm-enum-labels" not in destination_field
    assert "default" not in destination_field


def test_managed_offboarding_example_binding() -> None:
    """Сверка объявляет required identity, а эффекты берут её только из выхода."""
    example = CATALOG_DIR / "examples" / "offboarding" / "offboarding.json"
    graph = Graph.model_validate_json(example.read_bytes())
    nodes = {node.id: node for node in graph.nodes if isinstance(node, ActionNode)}
    # Недостающий required output — ошибка, а не повод пропустить проверку.
    assert {"person_id", "account_id", "source_id", "external_id"} <= set(
        find_action("access.resolve_account").outputs.model_fields
    ), "access.resolve_account must declare the registry selector identity"
    template_activities.build_snapshot(
        graph,
        template_run_request_id="offboarding-example-proof",
        execution_manifest=manifest_from_registered(graph),
    )
    engine = ExpressionEngine(salt="run")
    source = catalog_source_id("corp-directory")
    destination = "55555555-5555-4555-8555-555555555555"
    context = {
        "form": {
            "person": _CATALOG_FORM["person_id"],
            "account": _CATALOG_FORM["account_id"],
            "source": source,
            "destination": destination,
            "destination_name": "jdoe",
            "mail_source": _CATALOG_FORM["mail_source"],
            "mail": _CATALOG_FORM["mail"],
        },
        "steps": {
            "resolve": {
                "output": {
                    "person_id": _CATALOG_FORM["person_id"],
                    "account_id": _CATALOG_FORM["account_id"],
                    "source_id": source,
                    "external_id": _DIRECTORY_EXTERNAL_UUID,
                }
            },
            "plan_disable": {"output": {"operation_id": _RESOURCE_OPERATION_UUID}},
            "plan_move": {"output": {"operation_id": _RESOURCE_OPERATION_UUID}},
        },
    }
    resolve = next(
        node for node in graph.nodes if isinstance(node, ActionNode) and node.id == "resolve"
    )
    assert resolve.action == "access.resolve_account"
    rendered = engine.render(resolve.inputs, context)
    assert rendered == {
        "selector": {
            "kind": "registry",
            "account_id": _CATALOG_FORM["account_id"],
            "person_id": _CATALOG_FORM["person_id"],
            "source_id": source,
        }
    }
    # Авторские входы проверяются штатной схемой самого действия.
    find_action("access.resolve_account").inputs.model_validate(rendered)
    assert engine.render(nodes["revoke_access"].inputs, context) == {
        "person_id": _CATALOG_FORM["person_id"],
        "scope": "person",
    }
    provider = next(item for item in load_manifest().providers if item.kind == "directory.ldap")
    assert provider.resources is not None
    disable = ResourceOperationIntent.model_validate(
        engine.render(nodes["plan_disable"].inputs, context)
    )
    assert validate_resource_intent(provider.resources, disable).action == (
        "directory.disable_user_managed"
    )
    assert disable.operation == "disable"
    assert disable.required_guarantee == "backend_atomic"
    assert set(disable.values) == {"enabled"}
    assert disable.values["enabled"].kind == "boolean"
    assert disable.values["enabled"].value is False
    # Move descriptor arrives with the provider; the authored contract is checked
    # by shape here, not by a fake local manifest.
    move = ResourceOperationIntent.model_validate(engine.render(nodes["plan_move"].inputs, context))
    assert move.operation == "move"
    assert move.required_guarantee == "backend_atomic"
    assert move.values == {}
    assert move.target.kind == "object"
    assert move.target.ref.source_id == disable.target.ref.source_id
    assert move.target.ref.external_id == _DIRECTORY_EXTERNAL_UUID
    assert move.destination is not None
    assert str(move.destination.parent.source_id) == source
    assert move.destination.parent.resource_type == "ou"
    assert move.destination.parent.external_id == destination
    assert move.destination.name == "jdoe"
    assert engine.render(nodes["execute_move"].inputs, context) == {
        "operation_id": _RESOURCE_OPERATION_UUID
    }
    assert engine.render(nodes["disable_mailbox"].inputs, context) == {
        "source": _CATALOG_FORM["mail_source"],
        "address": _CATALOG_FORM["mail"],
        "enabled": False,
    }


@pytest.mark.asyncio(loop_scope="session")
async def test_managed_offboarding_resolve_refusal_runs_no_effect(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Отказ сверки исполняется интерпретатором и не доходит до эффектов."""
    example = CATALOG_DIR / "examples" / "offboarding" / "offboarding.json"
    graph = Graph.model_validate_json(example.read_bytes())
    recorder = _Recorder()
    called: list[str] = []

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        called.append(request.action)
        raise ApplicationError("account does not belong to the selected person", non_retryable=True)

    request = RunTemplateInput(
        id="offboarding-refusal",
        template_name="offboarding-example",
        template_revision=1,
        snapshot=template_activities.build_snapshot(
            graph,
            template_run_request_id="offboarding-refusal",
            execution_manifest=manifest_from_registered(graph),
        ),
        variables={
            "person": _CATALOG_FORM["person_id"],
            "account": _CATALOG_FORM["account_id"],
            "source": catalog_source_id("corp-directory"),
            "destination": "55555555-5555-4555-8555-555555555555",
            "destination_name": "jdoe",
            "mail_source": _CATALOG_FORM["mail_source"],
            "mail": _CATALOG_FORM["mail"],
        },
    )
    result = await _run(temporal_env, request, recorder, execute)
    assert result.status == "failed"
    assert called == ["access.resolve_account"]
    assert recorder.executed == ["resolve"]
    effect_actions = {"access.revoke", "resource.plan", "resource.execute", "mail.set_enabled"}
    assert not effect_actions & set(called)


def test_directory_rename_catalog_binding() -> None:
    """Управляемое переименование: object target, observed version, только ``name``."""
    graph = load_template("directory-rename")
    template_activities.build_snapshot(
        graph,
        template_run_request_id="rename-proof",
        execution_manifest=manifest_from_registered(graph),
    )
    assert graph.start == "confirm"
    nodes = {node.id: node for node in graph.nodes if isinstance(node, ActionNode)}
    engine = ExpressionEngine(salt="run")
    context: dict[str, Any] = {
        "form": {
            "source": catalog_source_id("corp-directory"),
            "external_id": _DIRECTORY_EXTERNAL_UUID,
            "name": "alice.example",
        },
        "steps": {"plan_rename": {"output": {"operation_id": _RESOURCE_OPERATION_UUID}}},
    }
    intent = ResourceOperationIntent.model_validate(
        engine.render(nodes["plan_rename"].inputs, context)
    )
    provider = next(item for item in load_manifest().providers if item.kind == "directory.ldap")
    assert provider.resources is not None
    operation = validate_resource_intent(provider.resources, intent)
    assert intent.target.kind == "object"
    assert intent.target.ref.resource_type == "user"
    assert str(intent.target.ref.source_id) == catalog_source_id("corp-directory")
    assert intent.target.ref.external_id == _DIRECTORY_EXTERNAL_UUID
    assert intent.operation == "rename"
    assert intent.required_guarantee == "backend_atomic"
    assert intent.version is not None
    assert intent.version.kind == "observe"
    assert set(intent.values) == {"name"}
    assert intent.values["name"].kind == "string"
    assert intent.values["name"].value == "alice.example"
    assert operation.action == "directory.rename_user_managed"
    assert operation.attributes == ("name",)
    assert engine.render(nodes["execute_rename"].inputs, context) == {
        "operation_id": _RESOURCE_OPERATION_UUID
    }
    for confirmed, expected in ((True, "plan_rename"), (False, None)):
        branch = {
            **context,
            "steps": {**context["steps"], "confirm": {"output": {"confirm": confirmed}}},
        }
        assert run_template._next_node_id(graph, "confirm", engine, branch) == expected
    incompatible = intent.model_dump(mode="json")
    incompatible["values"] = {"name": {"kind": "string_list", "value": ["other"]}}
    mismatched_intent = ResourceOperationIntent.model_validate(incompatible)
    with pytest.raises(ResourceError):
        validate_resource_intent(provider.resources, mismatched_intent)
    incompatible["values"] = {"login_names": {"kind": "string", "value": "other"}}
    mistyped_intent = ResourceOperationIntent.model_validate(incompatible)
    with pytest.raises(ResourceError):
        validate_resource_intent(provider.resources, mistyped_intent)


def test_ad_offboarding_catalog_binding() -> None:  # noqa: PLR0915 - one template binding
    """AD-увольнение сверяет account registry, затем планирует observed_write."""
    graph = load_template("ad-offboarding")
    template_activities.build_snapshot(
        graph,
        template_run_request_id="ad-offboarding-binding",
        execution_manifest=manifest_from_registered(graph),
    )
    assert graph.start == "resolve"
    assert graph.launch_form is not None
    assert graph.launch_form.kind == "inline"
    schema = LaunchFormSchema.model_validate(graph.launch_form.schema_)
    assert schema.required == ["person_id", "account_id", "source"]
    properties = graph.launch_form.schema_["properties"]
    assert properties["person_id"]["format"] == "urm-person-id"
    assert properties["account_id"]["format"] == "urm-account-id"
    assert properties["source"]["x-urm-source-kind"] == "directory.ldap"

    form_source = catalog_source_id("corp-directory")
    resolved_person = "88888888-8888-4888-8888-888888888888"
    resolved_account = "77777777-7777-4777-8777-777777777777"
    resolved_source = "99999999-9999-4999-8999-999999999999"
    resolved = {
        "person_id": resolved_person,
        "account_id": resolved_account,
        "source_id": resolved_source,
        "external_id": _DIRECTORY_EXTERNAL_UUID,
    }
    nodes = {node.id: node for node in graph.nodes if isinstance(node, ActionNode)}
    engine = ExpressionEngine(salt="run")
    context: dict[str, Any] = {
        "form": {
            "person_id": _CATALOG_FORM["person_id"],
            "account_id": _CATALOG_FORM["account_id"],
            "source": form_source,
        },
        "steps": {
            "resolve": {"output": resolved},
            "plan_disable": {"output": {"operation_id": _RESOURCE_OPERATION_UUID}},
        },
    }
    selector = engine.render(nodes["resolve"].inputs, context)
    assert selector == {
        "selector": {
            "kind": "registry",
            "account_id": _CATALOG_FORM["account_id"],
            "person_id": _CATALOG_FORM["person_id"],
            "source_id": form_source,
        }
    }
    find_action("access.resolve_account").inputs.model_validate(selector)
    assert engine.render(nodes["revoke_access"].inputs, context) == {
        "person_id": resolved_person,
        "scope": "person",
    }
    find_action("access.revoke").inputs.model_validate(
        engine.render(nodes["revoke_access"].inputs, context)
    )
    intent = ResourceOperationIntent.model_validate(
        engine.render(nodes["plan_disable"].inputs, context)
    )
    provider = next(item for item in load_manifest().providers if item.kind == "directory.ldap")
    assert provider.resources is not None
    operation = validate_resource_intent(provider.resources, intent)
    assert operation.name == "disable_observed"
    assert operation.action == "directory.disable_user_managed"
    assert operation.guarantee == "observed_write"
    assert intent.target.kind == "object"
    assert intent.target.ref.resource_type == "user"
    assert str(intent.target.ref.source_id) == resolved_source
    assert intent.target.ref.external_id == _DIRECTORY_EXTERNAL_UUID
    assert intent.operation == "disable_observed"
    assert intent.required_guarantee == "observed_write"
    assert intent.version is not None
    assert intent.version.kind == "observe"
    assert set(intent.values) == {"enabled"}
    assert intent.values["enabled"].kind == "boolean"
    assert intent.values["enabled"].value is False
    assert intent.secret_refs == {}
    assert engine.render(nodes["execute_disable"].inputs, context) == {
        "operation_id": _RESOURCE_OPERATION_UUID
    }
    confirm = next(
        node for node in graph.nodes if isinstance(node, FormNode) and node.id == "confirm"
    )
    assert engine.render(confirm.prefill, context) == {
        "person_id": resolved_person,
        "account_id": resolved_account,
        "source": resolved_source,
    }
    for confirmed, expected in ((True, "plan_disable"), (False, None)):
        branch = {
            **context,
            "steps": {**context["steps"], "confirm": {"output": {"confirm": confirmed}}},
        }
        assert run_template._next_node_id(graph, "confirm", engine, branch) == expected
    assert run_template._next_node_id(graph, "plan_disable", engine, context) == "revoke_access"
    assert run_template._next_node_id(graph, "revoke_access", engine, context) == "execute_disable"
    assert run_template._next_node_id(graph, "execute_disable", engine, context) is None
    incompatible = intent.model_dump(mode="json")
    incompatible["required_guarantee"] = "backend_atomic"
    with pytest.raises(ResourceError):
        validate_resource_intent(
            provider.resources, ResourceOperationIntent.model_validate(incompatible)
        )


@pytest.mark.asyncio(loop_scope="session")
async def test_ad_offboarding_resolve_refusal_runs_no_mutation(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Отказ сверки учётной записи не доходит до подтверждения и эффектов."""
    graph = load_template("ad-offboarding")
    recorder = _Recorder()
    actions: list[str] = []

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        actions.append(request.action)
        assert request.action == "access.resolve_account"
        assert request.inputs == {
            "selector": {
                "kind": "registry",
                "account_id": _CATALOG_FORM["account_id"],
                "person_id": _CATALOG_FORM["person_id"],
                "source_id": catalog_source_id("corp-directory"),
            }
        }
        raise ApplicationError("account does not belong to the selected person", non_retryable=True)

    request = RunTemplateInput(
        id="ad-offboarding-refusal",
        template_name="ad-offboarding",
        template_revision=1,
        snapshot=template_activities.build_snapshot(
            graph,
            template_run_request_id="ad-offboarding-refusal",
            execution_manifest=manifest_from_registered(graph),
        ),
        variables={
            "person_id": _CATALOG_FORM["person_id"],
            "account_id": _CATALOG_FORM["account_id"],
            "source": catalog_source_id("corp-directory"),
        },
    )
    result = await _run(temporal_env, request, recorder, execute)
    assert result.status == "failed"
    assert recorder.executed == ["resolve"]
    assert actions == ["access.resolve_account"]


@pytest.mark.asyncio(loop_scope="session")
async def test_ad_offboarding_declined_confirmation_runs_resolve_only(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Подтверждение false завершает прогон после сверки без эффектов."""
    graph = load_template("ad-offboarding")
    recorder = _Recorder(form_answers={"confirm": False})
    actions: list[str] = []

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        actions.append(request.action)
        if request.action == "access.resolve_account":
            return ExecuteActionResult(
                detail="resolved",
                outputs={
                    "person_id": _CATALOG_FORM["person_id"],
                    "account_id": _CATALOG_FORM["account_id"],
                    "source_id": catalog_source_id("corp-directory"),
                    "external_id": _DIRECTORY_EXTERNAL_UUID,
                },
            )
        raise AssertionError(f"effect after declined confirmation: {request.action}")

    request = RunTemplateInput(
        id="ad-offboarding-declined",
        template_name="ad-offboarding",
        template_revision=1,
        snapshot=template_activities.build_snapshot(
            graph,
            template_run_request_id="ad-offboarding-declined",
            execution_manifest=manifest_from_registered(graph),
        ),
        variables={
            "person_id": _CATALOG_FORM["person_id"],
            "account_id": _CATALOG_FORM["account_id"],
            "source": catalog_source_id("corp-directory"),
        },
    )
    result = await _run(temporal_env, request, recorder, execute)
    assert result.status == "succeeded"
    assert recorder.executed == ["resolve"]
    assert actions == ["access.resolve_account"]


@pytest.mark.asyncio(loop_scope="session")
async def test_ad_offboarding_planning_failure_stops_before_revoke(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Неудача resource.plan завершает прогон до access.revoke и resource.execute."""
    graph = load_template("ad-offboarding")
    recorder = _Recorder(form_answers={"confirm": True})
    actions: list[str] = []

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        actions.append(request.action)
        if request.action == "access.resolve_account":
            return ExecuteActionResult(
                detail="resolved",
                outputs={
                    "person_id": _CATALOG_FORM["person_id"],
                    "account_id": _CATALOG_FORM["account_id"],
                    "source_id": catalog_source_id("corp-directory"),
                    "external_id": _DIRECTORY_EXTERNAL_UUID,
                },
            )
        if request.action == "resource.plan":
            raise ApplicationError(
                "resource operation failed", type="ResourceOperationFailed", non_retryable=True
            )
        raise AssertionError(f"effect after failed planning: {request.action}")

    request = RunTemplateInput(
        id="ad-offboarding-plan-failure",
        template_name="ad-offboarding",
        template_revision=1,
        snapshot=template_activities.build_snapshot(
            graph,
            template_run_request_id="ad-offboarding-plan-failure",
            execution_manifest=manifest_from_registered(graph),
        ),
        variables={
            "person_id": _CATALOG_FORM["person_id"],
            "account_id": _CATALOG_FORM["account_id"],
            "source": catalog_source_id("corp-directory"),
        },
    )
    result = await _run(temporal_env, request, recorder, execute)
    assert result.status == "failed"
    assert recorder.executed == ["resolve", "plan_disable"]
    assert actions == ["access.resolve_account", "resource.plan"]


@pytest.mark.parametrize(
    "path",
    [CATALOG_DIR / "onboarding.json", *sorted(CATALOG_DIR.glob("clients/*/onboarding.json"))],
    ids=lambda path: str(path.relative_to(CATALOG_DIR)),
)
def test_onboarding_resolves_authoritative_execute_ref(path: Path) -> None:
    graph = Graph.model_validate_json(path.read_bytes())
    template_activities.build_snapshot(
        graph,
        template_run_request_id="onboarding-ref-proof",
        execution_manifest=manifest_from_registered(graph),
    )
    resolve = next(
        node
        for node in graph.nodes
        if isinstance(node, ActionNode) and node.id == "resolve_account"
    )
    source = catalog_source_id("corp-directory")
    context = {
        "steps": {
            "create_account": {
                "output": {
                    "status": "applied",
                    "ref": {
                        "source_id": source,
                        "resource_type": "user",
                        "external_id": _DIRECTORY_EXTERNAL_UUID,
                    },
                }
            }
        }
    }
    assert ExpressionEngine(salt="run").render(resolve.inputs, context) == {
        "selector": {
            "kind": "external",
            "source_id": source,
            "external_id": _DIRECTORY_EXTERNAL_UUID,
        }
    }


@pytest.mark.parametrize("name", ["keycloak-user-create", "keycloak-user-update"])
def test_keycloak_resource_input_schema_bindings(name: str) -> None:
    graph = load_template(name)
    nodes = {node.id: node for node in graph.nodes if isinstance(node, ActionNode)}
    create = name == "keycloak-user-create"
    plan = nodes["plan_create" if create else "plan_update"]
    schema = ResourceOperationIntent.model_json_schema()
    for path in [("target", "ref", "source_id"), ("values", "first_name", "value")]:
        leaf = template_activities._binding_property(
            schema, path, require_presence=False, instance=plan.inputs
        )
        assert isinstance(leaf, dict)
        assert leaf["type"] == "string"
    if create:
        leaf = template_activities._binding_property(
            schema, ("values", "enabled", "value"), require_presence=False, instance=plan.inputs
        )
        assert isinstance(leaf, dict)
        assert leaf["type"] == "boolean"


@pytest.mark.parametrize("name", ["keycloak-user-create", "keycloak-user-update"])
def test_keycloak_resource_snapshot_compiles(name: str) -> None:
    graph = load_template(name)
    snapshot = template_activities.build_snapshot(
        graph,
        template_run_request_id="resource-intent-proof",
        execution_manifest=manifest_from_registered(graph),
    )
    assert snapshot.graph.start == graph.start


@pytest.mark.parametrize("invalid", ["dynamic_tag", "ambiguous_tag", "nullable_reference"])
def test_profile_snapshot_rejects_unclassifiable_target_reference(invalid: str) -> None:
    graph = load_template("keycloak-user-update")
    manifest = manifest_from_registered(graph)
    plan = next(
        node for node in graph.nodes if isinstance(node, ActionNode) and node.id == "plan_update"
    )
    if invalid == "dynamic_tag":
        plan.inputs["target"]["kind"] = "{{ form.kind }}"
    elif invalid == "ambiguous_tag":
        pin = next(pin for pin in manifest.actions if pin.name == "resource.plan")
        pin.inputs_schema["$defs"]["ResourceCollectionTarget"]["properties"]["kind"]["const"] = (
            "object"
        )
    else:
        pin = next(pin for pin in manifest.actions if pin.name == "keycloak.find_user")
        pin.outputs_schema["properties"]["user_id"] = {
            "anyOf": [{"type": "string"}, {"type": "null"}]
        }
    with pytest.raises(template_activities.SnapshotUnavailableError, match="steps_reference"):
        template_activities.build_snapshot(
            graph, template_run_request_id="resource-intent-proof", execution_manifest=manifest
        )


@pytest.mark.parametrize("name", ["keycloak-user-create", "keycloak-user-update"])
def test_keycloak_resource_intent_renders_and_validates(name: str) -> None:
    graph = load_template(name)
    nodes = {node.id: node for node in graph.nodes if isinstance(node, ActionNode)}
    create = name == "keycloak-user-create"
    plan = nodes["plan_create" if create else "plan_update"]
    engine = ExpressionEngine(salt="run")
    context: dict[str, Any] = {
        "form": {
            "source": _KEYCLOAK_SOURCE_UUID,
            "username": "alice",
            "email": "alice@example.test",
            "first_name": "Alice",
            "last_name": "Example",
            "enabled": False,
        },
        "steps": {
            "find_user": {"output": {"user_id": "immutable-user"}},
            "plan_create": {"output": {"operation_id": _RESOURCE_OPERATION_UUID}},
            "plan_update": {"output": {"operation_id": _RESOURCE_OPERATION_UUID}},
        },
    }
    rendered = engine.render(plan.inputs, context)
    assert isinstance(rendered, dict)
    intent = ResourceOperationIntent.model_validate(rendered)
    provider = next(item for item in load_manifest().providers if item.kind == "idp.keycloak")
    assert provider.resources is not None
    validate_resource_intent(provider.resources, intent)
    assert str(intent.target.ref.source_id) == _KEYCLOAK_SOURCE_UUID
    if create:
        assert intent.target.kind == "collection"
        assert intent.values["enabled"].value is False
        assert intent.version is None
        assert graph.launch_form is not None
        assert graph.launch_form.kind == "inline"
        assert "enabled" in graph.launch_form.schema_["required"]
        assert "default" not in graph.launch_form.schema_["properties"]["enabled"]
        assert run_template._next_node_id(graph, "plan_create", engine, context) == "create_user"
    else:
        assert intent.target.kind == "object"
        assert intent.target.ref.external_id == "immutable-user"
        assert set(intent.values) == {"first_name", "last_name"}
        assert intent.version is not None
        assert intent.version.kind == "observe"
        assert engine.render(nodes["find_user"].inputs, context) == {
            "source": _KEYCLOAK_SOURCE_UUID,
            "username": "alice",
        }
        assert run_template._next_node_id(graph, "find_user", engine, context) == "plan_update"
        assert run_template._next_node_id(graph, "plan_update", engine, context) == "confirm"
        for confirmed, expected in ((True, "update_user"), (False, None)):
            branch = {
                **context,
                "steps": {**context["steps"], "confirm": {"output": {"confirm": confirmed}}},
            }
            assert run_template._next_node_id(graph, "confirm", engine, branch) == expected
    execute = nodes["create_user" if create else "update_user"]
    planned = _execute_resource_catalog(
        ExecuteActionInput(
            occurrence=1,
            node_id=plan.id,
            action=plan.action,
            inputs=rendered,
            pin=pin_for_spec(find_action(plan.action)),
            max_attempts=1,
        )
    )
    assert planned.outputs["operation_id"] == _RESOURCE_OPERATION_UUID
    execute_inputs = engine.render(execute.inputs, context)
    assert execute_inputs == {"operation_id": planned.outputs["operation_id"]}
    assert isinstance(execute_inputs, dict)
    applied = _execute_resource_catalog(
        ExecuteActionInput(
            occurrence=1,
            node_id=execute.id,
            action=execute.action,
            inputs=execute_inputs,
            pin=pin_for_spec(find_action(execute.action)),
            max_attempts=1,
        )
    )
    assert applied.detail == "applied"


def _execute_resource_catalog(request: ExecuteActionInput) -> ExecuteActionResult:
    if request.action == "resource.plan":
        intent = ResourceOperationIntent.model_validate(request.inputs)
        assert str(intent.target.ref.source_id) in {
            _KEYCLOAK_SOURCE_UUID,
            catalog_source_id("corp-directory"),
        }
        assert intent.target.ref.resource_type == "user"
        return ExecuteActionResult(
            detail="planned", outputs={"operation_id": _RESOURCE_OPERATION_UUID}
        )
    assert request.action == "resource.execute"
    assert request.inputs == {"operation_id": _RESOURCE_OPERATION_UUID}
    return ExecuteActionResult(
        detail="applied",
        outputs={
            "status": "applied",
            "ref": {
                "source_id": _KEYCLOAK_SOURCE_UUID,
                "resource_type": "user",
                "external_id": "user-1",
            },
        },
    )


def _execute_keycloak_catalog(request: ExecuteActionInput, source: str) -> ExecuteActionResult:
    assert request.inputs["source"] == source
    if request.action == "keycloak.find_user":
        assert request.inputs["username"] == _CATALOG_FORM["username"]
        return ExecuteActionResult(
            detail="found",
            outputs={
                "user_id": "user-1",
                "username": _CATALOG_FORM["username"],
                "email": None,
                "first_name": None,
                "last_name": None,
                "enabled": True,
                "required_actions": [],
            },
        )
    assert request.inputs["user_id"] == "user-1"
    return ExecuteActionResult(detail="observed", outputs={"user_id": "user-1"})


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize(
    ("name", "overrides", "expected"),
    [
        ("keycloak-group-membership", {"operation": "revoke"}, ["find_user", "leave_group"]),
        ("keycloak-realm-role", {"operation": "revoke"}, ["find_user", "revoke_role"]),
        (
            "keycloak-user-state",
            {"enabled": False},
            ["find_user", "set_enabled", "logout_sessions"],
        ),
        ("keycloak-password-reset", {}, ["find_user", "reset_password", "logout_sessions"]),
    ],
)
async def test_keycloak_confirmed_branches_keep_the_resolved_target(
    temporal_env: WorkflowEnvironment, name: str, overrides: dict[str, Any], expected: list[str]
) -> None:
    graph = load_template(name)
    recorder = _Recorder(
        form_answers={"confirm": True, "user_id": "edited-copy", "username": "edited-copy"}
    )

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        if request.action == "keycloak.find_user":
            return ExecuteActionResult(
                detail="found", outputs={"user_id": "resolved-id", "username": "resolved-user"}
            )
        assert request.inputs["user_id"] == "resolved-id"
        if request.action == "keycloak.reset_password":
            assert request.inputs["password"] == "secret://proof-run-password"
        if request.action == "keycloak.leave_group":
            assert request.inputs["group_id"] == "keycloak-group-1"
        return ExecuteActionResult(detail="observed", outputs={"user_id": "resolved-id"})

    request = RunTemplateInput(
        id=f"proof-{name}",
        template_name=name,
        template_revision=1,
        snapshot=template_activities.build_snapshot(
            graph,
            template_run_request_id=f"proof-{name}",
            execution_manifest=manifest_from_registered(graph),
        ),
        variables={
            **_CATALOG_FORM,
            "source": _KEYCLOAK_SOURCE_UUID,
            "new_password": "secret://proof-run-password",
            **overrides,
        },
    )
    result = await _run(
        temporal_env,
        request,
        recorder,
        execute,
    )
    assert result.status == "succeeded"
    assert recorder.executed == expected
    assert all(limit == 1 for _, limit in recorder.activity_attempts)


def test_keycloak_onboarding_catalog_binding() -> None:
    """Приём сверяет созданную учётную запись и выдаёт доступы через access.grant."""
    graph = load_template("keycloak-onboarding")
    template_activities.build_snapshot(
        graph,
        template_run_request_id="keycloak-onboarding-binding",
        execution_manifest=manifest_from_registered(graph),
    )
    assert graph.start == "plan_create"
    assert graph.launch_form is not None
    assert graph.launch_form.kind == "inline"
    schema = LaunchFormSchema.model_validate(graph.launch_form.schema_)
    assert schema.required == [
        "source",
        "username",
        "email",
        "first_name",
        "last_name",
        "group_id",
    ]
    properties = graph.launch_form.schema_["properties"]
    assert properties["source"]["x-urm-source-kind"] == "idp.keycloak"
    assert properties["group_id"]["format"] == "urm-group-id"
    assert properties["group_id"]["x-urm-single"] is True
    assert properties["second_group_id"]["format"] == "urm-group-id"
    assert properties["second_group_id"]["x-urm-single"] is True
    assert "expires_at" in properties
    nodes = {node.id: node for node in graph.nodes if isinstance(node, ActionNode)}
    assert set(nodes) == {
        "plan_create",
        "create_user",
        "resolve_account",
        "grant_access",
        "grant_second",
        "enable_user",
    }
    assert "keycloak.join_group" not in {
        node.action for node in graph.nodes if isinstance(node, ActionNode)
    }

    created_external = "cccccccc-cccc-4ccc-8ccc-cccccccccccc"
    resolved_person = "88888888-8888-4888-8888-888888888888"
    resolved_account = "77777777-7777-4777-8777-777777777777"
    second_group_id = "55555555-5555-4555-8555-555555555555"
    engine = ExpressionEngine(salt="run")
    context: dict[str, Any] = {
        "form": {
            **_CATALOG_FORM,
            "source": _KEYCLOAK_SOURCE_UUID,
            "second_group_id": second_group_id,
        },
        "steps": {
            "plan_create": {"output": {"operation_id": _RESOURCE_OPERATION_UUID}},
            "create_user": {
                "output": {
                    "status": "applied",
                    "ref": {
                        "source_id": _KEYCLOAK_SOURCE_UUID,
                        "resource_type": "user",
                        "external_id": created_external,
                    },
                }
            },
            "resolve_account": {
                "output": {
                    "person_id": resolved_person,
                    "account_id": resolved_account,
                    "source_id": _KEYCLOAK_SOURCE_UUID,
                    "external_id": created_external,
                }
            },
        },
    }
    resolve_inputs = engine.render(nodes["resolve_account"].inputs, context)
    assert resolve_inputs == {
        "selector": {
            "kind": "external",
            "source_id": _KEYCLOAK_SOURCE_UUID,
            "external_id": created_external,
        }
    }
    find_action("access.resolve_account").inputs.model_validate(resolve_inputs)
    grant_inputs = engine.render(nodes["grant_access"].inputs, context)
    assert grant_inputs == {
        "person_id": resolved_person,
        "account_id": resolved_account,
        "group_id": _CATALOG_FORM["group_id"],
        "expires_at": _CATALOG_FORM["expires_at"],
        "notice_policy": {"stages": []},
    }
    find_action("access.grant").inputs.model_validate(grant_inputs)
    second_inputs = engine.render(nodes["grant_second"].inputs, context)
    assert second_inputs == {
        "person_id": resolved_person,
        "account_id": resolved_account,
        "group_id": second_group_id,
        "expires_at": _CATALOG_FORM["expires_at"],
        "notice_policy": {"stages": []},
    }
    find_action("access.grant").inputs.model_validate(second_inputs)
    assert engine.render(nodes["enable_user"].inputs, context) == {
        "source": _KEYCLOAK_SOURCE_UUID,
        "user_id": created_external,
        "enabled": True,
    }
    intent = ResourceOperationIntent.model_validate(
        engine.render(nodes["plan_create"].inputs, context)
    )
    provider = next(item for item in load_manifest().providers if item.kind == "idp.keycloak")
    assert provider.resources is not None
    validate_resource_intent(provider.resources, intent)
    assert intent.operation == "create"
    assert intent.values["enabled"].value is False
    for second_group, expected in [
        (None, "enable_user"),
        ("", "enable_user"),
        (_CATALOG_FORM["group_id"], "enable_user"),
        (second_group_id, "grant_second"),
    ]:
        branch_form = {**_CATALOG_FORM, "source": _KEYCLOAK_SOURCE_UUID}
        if second_group is not None:
            branch_form["second_group_id"] = second_group
        branch = {**context, "form": branch_form}
        assert run_template._next_node_id(graph, "grant_access", engine, branch) == expected
    assert run_template._next_node_id(graph, "grant_second", engine, context) == "enable_user"
    assert run_template._next_node_id(graph, "enable_user", engine, context) is None


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize(
    ("second_group_id", "expected"),
    [
        (
            None,
            ["plan_create", "create_user", "resolve_account", "grant_access", "enable_user"],
        ),
        (
            "",
            ["plan_create", "create_user", "resolve_account", "grant_access", "enable_user"],
        ),
        (
            "44444444-4444-4444-8444-444444444444",
            ["plan_create", "create_user", "resolve_account", "grant_access", "enable_user"],
        ),
        (
            "55555555-5555-4555-8555-555555555555",
            [
                "plan_create",
                "create_user",
                "resolve_account",
                "grant_access",
                "grant_second",
                "enable_user",
            ],
        ),
    ],
)
async def test_keycloak_onboarding_grants_registry_groups_then_enables(
    temporal_env: WorkflowEnvironment,
    second_group_id: str | None,
    expected: list[str],
) -> None:
    graph = load_template("keycloak-onboarding")
    recorder = _Recorder()
    created_external = _KEYCLOAK_EXTERNAL_UUID
    resolved_person = "88888888-8888-4888-8888-888888888888"
    resolved_account = "77777777-7777-4777-8777-777777777777"
    actions: list[str] = []
    seen: dict[str, dict[str, Any]] = {}

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        assert request.node_id is not None
        actions.append(request.action)
        seen[request.node_id] = dict(request.inputs)
        if request.action == "resource.plan":
            intent = ResourceOperationIntent.model_validate(request.inputs)
            assert str(intent.target.ref.source_id) == _KEYCLOAK_SOURCE_UUID
            assert intent.target.kind == "collection"
            assert intent.target.ref.resource_type == "user"
            assert intent.operation == "create"
            assert intent.required_guarantee == "create"
            assert intent.version is None
            assert set(intent.values) == {
                "username",
                "email",
                "first_name",
                "last_name",
                "enabled",
            }
            assert intent.values["enabled"].value is False
            for field in ("username", "email", "first_name", "last_name"):
                assert intent.values[field].value == _CATALOG_FORM[field]
            return ExecuteActionResult(
                detail="planned", outputs={"operation_id": _RESOURCE_OPERATION_UUID}
            )
        if request.action == "resource.execute":
            assert request.inputs == {"operation_id": _RESOURCE_OPERATION_UUID}
            return ExecuteActionResult(
                detail="applied",
                outputs={
                    "status": "applied",
                    "ref": {
                        "source_id": _KEYCLOAK_SOURCE_UUID,
                        "resource_type": "user",
                        "external_id": created_external,
                    },
                },
            )
        if request.action == "access.resolve_account":
            assert request.node_id == "resolve_account"
            assert request.inputs == {
                "selector": {
                    "kind": "external",
                    "source_id": _KEYCLOAK_SOURCE_UUID,
                    "external_id": created_external,
                }
            }
            return ExecuteActionResult(
                detail="resolved",
                outputs={
                    "person_id": resolved_person,
                    "account_id": resolved_account,
                    "source_id": _KEYCLOAK_SOURCE_UUID,
                    "external_id": created_external,
                },
            )
        if request.action == "access.grant":
            group_id = (
                _CATALOG_FORM["group_id"] if request.node_id == "grant_access" else second_group_id
            )
            assert request.inputs == {
                "person_id": resolved_person,
                "account_id": resolved_account,
                "group_id": group_id,
                "expires_at": _CATALOG_FORM["expires_at"],
                "notice_policy": {"stages": []},
            }
            return ExecuteActionResult(detail="granted", outputs={})
        assert request.action == "keycloak.set_user_enabled"
        assert request.inputs == {
            "source": _KEYCLOAK_SOURCE_UUID,
            "user_id": created_external,
            "enabled": True,
        }
        return ExecuteActionResult(
            detail="enabled", outputs={"user_id": created_external, "enabled": True}
        )

    variables = {**_CATALOG_FORM, "source": _KEYCLOAK_SOURCE_UUID}
    if second_group_id is not None:
        variables["second_group_id"] = second_group_id
    request = RunTemplateInput(
        id=f"onboarding-{second_group_id}",
        template_name="keycloak-onboarding",
        template_revision=1,
        snapshot=template_activities.build_snapshot(
            graph,
            template_run_request_id=f"onboarding-{second_group_id}",
            execution_manifest=manifest_from_registered(graph),
        ),
        variables=variables,
    )
    result = await _run(temporal_env, request, recorder, execute)
    assert result.status == "succeeded"
    assert recorder.executed == expected
    expected_actions = {
        "plan_create": "resource.plan",
        "create_user": "resource.execute",
        "resolve_account": "access.resolve_account",
        "grant_access": "access.grant",
        "grant_second": "access.grant",
        "enable_user": "keycloak.set_user_enabled",
    }
    assert actions == [expected_actions[node] for node in expected]
    assert "keycloak.join_group" not in actions
    assert seen["enable_user"]["enabled"] is True


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize(
    ("failure_node", "second_group_id", "expected"),
    [
        ("plan_create", None, ["plan_create"]),
        ("create_user", None, ["plan_create", "create_user"]),
        (
            "resolve_account",
            None,
            ["plan_create", "create_user", "resolve_account"],
        ),
        (
            "grant_access",
            None,
            ["plan_create", "create_user", "resolve_account", "grant_access"],
        ),
        (
            "grant_second",
            "55555555-5555-4555-8555-555555555555",
            ["plan_create", "create_user", "resolve_account", "grant_access", "grant_second"],
        ),
    ],
)
async def test_keycloak_onboarding_failure_before_enable_never_enables(
    temporal_env: WorkflowEnvironment,
    failure_node: str,
    second_group_id: str | None,
    expected: list[str],
) -> None:
    graph = load_template("keycloak-onboarding")
    recorder = _Recorder()
    created_external = _KEYCLOAK_EXTERNAL_UUID
    executed: list[str] = []
    actions: list[str] = []

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        node = request.node_id or ""
        executed.append(node)
        actions.append(request.action)
        if node == failure_node:
            raise ApplicationError("step failed", type="StepFailed", non_retryable=True)
        if request.action == "resource.plan":
            return ExecuteActionResult(
                detail="planned", outputs={"operation_id": _RESOURCE_OPERATION_UUID}
            )
        if request.action == "resource.execute":
            return ExecuteActionResult(
                detail="applied",
                outputs={
                    "status": "applied",
                    "ref": {
                        "source_id": _KEYCLOAK_SOURCE_UUID,
                        "resource_type": "user",
                        "external_id": created_external,
                    },
                },
            )
        if request.action == "access.resolve_account":
            return ExecuteActionResult(
                detail="resolved",
                outputs={
                    "person_id": "88888888-8888-4888-8888-888888888888",
                    "account_id": "77777777-7777-4777-8777-777777777777",
                    "source_id": _KEYCLOAK_SOURCE_UUID,
                    "external_id": created_external,
                },
            )
        if request.action == "access.grant":
            return ExecuteActionResult(detail="granted", outputs={})
        raise AssertionError(f"unexpected action after failure: {request.action}")

    variables = {**_CATALOG_FORM, "source": _KEYCLOAK_SOURCE_UUID}
    if second_group_id is not None:
        variables["second_group_id"] = second_group_id
    request = RunTemplateInput(
        id=f"onboarding-failure-{failure_node}",
        template_name="keycloak-onboarding",
        template_revision=1,
        snapshot=template_activities.build_snapshot(
            graph,
            template_run_request_id=f"onboarding-failure-{failure_node}",
            execution_manifest=manifest_from_registered(graph),
        ),
        variables=variables,
    )
    result = await _run(temporal_env, request, recorder, execute)
    assert result.status == "failed"
    assert recorder.executed == expected
    assert executed == expected
    assert "enable_user" not in executed
    assert "keycloak.set_user_enabled" not in actions


@pytest.mark.asyncio(loop_scope="session")
async def test_keycloak_offboarding_disables_sessions_and_revokes_resolved_access(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Увольнение сверяет registry, отключает/завершает сессии и отзывает доступы."""
    graph = load_template("keycloak-offboarding")
    assert graph.start == "resolve"
    assert graph.launch_form is not None
    assert graph.launch_form.kind == "inline"
    schema = LaunchFormSchema.model_validate(graph.launch_form.schema_)
    assert schema.required == ["person_id", "account_id", "source"]
    assert set(graph.launch_form.schema_["properties"]) == {
        "person_id",
        "account_id",
        "source",
    }
    assert graph.launch_form.schema_["properties"]["source"]["x-urm-source-kind"] == "idp.keycloak"
    confirm = next(
        node for node in graph.nodes if isinstance(node, FormNode) and node.id == "confirm"
    )
    confirm_schema = confirm.form.model_dump(mode="json")["schema"]
    assert set(confirm_schema["properties"]) == {"person_id", "account_id", "source", "confirm"}
    for readonly_field in ("person_id", "account_id", "source"):
        assert confirm_schema["properties"][readonly_field]["readOnly"] is True
    action_names = {node.action for node in graph.nodes if isinstance(node, ActionNode)}
    assert action_names == {
        "access.resolve_account",
        "access.revoke",
        "keycloak.logout_sessions",
        "keycloak.set_user_enabled",
    }
    assert "keycloak.leave_group" not in action_names

    resolved_person = "88888888-8888-4888-8888-888888888888"
    resolved_account = "77777777-7777-4777-8777-777777777777"
    resolved_source = "99999999-9999-4999-8999-999999999999"
    resolved = {
        "person_id": resolved_person,
        "account_id": resolved_account,
        "source_id": resolved_source,
        "external_id": _KEYCLOAK_EXTERNAL_UUID,
    }
    engine = ExpressionEngine(salt="run")
    assert engine.render(confirm.prefill, {"steps": {"resolve": {"output": resolved}}}) == {
        "person_id": resolved_person,
        "account_id": resolved_account,
        "source": resolved_source,
    }

    recorder = _Recorder(form_answers={"confirm": True})
    actions: list[str] = []
    seen: dict[str, dict[str, Any]] = {}

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        assert request.node_id is not None
        actions.append(request.action)
        seen[request.node_id] = dict(request.inputs)
        if request.action == "access.resolve_account":
            assert request.inputs == {
                "selector": {
                    "kind": "registry",
                    "account_id": _CATALOG_FORM["account_id"],
                    "person_id": _CATALOG_FORM["person_id"],
                    "source_id": _KEYCLOAK_SOURCE_UUID,
                }
            }
            return ExecuteActionResult(detail="resolved", outputs=resolved)
        if request.action == "keycloak.set_user_enabled":
            assert request.node_id == "disable_user"
            assert request.inputs == {
                "source": _KEYCLOAK_SOURCE_UUID,
                "user_id": _KEYCLOAK_EXTERNAL_UUID,
                "enabled": False,
            }
            return ExecuteActionResult(
                detail="disabled",
                outputs={"user_id": _KEYCLOAK_EXTERNAL_UUID, "enabled": False},
            )
        if request.action == "keycloak.logout_sessions":
            assert request.inputs == {
                "source": _KEYCLOAK_SOURCE_UUID,
                "user_id": _KEYCLOAK_EXTERNAL_UUID,
            }
            return ExecuteActionResult(
                detail="logged_out",
                outputs={"user_id": _KEYCLOAK_EXTERNAL_UUID, "remaining_sessions": 0},
            )
        assert request.action == "access.revoke"
        assert request.inputs == {"person_id": resolved_person, "scope": "person"}
        return ExecuteActionResult(detail="revoked", outputs={})

    request = RunTemplateInput(
        id="offboarding-resolved",
        template_name="keycloak-offboarding",
        template_revision=1,
        snapshot=template_activities.build_snapshot(
            graph,
            template_run_request_id="offboarding-resolved",
            execution_manifest=manifest_from_registered(graph),
        ),
        variables={
            "person_id": _CATALOG_FORM["person_id"],
            "account_id": _CATALOG_FORM["account_id"],
            "source": _KEYCLOAK_SOURCE_UUID,
        },
    )
    result = await _run(temporal_env, request, recorder, execute)
    assert result.status == "succeeded"
    assert recorder.executed == ["resolve", "disable_user", "logout_sessions", "revoke_access"]
    assert actions == [
        "access.resolve_account",
        "keycloak.set_user_enabled",
        "keycloak.logout_sessions",
        "access.revoke",
    ]
    assert all(
        not ({"group_id", "keycloak_group_id", "second_group_id"} & set(inputs))
        and not any("group" in key for key in inputs)
        for inputs in recorder.action_inputs
    )
    assert seen["disable_user"]["source"] == _KEYCLOAK_SOURCE_UUID
    assert seen["logout_sessions"]["source"] == _KEYCLOAK_SOURCE_UUID


@pytest.mark.asyncio(loop_scope="session")
async def test_keycloak_offboarding_resolve_mismatch_runs_no_effects(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Отказ сверки registry не подтверждает и не выполняет ни одного эффекта."""
    graph = load_template("keycloak-offboarding")
    recorder = _Recorder(form_answers={"confirm": True})
    actions: list[str] = []

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        actions.append(request.action)
        assert request.action == "access.resolve_account"
        assert request.inputs == {
            "selector": {
                "kind": "registry",
                "account_id": _CATALOG_FORM["account_id"],
                "person_id": _CATALOG_FORM["person_id"],
                "source_id": _KEYCLOAK_SOURCE_UUID,
            }
        }
        raise ApplicationError(
            "account does not belong to the selected person or source", non_retryable=True
        )

    request = RunTemplateInput(
        id="offboarding-mismatch",
        template_name="keycloak-offboarding",
        template_revision=1,
        snapshot=template_activities.build_snapshot(
            graph,
            template_run_request_id="offboarding-mismatch",
            execution_manifest=manifest_from_registered(graph),
        ),
        variables={
            "person_id": _CATALOG_FORM["person_id"],
            "account_id": _CATALOG_FORM["account_id"],
            "source": _KEYCLOAK_SOURCE_UUID,
        },
    )
    result = await _run(temporal_env, request, recorder, execute)
    assert result.status == "failed"
    assert recorder.executed == ["resolve"]
    assert actions == ["access.resolve_account"]


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize(
    "name",
    sorted(
        name
        for name in _CATALOG
        if name.startswith("keycloak-")
        and name
        not in {
            "keycloak-user-create",
            "keycloak-user-inspect",
            # Приём не содержит формы подтверждения: запуск создаёт и включает
            # учётную запись целиком, его поведение проверяется отдельно.
            "keycloak-onboarding",
        }
    ),
)
async def test_keycloak_declined_confirmation_performs_no_mutation(
    temporal_env: WorkflowEnvironment, name: str
) -> None:
    graph = load_template(name)
    recorder = _Recorder(form_answers={"confirm": False})

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        if request.action == "resource.plan":
            intent = ResourceOperationIntent.model_validate(request.inputs)
            assert str(intent.target.ref.source_id) == _KEYCLOAK_SOURCE_UUID
            return ExecuteActionResult(
                detail="planned", outputs={"operation_id": _RESOURCE_OPERATION_UUID}
            )
        if name == "keycloak-offboarding":
            assert request.action == "access.resolve_account"
            assert request.inputs == {
                "selector": {
                    "kind": "registry",
                    "account_id": _CATALOG_FORM["account_id"],
                    "person_id": _CATALOG_FORM["person_id"],
                    "source_id": _KEYCLOAK_SOURCE_UUID,
                }
            }
            return ExecuteActionResult(
                detail="resolved",
                outputs={
                    "person_id": _CATALOG_FORM["person_id"],
                    "account_id": _CATALOG_FORM["account_id"],
                    "source_id": _KEYCLOAK_SOURCE_UUID,
                    "external_id": _KEYCLOAK_EXTERNAL_UUID,
                },
            )
        assert request.action == "keycloak.find_user"
        return ExecuteActionResult(
            detail="found", outputs={"user_id": "resolved-id", "username": "resolved-user"}
        )

    request = RunTemplateInput(
        id=f"declined-{name}",
        template_name=name,
        template_revision=1,
        snapshot=template_activities.build_snapshot(
            graph,
            template_run_request_id=f"declined-{name}",
            execution_manifest=manifest_from_registered(graph),
        ),
        variables=(
            {
                "person_id": _CATALOG_FORM["person_id"],
                "account_id": _CATALOG_FORM["account_id"],
                "source": _KEYCLOAK_SOURCE_UUID,
            }
            if name == "keycloak-offboarding"
            else {
                **_CATALOG_FORM,
                "source": _KEYCLOAK_SOURCE_UUID,
            }
        ),
    )
    result = await _run(temporal_env, request, recorder, execute)
    assert result.status == "succeeded"
    assert recorder.executed == {
        "keycloak-offboarding": ["resolve"],
        "keycloak-user-update": ["find_user", "plan_update"],
    }.get(name, ["find_user"])
    if name == "keycloak-offboarding":
        assert all(
            not ({"group_id", "keycloak_group_id", "second_group_id"} & set(inputs))
            for inputs in recorder.action_inputs
        )


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("saas_operation", ["grant", "revoke"])
async def test_catalog_templates_execute_through_the_interpreter(  # noqa: PLR0915 - shared interpreter covers catalog-specific assertions
    temporal_env: WorkflowEnvironment,
    saas_operation: str,
) -> None:
    """Каждый каталожный шаблон проходит интерпретатор до ``end``, а не только
    разбирается.

    Проверяются именно исполнение и подстановка: узлы рендерят входы из формы
    запуска, действие вызывается по разу и в порядке графа. Значение формы
    доезжает до действия без значения по умолчанию в шаблоне — шаблон ссылается
    на то, что контекст гарантирует, а не на ``person``/``vars.*``, которых в
    нём нет.
    """
    graphs = load_catalog()

    async def execute(  # noqa: PLR0911, PLR0912 - each external command has distinct outputs
        request: ExecuteActionInput,
    ) -> ExecuteActionResult:
        if request.action == "access.adopt":
            assert request.inputs["accept_management"] is True
            return ExecuteActionResult(
                detail="adopted",
                outputs={
                    "command_id": _CATALOG_FORM["grant_id"],
                    "action": "access.adopt",
                    "command_state": "complete",
                    "grant": {"id": _CATALOG_FORM["grant_id"]},
                },
            )
        if request.node_id == "revoke_access":
            if request.inputs.get("scope") == "person":
                assert request.inputs == {
                    "person_id": _CATALOG_FORM["person_id"],
                    "scope": "person",
                }
            else:
                assert request.inputs == {
                    "person_id": _CATALOG_FORM["person_id"],
                    "scope": "grant",
                    "grant_id": _CATALOG_FORM["grant_id"],
                }
        if request.action.startswith("google_workspace."):
            assert request.inputs["source"] == _CATALOG_FORM["google_workspace_source"]
            assert request.inputs["group_id"] == "group-1"
            assert request.inputs["member_id"] == "user-1"
            if request.action == "google_workspace.grant_group_membership":
                assert request.inputs["role"] == "MANAGER"
            return ExecuteActionResult(detail="observed", outputs={})
        if request.action.startswith("yandex_cloud."):
            assert request.inputs == {
                "source": _CATALOG_FORM["yandex_cloud_source"],
                "subject_type": "userAccount",
                "subject_id": "user-1",
                "role_id": "example.role",
            }
        if request.action.startswith("miro."):
            assert request.inputs["source"] == _CATALOG_FORM["miro_source"]
            assert request.inputs["team_id"] == _CATALOG_FORM["team_id"]
            assert request.inputs["member_id"] == _CATALOG_FORM["member_id"]
            if request.action == "miro.grant_team_membership":
                assert request.inputs["role"] == _CATALOG_FORM["role"]
            return ExecuteActionResult(detail="observed", outputs={})
        if request.action.startswith("github."):
            assert request.inputs["source"] == _CATALOG_FORM["github_source"]
            assert request.inputs["organization"] == _CATALOG_FORM["organization"]
            assert request.inputs["username"] == _CATALOG_FORM["username"]
            outputs = {"login": "jdoe", "state": "absent"}
            if request.action == "github.grant_membership":
                assert request.inputs["role"] == _CATALOG_FORM["role"]
                outputs.update(role="member", state="pending")
            return ExecuteActionResult(detail="observed", outputs=outputs)
        if request.node_id in {"plan_create_account", "create_account"}:
            return _execute_onboarding_create(request)
        if request.action == "access.resolve_account":
            selector = request.inputs.get("selector")
            if isinstance(selector, dict) and selector.get("kind") == "registry":
                source_id = selector.get("source_id")
                assert source_id in {catalog_source_id("corp-directory"), _KEYCLOAK_SOURCE_UUID}
                assert selector == {
                    "kind": "registry",
                    "account_id": _CATALOG_FORM["account_id"],
                    "person_id": _CATALOG_FORM["person_id"],
                    "source_id": source_id,
                }
                external_id = (
                    "user-1" if source_id == _KEYCLOAK_SOURCE_UUID else _DIRECTORY_EXTERNAL_UUID
                )
            else:
                assert isinstance(selector, dict)
                external_source = selector.get("source_id")
                assert external_source in {
                    _CATALOG_FORM["directory_source"],
                    _KEYCLOAK_SOURCE_UUID,
                }
                external_id = (
                    _DIRECTORY_EXTERNAL_UUID
                    if external_source == _CATALOG_FORM["directory_source"]
                    else "user-1"
                )
                assert request.inputs == {
                    "selector": {
                        "kind": "external",
                        "source_id": external_source,
                        "external_id": external_id,
                    }
                }
                source_id = external_source
            return ExecuteActionResult(
                detail="resolved",
                outputs={
                    "person_id": _CATALOG_FORM["person_id"],
                    "account_id": _CATALOG_FORM["account_id"],
                    "source_id": source_id,
                    "external_id": external_id,
                },
            )
        if request.action == "access.grant" and request.node_id == "grant_access":
            assert request.inputs == {
                "person_id": _CATALOG_FORM["person_id"],
                "account_id": _CATALOG_FORM["account_id"],
                "group_id": _CATALOG_FORM["group_id"],
                "expires_at": _CATALOG_FORM["expires_at"],
                "notice_policy": {"stages": []},
            }
        return (
            _execute_keycloak_catalog(request, _KEYCLOAK_SOURCE_UUID)
            if request.action.startswith("keycloak.")
            else _execute_resource_catalog(request)
            if request.action.startswith("resource.")
            else ExecuteActionResult(detail=f"{request.action}: ok", outputs={})
        )

    for name in sorted(graphs):
        if saas_operation == "revoke" and name not in _SAAS_TEMPLATES:
            continue
        graph = graphs[name]
        managed_directory = name.startswith("directory-profile-") or name == "directory-rename"
        recorder = _Recorder(
            form_answers={"confirm": True}
            if name.startswith("keycloak-") or managed_directory or name == "ad-offboarding"
            else None
        )
        request = RunTemplateInput(
            id=f"run-{name}",
            template_name=name,
            template_revision=1,
            snapshot=template_activities.build_snapshot(
                graph,
                template_run_request_id=f"run-{name}",
                execution_manifest=manifest_from_registered(graph),
            ),
            variables={
                **(_ONBOARDING_FORM if name == "onboarding" else _CATALOG_FORM),
                **({"source": _KEYCLOAK_SOURCE_UUID} if name.startswith("keycloak-") else {}),
                **(
                    {
                        "source": catalog_source_id("corp-directory"),
                        "external_id": _DIRECTORY_EXTERNAL_UUID,
                        "field": "display_names",
                        "values": ["Alice Example"],
                    }
                    if name.startswith("directory-profile-")
                    else {}
                ),
                **(
                    {
                        "source": catalog_source_id("corp-directory"),
                        "external_id": _DIRECTORY_EXTERNAL_UUID,
                        "name": "alice.example",
                    }
                    if name == "directory-rename"
                    else {}
                ),
                **(
                    {"group_id": "group-1", "member_id": "user-1", "role": "MANAGER"}
                    if name == "access-google-workspace"
                    else {}
                ),
                **(
                    {
                        "role": "employee",
                        "notify_email": "manager@example.test",
                        "notify_body": "Доступ к учётной записи",
                    }
                    if name == "onboarding"
                    else {}
                ),
                "operation": saas_operation,
                "mail_domain": "urm.qa",
                "create_mailbox": True,
            },
        )

        result = await _run(
            temporal_env,
            request,
            recorder,
            execute,
        )

        action_nodes = [node.id for node in graph.nodes if isinstance(node, ActionNode)]
        assert result.status == "succeeded", (name, [(t.node_id, t.detail) for t in result.trace])
        expected_order = action_nodes
        if name in _SAAS_TEMPLATES:
            expected_order = [
                f"{saas_operation}_role"
                if name == "access-yandex-cloud"
                else f"{saas_operation}_membership"
            ]
        if name in _KEYCLOAK_DEFAULT_ORDER:
            expected_order = _KEYCLOAK_DEFAULT_ORDER[name]
        if name.startswith("directory-profile-"):
            expected_order = ["plan_display_names", "execute_display_names"]
        assert recorder.executed == expected_order, f"{name}: узлы действий"
        assert all(trace.status == "succeeded" for trace in result.trace), name
        # UUID источника взят из формы, а не зашит в шаблоне, и ни одно
        # выражение не осталось нераскрытым.
        rendered_sources = {
            inputs["source"] for inputs in recorder.action_inputs if "source" in inputs
        }
        assert bool(rendered_sources) is (
            (not name.startswith("access-") or name in _SAAS_TEMPLATES)
            and name not in {"keycloak-user-create", "ad-offboarding"}
            and not managed_directory
        ), name
        assert rendered_sources <= _CATALOG_FORM_SOURCES, name
        assert all(
            "{{" not in str(value) for inputs in recorder.action_inputs for value in inputs.values()
        ), name


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("operation", ["grant", "revoke"])
@pytest.mark.parametrize("mode", ["ok", "noop", "forbidden", "wrong-pin"])
async def test_catalog_miro_native_pinned_actions(
    temporal_env: WorkflowEnvironment,
    monkeypatch: pytest.MonkeyPatch,
    operation: str,
    mode: str,
) -> None:
    graph = load_template("access-miro")
    manifest = manifest_from_registered(graph)
    if mode == "wrong-pin":
        manifest = manifest.model_copy(
            update={
                "actions": [
                    pin.model_copy(update={"content_digest": "sha256:" + "0" * 64})
                    for pin in manifest.actions
                ]
            }
        )
    member: dict[str, object] | None = {
        "id": "member-1",
        "teamId": "team-1",
        "role": "admin",
    }
    if mode == "noop":
        member = (
            {"id": "member-1", "teamId": "team-1", "role": "member"}
            if operation == "grant"
            else None
        )
    mutations: list[str] = []
    secret_reads: list[object] = []
    real_client = httpx.AsyncClient

    def respond(request: httpx.Request) -> httpx.Response:
        nonlocal member
        assert request.url.host == "api.miro.com"
        assert request.headers["Authorization"] == "Bearer isolated-miro-credential"
        if mode == "forbidden":
            return httpx.Response(403)
        if request.method == "GET":
            return httpx.Response(
                200,
                json={
                    "data": [member] if member else [],
                    "size": int(member is not None),
                    "limit": 100,
                },
            )
        mutations.append(request.method)
        assert request.url.path == "/v2/orgs/org-1/teams/team-1/members/member-1"
        if operation == "grant":
            assert request.method == "PATCH"
            assert json.loads(request.content) == {"role": "member"}
            member = {"id": "member-1", "teamId": "team-1", "role": "member"}
            return httpx.Response(200, json=member)
        assert request.method == "DELETE"
        member = None
        return httpx.Response(204)

    def client(**kwargs: Any) -> httpx.AsyncClient:  # noqa: ANN401 — httpx constructor kwargs
        return real_client(**kwargs, transport=httpx.MockTransport(respond))

    monkeypatch.setattr(httpx, "AsyncClient", client)

    async def source(source_id: str) -> dict[str, object]:
        assert source_id == catalog_source_id("configured-miro")
        return {"org_id": "org-1", "token_ref": "secret:isolated-miro"}

    async def secret(ref: object) -> SecretStr:
        secret_reads.append(ref)
        return SecretStr("isolated-miro-credential")

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        pin = next(pin for pin in manifest.actions if pin.name == request.action)
        spec = find_action(request.action, expected=pin)
        inputs = await template_activities.resolve_action_inputs(
            request.inputs,
            resolve_source=source,
            secret_resolver=secret,
        )
        output = await spec.invoke(ActionContext(secret_resolver=secret), inputs)
        return ExecuteActionResult(detail="observed", outputs=output.model_dump(mode="json"))

    recorder = _Recorder()
    request = RunTemplateInput(
        id=f"run-miro-{operation}-{mode}",
        template_name="access-miro",
        template_revision=1,
        snapshot=template_activities.build_snapshot(
            graph,
            template_run_request_id=f"run-miro-{operation}-{mode}",
            execution_manifest=manifest,
        ),
        variables={**_CATALOG_FORM, "operation": operation},
    )
    result = await _run(temporal_env, request, recorder, execute)
    assert result.status == ("failed" if mode in {"forbidden", "wrong-pin"} else "succeeded")
    assert mutations == (["PATCH" if operation == "grant" else "DELETE"] if mode == "ok" else [])
    if mode == "wrong-pin":
        assert secret_reads == []


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("operation", ["grant", "revoke"])
@pytest.mark.parametrize(
    "mode", ["ok", "noop", "forbidden", "wrong-digest", "wrong-schema", "wrong-capability"]
)
async def test_catalog_google_native_pinned_actions(
    temporal_env: WorkflowEnvironment,
    monkeypatch: pytest.MonkeyPatch,
    google_signing: google_proof.SigningMaterial,
    operation: str,
    mode: str,
) -> None:
    graph = load_template("access-google-workspace")
    manifest = manifest_from_registered(graph)
    assert all(
        pin.package == "access-google-workspace" and pin.undo is None and not pin.form_check
        for pin in manifest.actions
    )
    if mode.startswith("wrong-"):
        changes: dict[str, dict[str, object]] = {
            "wrong-digest": {"content_digest": "sha256:" + "0" * 64},
            "wrong-schema": {"inputs_schema": {"type": "object"}},
            "wrong-capability": {"form_check": True},
        }
        change = changes[mode]
        manifest = manifest.model_copy(
            update={"actions": [pin.model_copy(update=change) for pin in manifest.actions]}
        )

    initial = {"id": "user-1", "type": "USER", "role": "MEMBER"}
    directory = google_proof.Directory(
        ({**initial, "role": "MANAGER"} if operation == "grant" else None)
        if mode == "noop"
        else (None if operation == "grant" else initial)
    )
    http_calls: list[str] = []

    def respond(request: httpx.Request) -> httpx.Response:
        http_calls.append(request.method)
        return httpx.Response(403) if mode == "forbidden" else directory.respond(request)

    oauth = google_proof._transport(monkeypatch, google_signing, respond)
    source_reads: list[str] = []
    secret_reads: list[object] = []

    async def source(source_id: str) -> dict[str, object]:
        source_reads.append(source_id)
        assert source_id == catalog_source_id("configured-google-workspace")
        return {
            "domain": "example.test",
            "delegated_admin": "admin@example.test",
            "service_account_ref": "synthetic-service-account",
        }

    async def secret(ref: object) -> SecretStr:
        secret_reads.append(ref)
        assert ref == SecretRef("synthetic-service-account")
        return SecretStr(json.dumps(google_signing.info))

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        pin = next(pin for pin in manifest.actions if pin.name == request.action)
        spec = find_action(request.action, expected=pin)
        inputs = await template_activities.resolve_action_inputs(
            request.inputs,
            resolve_source=source,
            secret_resolver=secret,
        )
        output = await spec.invoke(ActionContext(secret_resolver=secret), inputs)
        return ExecuteActionResult(detail="observed", outputs=output.model_dump(mode="json"))

    recorder = _Recorder()
    request = RunTemplateInput(
        id=f"run-google-{operation}-{mode}",
        template_name="access-google-workspace",
        template_revision=1,
        snapshot=template_activities.build_snapshot(
            graph,
            template_run_request_id=f"run-google-{operation}-{mode}",
            execution_manifest=manifest,
        ),
        variables={
            "google_workspace_source": catalog_source_id("configured-google-workspace"),
            "group_id": "group-1",
            "member_id": "user-1",
            "role": "MANAGER",
            "operation": operation,
        },
    )
    result = await _run(temporal_env, request, recorder, execute)
    failed = mode == "forbidden" or mode.startswith("wrong-")
    assert result.status == ("failed" if failed else "succeeded")
    assert recorder.executed == [f"{operation}_membership"]
    assert recorder.finishes[-1].status == result.status
    assert recorder.reports[-1].status == result.status
    assert [step.status for step in result.trace] == [
        "succeeded",
        "failed" if failed else "succeeded",
    ]
    assert directory.writes == (
        [("POST", {"email": directory.user["primaryEmail"], "role": "MANAGER"})]
        if mode == "ok" and operation == "grant"
        else [("DELETE", None)]
        if mode == "ok"
        else []
    )
    if mode.startswith("wrong-"):
        assert source_reads == []
        assert secret_reads == []
        assert http_calls == []
        assert oauth == []
    else:
        assert source_reads == [catalog_source_id("configured-google-workspace")]
        assert len(secret_reads) == len(oauth) == 1
    if not failed:
        assert result.trace[-1].outputs == {
            "group_id": "group-1",
            "member_id": "user-1",
            "type": "USER" if operation == "grant" else None,
            "role": "MANAGER" if operation == "grant" else None,
            "presence": "present" if operation == "grant" else "absent",
        }
    else:
        assert result.trace[-1].outputs is None


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("operation", ["grant", "revoke"])
@pytest.mark.parametrize(
    "mode", ["ok", "noop", "forbidden", "wrong-digest", "wrong-schema", "wrong-capability"]
)
async def test_catalog_yandex_native_pinned_actions(
    temporal_env: WorkflowEnvironment,
    monkeypatch: pytest.MonkeyPatch,
    yandex_signing: yandex_proof.SigningMaterial,
    operation: str,
    mode: str,
) -> None:
    graph = load_template("access-yandex-cloud")
    manifest = manifest_from_registered(graph)
    if mode.startswith("wrong-"):
        changes: dict[str, dict[str, object]] = {
            "wrong-digest": {"content_digest": "sha256:" + "0" * 64},
            "wrong-schema": {"inputs_schema": {"type": "object"}},
            "wrong-capability": {"form_check": True},
        }
        manifest = manifest.model_copy(
            update={"actions": [pin.model_copy(update=changes[mode]) for pin in manifest.actions]}
        )
    present = (operation == "grant") if mode == "noop" else (operation == "revoke")
    org = yandex_proof.Organization(bindings=[yandex_proof.binding()] if present else [])

    def respond(request: httpx.Request) -> httpx.Response:
        return httpx.Response(403) if mode == "forbidden" else org.respond(request)

    calls = yandex_proof.transport(monkeypatch, yandex_signing, respond)
    source_reads: list[str] = []
    ctx, secret_reads = yandex_proof.context(yandex_signing)

    async def source(source_id: str) -> dict[str, object]:
        source_reads.append(source_id)
        assert source_id == catalog_source_id("configured-yandex-cloud")
        return dict(yandex_proof.SOURCE)

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        pin = next(pin for pin in manifest.actions if pin.name == request.action)
        spec = find_action(request.action, expected=pin)
        inputs = await template_activities.resolve_action_inputs(
            request.inputs, resolve_source=source, secret_resolver=ctx.secret
        )
        output = await spec.invoke(ctx, inputs)
        return ExecuteActionResult(detail="observed", outputs=output.model_dump(mode="json"))

    recorder = _Recorder()
    request = RunTemplateInput(
        id=f"run-yandex-{operation}-{mode}",
        template_name="access-yandex-cloud",
        template_revision=1,
        snapshot=template_activities.build_snapshot(
            graph,
            template_run_request_id=f"run-yandex-{operation}-{mode}",
            execution_manifest=manifest,
        ),
        variables={
            "yandex_cloud_source": catalog_source_id("configured-yandex-cloud"),
            "subject_type": "userAccount",
            "subject_id": "user-1",
            "role_id": "example.role",
            "operation": operation,
        },
    )
    result = await _run(temporal_env, request, recorder, execute)
    failed = mode == "forbidden" or mode.startswith("wrong-")
    assert result.status == ("failed" if failed else "succeeded")
    assert recorder.executed == [f"{operation}_role"]
    assert len(org.writes) == int(mode == "ok")
    if mode.startswith("wrong-"):
        assert source_reads == []
        assert secret_reads == []
        assert calls == []
    else:
        assert source_reads == [catalog_source_id("configured-yandex-cloud")]
        assert len(secret_reads) == 1
    if not failed:
        assert result.trace[-1].outputs == {
            "organization_id": "org-1",
            "subject_type": "userAccount",
            "subject_id": "user-1",
            "role_id": "example.role",
            "presence": "present" if operation == "grant" else "absent",
        }
    else:
        assert result.trace[-1].outputs is None


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("create_mailbox", [True, False])
async def test_onboarding_consumes_confirmed_identity_and_contact_mode_skips_mail(
    temporal_env: WorkflowEnvironment, create_mailbox: bool
) -> None:
    graph = load_template("onboarding")
    recorder = _Recorder()

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        if request.node_id in {"plan_create_account", "create_account"}:
            if request.action == "resource.plan":
                assert request.inputs["values"]["mail_addresses"]["value"] == ["confirmed@urm.qa"]
            return _execute_onboarding_create(request)
        if request.action == "access.resolve_account":
            assert request.inputs == {
                "selector": {
                    "kind": "external",
                    "source_id": catalog_source_id("corp-directory"),
                    "external_id": _DIRECTORY_EXTERNAL_UUID,
                }
            }
            return ExecuteActionResult(
                detail="resolved",
                outputs={
                    "person_id": _CATALOG_FORM["person_id"],
                    "account_id": _CATALOG_FORM["account_id"],
                    "source_id": catalog_source_id("corp-directory"),
                    "external_id": _DIRECTORY_EXTERNAL_UUID,
                },
            )
        if request.action == "mail.create_mailbox":
            assert create_mailbox
            assert request.inputs["address"] == "confirmed@urm.qa"
        if request.action == "notify.send_message":
            assert "confirmed@urm.qa" in request.inputs["body"]
        return ExecuteActionResult(detail="observed", outputs={})

    request = RunTemplateInput(
        id="onboarding-confirmed",
        template_name="onboarding",
        template_revision=1,
        snapshot=template_activities.build_snapshot(
            graph,
            template_run_request_id="onboarding-confirmed",
            execution_manifest=manifest_from_registered(graph),
        ),
        variables={
            **_ONBOARDING_FORM,
            "mail": "confirmed@urm.qa",
            "mail_domain": "urm.qa",
            "create_mailbox": create_mailbox,
            "role": "employee",
            "notify_email": "manager@example.test",
            "notify_body": "Доступ к учётной записи: confirmed@urm.qa",
        },
    )
    result = await _run(temporal_env, request, recorder, execute)
    assert result.status == "succeeded"
    assert recorder.executed == [
        "plan_create_account",
        "create_account",
        "resolve_account",
        "grant_access",
        *(["create_mailbox"] if create_mailbox else []),
        "send_credentials",
    ]


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize("create_mailbox", [True, False])
async def test_onboarding_skips_notification_without_recipients(
    temporal_env: WorkflowEnvironment, create_mailbox: bool
) -> None:
    graph = load_template("onboarding")
    recorder = _Recorder()

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        if request.node_id in {"plan_create_account", "create_account"}:
            return _execute_onboarding_create(request)
        if request.action == "access.resolve_account":
            assert request.inputs == {
                "selector": {
                    "kind": "external",
                    "source_id": catalog_source_id("corp-directory"),
                    "external_id": _DIRECTORY_EXTERNAL_UUID,
                }
            }
            return ExecuteActionResult(
                detail="resolved",
                outputs={
                    "person_id": _CATALOG_FORM["person_id"],
                    "account_id": _CATALOG_FORM["account_id"],
                    "source_id": catalog_source_id("corp-directory"),
                    "external_id": _DIRECTORY_EXTERNAL_UUID,
                },
            )
        if request.action == "mail.create_mailbox":
            assert create_mailbox
        if request.action == "notify.send_message":
            raise AssertionError("notification must not run without recipients")
        return ExecuteActionResult(detail="observed", outputs={})

    request = RunTemplateInput(
        id="onboarding-no-recipient",
        template_name="onboarding",
        template_revision=1,
        snapshot=template_activities.build_snapshot(
            graph,
            template_run_request_id="onboarding-no-recipient",
            execution_manifest=manifest_from_registered(graph),
        ),
        variables={
            **_ONBOARDING_FORM,
            "mail": "confirmed@urm.qa",
            "mail_domain": "urm.qa",
            "create_mailbox": create_mailbox,
            "role": "employee",
            "notify_email": "",
            "notify_body": "",
        },
    )
    result = await _run(temporal_env, request, recorder, execute)
    assert result.status == "succeeded"
    assert "send_credentials" not in recorder.executed
    assert ("create_mailbox" in recorder.executed) is create_mailbox


@pytest.mark.asyncio(loop_scope="session")
async def test_onboarding_unknown_create_never_resolves_or_grants(
    temporal_env: WorkflowEnvironment,
) -> None:
    graph = load_template("onboarding")
    recorder = _Recorder()

    async def execute(request: ExecuteActionInput) -> ExecuteActionResult:
        if request.node_id == "plan_create_account":
            return _execute_onboarding_create(request)
        assert request.node_id == "create_account"
        assert request.max_attempts == 1
        raise RuntimeError("effect_unknown")

    request = RunTemplateInput(
        id="onboarding-unknown-create",
        template_name="onboarding",
        template_revision=1,
        snapshot=template_activities.build_snapshot(
            graph,
            template_run_request_id="onboarding-unknown-create",
            execution_manifest=manifest_from_registered(graph),
        ),
        variables={**_ONBOARDING_FORM, "role": "employee"},
    )
    result = await _run(temporal_env, request, recorder, execute)
    assert result.status == "failed"
    assert recorder.executed == ["plan_create_account", "create_account"]


def _predicate_graph(predicate: str) -> Graph:
    return _graph(
        start="gate",
        nodes=[{"id": "gate", "type": "condition"}],
        edges=[
            {"from": "gate", "to": None, "when": predicate},
            {"from": "gate", "to": None},
        ],
    )


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("predicate", "variables"),
    [
        ("form.count", {"count": 0}),
        ("form.label", {"label": "yes"}),
        ("form.missing", {}),
        ("form.count + form.label", {"count": 1, "label": "x"}),
    ],
)
async def test_predicate_must_evaluate_to_a_boolean(
    predicate: str, variables: dict[str, Any]
) -> None:
    """A guard that is not an actual bool fails the run instead of coercing."""
    graph = _predicate_graph(predicate)
    request = RunTemplateInput(
        id="run-predicate",
        template_name="predicate",
        template_revision=1,
        snapshot=_snapshot(graph, "run-predicate"),
        variables=variables,
    )

    outcome = await run_dry_run(request)

    assert outcome.status == "failed"
    assert outcome.error


@pytest.mark.asyncio
async def test_boolean_predicate_is_accepted() -> None:
    graph = _predicate_graph("form.count == 1")
    request = RunTemplateInput(
        id="run-predicate-true",
        template_name="predicate",
        template_revision=1,
        snapshot=_snapshot(graph, "run-predicate-true"),
        variables={"count": 1},
    )

    outcome = await run_dry_run(request)

    assert outcome.status == "succeeded"


@pytest.mark.asyncio(loop_scope="session")
async def test_on_fail_continue_at_a_terminal_action_succeeds(
    temporal_env: WorkflowEnvironment,
) -> None:
    """``on_fail: continue`` at a node with no next node still ends succeeded."""
    graph = _graph(
        start="a",
        nodes=[
            {
                "id": "a",
                "type": "action",
                "action": "tests.a",
                "inputs": {},
                "on_fail": "continue",
            }
        ],
        edges=[{"from": "a", "to": None}],
    )
    recorder = _Recorder()

    async def fail(_request: ExecuteActionInput) -> ExecuteActionResult:
        raise RuntimeError("boom")

    result = await _run(temporal_env, _request(graph), recorder, fail)

    assert result.status == "succeeded"
    assert recorder.executed == ["a"]
    assert [trace.status for trace in result.trace] == ["failed", "failed"]
    assert result.trace[-1].detail is not None
    assert "продолжено несмотря на ошибку" in result.trace[-1].detail

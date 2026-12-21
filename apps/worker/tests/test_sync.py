"""Сборка батча, интервал расписания, воркфлоу ``urm.sync-source``
над time-skipping test server и сверка расписаний.

Каталог не поднимается: activities подменяются на фиктивные — здесь
проверяется оркестрация, а живой LDAP покрыт контрактным набором и
e2e-джобой стенда.
"""

from __future__ import annotations

import json
import logging
import uuid
from collections.abc import AsyncIterator, Mapping
from dataclasses import replace
from datetime import timedelta
from types import SimpleNamespace
from typing import Any, cast

import pytest
from pydantic import BaseModel
from temporalio import activity
from temporalio.client import (
    Client,
    Schedule,
    ScheduleAlreadyRunningError,
    WorkflowFailureError,
)
from temporalio.exceptions import ApplicationError
from temporalio.testing import ActivityEnvironment, WorkflowEnvironment
from temporalio.worker import Worker
from urm_directory_ldap import plugin as ldap_plugin
from urm_directory_ldap.plugin import LdapConfig, _list_users
from urm_idp_keycloak.plugin import KeycloakProvider

from urm_worker import run_reporting as run_reporting_module
from urm_worker import sync as sync_module
from urm_worker.config import WorkerConfig
from urm_worker.logging import JsonFormatter
from urm_worker.plugins import ActionContext, Secret, SecretRef
from urm_worker.plugins.resources import ResourceError
from urm_worker.run_contract import REPORT_RUN_ACTIVITY, REPORT_RUN_STEPS_ACTIVITY, RunReport
from urm_worker.run_reporting import RunReportingActivities
from urm_worker.sync import (
    SyncActivities,
    _account_attributes,
    build_batch,
    reconcile_schedules,
    schedule_id,
    sync_interval,
)
from urm_worker.sync_contract import (
    DEFAULT_SYNC_INTERVAL,
    IDP_KEYCLOAK,
    LOAD_SOURCE_ACTIVITY,
    MAIL_STALWART,
    PUSH_MAILBOXES_ACTIVITY,
    PUSH_SNAPSHOT_ACTIVITY,
    READ_DIRECTORY_ACTIVITY,
    READ_MAILBOXES_ACTIVITY,
    SYNC_SOURCE_DIRECT_ACTIVITY,
    SYNC_SOURCE_WORKFLOW,
    MailboxBatch,
    MailboxRecord,
    SourceReadInput,
    SourceRecord,
    SyncBatch,
    SyncResult,
)
from urm_worker.template_contract import JournalStepOpened
from urm_worker.workflows import SyncSource

SOURCE_ID = "11111111-2222-4333-8444-555555555555"
ALICE_ID = "00000000-0000-4000-8000-000000000001"
BOB_ID = "00000000-0000-4000-8000-000000000002"
GROUP_ID = "00000000-0000-4000-8000-000000000003"
CAROL_ID = "00000000-0000-4000-8000-000000000004"

#: Потолок запуска в тесте. Считается заранее: внутри `pytest.raises` должен
#: оставаться ровно один вызов, способный бросить (python:S5778).
WORKFLOW_EXECUTION_TIMEOUT = timedelta(seconds=30)

USERS = [
    {
        "external_id": ALICE_ID,
        "dn": "uid=alice,ou=People,dc=example,dc=org",
        "login": "alice",
        "display_name": "Alice",
        "email": "alice@example.com",
    },
    {"external_id": BOB_ID, "dn": "uid=bob,ou=People,dc=example,dc=org", "login": "bob"},
]
GROUPS = [
    {
        "external_id": GROUP_ID,
        "dn": "cn=admins,ou=Group,dc=example,dc=org",
        "name": "admins",
        "member_dns": [
            "uid=alice,ou=People,dc=example,dc=org",
            "uid=svc-urm,ou=Services,dc=example,dc=org",
        ],
    }
]


def _source(**overrides: object) -> SourceRecord:
    payload: dict[str, object] = {
        "id": SOURCE_ID,
        "name": "ldap.example.com",
        "kind": "directory.ldap",
        "config": {"dialect": "openldap", "bind_password_ref": "ldap.bind"},
        "sync_schedule": None,
    }
    payload.update(overrides)
    return SourceRecord.model_validate(payload)


@pytest.mark.asyncio
async def test_keycloak_sync_requires_opt_in_and_resolves_only_native_pairs(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    source = _source(
        kind=IDP_KEYCLOAK,
        config={
            "base_url": "https://idp.example.test",
            "realm": "test",
            "client_id": "inventory",
            "client_secret_ref": "inventory-client",
        },
    )

    async def no_secret(_ref: SecretRef) -> Secret:
        raise AssertionError("no live client")

    pairs = [(ALICE_ID, GROUP_ID)]

    async def snapshot(
        _self: KeycloakProvider, _ctx: ActionContext, _config: BaseModel
    ) -> tuple[list[dict[str, Any]], list[dict[str, Any]], list[tuple[str, str]]]:
        return (
            [{"external_id": ALICE_ID, "attributes": {"login": "alice", "disabled": False}}],
            [
                {
                    "external_id": GROUP_ID,
                    "name": "Design",
                    "attributes": {"membership_support": "keycloak_direct"},
                }
            ],
            pairs,
        )

    ctx = ActionContext(secret_resolver=no_secret)
    monkeypatch.setattr(KeycloakProvider, "membership_snapshot", snapshot)
    with pytest.raises(ResourceError):
        await sync_module.read_directory_snapshot(ctx, source)
    source.config["sync_memberships"] = True
    batch = await sync_module.read_directory_snapshot(ctx, source)
    assert batch.accounts[0].locator_dn == f"users/{ALICE_ID}"
    assert batch.groups[0].attributes == {"cn": "Design", "membership_support": "keycloak_direct"}
    assert batch.memberships[0].account_external_id == ALICE_ID
    assert batch.memberships[0].group_external_id == GROUP_ID
    pairs.append((BOB_ID, GROUP_ID))
    with pytest.raises(ResourceError):
        await sync_module.read_directory_snapshot(ctx, source)


@pytest.mark.parametrize("failed_read", [None, "users", "groups"])
@pytest.mark.parametrize("in_activity", [False, True])
@pytest.mark.asyncio
async def test_snapshot_read_timings_are_numeric_and_do_not_change_failures(
    failed_read: str | None,
    in_activity: bool,
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    clock = iter([0.0, 0.01, 0.03, 0.06])
    monkeypatch.setattr(sync_module, "perf_counter", lambda: next(clock))
    calls: list[str] = []
    failure = RuntimeError("snapshot-timing-private-error-canary")
    run_id = str(uuid.uuid4())
    monkeypatch.setattr(activity, "in_activity", lambda: in_activity)
    monkeypatch.setattr(
        activity,
        "info",
        lambda: SimpleNamespace(workflow_run_id=run_id, workflow_id=str(failure)),
    )

    class Output(BaseModel):
        users: list[dict[str, Any]]
        groups: list[dict[str, Any]]

    class ReadAction:
        def __init__(self, name: str) -> None:
            self.name = name

        async def invoke(self, _ctx: ActionContext, _inputs: Mapping[str, Any]) -> BaseModel:
            calls.append(self.name)
            if self.name == f"directory.list_{failed_read}":
                raise failure
            return Output(users=USERS, groups=GROUPS)

    async def no_secret(_ref: SecretRef) -> Secret:
        raise AssertionError("the stub directory reader must not resolve credentials")

    monkeypatch.setattr(sync_module, "find_action", ReadAction)
    source = _source()
    ctx = ActionContext(secret_resolver=no_secret)
    with caplog.at_level(logging.INFO, logger="urm_worker.sync"):
        if failed_read is None:
            batch = await sync_module.read_directory_snapshot(
                ActionContext(secret_resolver=no_secret), source
            )
            assert batch == build_batch(SOURCE_ID, USERS, GROUPS)
        else:
            with pytest.raises(RuntimeError) as error:
                await sync_module.read_directory_snapshot(ctx, source)
            assert error.value is failure

    assert calls == ["directory.list_users"] + (
        ["directory.list_groups"] if failed_read != "users" else []
    )
    records = [record for record in caplog.records if record.name == "urm_worker.sync"]
    if failed_read is not None:
        assert not records
        return
    assert len(records) == 1
    rendered = JsonFormatter().format(records[0])
    fields = json.loads(rendered)
    assert fields["message"] == "directory snapshot read duration"
    assert fields["users_read_ms"] == pytest.approx(10)
    assert fields["groups_read_ms"] == pytest.approx(20)
    assert fields["batch_build_ms"] == pytest.approx(30)
    assert fields["temporal_run_id"] == (run_id if in_activity else None)
    assert str(failure) not in rendered
    assert source.id not in rendered
    assert source.name not in rendered
    assert "ldap.bind" not in rendered
    assert "uid=alice" not in rendered


def test_batch_maps_directory_entries_onto_the_sync_contract() -> None:
    batch = build_batch(SOURCE_ID, USERS, GROUPS)

    assert batch.source_id == SOURCE_ID
    assert [account.model_dump() for account in batch.accounts] == [
        {
            "external_id": ALICE_ID,
            "locator_dn": USERS[0]["dn"],
            "manager_external_id": None,
            "attributes": {
                "login": "alice",
                "display_name": "Alice",
                "mail": "alice@example.com",
            },
        },
        {
            "external_id": BOB_ID,
            "locator_dn": USERS[1]["dn"],
            "manager_external_id": None,
            "attributes": {"login": "bob"},
        },
    ]
    assert [group.model_dump() for group in batch.groups] == [
        {
            "external_id": GROUP_ID,
            "locator_dn": GROUPS[0]["dn"],
            "attributes": {
                "cn": "admins",
                "object_classes": [],
                "membership_support": "unsupported",
                "members": [
                    "uid=alice,ou=People,dc=example,dc=org",
                    "uid=svc-urm,ou=Services,dc=example,dc=org",
                ],
            },
        }
    ]


def test_account_attributes_carry_the_manager_when_the_catalogue_gave_one() -> None:
    """Руководитель из каталога доезжает до API тем же ключом ``manager``:
    без него напоминания не смогут уйти руководителю."""
    attributes = _account_attributes(
        {
            "login": "alice",
            "display_name": "Alice",
            "email": "alice@example.com",
            "manager": "uid=boss,ou=People,dc=example,dc=org",
        }
    )

    assert attributes["manager"] == "uid=boss,ou=People,dc=example,dc=org"


def test_account_attributes_omit_an_absent_or_blank_manager() -> None:
    """Каталог не отдал руководителя — ключа нет: выдумывать его нельзя."""
    base = {"login": "alice", "display_name": "Alice", "email": "alice@example.com"}

    assert "manager" not in _account_attributes(base)
    assert "manager" not in _account_attributes({**base, "manager": None})
    assert "manager" not in _account_attributes({**base, "manager": ""})


def test_account_attributes_copy_the_observed_account_metrics() -> None:
    """Канонические метрики каталога доезжают до API теми же именами: ноль
    неудачных паролей и ``False`` «смены не требуется» — наблюдения, а не
    отсутствие значения."""
    attributes = _account_attributes(
        {
            "login": "alice",
            "display_name": "Alice",
            "disabled": False,
            "last_login_at": "2024-03-01T10:30:15Z",
            "password_changed_at": "2024-02-01T08:00:00Z",
            "account_expires_at": "2025-01-01T00:00:00Z",
            "locked_at": "2024-03-02T09:00:00Z",
            "bad_password_count": 0,
            "created_at": "2020-01-01T12:00:00Z",
            "changed_at": "2024-03-02T09:00:00Z",
            "password_must_change": False,
        }
    )

    assert attributes == {
        "login": "alice",
        "display_name": "Alice",
        "disabled": False,
        "last_login_at": "2024-03-01T10:30:15Z",
        "password_changed_at": "2024-02-01T08:00:00Z",
        "account_expires_at": "2025-01-01T00:00:00Z",
        "locked_at": "2024-03-02T09:00:00Z",
        "bad_password_count": 0,
        "created_at": "2020-01-01T12:00:00Z",
        "changed_at": "2024-03-02T09:00:00Z",
        "password_must_change": False,
    }


def test_account_attributes_omit_the_account_metrics_the_catalogue_did_not_give() -> None:
    """OpenLDAP не отдаёт метрик AD — ключей нет вовсе, а не ``None``: API и
    отчёт отличают «не наблюдалось» от пустого значения."""
    attributes = _account_attributes(
        {
            "login": "alice",
            "display_name": "Alice",
            "disabled": True,
            "last_login_at": None,
            "password_changed_at": None,
            "account_expires_at": None,
            "locked_at": None,
            "bad_password_count": None,
            "created_at": None,
            "changed_at": None,
            "password_must_change": None,
        }
    )

    assert attributes == {"login": "alice", "display_name": "Alice", "disabled": True}


def test_a_member_outside_the_people_list_is_dropped_instead_of_failing_the_batch() -> None:
    """`svc-urm` лежит в `ou=Services` и людьми не считается (`mail`-фильтр
    провайдера), но остаётся членом группы в каталоге. API отвергает весь
    батч за ссылку, которая не резолвится, — такое членство опускается."""
    batch = build_batch(SOURCE_ID, USERS, GROUPS)

    assert [membership.model_dump() for membership in batch.memberships] == [
        {
            "account_external_id": ALICE_ID,
            "group_external_id": GROUP_ID,
        }
    ]


class _FakeConnection:
    def unbind(self) -> None:
        return None


@pytest.mark.asyncio(loop_scope="session")
async def test_the_batch_always_carries_a_non_empty_display_name(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """OpenLDAP ``inetOrgPerson`` не отдаёт ``displayName`` — только
    ``cn``/``givenName``+``sn``/``uid``, как реальные записи харнесса. До
    исправления ``_list_users`` эта запись давала ``display_name=None``, и
    ``_account_attributes`` тихо опускал ключ — ровно тот дефект, из-за
    которого «Люди» показывали DN. Здесь проверяется весь путь
    каталог → батч, а не только сам плагин.
    """
    config = LdapConfig.model_validate(
        {
            "dialect": "openldap",
            "mode": "ldaps",
            "hosts": ["openldap.urm.test"],
            "base_dn": "ou=People,dc=urm,dc=test",
            "bind_dn": "cn=svc-urm,dc=urm,dc=test",
            "bind_password_ref": "secret-ref:svc-urm",
        }
    )
    dn = "uid=carol,ou=People,dc=urm,dc=test"
    monkeypatch.setattr(ldap_plugin, "_bind_sync", lambda *_a, **_k: _FakeConnection())
    monkeypatch.setattr(
        ldap_plugin,
        "_search_sync",
        lambda *_a, **_k: [
            (dn, {"_external_id": [CAROL_ID], "uid": ["carol"], "mail": ["carol@urm.test"]})
        ],
    )

    users_out = await _list_users(config, "pw", None)
    batch = build_batch(SOURCE_ID, users_out.model_dump()["users"], [])

    assert [account.model_dump() for account in batch.accounts] == [
        {
            "external_id": CAROL_ID,
            "locator_dn": dn,
            "manager_external_id": None,
            "attributes": {
                "login": "carol",
                "display_name": "carol",
                "mail": "carol@urm.test",
                "disabled": False,
            },
        }
    ]


def test_sync_interval_falls_back_to_the_default_when_unset_or_invalid() -> None:
    assert sync_interval(_source()) == DEFAULT_SYNC_INTERVAL
    assert sync_interval(_source(sync_schedule={"every_seconds": 0})) == DEFAULT_SYNC_INTERVAL
    assert sync_interval(_source(sync_schedule={"every_seconds": "часто"})) == DEFAULT_SYNC_INTERVAL
    assert sync_interval(_source(sync_schedule={"every_seconds": 60})) == timedelta(seconds=60)


@activity.defn(name=REPORT_RUN_ACTIVITY)
async def _admitted_run(_report: RunReport) -> None:
    """Стенд допускает запуск: подмена ``POST /internal/runs`` без сети.

    Допуск обязателен для каждого прогона, который ведёт журнал шагов, поэтому
    тесты, которым важен не отчёт, а сама работа, регистрируют эту activity.
    """


@activity.defn(name=REPORT_RUN_STEPS_ACTIVITY)
async def _admitted_run_steps(_report: dict[str, Any]) -> None:
    """Стенд принимает отчёт о шагах: сводки стадий живут в activity."""


@activity.defn(name=LOAD_SOURCE_ACTIVITY)
async def _fake_load_source(source_id: str) -> SourceRecord:
    return _source(id=source_id)


@activity.defn(name=LOAD_SOURCE_ACTIVITY)
async def _fake_load_mail_source(source_id: str) -> SourceRecord:
    return _source(id=source_id, name="mail", kind=MAIL_STALWART)


@activity.defn(name=READ_DIRECTORY_ACTIVITY)
async def _fake_read_directory(request: SourceReadInput) -> SyncBatch:
    assert (request.node_id, request.max_attempts) == (READ_DIRECTORY_ACTIVITY, 3)
    return build_batch(request.source.id, USERS, GROUPS)


@activity.defn(name=PUSH_SNAPSHOT_ACTIVITY)
async def _fake_push_snapshot(batch: SyncBatch) -> SyncResult:
    return SyncResult(
        accounts=len(batch.accounts),
        groups=len(batch.groups),
        memberships=len(batch.memberships),
    )


@activity.defn(name=SYNC_SOURCE_DIRECT_ACTIVITY)
async def _fake_sync_direct(source_id: str) -> SyncResult:
    source = await _fake_load_source(source_id)
    batch = await _fake_read_directory(
        SourceReadInput(source=source, node_id=READ_DIRECTORY_ACTIVITY, max_attempts=3)
    )
    return await _fake_push_snapshot(batch)


@activity.defn(name=LOAD_SOURCE_ACTIVITY)
async def _missing_source(source_id: str) -> SourceRecord:
    message = f"источник {source_id} больше не существует"
    raise LookupError(message)


@pytest.mark.asyncio(loop_scope="session")
async def test_workflow_reads_the_source_then_the_directory_then_pushes(
    temporal_env: WorkflowEnvironment,
) -> None:
    task_queue = f"urm-sync-{uuid.uuid4()}"
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[SyncSource],
        activities=[
            _admitted_run,
            _admitted_run_steps,
            _fake_load_source,
            _fake_read_directory,
            _fake_push_snapshot,
            _fake_sync_direct,
        ],
    ):
        result = await temporal_env.client.execute_workflow(
            SyncSource.run,
            SOURCE_ID,
            id=f"sync-{uuid.uuid4()}",
            task_queue=task_queue,
        )

    assert result == SyncResult(accounts=2, groups=1, memberships=1)


@pytest.mark.asyncio(loop_scope="session")
async def test_missing_ldap_identity_stops_workflow_before_push(
    temporal_env: WorkflowEnvironment, monkeypatch: pytest.MonkeyPatch
) -> None:
    pushed: list[bool] = []
    record = {
        "type": "searchResEntry",
        "dn": "uid=alice,dc=example,dc=org",
        "attributes": {"uid": ["alice"]},
        "raw_attributes": {},
    }

    def connection() -> SimpleNamespace:
        return SimpleNamespace(
            extend=SimpleNamespace(
                standard=SimpleNamespace(paged_search=lambda *_a, **_kw: [record])
            ),
            result={"result": 0},
            unbind=lambda: None,
        )

    monkeypatch.setattr(ldap_plugin, "_bind_sync", lambda *_a, **_kw: connection())
    config = LdapConfig.model_validate(
        {
            "dialect": "openldap",
            "mode": "ldaps",
            "hosts": ["ldap.example.org"],
            "base_dn": "dc=example,dc=org",
            "bind_dn": "cn=service,dc=example,dc=org",
            "bind_password_ref": "ldap.bind",
        }
    )

    class ReadAction:
        async def invoke(self, _ctx: ActionContext, _inputs: Mapping[str, Any]) -> BaseModel:
            return await _list_users(config, "synthetic-password", None)

    async def no_secret(_ref: SecretRef) -> Secret:
        raise AssertionError("the test does not resolve secrets")

    monkeypatch.setattr(sync_module, "find_action", lambda _name: ReadAction())

    @activity.defn(name=READ_DIRECTORY_ACTIVITY)
    async def read_directory(request: SourceReadInput) -> SyncBatch:
        return await sync_module.read_directory_snapshot(
            ActionContext(secret_resolver=no_secret), request.source
        )

    @activity.defn(name=PUSH_SNAPSHOT_ACTIVITY)
    async def push_snapshot(_batch: SyncBatch) -> SyncResult:
        pushed.append(True)
        return SyncResult()

    @activity.defn(name=SYNC_SOURCE_DIRECT_ACTIVITY)
    async def sync_direct(source_id: str) -> SyncResult:
        source = await _fake_load_source(source_id)
        batch = await read_directory(
            SourceReadInput(source=source, node_id=READ_DIRECTORY_ACTIVITY, max_attempts=3)
        )
        return await push_snapshot(batch)

    task_queue = f"urm-sync-no-id-{uuid.uuid4()}"
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[SyncSource],
        activities=[
            _admitted_run,
            _admitted_run_steps,
            _fake_load_source,
            read_directory,
            push_snapshot,
            sync_direct,
        ],
    ):
        with pytest.raises(WorkflowFailureError):
            await temporal_env.client.execute_workflow(
                SyncSource.run,
                SOURCE_ID,
                id=f"sync-no-id-{uuid.uuid4()}",
                task_queue=task_queue,
                execution_timeout=WORKFLOW_EXECUTION_TIMEOUT,
            )
    assert not pushed


@pytest.mark.asyncio(loop_scope="session")
async def test_workflow_dispatches_a_mail_source_to_the_mail_activities(
    temporal_env: WorkflowEnvironment,
) -> None:
    """Почтовый источник читается почтовыми activity, а не каталоговыми:
    каталоговая activity на нём подняла бы ``AssertionError``."""
    called: list[str] = []

    @activity.defn(name=READ_MAILBOXES_ACTIVITY)
    async def read_mailboxes(request: SourceReadInput) -> MailboxBatch:
        source = request.source
        called.append(READ_MAILBOXES_ACTIVITY)
        return MailboxBatch(
            source_id=source.id,
            mailboxes=[
                MailboxRecord(
                    external_id="acc-ada",
                    address="ada.engine@urm.test",
                    enabled=True,
                    used_bytes=0,
                )
            ],
        )

    @activity.defn(name=PUSH_MAILBOXES_ACTIVITY)
    async def push_mailboxes(batch: MailboxBatch) -> SyncResult:
        called.append(PUSH_MAILBOXES_ACTIVITY)
        return SyncResult(mailboxes=len(batch.mailboxes))

    @activity.defn(name=READ_DIRECTORY_ACTIVITY)
    async def read_directory(_request: SourceReadInput) -> SyncBatch:
        message = "a mail source must not read the directory"
        raise AssertionError(message)

    @activity.defn(name=SYNC_SOURCE_DIRECT_ACTIVITY)
    async def sync_direct(source_id: str) -> SyncResult:
        source = await _fake_load_mail_source(source_id)
        if source.kind == MAIL_STALWART:
            batch = await read_mailboxes(
                SourceReadInput(source=source, node_id=READ_MAILBOXES_ACTIVITY, max_attempts=3)
            )
            return await push_mailboxes(batch)
        people = await read_directory(
            SourceReadInput(source=source, node_id=READ_DIRECTORY_ACTIVITY, max_attempts=3)
        )
        return await _fake_push_snapshot(people)

    task_queue = f"urm-sync-mail-{uuid.uuid4()}"
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[SyncSource],
        activities=[
            _admitted_run,
            _admitted_run_steps,
            _fake_load_mail_source,
            read_mailboxes,
            push_mailboxes,
            read_directory,
            sync_direct,
        ],
    ):
        result = await temporal_env.client.execute_workflow(
            SyncSource.run,
            SOURCE_ID,
            id=f"sync-mail-{uuid.uuid4()}",
            task_queue=task_queue,
        )

    assert result == SyncResult(mailboxes=1)
    assert called == [READ_MAILBOXES_ACTIVITY, PUSH_MAILBOXES_ACTIVITY]


@pytest.mark.asyncio(loop_scope="session")
async def test_a_source_deleted_between_runs_fails_the_workflow_instead_of_syncing_nothing(
    temporal_env: WorkflowEnvironment,
) -> None:
    @activity.defn(name=SYNC_SOURCE_DIRECT_ACTIVITY)
    async def missing_direct(source_id: str) -> SyncResult:
        source = await _missing_source(source_id)
        del source
        return SyncResult()

    task_queue = f"urm-sync-missing-{uuid.uuid4()}"
    workflow_id = f"sync-missing-{uuid.uuid4()}"
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[SyncSource],
        activities=[
            _admitted_run,
            _admitted_run_steps,
            _missing_source,
            _fake_read_directory,
            _fake_push_snapshot,
            missing_direct,
        ],
    ):
        with pytest.raises(WorkflowFailureError):
            await temporal_env.client.execute_workflow(
                SyncSource.run,
                SOURCE_ID,
                id=workflow_id,
                task_queue=task_queue,
                execution_timeout=WORKFLOW_EXECUTION_TIMEOUT,
            )


@pytest.mark.asyncio(loop_scope="session")
async def test_activities_refuse_to_run_without_an_internal_token() -> None:
    """Синхронизация без токена — отказ, а не тихий пустой прогон."""
    activities = SyncActivities(config=WorkerConfig(health_listen="127.0.0.1:0"))

    with pytest.raises(RuntimeError, match="URM_INTERNAL_WORKER_TOKEN"):
        await activities.load_source(SOURCE_ID)


class _MailboxesOut(BaseModel):
    """Выход ``mail.list_mailboxes`` ровно в том объёме, который читает
    ``read_mailboxes``: имя ``mailboxes`` и поля ящика."""

    mailboxes: list[dict[str, Any]]


class _FakeActionSpec:
    """Двойник ``ActionSpec``: пишет сырой вход и отдаёт заготовленный выход."""

    def __init__(self, output: BaseModel) -> None:
        self._output = output
        self.raw_inputs: list[Mapping[str, Any]] = []

    async def invoke(self, _ctx: ActionContext, raw_input: Mapping[str, Any]) -> BaseModel:
        self.raw_inputs.append(raw_input)
        return self._output


@pytest.mark.asyncio(loop_scope="session")
async def test_read_mailboxes_maps_the_plugin_result_onto_the_batch(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Плагин отдаёт ящики по своему контракту (``id``), а батч API ждёт
    ``external_id``: идентификатор ящика переносится из ``id``."""
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "token")
    spec = _FakeActionSpec(
        _MailboxesOut(
            mailboxes=[
                {
                    "id": "acc-ada",
                    "address": "ada.engine@urm.test",
                    "enabled": True,
                    "quota_bytes": None,
                    "used_bytes": 0,
                }
            ]
        )
    )
    monkeypatch.setattr(sync_module, "find_action", lambda _name: spec)
    source = _source(kind=MAIL_STALWART)
    activities = SyncActivities(config=WorkerConfig(health_listen="127.0.0.1:0"))

    async def opening(*_args: object, **_kwargs: object) -> JournalStepOpened:
        return JournalStepOpened(
            step_id="fixture-step",
            attempt_id="fixture-attempt",
            next_seq=1,
            next_invocation=1,
            artifact_bytes=0,
        )

    async def close(*_args: object, **_kwargs: object) -> None:
        pass

    monkeypatch.setattr(sync_module, "open_journal_step", opening)
    monkeypatch.setattr(sync_module, "close_journal_attempt", close)
    env = ActivityEnvironment()
    env.info = replace(env.info, workflow_run_id="source-run")
    batch = await env.run(
        activities.read_mailboxes,
        SourceReadInput(source=source, node_id=READ_MAILBOXES_ACTIVITY, max_attempts=3),
    )

    assert batch == MailboxBatch(
        source_id=SOURCE_ID,
        mailboxes=[
            MailboxRecord(
                external_id="acc-ada",
                address="ada.engine@urm.test",
                enabled=True,
                quota_bytes=None,
                used_bytes=0,
            )
        ],
    )
    assert spec.raw_inputs == [{"source": source.config}]


@pytest.mark.asyncio(loop_scope="session")
async def test_push_mailboxes_posts_the_batch_and_returns_the_count(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "token")
    captured: list[dict[str, Any]] = []

    async def fake_sync(batch: dict[str, Any], **_kwargs: object) -> int:
        captured.append(batch)
        return len(batch["mailboxes"])

    monkeypatch.setattr(sync_module, "sync_mailboxes", fake_sync)
    activities = SyncActivities(config=WorkerConfig(health_listen="127.0.0.1:0"))
    batch = MailboxBatch(
        source_id=SOURCE_ID,
        mailboxes=[
            MailboxRecord(external_id="acc-ada", address="ada.engine@urm.test", enabled=True),
            MailboxRecord(external_id="acc-bram", address="bram.compiler@urm.test", enabled=True),
        ],
    )

    result = await activities.push_mailboxes(batch)

    assert result == SyncResult(mailboxes=2)
    assert captured == [batch.model_dump()]


def test_schedule_id_is_derived_from_the_source_id() -> None:
    assert schedule_id(SOURCE_ID) == f"urm-sync-source-{SOURCE_ID}"
    assert SYNC_SOURCE_WORKFLOW == "urm.sync-source"


class _FakeScheduleHandle:
    def __init__(self, schedule_id_: str, deleted: list[str]) -> None:
        self._id = schedule_id_
        self._deleted = deleted

    async def delete(self) -> None:
        self._deleted.append(self._id)


class _FakeDescription:
    def __init__(self, schedule_id_: str) -> None:
        self.id = schedule_id_


class _FakeClient:
    """Клиент Temporal ровно в том объёме, который трогает сверка расписаний.

    Настоящий сервер здесь не годится: time-skipping test server не реализует
    ``CreateSchedule`` (``RPCError: … is unimplemented``), а живые расписания
    проверяются на стенде. Здесь проверяется решение сверки — что завести и
    что удалить, — а не транспорт.
    """

    def __init__(self, existing: list[str]) -> None:
        self.existing = list(existing)
        self.created: dict[str, Schedule] = {}
        self.deleted: list[str] = []

    async def list_schedules(self) -> AsyncIterator[_FakeDescription]:
        async def iterate() -> AsyncIterator[_FakeDescription]:
            for schedule_id_ in self.existing:
                yield _FakeDescription(schedule_id_)

        return iterate()

    def get_schedule_handle(self, schedule_id_: str) -> _FakeScheduleHandle:
        return _FakeScheduleHandle(schedule_id_, self.deleted)

    async def create_schedule(
        self, schedule_id_: str, schedule: Schedule, **_kwargs: object
    ) -> None:
        self.created[schedule_id_] = schedule


@pytest.mark.asyncio(loop_scope="session")
async def test_reconcile_creates_missing_schedules_and_removes_orphans(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Расписание источника, которого больше нет, удаляется: иначе удалённый
    источник продолжал бы синхронизироваться вечно. Почтовый источник Stalwart
    синхронизируется так же, как каталоговый, и тоже получает расписание."""
    live_id = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa"
    mail_id = "cccccccc-3333-4333-8333-cccccccccccc"
    orphan_id = "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb"
    realm_id = "dddddddd-4444-4444-8444-dddddddddddd"
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "token")
    config = WorkerConfig(health_listen="127.0.0.1:0")

    async def only_live(**_kwargs: object) -> list[SourceRecord]:
        return [
            _source(id=live_id, name="ldap", sync_schedule={"every_seconds": 300}),
            _source(id=mail_id, name="mail", kind=MAIL_STALWART),
            _source(id=realm_id, kind=IDP_KEYCLOAK, config={"sync_memberships": True}),
            _source(id=orphan_id, kind=IDP_KEYCLOAK, config={}),
        ]

    monkeypatch.setattr(sync_module, "list_sources", only_live)
    client = _FakeClient([schedule_id(orphan_id)])

    wanted = await reconcile_schedules(cast("Client", client), config)

    assert wanted == {schedule_id(live_id), schedule_id(mail_id), schedule_id(realm_id)}
    assert client.deleted == [schedule_id(orphan_id)]
    assert set(client.created) == wanted
    interval = client.created[schedule_id(live_id)].spec.intervals[0].every
    assert interval == timedelta(seconds=300)
    mail_interval = client.created[schedule_id(mail_id)].spec.intervals[0].every
    assert mail_interval == DEFAULT_SYNC_INTERVAL


@pytest.mark.asyncio(loop_scope="session")
async def test_reconcile_without_an_internal_token_touches_no_schedules() -> None:
    client = _FakeClient([])

    assert (
        await reconcile_schedules(cast("Client", client), WorkerConfig(health_listen="127.0.0.1:0"))
        == set()
    )
    assert client.created == {}
    assert client.deleted == []


@pytest.mark.asyncio(loop_scope="session")
async def test_a_schedule_created_by_another_replica_is_not_a_startup_failure(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Две реплики воркера считают недостающие расписания до того, как первая
    запишет своё. ``ScheduleAlreadyRunningError`` не наследует ``RPCError``,
    поэтому мимо перехвата в runner'е она уронила бы процесс."""
    live_id = "dddddddd-4444-4444-8444-dddddddddddd"
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "token")
    config = WorkerConfig(health_listen="127.0.0.1:0")

    async def only_live(**_kwargs: object) -> list[SourceRecord]:
        return [_source(id=live_id, name="ldap")]

    monkeypatch.setattr(sync_module, "list_sources", only_live)
    client = _FakeClient([])

    async def already_running(*_args: object, **_kwargs: object) -> None:
        raise ScheduleAlreadyRunningError

    monkeypatch.setattr(client, "create_schedule", already_running)

    assert await reconcile_schedules(cast("Client", client), config) == {schedule_id(live_id)}


@pytest.mark.asyncio(loop_scope="session")
async def test_a_real_workflow_reports_running_then_succeeded(
    temporal_env: WorkflowEnvironment,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Настоящий ``SyncSource`` на time-skipping сервере отчитывается о
    запуске: в начале прогона уходит ``running``, в конце — ``succeeded``, оба
    с ``workflow_type == "urm.sync-source"``. Сеть отчёта подменена, activity —
    боевая, поэтому проверяется весь путь воркфлоу → activity → клиент."""
    reports: list[RunReport] = []

    async def capture(report: RunReport, **_kwargs: object) -> None:
        reports.append(report)

    monkeypatch.setattr(run_reporting_module, "report_run", capture)
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "token")
    reporting = RunReportingActivities(config=WorkerConfig(health_listen="127.0.0.1:0"))
    task_queue = f"urm-sync-report-{uuid.uuid4()}"
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[SyncSource],
        activities=[
            _fake_load_source,
            _fake_read_directory,
            _fake_push_snapshot,
            _fake_sync_direct,
            reporting.report_run,
        ],
    ):
        await temporal_env.client.execute_workflow(
            SyncSource.run,
            SOURCE_ID,
            id=f"sync-report-{uuid.uuid4()}",
            task_queue=task_queue,
        )

    assert [report.status for report in reports] == ["running", "succeeded"]
    assert {report.workflow_type for report in reports} == {"urm.sync-source"}
    assert reports[0].temporal_run_id == reports[1].temporal_run_id
    assert reports[1].finished_at is not None


@pytest.mark.asyncio(loop_scope="session")
async def test_a_lost_run_admission_fails_the_run_before_any_step(
    temporal_env: WorkflowEnvironment,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Потерянный допуск — ошибка допуска, а не 404 на открытии журнала.

    Строку ``run`` создаёт первый отчёт; без неё ``journal/open`` каждого шага
    отвечает ``404``. Поэтому сбой первого отчёта обязан остановить прогон до
    чтения каталога и до отправки среза, назвав причину.
    """

    reports: list[RunReport] = []

    async def unavailable(report: RunReport, **_kwargs: object) -> None:
        reports.append(report)
        if report.status == "running":
            message = "internal API is down"
            raise RuntimeError(message)

    monkeypatch.setattr(run_reporting_module, "report_run", unavailable)
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "token")
    reporting = RunReportingActivities(config=WorkerConfig(health_listen="127.0.0.1:0"))
    calls: list[str] = []

    @activity.defn(name=READ_DIRECTORY_ACTIVITY)
    async def read_directory(_request: SourceReadInput) -> SyncBatch:
        calls.append(READ_DIRECTORY_ACTIVITY)
        return build_batch(SOURCE_ID, USERS, GROUPS)

    @activity.defn(name=PUSH_SNAPSHOT_ACTIVITY)
    async def push_snapshot(_batch: SyncBatch) -> SyncResult:
        calls.append(PUSH_SNAPSHOT_ACTIVITY)
        return SyncResult()

    task_queue = f"urm-sync-admission-{uuid.uuid4()}"
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[SyncSource],
        activities=[
            _fake_load_source,
            read_directory,
            push_snapshot,
            reporting.report_run,
            _admitted_run_steps,
        ],
    ):
        with pytest.raises(WorkflowFailureError) as failure:
            await temporal_env.client.execute_workflow(
                SyncSource.run,
                SOURCE_ID,
                id=f"sync-admission-{uuid.uuid4()}",
                task_queue=task_queue,
                execution_timeout=WORKFLOW_EXECUTION_TIMEOUT,
            )
    assert calls == []
    cause = failure.value.cause
    assert isinstance(cause, ApplicationError)
    assert cause.type == "RunAdmissionUnavailable"
    # The row may already exist (committed report, lost acknowledgement): the
    # terminal failed report is attempted even though admission never returned.
    assert [report.status for report in reports if report.status != "running"] == ["failed"]
    assert reports[-1].error is not None


@pytest.mark.asyncio(loop_scope="session")
async def test_a_failed_directory_read_never_pushes_an_empty_replacement(
    temporal_env: WorkflowEnvironment,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Сбой чтения каталога не превращается в пустой срез.

    Провайдер поднимает ошибку кода результата LDAP вместо пустого списка; здесь
    проверяется вторая половина: воркфлоу падает до отправки, поэтому API не
    получает пустой батч, который пометил бы весь реестр отсутствующим.
    """
    reports: list[RunReport] = []

    async def capture(report: RunReport, **_kwargs: object) -> None:
        reports.append(report)

    monkeypatch.setattr(run_reporting_module, "report_run", capture)
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "token")
    reporting = RunReportingActivities(config=WorkerConfig(health_listen="127.0.0.1:0"))
    pushed: list[SyncBatch] = []

    @activity.defn(name=READ_DIRECTORY_ACTIVITY)
    async def read_directory(_request: SourceReadInput) -> SyncBatch:
        message = "LDAP-поиск завершился ошибкой sizeLimitExceeded (код 4)"
        raise ConnectionError(message)

    @activity.defn(name=PUSH_SNAPSHOT_ACTIVITY)
    async def push_snapshot(batch: SyncBatch) -> SyncResult:
        pushed.append(batch)
        return SyncResult()

    @activity.defn(name=SYNC_SOURCE_DIRECT_ACTIVITY)
    async def sync_direct(source_id: str) -> SyncResult:
        source = await _fake_load_source(source_id)
        batch = await read_directory(
            SourceReadInput(source=source, node_id=READ_DIRECTORY_ACTIVITY, max_attempts=3)
        )
        return await push_snapshot(batch)

    task_queue = f"urm-sync-empty-{uuid.uuid4()}"
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[SyncSource],
        activities=[
            _fake_load_source,
            read_directory,
            push_snapshot,
            sync_direct,
            reporting.report_run,
            _admitted_run_steps,
        ],
    ):
        with pytest.raises(WorkflowFailureError):
            await temporal_env.client.execute_workflow(
                SyncSource.run,
                SOURCE_ID,
                id=f"sync-empty-{uuid.uuid4()}",
                task_queue=task_queue,
                execution_timeout=WORKFLOW_EXECUTION_TIMEOUT,
            )
    assert pushed == [], "a failed read must not reach the snapshot endpoint"
    assert [report.status for report in reports] == ["running", "failed"]
    assert reports[1].finished_at is not None


#: Имя activity шагов, зарегистрированной тестом. Строкой, а не константой из
#: ``run_contract``: тест до реализации фичи не должен падать на импорте, а
#: обязан упасть на пустом списке пойманных отчётов.
RUN_STEP_REPORT_ACTIVITY = "urm.report-run-steps"


@pytest.mark.asyncio(loop_scope="session")
async def test_workflow_reports_only_stages_not_owned_by_the_read_activity(
    temporal_env: WorkflowEnvironment,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Workflow summaries must not race the source-read activity's journal."""
    captured: list[dict[str, Any]] = []

    async def capture_run(report: RunReport, **_kwargs: object) -> None:
        del report  # сам запуск здесь не важен, важен его шаг

    monkeypatch.setattr(run_reporting_module, "report_run", capture_run)
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "token")
    reporting = RunReportingActivities(config=WorkerConfig(health_listen="127.0.0.1:0"))

    @activity.defn(name=RUN_STEP_REPORT_ACTIVITY)
    async def capture_steps(report: dict[str, Any]) -> None:
        captured.append(report)

    task_queue = f"urm-sync-steps-{uuid.uuid4()}"
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[SyncSource],
        activities=[
            _fake_load_source,
            _fake_read_directory,
            _fake_push_snapshot,
            _fake_sync_direct,
            reporting.report_run,
            capture_steps,
        ],
    ):
        await temporal_env.client.execute_workflow(
            SyncSource.run,
            SOURCE_ID,
            id=f"sync-steps-{uuid.uuid4()}",
            task_queue=task_queue,
        )

    assert captured, "a run must report its steps"
    names = [step["name"] for step in captured[-1]["steps"]]
    assert names == [SYNC_SOURCE_DIRECT_ACTIVITY]
    assert [step["status"] for step in captured[-1]["steps"]] == ["succeeded"]
    assert captured[-1]["steps"][0]["detail"] == "accounts=2, groups=1, memberships=1, mailboxes=0"
    assert captured[-1]["steps"][0]["finished_at"] is not None


@pytest.mark.asyncio(loop_scope="session")
async def test_a_failed_step_report_does_not_fail_the_workflow(
    temporal_env: WorkflowEnvironment,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """API отчёта о шагах недоступен — шаги теряются, но прогон завершается
    успешно: отчёт остаётся телеметрией, а не шагом синхронизации."""
    called = False

    async def capture_run(report: RunReport, **_kwargs: object) -> None:
        del report

    monkeypatch.setattr(run_reporting_module, "report_run", capture_run)
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "token")
    reporting = RunReportingActivities(config=WorkerConfig(health_listen="127.0.0.1:0"))

    @activity.defn(name=RUN_STEP_REPORT_ACTIVITY)
    async def failing_steps(_report: dict[str, Any]) -> None:
        nonlocal called
        called = True
        message = "step report is down"
        raise RuntimeError(message)

    task_queue = f"urm-sync-steps-down-{uuid.uuid4()}"
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[SyncSource],
        activities=[
            _fake_load_source,
            _fake_read_directory,
            _fake_push_snapshot,
            _fake_sync_direct,
            reporting.report_run,
            failing_steps,
        ],
    ):
        result = await temporal_env.client.execute_workflow(
            SyncSource.run,
            SOURCE_ID,
            id=f"sync-steps-down-{uuid.uuid4()}",
            task_queue=task_queue,
        )

    assert result == SyncResult(accounts=2, groups=1, memberships=1)
    assert called is True, "the workflow must have tried to report a step"


def test_batch_projects_the_group_membership_model_into_attributes() -> None:
    """POSIX-группа: провенанс ``membership_support`` и наблюдения ``memberUid``
    (с первичностью) едут в ``directory_group.attributes`` — без миграции и без
    второго источника истины. Разрешённые uid уже дали DN в ``memberships``."""
    groups = [
        {
            "external_id": GROUP_ID,
            "dn": "cn=everybody,ou=Group,dc=example,dc=org",
            "name": "everybody",
            "object_classes": ["top", "posixGroup"],
            "membership_support": "posix_member_uid",
            "member_dns": ["uid=alice,ou=People,dc=example,dc=org"],
            "posix_members": [
                {
                    "uid": "alice",
                    "primary": True,
                    "secondary": False,
                    "gid_number": "1000",
                    "dn": USERS[0]["dn"],
                },
                {
                    "uid": "ghost",
                    "primary": False,
                    "secondary": True,
                    "gid_number": "2001",
                    "dn": None,
                },
            ],
            "unsupported_member_uids": ["ghost"],
        }
    ]

    batch = build_batch(SOURCE_ID, USERS, groups)

    attributes = batch.groups[0].attributes
    assert attributes["cn"] == "everybody"
    assert attributes["membership_support"] == "posix_member_uid"
    assert attributes["members"] == ["uid=alice,ou=People,dc=example,dc=org"]
    assert attributes["posix_members"] == [
        {
            "uid": "alice",
            "primary": True,
            "secondary": False,
            "gid_number": "1000",
            "dn": USERS[0]["dn"],
        },
        {"uid": "ghost", "primary": False, "secondary": True, "gid_number": "2001"},
    ]
    assert attributes["unsupported_member_uids"] == ["ghost"]
    assert attributes["object_classes"] == ["top", "posixGroup"]


def test_batch_canonicalizes_dn_case_and_dedupes_observed_pairs() -> None:
    dn = USERS[0]["dn"]
    group = {
        "external_id": GROUP_ID,
        "dn": "cn=posix,dc=example,dc=org",
        "name": "posix",
        "member_dns": [dn.upper(), dn],
    }
    batch = build_batch(SOURCE_ID, USERS, [group])
    assert [item.model_dump() for item in batch.memberships] == [
        {"account_external_id": ALICE_ID, "group_external_id": GROUP_ID}
    ]


def test_batch_rejects_ambiguous_account_dns() -> None:
    users = [*USERS, {**USERS[0], "dn": USERS[0]["dn"].upper()}]
    with pytest.raises(ValueError, match="duplicate account DNs"):
        build_batch(SOURCE_ID, users, GROUPS)


def test_batch_membership_support_defaults_to_unsupported_without_a_model() -> None:
    """Группа без явной модели (старый/чужой ответ) не выдаёт writable-класс
    по умолчанию: поддержка остаётся ``unsupported``, запись запрещена."""
    groups = [{"external_id": GROUP_ID, "dn": "cn=x,dc=example,dc=org", "name": "x"}]

    attributes = build_batch(SOURCE_ID, USERS, groups).groups[0].attributes

    assert attributes["membership_support"] == "unsupported"

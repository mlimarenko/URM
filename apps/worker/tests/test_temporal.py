"""Воркер над реальным Temporal (time-skipping test server из conftest).

Проверяется то, что раньше было заглушкой: воркфлоу из ``WORKFLOWS``
зарегистрированы на очереди ``config.task_queue``, ``main()`` обслуживает её
до сигнала остановки, а недоступный Temporal — отказ запуска, не деградация.
"""

from __future__ import annotations

import asyncio
import inspect
import logging
import uuid
from datetime import timedelta
from functools import partial

import httpx
import pytest
from temporalio import activity, workflow
from temporalio.client import WorkflowFailureError
from temporalio.common import RetryPolicy
from temporalio.testing import WorkflowEnvironment
from temporalio.worker import Worker

from urm_worker.config import WorkerConfig
from urm_worker.grant_contract import (
    APPLY_PENDING_GRANTS_ACTIVITY,
    PREPARE_GRANT_NOTICES_ACTIVITY,
    REMOVE_REVOKED_MEMBERSHIPS_ACTIVITY,
    REVOKE_EXPIRED_GRANTS_ACTIVITY,
    GrantNoticePreparationResult,
)
from urm_worker.grant_lifecycle import GrantLifecycleActivities
from urm_worker.internal_api import prepare_grant_notices
from urm_worker.people_contract import (
    APPLY_PENDING_PEOPLE_CREATES_ACTIVITY,
)
from urm_worker.person_offboarding_contract import (
    APPLY_PENDING_OFFBOARDINGS_ACTIVITY,
    CHECK_OFFBOARDING_ACCESS_ACTIVITY,
    DISABLE_OFFBOARDING_MAILBOXES_ACTIVITY,
    LIST_PENDING_OFFBOARDINGS_ACTIVITY,
    MARK_OFFBOARDING_STARTED_ACTIVITY,
    REPORT_OFFBOARDING_RESULT_ACTIVITY,
)
from urm_worker.runner import main
from urm_worker.temporal import DATA_CONVERTER, activities, build_worker, workflow_worker
from urm_worker.workflows import AccessExpiryTimer

WORKFLOW_TIMEOUT_SECONDS = 20

#: Предел ожидания готовности ``main()``, а не обслуживания очереди. На
#: загруженном runner'е синхронное создание SDK-воркера занимает десятки секунд;
#: этот бюджет отделён от ``WORKFLOW_TIMEOUT_SECONDS``, чтобы старт процесса не
#: отменял RPC, который проверяет уже готовый воркер.
WORKER_STARTUP_TIMEOUT_SECONDS = 60


async def _wait_for_worker_started(
    process: asyncio.Task[None],
    caplog: pytest.LogCaptureFixture,
    task_queue: str,
) -> None:
    """Дождаться, пока ``main()`` создаст воркер, прежде чем мерить очередь.

    ``main()`` строит SDK-воркер синхронно на том же событийном цикле, что и
    проверка. Пока это создание идёт, цикл не обрабатывает ответ
    ``start_workflow_execution``, поэтому прежний общий бюджет 20 с отменял RPC
    на загруженном CI, хотя продукт исправен. Ждём существующий лог старта
    воркера: он пишется сразу после создания воркера, до начала обслуживания.
    """
    loop = asyncio.get_running_loop()
    deadline = loop.time() + WORKER_STARTUP_TIMEOUT_SECONDS
    while loop.time() < deadline:
        if process.done():
            process.result()
            return
        for record in caplog.records:
            if (
                record.name == "urm_worker.temporal"
                and record.getMessage() == "temporal worker started"
                and getattr(record, "task_queue", None) == task_queue
            ):
                return
        await asyncio.sleep(0.05)
    raise AssertionError("main() did not start the Temporal worker")


#: Имена activities, которые планирует ``PeopleCreate.run`` и его шаги. Набор
#: собран из констант контракта, а не из списка в ``temporal.py``.
_PEOPLE_CREATE_ACTIVITY_NAMES = {
    APPLY_PENDING_PEOPLE_CREATES_ACTIVITY,
}

#: Имена activities, которые планирует ``PersonOffboarding.run``,
#: ``DrainPersonOffboarding.run`` и их шаги. Набор собран из констант
#: контракта, а не из списка в ``temporal.py``.
_OFFBOARDING_ACTIVITY_NAMES = {
    APPLY_PENDING_OFFBOARDINGS_ACTIVITY,
    DISABLE_OFFBOARDING_MAILBOXES_ACTIVITY,
    LIST_PENDING_OFFBOARDINGS_ACTIVITY,
    MARK_OFFBOARDING_STARTED_ACTIVITY,
    REPORT_OFFBOARDING_RESULT_ACTIVITY,
    CHECK_OFFBOARDING_ACCESS_ACTIVITY,
}


def _config(env: WorkflowEnvironment, task_queue: str) -> WorkerConfig:
    return WorkerConfig(
        temporal_address=env.client.service_client.config.target_host,
        temporal_namespace=env.client.namespace,
        task_queue=task_queue,
        health_listen="127.0.0.1:0",
    )


def _registered_activity_names(config: WorkerConfig) -> set[str]:
    """Имена, под которыми ``activities(config)`` отдаёт activities воркеру."""
    names: set[str] = set()
    for function in activities(config):
        definition = activity._Definition.must_from_callable(function)
        if definition.name is not None:
            names.add(definition.name)
    return names


def test_every_lifecycle_activity_is_registered_on_the_worker() -> None:
    """Класс дефекта: activity, которую планирует воркфлоу и не обслуживает
    воркер, роняет прогон первым workflow task'ом с «activity type not
    registered». Проверяются все имена жизненного цикла сразу, а не только три
    однажды забытых."""
    registered = _registered_activity_names(WorkerConfig(health_listen="127.0.0.1:0"))

    expected = {
        definition.name
        for _, function in inspect.getmembers(GrantLifecycleActivities, inspect.isfunction)
        if (definition := activity._Definition.from_callable(function)) is not None
        and definition.name is not None
    }
    missing = expected - registered

    assert expected == {
        APPLY_PENDING_GRANTS_ACTIVITY,
        PREPARE_GRANT_NOTICES_ACTIVITY,
        REVOKE_EXPIRED_GRANTS_ACTIVITY,
        REMOVE_REVOKED_MEMBERSHIPS_ACTIVITY,
    }
    assert registered >= expected, f"activities не зарегистрированы: {sorted(missing)}"


@workflow.defn(sandboxed=False)
class _NoticePreparationProbe:
    @workflow.run
    async def run(self) -> GrantNoticePreparationResult:
        result: GrantNoticePreparationResult = await workflow.execute_activity(
            PREPARE_GRANT_NOTICES_ACTIVITY,
            result_type=GrantNoticePreparationResult,
            start_to_close_timeout=timedelta(seconds=5),
            retry_policy=RetryPolicy(maximum_attempts=1),
        )
        return result


@pytest.mark.asyncio(loop_scope="session")
async def test_registered_notice_preparation_keeps_data_out_of_history(
    temporal_env: WorkflowEnvironment,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    calls: list[str] = []

    async def prepare(*, api_url: str, internal_token: str) -> GrantNoticePreparationResult:
        assert internal_token
        calls.append(api_url)
        return GrantNoticePreparationResult(queued=3, skipped=2)

    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "private-token-canary")
    monkeypatch.setattr("urm_worker.grant_lifecycle.prepare_grant_notices", prepare)
    task_queue = f"notice-preparation-{uuid.uuid4()}"
    config = _config(temporal_env, task_queue)
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[_NoticePreparationProbe],
        activities=list(activities(config)),
    ):
        handle = await temporal_env.client.start_workflow(
            _NoticePreparationProbe.run,
            id=f"notice-preparation-{uuid.uuid4()}",
            task_queue=task_queue,
        )
        result = await asyncio.wait_for(handle.result(), timeout=WORKFLOW_TIMEOUT_SECONDS)
        history = await handle.fetch_history()
    assert result == GrantNoticePreparationResult(queued=3, skipped=2)
    assert calls == ["http://api:8080/"]
    encoded = history.to_json()
    assert "private-token-canary" not in encoded
    assert "http://api:8080" not in encoded
    # Temporal payloads are base64 in JSON: inspect decoded payloads, not only
    # plaintext searches that would miss addresses or tokens in arguments.
    completed_payloads: list[object] = []
    for event in history.events:
        if event.HasField("activity_task_scheduled_event_attributes"):
            assert not event.activity_task_scheduled_event_attributes.input.payloads
        if event.HasField("activity_task_completed_event_attributes"):
            completed_payloads.extend(
                DATA_CONVERTER.payload_converter.from_payloads(
                    list(event.activity_task_completed_event_attributes.result.payloads)
                )
            )
    assert completed_payloads == [{"queued": 3, "skipped": 2}]


@pytest.mark.asyncio(loop_scope="session")
async def test_preparation_failure_history_does_not_contain_api_payload(
    temporal_env: WorkflowEnvironment,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200,
            json={
                "queued": "private-response-canary",
                "skipped": 0,
                "body": "private-body-canary",
                "mail": "private-address-canary",
            },
        )

    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "private-token-canary")
    monkeypatch.setattr(
        "urm_worker.grant_lifecycle.prepare_grant_notices",
        partial(prepare_grant_notices, transport=httpx.MockTransport(handler)),
    )
    task_queue = f"notice-preparation-failure-{uuid.uuid4()}"
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[_NoticePreparationProbe],
        activities=list(activities(_config(temporal_env, task_queue))),
    ):
        handle = await temporal_env.client.start_workflow(
            _NoticePreparationProbe.run,
            id=f"notice-preparation-failure-{uuid.uuid4()}",
            task_queue=task_queue,
        )
        with pytest.raises(WorkflowFailureError):
            await handle.result()
        history = await handle.fetch_history()
    assert "failed to prepare grant notices" in history.to_json()
    assert "canary" not in history.to_json()


def test_every_people_create_activity_is_registered_on_the_worker() -> None:
    """Тот же класс дефекта для создания учёток: activity, которую планирует
    воркфлоу и не обслуживает воркер, роняет прогон первым workflow task'ом."""
    registered = _registered_activity_names(WorkerConfig(health_listen="127.0.0.1:0"))

    missing = _PEOPLE_CREATE_ACTIVITY_NAMES - registered

    assert registered >= _PEOPLE_CREATE_ACTIVITY_NAMES, (
        f"activities не зарегистрированы: {sorted(missing)}"
    )


def test_every_offboarding_activity_is_registered_on_the_worker() -> None:
    """Тот же класс дефекта для отключения человека: activity, которую
    планирует воркфлоу и не обслуживает воркер, роняет прогон первым workflow
    task'ом."""
    registered = _registered_activity_names(WorkerConfig(health_listen="127.0.0.1:0"))

    missing = _OFFBOARDING_ACTIVITY_NAMES - registered

    assert registered >= _OFFBOARDING_ACTIVITY_NAMES, (
        f"activities не зарегистрированы: {sorted(missing)}"
    )


@pytest.mark.asyncio(loop_scope="session")
async def test_build_worker_registers_the_workflows_on_the_configured_queue(
    temporal_timer_env: WorkflowEnvironment,
) -> None:
    """Собственный сервер: пропуск времени не зависит от чужих очередей."""
    task_queue = f"urm-build-{uuid.uuid4()}"
    config = _config(temporal_timer_env, task_queue)

    async with build_worker(temporal_timer_env.client, config):
        # Таймаут — чтобы воркер, слушающий не ту очередь, был красным тестом,
        # а не вечным ожиданием. Таймер немедленный: здесь проверяется
        # обслуживание очереди, а не пропуск времени.
        elapsed = await asyncio.wait_for(
            temporal_timer_env.client.execute_workflow(
                AccessExpiryTimer.run,
                timedelta(),
                id=f"build-worker-{uuid.uuid4()}",
                task_queue=task_queue,
            ),
            timeout=WORKFLOW_TIMEOUT_SECONDS,
        )

    assert elapsed >= timedelta()


@pytest.mark.asyncio(loop_scope="session")
async def test_main_serves_the_task_queue_until_stopped(
    temporal_timer_env: WorkflowEnvironment,
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Полный путь процесса: ``main()`` сам подключается по адресу из конфигурации.

    Собственный сервер из ``temporal_timer_env``: он не зависит от чужих
    очередей. Таймер немедленный — проверяется обслуживание очереди и остановка
    ``main()``, а не пропуск времени.
    """
    task_queue = f"urm-main-{uuid.uuid4()}"
    stop = asyncio.Event()
    caplog.set_level(logging.INFO)
    # Клиент тестовой среды не должен перематывать время: здесь проверяется
    # очередь воркера, подключенного через main(), а не работа таймера.
    with temporal_timer_env.auto_time_skipping_disabled():
        process = asyncio.create_task(main(_config(temporal_timer_env, task_queue), stop=stop))
        try:
            # Старт процесса не измеряем: пока main() синхронно строит воркер,
            # цикл не обрабатывает ответ RPC, и общий бюджет отменял бы
            # start_workflow_execution. Он ждёт обслуживание, а не старт.
            await _wait_for_worker_started(process, caplog, task_queue)
            elapsed = await asyncio.wait_for(
                # Явный предел RPC: без него SDK повторяет retryable-ответ
                # бесконечно, и падение выглядит как пустое ожидание вместо
                # статуса. Таймаут теста остаётся прежним.
                temporal_timer_env.client.execute_workflow(
                    AccessExpiryTimer.run,
                    timedelta(),
                    id=f"main-{uuid.uuid4()}",
                    task_queue=task_queue,
                    rpc_timeout=timedelta(seconds=WORKFLOW_TIMEOUT_SECONDS),
                ),
                timeout=WORKFLOW_TIMEOUT_SECONDS,
            )
        finally:
            stop.set()
            await asyncio.wait_for(process, timeout=WORKFLOW_TIMEOUT_SECONDS)

    assert elapsed >= timedelta()


@pytest.mark.asyncio(loop_scope="session")
async def test_unreachable_temporal_is_a_startup_failure() -> None:
    config = WorkerConfig(temporal_address="127.0.0.1:1", health_listen="127.0.0.1:0")

    async def start() -> None:
        async with workflow_worker(config):
            pytest.fail("воркер не должен стартовать без Temporal")

    with pytest.raises(RuntimeError):
        await start()

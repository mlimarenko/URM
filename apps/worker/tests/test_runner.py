from __future__ import annotations

import asyncio
import json
import logging
import urllib.request
from collections.abc import AsyncIterator, Iterator
from contextlib import asynccontextmanager
from http import HTTPStatus
from unittest.mock import AsyncMock, patch

import pytest

from urm_worker.config import WorkerConfig
from urm_worker.internal_api import (
    CatalogSyncError,
    CatalogSyncItem,
    CatalogSyncSummary,
    ManifestRegistrationError,
    RegistrationSummary,
)
from urm_worker.plugins import Manifest
from urm_worker.runner import _register_plugin_manifest, main


def _config() -> WorkerConfig:
    return WorkerConfig(health_listen="127.0.0.1:0", log_level="debug")


class _StubScheduleHandle:
    async def delete(self) -> None:
        return None


class _StubClient:
    """Temporal-клиент ровно в том объёме, который трогает старт: завести
    расписание и удалить устаревшее."""

    async def create_schedule(self, *_args: object, **_kwargs: object) -> None:
        return None

    def get_schedule_handle(self, _schedule_id: str) -> _StubScheduleHandle:
        return _StubScheduleHandle()


@pytest.fixture(autouse=True)
def _no_temporal() -> Iterator[None]:
    """Тесты этого модуля — про жизненный цикл процесса вокруг Temporal-воркера,
    не про сам Temporal (он в ``test_temporal.py`` над test server); подключение
    подменяется пустым контекстом, чтобы ``main()`` не ходил в сеть."""

    @asynccontextmanager
    async def no_worker(config: WorkerConfig) -> AsyncIterator[_StubClient]:
        del config
        yield _StubClient()

    with (
        patch("urm_worker.runner.workflow_worker_pools", no_worker),
        patch("urm_worker.runner._MANIFEST_RETRY_DELAYS", ()),
    ):
        yield


def test_main_serves_health_until_stopped(caplog: pytest.LogCaptureFixture) -> None:
    probe: dict[str, object] = {}

    async def scenario() -> None:
        stop = asyncio.Event()
        worker = asyncio.create_task(main(_config(), stop=stop))
        port = await _wait_for_port(caplog)
        with urllib.request.urlopen(f"http://127.0.0.1:{port}/healthz", timeout=5) as response:
            probe["status"] = int(response.status)
            probe["body"] = json.loads(response.read())
        stop.set()
        await asyncio.wait_for(worker, timeout=5)

    with caplog.at_level(logging.DEBUG):
        asyncio.run(scenario())

    assert probe["status"] == HTTPStatus.OK
    assert probe["body"] == {"status": "ok"}
    assert "worker stopped" in caplog.text


async def _wait_for_port(caplog: pytest.LogCaptureFixture) -> int:
    for _ in range(100):
        for record in caplog.records:
            port = getattr(record, "health_port", None)
            if isinstance(port, int):
                return port
        await asyncio.sleep(0.01)
    message = "health server did not report its port"
    raise AssertionError(message)


def test_temporal_worker_is_held_open_around_registration_and_shutdown(
    caplog: pytest.LogCaptureFixture,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Порядок жизненного цикла: воркер поднят до регистрации манифеста
    и остановлен после сигнала, но до остановки health-сервера."""
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "test-token")
    events: list[str] = []

    @asynccontextmanager
    async def fake_worker(config: WorkerConfig) -> AsyncIterator[_StubClient]:
        events.append(f"worker up {config.task_queue}")
        yield _StubClient()
        events.append("worker down")

    async def fake_registration(*args: object, **kwargs: object) -> RegistrationSummary:
        del args, kwargs
        events.append("manifest registered")
        return RegistrationSummary(providers=0, actions=0)

    async def fake_catalog_sync(*args: object, **kwargs: object) -> CatalogSyncSummary:
        del args, kwargs
        events.append("catalog synced")
        return CatalogSyncSummary(items=[])

    async def scenario() -> None:
        stop = asyncio.Event()
        stop.set()
        with (
            patch("urm_worker.runner.workflow_worker_pools", fake_worker),
            patch("urm_worker.runner.register_manifest", fake_registration),
            patch("urm_worker.runner.sync_catalog", fake_catalog_sync),
        ):
            await main(_config(), stop=stop)

    with caplog.at_level(logging.INFO):
        asyncio.run(scenario())

    assert events == ["worker up urm", "manifest registered", "catalog synced", "worker down"]
    assert caplog.text.index("worker started") < caplog.text.index("worker stopped")


def test_manifest_registration_is_skipped_without_a_configured_token(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Отсутствие токена — не сбой, а обычный путь для
    стенда без него настроенного; не должно тянуть за собой сетевой вызов."""

    async def scenario() -> None:
        stop = asyncio.Event()
        stop.set()
        with (
            patch("urm_worker.runner.register_manifest") as registration,
            patch("urm_worker.runner.sync_catalog") as catalog_sync,
        ):
            await main(_config(), stop=stop)
            registration.assert_not_called()
            catalog_sync.assert_not_called()

    with caplog.at_level(logging.INFO):
        asyncio.run(scenario())

    assert "plugin manifest registration skipped" in caplog.text
    assert "template catalog sync skipped" in caplog.text
    assert "worker stopped" in caplog.text


def test_manifest_registration_failure_is_logged_and_does_not_crash_the_worker(
    caplog: pytest.LogCaptureFixture,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Недоступность API при старте не роняет worker —
    здесь `register_manifest` вместо реальной сети кидает
    `ManifestRegistrationError` напрямую (её и должна кидать неудачная сеть,
    см. `test_internal_api.py`), и `main()` обязан дожить до `shutdown.wait()`."""
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "test-token")

    async def scenario() -> None:
        stop = asyncio.Event()
        stop.set()
        failing = AsyncMock(side_effect=ManifestRegistrationError("api unreachable"))
        empty_sync = AsyncMock(return_value=CatalogSyncSummary(items=[]))
        with (
            patch("urm_worker.runner.register_manifest", failing),
            patch("urm_worker.runner.sync_catalog", empty_sync),
        ):
            await main(_config(), stop=stop)

    with caplog.at_level(logging.INFO):
        asyncio.run(scenario())

    assert "plugin manifest registration failed" in caplog.text
    assert "worker stopped" in caplog.text


def test_manifest_registration_success_logs_the_reported_counts(
    caplog: pytest.LogCaptureFixture,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "test-token")
    summary = RegistrationSummary(providers=1, actions=2)

    async def scenario() -> None:
        stop = asyncio.Event()
        stop.set()
        succeeding = AsyncMock(return_value=summary)
        empty_sync = AsyncMock(return_value=CatalogSyncSummary(items=[]))
        with (
            patch("urm_worker.runner.register_manifest", succeeding),
            patch("urm_worker.runner.sync_catalog", empty_sync),
        ):
            await main(_config(), stop=stop)
        succeeding.assert_awaited_once()

    with caplog.at_level(logging.INFO):
        asyncio.run(scenario())

    assert "plugin manifest registered" in caplog.text
    assert "discovered plugin snapshot is empty" not in caplog.text


def test_empty_plugin_snapshot_warns_and_still_registers(
    caplog: pytest.LogCaptureFixture,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "marker-not-for-logs")
    config = _config()
    manifest = Manifest(plugins=())
    registration = AsyncMock(return_value=RegistrationSummary(providers=0, actions=0))

    with (
        patch("urm_worker.runner.load_manifest", return_value=manifest),
        patch("urm_worker.runner.register_manifest", registration),
        caplog.at_level(logging.INFO),
    ):
        asyncio.run(_register_plugin_manifest(config))

    registration.assert_awaited_once_with(
        manifest, api_url=str(config.api_url), internal_token=config.internal_token
    )
    warnings = [record for record in caplog.records if record.levelno == logging.WARNING]
    assert len(warnings) == 1
    assert "discovered plugin snapshot is empty" in warnings[0].getMessage()
    assert "API catalog will clear" in warnings[0].getMessage()
    assert getattr(warnings[0], "plugins", None) == 0
    assert getattr(warnings[0], "providers", None) == 0
    assert getattr(warnings[0], "actions", None) == 0
    assert all("marker-not-for-logs" not in str(record.__dict__) for record in caplog.records)
    assert "plugin manifest registered" in caplog.text


def test_catalog_sync_failure_is_logged_and_does_not_crash_the_worker(
    caplog: pytest.LogCaptureFixture,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Недоступность API на синхронизации каталога не роняет worker.

    Публикацию каталога закрывает API (fail-closed), воркер лишь запускает её,
    поэтому сбой синхронизации — деградация, как и у регистрации манифеста.
    Здесь `sync_catalog` вместо реальной сети кидает `CatalogSyncError`
    напрямую (её и должна кидать неудачная сеть, см. `test_internal_api.py`),
    и `main()` обязан дожить до `shutdown.wait()`.
    """
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "test-token")

    async def scenario() -> None:
        stop = asyncio.Event()
        stop.set()
        failing = AsyncMock(side_effect=CatalogSyncError("api unreachable"))
        registration = AsyncMock(return_value=RegistrationSummary(providers=0, actions=0))
        with (
            patch("urm_worker.runner.register_manifest", registration),
            patch("urm_worker.runner.sync_catalog", failing),
        ):
            await main(_config(), stop=stop)

    with caplog.at_level(logging.INFO):
        asyncio.run(scenario())

    assert "template catalog sync failed" in caplog.text
    assert "worker stopped" in caplog.text


def test_catalog_sync_logs_a_status_summary_and_names_rejected_templates(
    caplog: pytest.LogCaptureFixture,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Сводка — по статусам, отвергнутый шаблон назван с причиной на error.

    Тела записей не логируются: имя отвергнутого шаблона — единственное, что
    попадает в лог кроме сводки, поэтому запись «unchanged» видна только
    счётчиком.
    """
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "test-token")
    summary = CatalogSyncSummary(
        items=[
            CatalogSyncItem(name="onboarding", status="unchanged", revision=1),
            CatalogSyncItem(name="access-revoke", status="created", revision=1),
            CatalogSyncItem(
                name="bad", status="rejected", revision=None, error="unknown action 'x'"
            ),
        ]
    )

    async def scenario() -> None:
        stop = asyncio.Event()
        stop.set()
        registration = AsyncMock(return_value=RegistrationSummary(providers=0, actions=0))
        with (
            patch("urm_worker.runner.register_manifest", registration),
            patch("urm_worker.runner.sync_catalog", AsyncMock(return_value=summary)),
        ):
            await main(_config(), stop=stop)

    with caplog.at_level(logging.INFO):
        asyncio.run(scenario())

    summary_records = [
        record for record in caplog.records if record.getMessage() == "template catalog synced"
    ]
    assert len(summary_records) == 1
    assert getattr(summary_records[0], "statuses", None) == {
        "unchanged": 1,
        "created": 1,
        "rejected": 1,
    }
    rejected_records = [
        record for record in caplog.records if getattr(record, "template", None) == "bad"
    ]
    assert len(rejected_records) == 1
    assert rejected_records[0].levelno == logging.ERROR
    assert getattr(rejected_records[0], "error", None) == "unknown action 'x'"
    assert "onboarding" not in caplog.text

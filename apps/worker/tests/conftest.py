from __future__ import annotations

import os
from collections.abc import AsyncIterator
from pathlib import Path

import pytest
import pytest_asyncio
from temporalio.testing import WorkflowEnvironment

from urm_worker.plugins.loader import load_manifest
from urm_worker.temporal import DATA_CONVERTER

ENV_PREFIX = "URM_WORKER_"

#: Единственный источник правды о том, какие действия ``directory.ldap`` не
#: меняют каталог. Всё остальное из ``capabilities()`` — мутирующее и обязано
#: пройти гейт ``allow_writes``. Список содержит только read-only имена: новое
#: действие, забытое здесь, автоматически попадёт в гейт и упадёт там, а не
#: проскользнёт мимо него (см. FIX 3 ревью URM-94).
_READ_ONLY_ACTIONS = frozenset(
    {"directory.list_users", "directory.list_groups", "directory.check_user_create"}
)
_ACTION_PREFIX = "directory."


_FROZEN_MANIFEST = load_manifest()
_LDAP_DIRECTORY = next(
    provider for provider in _FROZEN_MANIFEST.providers if provider.kind == "directory.ldap"
)


def _declared_directory_actions() -> tuple[str, ...]:
    return _LDAP_DIRECTORY().capabilities().actions


def _mutating_action_names() -> list[str]:
    return sorted(
        action.removeprefix(_ACTION_PREFIX)
        for action in _declared_directory_actions()
        if action not in _READ_ONLY_ACTIONS
    )


def pytest_generate_tests(metafunc: pytest.Metafunc) -> None:
    """Параметризовать гейт записей набором мутирующих действий провайдера.

    Список выводится из ``capabilities()`` минус явный read-only allowlist;
    тесты лишь принимают ``mutating_action`` и строят вход. Забыть действие
    нельзя: оно появится в параметрах, а неизвестный вход уронит гейт с его
    именем."""
    if "mutating_action" in metafunc.fixturenames:
        metafunc.parametrize("mutating_action", _mutating_action_names())


@pytest.fixture
def declared_directory_actions() -> frozenset[str]:
    return frozenset(_declared_directory_actions())


@pytest.fixture
def read_only_directory_actions() -> frozenset[str]:
    return _READ_ONLY_ACTIONS


@pytest.fixture
def mutating_directory_actions() -> frozenset[str]:
    return frozenset(f"{_ACTION_PREFIX}{name}" for name in _mutating_action_names())


# Не под ENV_PREFIX по конструкции (config.py::WorkerConfig.internal_token,
# validation_alias без префикса — общий секрет с apps/api) — чистить отдельно,
# той же причиной воспроизводимости.
UNPREFIXED_ENV_VARS = ("URM_INTERNAL_WORKER_TOKEN",)

# Бинарь time-skipping test server SDK скачивает один раз и переиспользует.
# Каталог внутри apps/worker, чтобы CI мог его кэшировать (см. .gitlab-ci.yml);
# после прогрева `make worker-test` работает без сети.
TEST_SERVER_DIR = Path(
    os.environ.get(
        "URM_WORKER_TEST_SERVER_DIR",
        str(Path(__file__).resolve().parent.parent / ".cache" / "temporal-test-server"),
    ),
)


@pytest_asyncio.fixture(scope="session", loop_scope="session")
async def test_server_binary(temporal_env: WorkflowEnvironment) -> Path:
    """Бинарь test server из кеша, который наполняет официальная session-фикстура.

    ``temporal_env`` — единственный владелец загрузки SDK: первый прогон на чистом
    checkout скачивает бинарь в ``TEST_SERVER_DIR``, как обещает README. Тесты,
    которые поднимают собственный сервер с ``test_server_existing_path``, берут
    путь отсюда и не зависят от порядка прогрева кеша.
    """
    del temporal_env
    candidates = sorted(TEST_SERVER_DIR.glob("temporal-test-server-sdk-python-*"))
    if not candidates:
        raise AssertionError("session Temporal environment produced no cached test-server binary")
    return candidates[-1]


@pytest_asyncio.fixture(loop_scope="session")
async def temporal_timer_env(test_server_binary: Path) -> AsyncIterator[WorkflowEnvironment]:
    """Собственный time-skipping сервер для тестов, которые меряют пропуск времени.

    Пропуск времени в общем session-сервере блокируется любым workflow,
    оставшимся ждать на необслуживаемой очереди от другого теста: тогда таймер
    на час или семь дней не укладывается в настенный бюджет теста. Свой сервер
    на уже скачанном бинаре делает такие проверки независимыми от порядка и
    соседей, не меняя их собственные таймауты и утверждения.
    """
    async with await WorkflowEnvironment.start_time_skipping(
        test_server_existing_path=str(test_server_binary),
        data_converter=DATA_CONVERTER,
    ) as env:
        yield env


@pytest.fixture(autouse=True)
def _clean_env(monkeypatch: pytest.MonkeyPatch) -> None:
    """Убрать URM_WORKER_* окружения хоста, чтобы тесты были воспроизводимы."""
    for name in list(os.environ):
        if name.startswith(ENV_PREFIX):
            monkeypatch.delenv(name, raising=False)
    for name in UNPREFIXED_ENV_VARS:
        monkeypatch.delenv(name, raising=False)


@pytest_asyncio.fixture(scope="session", loop_scope="session")
async def temporal_env() -> AsyncIterator[WorkflowEnvironment]:
    """Temporal test server с пропуском времени — один на сессию тестов."""
    TEST_SERVER_DIR.mkdir(parents=True, exist_ok=True)
    async with await WorkflowEnvironment.start_time_skipping(
        data_converter=DATA_CONVERTER,
        download_dest_dir=str(TEST_SERVER_DIR),
    ) as env:
        yield env


@pytest_asyncio.fixture(loop_scope="session")
async def temporal_cancellation_env() -> AsyncIterator[WorkflowEnvironment]:
    """Cancelled outstanding activities must not affect unrelated timer tests."""
    TEST_SERVER_DIR.mkdir(parents=True, exist_ok=True)
    async with await WorkflowEnvironment.start_time_skipping(
        data_converter=DATA_CONVERTER,
        download_dest_dir=str(TEST_SERVER_DIR),
    ) as env:
        yield env

"""Дев-фикстура e2e: одно управляемое медленное действие, не публикуется."""

from __future__ import annotations

import asyncio
import pathlib
import time

from pydantic import BaseModel, SecretStr

from urm_worker.plugins import ActionContext, Capabilities, Provider, action

#: Период опроса файла-флага: контракт, на который опирается e2e.
_POLL_INTERVAL_SECONDS = 0.5


class E2eFixtureConfig(BaseModel):
    """Конфигурация фикстуры: полей нет — источник не параметризуется."""


class E2eFixture(Provider):
    """Провайдер фикстуры: ровно одно действие ``e2e.wait_for_flag``."""

    kind = "e2e.fixture"
    config_schema = E2eFixtureConfig

    def capabilities(self) -> Capabilities:
        return Capabilities(actions=("e2e.wait_for_flag",))


class WaitForFlagIn(BaseModel):
    """Вход ожидания: путь флага, таймаут и секрет-маркер для санитайзера.

    ``password`` не читается обработчиком: поле существует, чтобы у воркера
    был реальный секрет-размеченный вход для проверки редактирования логов.
    """

    flag: str
    password: SecretStr | None = None
    timeout_seconds: float = 300.0


class WaitForFlagOut(BaseModel):
    """Выход ожидания: какой флаг дождались и сколько это заняло."""

    flag: str
    present: bool
    waited_seconds: float


@action(
    "e2e.wait_for_flag",
    inputs=WaitForFlagIn,
    outputs=WaitForFlagOut,
    example_output={"flag": "/tmp/e2e.flag", "present": True, "waited_seconds": 0.5},
)
async def wait_for_flag(_ctx: ActionContext, inp: WaitForFlagIn) -> WaitForFlagOut:
    """Ждать появления файла ``inp.flag``, опрашивая ``Path.exists()``.

    Опрос идёт раз в ``_POLL_INTERVAL_SECONDS`` через ``asyncio.sleep``.
    Истёкший таймаут — ``RuntimeError`` с путём флага: шаг обязан упасть, а
    не вернуть ``present=False``, который можно принять за успех.
    """
    flag_path = pathlib.Path(inp.flag)
    started = time.monotonic()
    while not flag_path.exists():
        elapsed = time.monotonic() - started
        if elapsed >= inp.timeout_seconds:
            message = f"флаг {inp.flag!r} не появился за {inp.timeout_seconds} с"
            raise RuntimeError(message)
        await asyncio.sleep(_POLL_INTERVAL_SECONDS)
    waited_seconds = time.monotonic() - started
    return WaitForFlagOut(flag=inp.flag, present=True, waited_seconds=waited_seconds)

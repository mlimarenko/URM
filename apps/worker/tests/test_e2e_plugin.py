"""Дев-фикстура ``e2e.wait_for_flag``: загрузчик её видит, поле пароля помечено
секретом, ожидание флага завершается, таймаут называет путь.

Тест идёт через ``find_action`` — тот же путь, которым действие достаёт
боевой код, — а не через прямой импорт модуля фикстуры.
"""

from __future__ import annotations

import asyncio
from pathlib import Path

import pytest

from urm_worker.plugins import ActionContext, Secret, SecretRef, find_action

ACTION_NAME = "e2e.wait_for_flag"
# Значение, переданное во вход как секрет: оно не должно попасть в результат.
PASSWORD_VALUE = "e2e-password-value-that-must-not-leak"


async def _unused_resolver(_ref: SecretRef) -> Secret:
    """Действие не разрешает секреты: обращение к резолверу — уже дефект."""
    message = "e2e.wait_for_flag не должен разрешать секреты"
    raise AssertionError(message)


def _ctx() -> ActionContext:
    return ActionContext(secret_resolver=_unused_resolver)


def test_e2e_wait_for_flag_is_discoverable_with_a_secret_password_input() -> None:
    spec = find_action(ACTION_NAME)

    assert spec.name == ACTION_NAME
    assert spec.undo is None

    inputs_schema = spec.inputs.model_json_schema()
    assert set(inputs_schema["required"]) == {"flag"}
    assert set(inputs_schema["properties"]) == {"flag", "password", "timeout_seconds"}
    password_schema = inputs_schema["properties"]["password"]
    variants = password_schema.get("anyOf", [password_schema])
    assert any(
        variant.get("format") == "password" or variant.get("writeOnly") is True
        for variant in variants
    )

    assert set(spec.outputs.model_json_schema()["properties"]) == {
        "flag",
        "present",
        "waited_seconds",
    }


@pytest.mark.asyncio
async def test_wait_for_flag_returns_present_after_the_flag_appears(tmp_path: Path) -> None:
    spec = find_action(ACTION_NAME)
    flag = tmp_path / "e2e.flag"

    async def create_flag() -> None:
        # Больше половины периода опроса: обработчик обязан дождаться её,
        # а не вернуть present=True сразу.
        await asyncio.sleep(0.2)
        flag.write_text("ready", encoding="utf-8")

    creator = asyncio.create_task(create_flag())
    try:
        result = await asyncio.wait_for(
            spec.invoke(
                _ctx(),
                {"flag": str(flag), "timeout_seconds": 5.0, "password": PASSWORD_VALUE},
            ),
            timeout=5.0,
        )
    finally:
        await creator

    payload = result.model_dump()
    assert payload["present"] is True
    assert payload["flag"] == str(flag)
    assert payload["waited_seconds"] >= 0.0
    assert "password" not in payload
    assert PASSWORD_VALUE not in result.model_dump_json()


@pytest.mark.asyncio
async def test_wait_for_flag_times_out_naming_the_missing_path(tmp_path: Path) -> None:
    spec = find_action(ACTION_NAME)
    missing = tmp_path / "never.flag"

    ctx = _ctx()
    flag_path = str(missing)
    with pytest.raises(RuntimeError, match=r"never\.flag"):
        await spec.invoke(ctx, {"flag": flag_path, "timeout_seconds": 0.0})

    assert not missing.exists()

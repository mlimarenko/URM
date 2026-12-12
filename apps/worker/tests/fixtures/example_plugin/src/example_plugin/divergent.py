"""Тестовая фикстура: провайдер, чьи ``capabilities()`` расходятся с набором
``@action`` этого же модуля — загрузчик обязан отвергнуть такой плагин.

Точкой входа не зарегистрирован намеренно: тест сам подставляет его в
``entry_points``. Зарегистрированный расходящийся модуль ломал бы каждый
``load_manifest()``, а не только проверяющий гейт.
"""

from __future__ import annotations

from pydantic import BaseModel

from urm_worker.plugins import (
    ActionContext,
    Capabilities,
    DirectoryProvider,
    action,
)


class DivergentConfig(BaseModel):
    pass


class DivergentDirectory(DirectoryProvider):
    kind = "directory.divergent"
    config_schema = DivergentConfig

    def capabilities(self) -> Capabilities:
        # ``delete_user`` объявлен, но не реализован; ``reset_password``
        # реализован, но не объявлен — разность не пуста в обе стороны.
        return Capabilities(
            actions=("example.create_user", "example.delete_user"),
        )


class CreateUserIn(BaseModel):
    username: str


class CreateUserOut(BaseModel):
    created: bool
    username: str


class ResetPasswordOut(BaseModel):
    reset: bool


@action("example.create_user", inputs=CreateUserIn, outputs=CreateUserOut)
async def create_user(_ctx: ActionContext, inp: CreateUserIn) -> CreateUserOut:
    return CreateUserOut(created=True, username=inp.username)


@action("example.reset_password", inputs=CreateUserIn, outputs=ResetPasswordOut)
async def reset_password(_ctx: ActionContext, _inp: CreateUserIn) -> ResetPasswordOut:
    return ResetPasswordOut(reset=True)

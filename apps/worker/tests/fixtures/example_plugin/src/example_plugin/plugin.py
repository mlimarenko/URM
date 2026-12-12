"""Пример плагина (test fixture): один провайдер, одно действие.

Контракт описан в docs/ru/connectors.md. ``DirectoryProvider`` импортирован
сюда по ссылке специально: загрузчик (``urm_worker.plugins.loader``) должен
не принять этот реэкспортированный базовый класс за отдельный провайдер —
это то, что ``tests/test_loader.py::test_reexported_base_class_is_not_a_provider``
проверяет напрямую.
"""

from __future__ import annotations

from pydantic import BaseModel

from urm_worker.plugins import (
    ActionContext,
    Capabilities,
    DirectoryProvider,
    SecretRef,
    action,
)


class ExampleDirectoryConfig(BaseModel):
    base_dn: str
    bind_password_ref: str


class ExampleDirectory(DirectoryProvider):
    kind = "directory.example"
    config_schema = ExampleDirectoryConfig

    def capabilities(self) -> Capabilities:
        return Capabilities(actions=("example.create_user",))


class CreateUserIn(BaseModel):
    username: str
    bind_password_ref: SecretRef


class CreateUserOut(BaseModel):
    created: bool
    username: str


@action(
    "example.create_user",
    inputs=CreateUserIn,
    outputs=CreateUserOut,
    undo="example.delete_user",
    example_output={"created": True, "username": "jdoe"},
)
async def create_user(ctx: ActionContext, inp: CreateUserIn) -> CreateUserOut:
    await ctx.secret(inp.bind_password_ref)
    return CreateUserOut(created=True, username=inp.username)


def not_an_action(x: int) -> int:
    """Обычная функция модуля — загрузчик не должен принять её за действие."""
    return x

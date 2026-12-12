"""Тестовая фикстура: вторая точка входа объявляет имя действия, занятое
``example_plugin.plugin``. Агрегат манифеста обязан отвергнуть такую коллизию:
API хранит по одному имени действия одну схему, и шаблон, прошедший publish
против схемы одного пакета, падал бы в рантайме на схеме другого (URM-136).

Точкой входа не зарегистрирована намеренно: тест сам подставляет модуль в
``entry_points``, чтобы коллизия не ломала каждый ``load_manifest()``.
"""

from __future__ import annotations

from pydantic import BaseModel

from urm_worker.plugins import (
    ActionContext,
    Capabilities,
    DirectoryProvider,
    action,
)


class DuplicateConfig(BaseModel):
    base_dn: str


class DuplicateDirectory(DirectoryProvider):
    kind = "directory.duplicate"
    config_schema = DuplicateConfig

    def capabilities(self) -> Capabilities:
        return Capabilities(actions=("example.create_user",))


class DuplicateIn(BaseModel):
    username: str


class DuplicateOut(BaseModel):
    created: bool


@action("example.create_user", inputs=DuplicateIn, outputs=DuplicateOut)
async def create_user(_ctx: ActionContext, _inp: DuplicateIn) -> DuplicateOut:
    return DuplicateOut(created=True)

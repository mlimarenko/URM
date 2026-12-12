"""Тестовая фикстура: вторая точка входа объявляет ``kind`` провайдера, занятый
``example_plugin.plugin``, при своём (не конфликтующем) имени действия. Агрегат
манифеста обязан отвергнуть и такую коллизию: API хранит по одному ``kind`` одну
``config_schema``, и источник, настроенный по схеме одного пакета, читался бы
схемой другого (URM-136).

Точкой входа не зарегистрирована намеренно: тест сам подставляет модуль в
``entry_points``.
"""

from __future__ import annotations

from pydantic import BaseModel

from urm_worker.plugins import (
    ActionContext,
    Capabilities,
    DirectoryProvider,
    action,
)


class DuplicateProviderConfig(BaseModel):
    base_dn: str


class DuplicateProviderDirectory(DirectoryProvider):
    kind = "directory.example"
    config_schema = DuplicateProviderConfig

    def capabilities(self) -> Capabilities:
        return Capabilities(actions=("example.list",))


class ListIn(BaseModel):
    pass


class ListOut(BaseModel):
    items: list[str]


@action("example.list", inputs=ListIn, outputs=ListOut)
async def list_entries(_ctx: ActionContext, _inp: ListIn) -> ListOut:
    return ListOut(items=[])

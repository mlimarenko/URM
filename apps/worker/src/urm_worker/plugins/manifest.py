"""Манифест плагинов: результат загрузчика точек входа в памяти.

Регистрация манифеста в API (``POST /internal/...``, см.
``apps/api/crates/urm-api/src/internal.rs``) — отдельная часть; здесь только
структура, которую та часть будет сериализовать.
"""

from __future__ import annotations

from dataclasses import dataclass

from urm_worker.plugins.actions import ActionSpec
from urm_worker.plugins.capabilities import Provider


@dataclass(frozen=True)
class PluginManifest:
    """Что нашлось в одном плагин-пакете (одна точка входа группы ``urm.plugins``).

    ``content_digest`` — исполняемая идентичность пакета (``sha256:<64 hex>``),
    обязательна и всегда строка: пакет без неё в манифест не попадает.
    ``distribution_version`` — версия дистрибутива из ``EntryPoint.dist.version``
    или ``None`` для смонтированного пакета. Оба поля общие для
    провайдеров/действий одного пакета."""

    package: str
    providers: tuple[type[Provider], ...]
    actions: tuple[ActionSpec, ...]
    content_digest: str
    distribution_version: str | None = None


@dataclass(frozen=True)
class Manifest:
    """Манифест всех плагинов, обнаруженных загрузчиком за один запуск."""

    plugins: tuple[PluginManifest, ...]

    @property
    def providers(self) -> tuple[type[Provider], ...]:
        """Провайдеры всех плагинов одним плоским списком."""
        return tuple(provider for plugin in self.plugins for provider in plugin.providers)

    @property
    def actions(self) -> tuple[ActionSpec, ...]:
        """Действия всех плагинов одним плоским списком."""
        return tuple(spec for plugin in self.plugins for spec in plugin.actions)

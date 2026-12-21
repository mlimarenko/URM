"""Контракты провайдеров и запросов записи членств.

AD и OpenLDAP используют один Provider с диалектом в конфигурации (D-6).
Ресурсные типы и операции расширяют тот же контракт, не отдельный SDK.
"""

from __future__ import annotations

from abc import ABC, abstractmethod
from typing import Any, ClassVar, Literal, Self
from uuid import UUID

from pydantic import BaseModel, ConfigDict, Field, model_validator

from urm_worker.plugins.context import ActionContext
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceGetRequest,
    ResourceListRequest,
    ResourceObject,
    ResourcePage,
    ResourceProbeRequest,
    ResourceProbeResult,
    ResourceProviderSpec,
    ResourceRef,
)


class Capabilities(BaseModel):
    """Набор операций, который провайдер объявляет о себе при регистрации."""

    actions: tuple[str, ...] = ()


class Provider(ABC):
    """Базовый контракт капабилити-провайдера плагина.

    ``kind`` — стабильный идентификатор вида провайдера (например
    ``directory.ldap``), под которым он попадает в манифест и на него ссылаются
    источники (``sources.kind`` в БД API). ``config_schema`` — pydantic-модель
    конфигурации конкретного экземпляра источника.
    """

    kind: ClassVar[str]
    config_schema: ClassVar[type[BaseModel]]
    resources: ClassVar[ResourceProviderSpec | None] = None

    async def resource_list(
        self,
        _ctx: ActionContext,
        _config: BaseModel,
        _request: ResourceListRequest,
    ) -> ResourcePage:
        """Only overridden methods may be advertised by ``resources``."""
        raise ResourceError("unsupported")

    async def resource_get(
        self,
        _ctx: ActionContext,
        _config: BaseModel,
        _request: ResourceGetRequest,
    ) -> ResourceObject:
        raise ResourceError("unsupported")

    async def resource_probe(
        self,
        _ctx: ActionContext,
        _config: BaseModel,
        _request: ResourceProbeRequest,
    ) -> ResourceProbeResult:
        raise ResourceError("unsupported")

    @abstractmethod
    def capabilities(self) -> Capabilities:
        """Какие действия этот экземпляр провайдера поддерживает."""


class MembershipWriteRequest(BaseModel):
    """Private, immutable directory membership target."""

    model_config = ConfigDict(extra="forbid")

    member_ref: ResourceRef
    group_ref: ResourceRef
    kind: Literal["apply", "remove"]

    @model_validator(mode="after")
    def validate_targets(self) -> Self:
        if self.member_ref.source_id != self.group_ref.source_id:
            raise ValueError("membership references must belong to the same source")
        if self.member_ref.resource_type != "user" or self.group_ref.resource_type != "group":
            raise ValueError("membership requires a user and a group")
        for ref in (self.member_ref, self.group_ref):
            try:
                canonical = str(UUID(ref.external_id))
            except ValueError as exc:
                raise ValueError("membership identity must be a canonical UUID") from exc
            if canonical != ref.external_id:
                raise ValueError("membership identity must be a canonical UUID")
        return self


class MembershipWriteOutcome(BaseModel):
    """Whether the provider proved it changed the membership."""

    model_config = ConfigDict(extra="forbid")
    changed: bool = Field(strict=True)


class DirectoryProvider(Provider):
    """Капабилити «каталог» (LDAP/AD и совместимые источники)."""

    async def membership_snapshot(
        self, _ctx: ActionContext, _config: BaseModel
    ) -> tuple[list[dict[str, Any]], list[dict[str, Any]], list[tuple[str, str]]]:
        """Return users, groups and direct membership pairs by immutable IDs."""
        raise ResourceError("unsupported")

    async def membership_write(
        self, _ctx: ActionContext, _config: BaseModel, _request: MembershipWriteRequest
    ) -> MembershipWriteOutcome:
        raise ResourceError("unsupported")

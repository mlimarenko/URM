"""Mounted SDK contract fixture; no external provider is advertised by the product."""

from datetime import UTC, datetime
from uuid import uuid4

from pydantic import BaseModel

from urm_worker.plugins import ActionContext, Capabilities, Provider, action
from urm_worker.plugins.resources import (
    ResourceActionInput,
    ResourceAttributeSpec,
    ResourceError,
    ResourceFreshness,
    ResourceGetRequest,
    ResourceListRequest,
    ResourceObject,
    ResourceOperationResult,
    ResourceOperationSpec,
    ResourcePage,
    ResourceProbeRequest,
    ResourceProbeResult,
    ResourceProviderSpec,
    ResourceReadCapabilities,
    ResourceRef,
    ResourceTypeSpec,
)


class Config(BaseModel):
    fail: bool = False


class UpdateInput(ResourceActionInput):
    config: Config


@action("fixture.update", inputs=UpdateInput, outputs=ResourceOperationResult)
async def update(_ctx: ActionContext, _inputs: UpdateInput) -> ResourceOperationResult:
    return ResourceOperationResult(status="unchanged")


@action("fixture.create", inputs=UpdateInput, outputs=ResourceOperationResult)
async def create(_ctx: ActionContext, inputs: UpdateInput) -> ResourceOperationResult:
    target = inputs.request.target.ref
    created = resource(
        ResourceRef(
            source_id=target.source_id,
            resource_type=target.resource_type,
            external_id=str(uuid4()),
        )
    )
    return ResourceOperationResult(status="applied", resource=created, changed_attributes=("name",))


def freshness() -> ResourceFreshness:
    return ResourceFreshness(origin="live", observed_at=datetime.now(UTC))


def resource(ref: ResourceRef) -> ResourceObject:
    return ResourceObject(
        ref=ref,
        attributes={"id": ref.external_id, "name": "Alice", "password": "fixture-private-value"},
        version="revision-1",
        freshness=freshness(),
        supported_operations=("update",),
    )


class Example(Provider):
    kind = "fixture.resources"
    config_schema = Config
    resources = ResourceProviderSpec(
        version=1,
        probe=True,
        types=(
            ResourceTypeSpec(
                name="user",
                title="Users",
                identity_attribute="id",
                read=ResourceReadCapabilities(list=True, get=True, search=True),
                attributes=(
                    ResourceAttributeSpec(
                        name="id", title="ID", value_type="string", mutation_class="protected"
                    ),
                    ResourceAttributeSpec(
                        name="name",
                        title="Name",
                        value_type="string",
                        mutable=True,
                        mutation_class="ordinary",
                    ),
                    ResourceAttributeSpec(
                        name="password",
                        title="Password",
                        value_type="string",
                        mutation_class="protected",
                        visibility="secret",
                        mutable=True,
                    ),
                ),
                operations=(
                    ResourceOperationSpec(
                        name="update",
                        action="fixture.update",
                        permission="sources.manage",
                        target="object",
                        effect="write",
                        idempotency="safe",
                        guarantee="backend_atomic",
                        attributes=("name",),
                    ),
                    ResourceOperationSpec(
                        name="create",
                        action="fixture.create",
                        permission="sources.manage",
                        target="collection",
                        effect="create",
                        idempotency="unsafe",
                        guarantee="create",
                        attributes=("name",),
                    ),
                ),
            ),
        ),
    )

    def capabilities(self) -> Capabilities:
        return Capabilities(actions=("fixture.update", "fixture.create"))

    async def resource_list(
        self,
        _ctx: ActionContext,
        config: BaseModel,
        request: ResourceListRequest,
    ) -> ResourcePage:
        if isinstance(config, Config) and config.fail:
            raise RuntimeError("fixture-private-value")
        if request.cursor not in {None, "second"}:
            raise ResourceError("invalid_cursor")
        if request.cursor == "second" or request.query == "absent":
            return ResourcePage(items=(), freshness=freshness())
        item = resource(
            ResourceRef(
                source_id=request.source_id,
                resource_type=request.resource_type,
                external_id="immutable-1",
            )
        )
        return ResourcePage(items=(item,), next_cursor="second", freshness=freshness())

    async def resource_get(
        self,
        _ctx: ActionContext,
        _config: BaseModel,
        request: ResourceGetRequest,
    ) -> ResourceObject:
        if request.ref.external_id != "immutable-1":
            raise ResourceError("not_found")
        return resource(request.ref)

    async def resource_probe(
        self,
        _ctx: ActionContext,
        _config: BaseModel,
        _request: ResourceProbeRequest,
    ) -> ResourceProbeResult:
        return ResourceProbeResult(freshness=freshness())

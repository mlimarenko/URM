"""Resource facet of the existing provider SDK; versioned wire models and read dispatch."""

from __future__ import annotations

import inspect
import json
from datetime import UTC, datetime
from typing import TYPE_CHECKING, Annotated, Any, Literal, Self, get_args
from uuid import UUID

from pydantic import (
    AwareDatetime,
    BaseModel,
    ConfigDict,
    Field,
    FiniteFloat,
    JsonValue,
    StringConstraints,
    TypeAdapter,
    ValidationError,
    field_validator,
    model_validator,
)

from urm_worker.plugins.context import SECRET_REF_SCHEME, SecretRef

if TYPE_CHECKING:
    from collections.abc import Mapping

    from urm_worker.plugins.actions import ActionSpec
    from urm_worker.plugins.capabilities import Provider
    from urm_worker.plugins.context import ActionContext
    from urm_worker.plugins.loader import ResourceProviderPin
    from urm_worker.plugins.manifest import Manifest

ResourceName = Annotated[
    str, StringConstraints(min_length=1, max_length=128, pattern=r"^[a-z][a-z0-9_.-]*$")
]
ResourceKey = Annotated[str, StringConstraints(min_length=1, max_length=2048)]
ResourceCursor = Annotated[str, StringConstraints(min_length=1, max_length=4096)]
ResourceValueType = Literal[
    "string",
    "integer",
    "number",
    "boolean",
    "datetime",
    "string_list",
    "reference",
    "reference_list",
]
ResourceMutationClass = Literal["ordinary", "protected", "security"]
ResourceGuarantee = Literal[
    "backend_atomic",
    "observed_write",
    "observed_precondition",
    "create",
    "read_only",
    "access_owner",
]
ResourceErrorCode = Literal[
    "unsupported",
    "invalid_request",
    "invalid_cursor",
    "not_found",
    "permission_denied",
    "conflict",
    "invalid_secret",
    "unavailable",
    "timeout",
    "invalid_provider_response",
    "identity_mismatch",
    "effect_unknown",
]


class ResourceModel(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True, hide_input_in_errors=True)


class ResourceReadCapabilities(ResourceModel):
    list: bool = Field(default=False, strict=True)
    get: bool = Field(default=False, strict=True)
    search: bool = Field(default=False, strict=True)

    @model_validator(mode="after")
    def search_requires_list(self) -> Self:
        if self.search and not self.list:
            raise ValueError("search requires list")
        return self


class ResourceAttributeSpec(ResourceModel):
    name: ResourceName
    title: str = Field(min_length=1, max_length=256)
    value_type: ResourceValueType
    mutation_class: ResourceMutationClass
    mutable: bool = Field(default=False, strict=True)
    nullable: bool = Field(default=False, strict=True)
    visibility: Literal["public", "redacted", "secret"] = "public"


class ResourceOperationSpec(ResourceModel):
    name: ResourceName
    action: ResourceName
    permission: ResourceName
    target: Literal["object", "collection"]
    effect: Literal["read", "write", "create", "access", "destructive"]
    idempotency: Literal["safe", "provider_key", "unsafe"]
    guarantee: ResourceGuarantee
    managed_by: Literal["resource", "access"] = "resource"
    attributes: tuple[ResourceName, ...] = Field(default=(), max_length=128)
    expectation_attributes: tuple[ResourceName, ...] = Field(default=(), max_length=128)
    secret_attributes: tuple[ResourceName, ...] = Field(default=(), max_length=128)
    security_attributes: tuple[ResourceName, ...] = Field(default=(), max_length=128)
    destination: Literal["none", "required"] = "none"
    destination_effect: Literal["none", "operational_metadata"] = "none"

    @model_validator(mode="after")
    def access_owner(self) -> Self:
        _unique(self.attributes)
        _unique(self.expectation_attributes)
        if (self.target == "collection") != (self.effect == "create"):
            raise ValueError(
                "create requires a collection target; other operations require an object"
            )
        if self.managed_by == "access":
            if (
                self.effect != "access"
                or self.action
                not in {
                    "access.grant",
                    "access.adopt",
                    "access.renew",
                    "access.revoke",
                }
                or self.attributes
                or self.expectation_attributes
                or self.guarantee != "access_owner"
            ):
                raise ValueError("access operations require the managed access owner")
        elif self.effect == "access" or self.action.startswith("access."):
            raise ValueError("access operations require the managed access owner")
        elif self.guarantee == "access_owner":
            raise ValueError("access owner guarantee requires managed access")
        if self.action in {"directory.add_to_groups", "directory.remove_from_groups"}:
            raise ValueError("membership operations require the access owner")
        self._validate_guarantee()
        return self

    @model_validator(mode="after")
    def write_channels(self) -> Self:
        """`S1`, `S3`, `S5`, `S6`: the declared channels and their guarantee."""
        _unique(self.secret_attributes)
        _unique(self.security_attributes)
        declared = set(self.attributes) | set(self.expectation_attributes)
        if (
            set(self.secret_attributes) & declared
            or set(self.security_attributes) & declared
            or set(self.secret_attributes) & set(self.security_attributes)
        ):
            raise ValueError("write channels must be disjoint")
        if self.secret_attributes and not (
            (self.effect == "write" and self.guarantee in {"backend_atomic", "observed_write"})
            or (self.effect == "create" and self.guarantee == "create")
        ):
            raise ValueError("secret attributes require an atomic write or a create")
        if self.security_attributes and (
            self.effect != "write"
            or self.guarantee not in {"backend_atomic", "observed_write"}
            or self.managed_by != "resource"
        ):
            raise ValueError("security attributes require a managed atomic write")
        if self.destination != "none" and (
            self.target != "object"
            or self.effect != "write"
            or self.guarantee not in {"backend_atomic", "observed_write"}
            or self.managed_by != "resource"
        ):
            raise ValueError("destination requires a managed atomic object write")
        if self.destination_effect != "none" and self.destination != "required":
            raise ValueError("operational destination metadata requires a declared destination")
        return self

    def _validate_guarantee(self) -> None:
        if self.guarantee == "observed_precondition":
            if self.effect != "write" or self.target != "object" or self.managed_by != "resource":
                raise ValueError("observed preconditions require an object write")
        elif self.expectation_attributes:
            raise ValueError("expectation attributes require observed preconditions")
        if self.guarantee in {"backend_atomic", "observed_write"} and self.effect not in {
            "write",
            "destructive",
        }:
            raise ValueError("atomic or observed write requires write or destructive effect")
        if self.effect == "destructive" and (
            self.guarantee not in {"backend_atomic", "observed_write"} or self.attributes
        ):
            raise ValueError("destructive operations require an attribute-free managed delete")
        if (self.guarantee == "create") != (self.effect == "create"):
            raise ValueError("create guarantee requires create effect")
        if (self.guarantee == "read_only") != (self.effect == "read"):
            raise ValueError("read-only guarantee requires read effect")
        if self.effect == "read" and self.attributes:
            raise ValueError("read operations cannot write attributes")


class ResourceTypeSpec(ResourceModel):
    name: ResourceName
    title: str = Field(min_length=1, max_length=256)
    identity_attribute: ResourceName
    read: ResourceReadCapabilities = Field(default_factory=ResourceReadCapabilities)
    attributes: tuple[ResourceAttributeSpec, ...] = Field(default=(), max_length=128)
    operations: tuple[ResourceOperationSpec, ...] = Field(default=(), max_length=128)

    @model_validator(mode="after")
    def references(self) -> Self:
        _unique(tuple(item.name for item in self.attributes))
        _unique(tuple(item.name for item in self.operations))
        attributes = {item.name: item for item in self.attributes}
        identity = attributes.get(self.identity_attribute)
        if (
            identity is None
            or identity.mutable
            or identity.nullable
            or identity.mutation_class != "protected"
            or (identity.visibility != "public" or identity.value_type != "string")
        ):
            raise ValueError("identity must be a public immutable non-null string attribute")
        for operation in self.operations:
            self._validate_operation_references(operation, attributes)
        if any(
            a.visibility == "secret" and a.mutation_class != "protected" for a in self.attributes
        ):
            raise ValueError("secret attributes must be protected")
        if any(
            a.mutation_class == "security" and (not a.mutable or a.visibility != "public")
            for a in self.attributes
        ):
            raise ValueError("security mutation class requires a mutable public attribute")
        return self

    def _validate_operation_references(
        self, operation: ResourceOperationSpec, attributes: Mapping[str, ResourceAttributeSpec]
    ) -> None:
        if any(
            name not in attributes or not attributes[name].mutable for name in operation.attributes
        ):
            raise ValueError("operation attributes must reference mutable attributes")
        if any(attributes[name].mutation_class == "security" for name in operation.attributes):
            raise ValueError("operation attributes cannot use the security mutation class")
        if operation.guarantee in {
            "backend_atomic",
            "observed_write",
            "observed_precondition",
        } and any(
            attributes[name].mutation_class != "ordinary"
            or attributes[name].visibility != "public"
            or name == self.identity_attribute
            for name in operation.attributes
        ):
            raise ValueError("generic writes require ordinary public attributes")
        self._validate_operation_channels(operation, attributes)

    def _validate_operation_channels(
        self, operation: ResourceOperationSpec, attributes: Mapping[str, ResourceAttributeSpec]
    ) -> None:
        if any(
            name not in attributes
            or not attributes[name].mutable
            or attributes[name].visibility != "secret"
            or attributes[name].mutation_class != "protected"
            for name in operation.secret_attributes
        ):
            raise ValueError(
                "secret attributes must be declared mutable secret protected attributes"
            )
        if any(
            name not in attributes
            or not attributes[name].mutable
            or attributes[name].visibility != "public"
            or attributes[name].mutation_class != "security"
            for name in operation.security_attributes
        ):
            raise ValueError(
                "security attributes must be declared mutable public security attributes"
            )
        if any(
            name not in attributes or attributes[name].visibility != "public"
            for name in operation.expectation_attributes
        ):
            raise ValueError("expectation attributes must be public")


class ResourceProviderSpec(ResourceModel):
    version: Literal[1]
    probe: bool = Field(default=False, strict=True)
    types: tuple[ResourceTypeSpec, ...] = Field(default=(), max_length=128)

    @model_validator(mode="before")
    @classmethod
    def exact_version(cls, value: object) -> object:
        if isinstance(value, dict) and type(value.get("version")) is not int:
            raise ValueError("resource contract version must be an integer")
        return value

    @model_validator(mode="after")
    def unique_types(self) -> Self:
        _unique(tuple(item.name for item in self.types))
        return self


class ResourceRef(ResourceModel):
    source_id: UUID
    resource_type: ResourceName
    external_id: ResourceKey


class ResourceCollectionRef(ResourceModel):
    source_id: UUID
    resource_type: ResourceName


class ResourceDestination(ResourceModel):
    """Container identity for a move; a DN, path or plugin-local key is not one."""

    parent: ResourceRef
    name: ResourceKey

    @field_validator("name")
    @classmethod
    def named(cls, value: str) -> str:
        if not value.strip():
            raise ValueError("destination name must not be blank")
        return value


class ResourceObjectTarget(ResourceModel):
    kind: Literal["object"]
    ref: ResourceRef


class ResourceCollectionTarget(ResourceModel):
    kind: Literal["collection"]
    ref: ResourceCollectionRef


ResourceTarget = Annotated[
    ResourceObjectTarget | ResourceCollectionTarget, Field(discriminator="kind")
]


class ResourceFreshness(ResourceModel):
    origin: Literal["live", "snapshot"]
    observed_at: AwareDatetime
    expires_at: AwareDatetime | None = None

    @field_validator("observed_at", "expires_at")
    @classmethod
    def utc_timestamp(cls, value: datetime | None) -> datetime | None:
        return value.astimezone(UTC) if value is not None else None

    @model_validator(mode="after")
    def ordered_times(self) -> Self:
        if self.expires_at is not None and self.expires_at < self.observed_at:
            raise ValueError("expiry must not precede observation")
        return self


class ResourceObject(ResourceModel):
    ref: ResourceRef
    attributes: dict[str, JsonValue] = Field(default_factory=dict, repr=False)
    redacted_fields: tuple[ResourceName, ...] = ()
    unavailable_fields: tuple[ResourceName, ...] = ()
    version: ResourceKey | None = None
    freshness: ResourceFreshness
    supported_operations: tuple[ResourceName, ...] = ()


class ResourceListRequest(ResourceModel):
    kind: Literal["list"] = "list"
    source_id: UUID
    resource_type: ResourceName
    query: str | None = Field(default=None, min_length=1, max_length=512)
    cursor: ResourceCursor | None = None
    limit: int = Field(default=50, ge=1, le=200, strict=True)


class ResourceGetRequest(ResourceModel):
    kind: Literal["get"] = "get"
    ref: ResourceRef


class ResourceProbeRequest(ResourceModel):
    kind: Literal["probe"] = "probe"
    source_id: UUID


type ResourceReadRequest = ResourceListRequest | ResourceGetRequest | ResourceProbeRequest


class ResourcePage(ResourceModel):
    items: tuple[ResourceObject, ...] = Field(max_length=200)
    next_cursor: ResourceCursor | None = None
    freshness: ResourceFreshness


class ResourceProbeResult(ResourceModel):
    status: Literal["ok"] = "ok"
    freshness: ResourceFreshness


class ResourceExpectationPresent(ResourceModel):
    kind: Literal["present"]
    value: JsonValue


class ResourceExpectationAbsent(ResourceModel):
    kind: Literal["absent"]


ResourceAttributeExpectation = Annotated[
    ResourceExpectationPresent | ResourceExpectationAbsent, Field(discriminator="kind")
]


class ResourcePreconditions(ResourceModel):
    version: ResourceKey | None = None
    expectations: dict[ResourceName, ResourceAttributeExpectation] = Field(default_factory=dict)


class ResourceOperationRequest(ResourceModel):
    target: ResourceTarget
    operation: ResourceName
    required_guarantee: ResourceGuarantee
    values: dict[str, JsonValue] = Field(default_factory=dict, repr=False)
    preconditions: ResourcePreconditions = Field(default_factory=ResourcePreconditions)
    destination: ResourceDestination | None = None


class ResourcePlanChange(ResourceModel):
    attribute: ResourceName
    before: JsonValue = None
    after: JsonValue = None
    redacted: bool


class ResourceInitialAccountState(ResourceModel):
    enabled: bool = Field(strict=True)


class ResourcePlan(ResourceModel):
    guarantee: ResourceGuarantee
    allowed_attributes: tuple[ResourceName, ...]
    preconditions: ResourcePreconditions
    serialization: Literal["urm_object", "none"]
    limitations: tuple[Literal["external_writer_race", "destination_parent_metadata"], ...]
    changes: tuple[ResourcePlanChange, ...]
    destination: ResourceDestination | None = None
    initial_account_state: ResourceInitialAccountState | None = None


class ResourcePlanReceipt(ResourceModel):
    operation_id: UUID
    plan: ResourcePlan


class ObserveVersion(ResourceModel):
    kind: Literal["observe"]


class ExactVersion(ResourceModel):
    kind: Literal["exact"]
    version: ResourceKey


class ResourceIntentString(ResourceModel):
    kind: Literal["string"]
    value: str = Field(strict=True)


class ResourceIntentInteger(ResourceModel):
    kind: Literal["integer"]
    value: int = Field(strict=True)


class ResourceIntentNumber(ResourceModel):
    kind: Literal["number"]
    value: FiniteFloat = Field(strict=True)


class ResourceIntentBoolean(ResourceModel):
    kind: Literal["boolean"]
    value: bool = Field(strict=True)


class ResourceIntentDatetime(ResourceModel):
    kind: Literal["datetime"]
    value: AwareDatetime


class ResourceIntentStringList(ResourceModel):
    kind: Literal["string_list"]
    value: list[str]


class ResourceIntentReference(ResourceModel):
    kind: Literal["reference"]
    value: ResourceRef


class ResourceIntentReferenceList(ResourceModel):
    kind: Literal["reference_list"]
    value: list[ResourceRef]


class ResourceIntentNull(ResourceModel):
    kind: Literal["null"]
    value: None


ResourceIntentValue = Annotated[
    ResourceIntentString
    | ResourceIntentInteger
    | ResourceIntentNumber
    | ResourceIntentBoolean
    | ResourceIntentDatetime
    | ResourceIntentStringList
    | ResourceIntentReference
    | ResourceIntentReferenceList
    | ResourceIntentNull,
    Field(discriminator="kind"),
]


class ResourceOperationIntent(ResourceModel):
    target: ResourceTarget
    operation: ResourceName
    required_guarantee: ResourceGuarantee
    values: dict[ResourceName, ResourceIntentValue] = Field(default_factory=dict)
    secret_refs: dict[ResourceName, SecretRef] = Field(default_factory=dict)
    version: Annotated[ObserveVersion | ExactVersion, Field(discriminator="kind")] | None = None
    destination: ResourceDestination | None = None

    @model_validator(mode="after")
    def separate_secrets(self) -> Self:
        if self.values.keys() & self.secret_refs.keys():
            raise ValueError("public values and secret references overlap")
        if any(not _is_secret_uri(ref) for ref in self.secret_refs.values()):
            raise ValueError("secret references must be transport URIs")
        return self


class ResourceActionInput(ResourceModel):
    """Provider actions subclass this model and add their typed ``config`` field."""

    model_config = ConfigDict(json_schema_extra={"x-urm-resource-action": True})
    request: ResourceOperationRequest


class ResourceOperationResult(ResourceModel):
    status: Literal["applied", "unchanged"]
    resource: ResourceObject | None = None
    changed_attributes: tuple[ResourceName, ...] = ()


class ResourceExecutionReceipt(ResourceOperationResult):
    """Identity of an API-persisted successful managed operation."""

    ref: ResourceRef

    @model_validator(mode="after")
    def consistent_resource(self) -> Self:
        if self.resource is not None and self.resource.ref != self.ref:
            raise ValueError("resource does not match the successful operation identity")
        return self


class ResourceError(RuntimeError):
    """Only a stable code leaves the adapter; backend exception text is never serialized."""

    def __init__(self, code: ResourceErrorCode) -> None:
        if code not in get_args(ResourceErrorCode):
            raise ValueError("unknown resource error code")
        self.code = code
        self.retryable = code in {"unavailable", "timeout"}
        self.effect: Literal["not_applied", "unknown"] = (
            "unknown" if code == "effect_unknown" else "not_applied"
        )
        super().__init__(f"Resource request failed: {code}")


def _unique(names: tuple[str, ...]) -> None:
    if len(names) != len(set(names)):
        raise ValueError("resource names must be unique")


def _is_secret_uri(value: object) -> bool:
    """A transport reference to a secret record; never the secret itself."""
    return (
        isinstance(value, str)
        and value.startswith(SECRET_REF_SCHEME)
        and bool(value[len(SECRET_REF_SCHEME) :].strip())
    )


def _write_channel(
    operation: ResourceOperationSpec, name: str
) -> Literal["generic", "secret", "security"]:
    if name in operation.secret_attributes:
        return "secret"
    return "security" if name in operation.security_attributes else "generic"


def _declared_attributes(operation: ResourceOperationSpec) -> tuple[ResourceName, ...]:
    """Every attribute channel the operation may write, in plan display order."""
    return operation.attributes + operation.secret_attributes + operation.security_attributes


def _validate_destination(
    spec: ResourceProviderSpec,
    target: ResourceTarget,
    destination: ResourceDestination | None,
    operation: ResourceOperationSpec,
) -> None:
    """`D1`..`D8`: the parent is a declared, gettable identity of the same source.

    `D5` is structural: `ResourceRef` and `ResourceKey` already reject a
    non-identity parent and a blank or over-long name. The provider guards the
    destination by that immutable identity and refuses `unsupported` before any
    effect when it cannot.
    """
    if operation.destination == "none":
        if destination is not None:
            raise ResourceError("invalid_request")
        return
    if destination is None or not isinstance(target, ResourceObjectTarget):
        raise ResourceError("invalid_request")
    parent = destination.parent
    parent_type = next((item for item in spec.types if item.name == parent.resource_type), None)
    if (
        parent.source_id != target.ref.source_id
        or parent == target.ref
        or parent_type is None
        or not parent_type.read.get
    ):
        raise ResourceError("invalid_request")


def resource_type(spec: ResourceProviderSpec, name: str) -> ResourceTypeSpec:
    for item in spec.types:
        if item.name == name:
            return item
    raise ResourceError("unsupported")


def validate_resource_provider(provider: type[Provider]) -> None:
    """Reject a capability without a handler before registering a plugin."""
    # Provider imports these wire models while initializing the SDK.
    from urm_worker.plugins.capabilities import Provider  # noqa: PLC0415

    spec = provider.resources
    if spec is None:
        return
    if not isinstance(spec, ResourceProviderSpec):
        raise ValueError("resources must be ResourceProviderSpec")
    methods = {
        "resource_probe": spec.probe,
        "resource_list": any(item.read.list for item in spec.types),
        "resource_get": any(item.read.get for item in spec.types),
    }
    for name, required in methods.items():
        handler = getattr(provider, name)
        if required and (
            handler is getattr(Provider, name) or not inspect.iscoroutinefunction(handler)
        ):
            raise ValueError("resource capability requires an async implementation")


def validate_resource_actions(manifest: Manifest) -> None:
    """Operations reference registered actions, never a second handler registry."""
    actions = {
        spec.name: (plugin.package, spec) for plugin in manifest.plugins for spec in plugin.actions
    }
    for plugin in manifest.plugins:
        for provider in plugin.providers:
            if provider.resources is None:
                continue
            for item in provider.resources.types:
                for operation in item.operations:
                    _validate_operation_action(
                        operation, actions.get(operation.action), plugin.package, provider
                    )


def _validate_operation_action(
    operation: ResourceOperationSpec,
    found: tuple[str, ActionSpec] | None,
    owner: str,
    provider: type[Provider],
) -> None:
    if found is None:
        raise ValueError("resource operation action is not registered")
    package, action = found
    if operation.managed_by == "access":
        return
    config = action.inputs.model_fields.get("config")
    if (
        package != owner
        or not issubclass(action.inputs, ResourceActionInput)
        or (
            action.outputs is not ResourceOperationResult
            or config is None
            or config.annotation is not provider.config_schema
            or action.form_check
        )
    ):
        raise ValueError("resource operation requires its owning typed resource action")


_VALUE_ADAPTERS: dict[ResourceValueType, TypeAdapter[Any]] = {
    "string": TypeAdapter(str),
    "integer": TypeAdapter(int),
    "number": TypeAdapter(FiniteFloat),
    "boolean": TypeAdapter(bool),
    "datetime": TypeAdapter(AwareDatetime),
    "string_list": TypeAdapter(list[str]),
    "reference": TypeAdapter(ResourceRef),
    "reference_list": TypeAdapter(list[ResourceRef]),
}


def _valid_value(attribute: ResourceAttributeSpec, value: JsonValue) -> bool:
    if value is None:
        return attribute.nullable
    try:
        _VALUE_ADAPTERS[attribute.value_type].validate_json(
            json.dumps(value, allow_nan=False), strict=True
        )
    except ValueError:
        return False
    return True


def _validate_preconditions(
    operation: ResourceOperationSpec,
    request: ResourceOperationRequest,
) -> None:
    preconditions = request.preconditions
    if operation.guarantee in {"backend_atomic", "observed_write"}:
        if preconditions.version is None:
            raise ResourceError("conflict")
        if preconditions.expectations:
            raise ResourceError("invalid_request")
    elif operation.guarantee == "observed_precondition":
        if not request.values or set(preconditions.expectations) != set(request.values) | set(
            operation.expectation_attributes
        ):
            raise ResourceError("invalid_request")
    elif preconditions.version is not None or preconditions.expectations:
        raise ResourceError("invalid_request")


def _validate_request_values(
    operation: ResourceOperationSpec,
    attributes: Mapping[str, ResourceAttributeSpec],
    values: Mapping[str, JsonValue],
) -> None:
    """`V1`..`V3`: each channel accepts only its own value form."""
    for name, value in values.items():
        channel = _write_channel(operation, name)
        if channel == "generic" and name not in operation.attributes:
            raise ResourceError("invalid_request")
        attribute = attributes[name]
        _validate_channel_value(channel, attribute, value)


def _validate_channel_value(
    channel: Literal["generic", "secret", "security"],
    attribute: ResourceAttributeSpec,
    value: JsonValue,
) -> None:
    if channel == "security":
        if _is_secret_uri(value) or not _valid_value(attribute, value):
            raise ResourceError("invalid_request")
    elif channel == "secret" or attribute.visibility == "secret":
        if not _is_secret_uri(value):
            raise ResourceError("invalid_secret")
    elif not _valid_value(attribute, value):
        raise ResourceError("invalid_request")


def validate_operation(
    spec: ResourceProviderSpec,
    request: ResourceOperationRequest,
) -> ResourceOperationSpec:
    """Validate intent only. Authorization and invocation belong to the managed run owner."""
    item = resource_type(spec, request.target.ref.resource_type)
    operation = next((op for op in item.operations if op.name == request.operation), None)
    if operation is None:
        raise ResourceError("unsupported")
    if operation.target != request.target.kind:
        raise ResourceError("invalid_request")
    if operation.managed_by == "access":
        raise ResourceError("unsupported")
    if request.required_guarantee != operation.guarantee:
        raise ResourceError("invalid_request")
    _validate_destination(spec, request.target, request.destination, operation)
    if operation.effect == "write" and _declared_attributes(operation) and not request.values:
        raise ResourceError("invalid_request")
    _validate_preconditions(operation, request)
    attributes = {attr.name: attr for attr in item.attributes}
    _validate_request_values(operation, attributes, request.values)
    for name, expectation in request.preconditions.expectations.items():
        attribute = attributes[name]
        if isinstance(expectation, ResourceExpectationPresent) and not _valid_value(
            attribute, expectation.value
        ):
            raise ResourceError("invalid_request")
    return operation


def validate_resource_intent(
    spec: ResourceProviderSpec,
    intent: ResourceOperationIntent,
) -> ResourceOperationSpec:
    """Validate graph values and transport-only secret references against the descriptor."""
    item = resource_type(spec, intent.target.ref.resource_type)
    operation = next((op for op in item.operations if op.name == intent.operation), None)
    if operation is None or operation.managed_by == "access":
        raise ResourceError("unsupported")
    if operation.target != intent.target.kind or operation.guarantee != intent.required_guarantee:
        raise ResourceError("invalid_request")
    _validate_destination(spec, intent.target, intent.destination, operation)
    # A write with a declared writable name must be supplied with at least one of
    # them; a stated value equal to the observation still counts as supplied. An
    # operation without writable names (a destination-only move) stays valid.
    if (
        operation.effect == "write"
        and _declared_attributes(operation)
        and not intent.values
        and not intent.secret_refs
    ):
        raise ResourceError("invalid_request")
    attributes = {attribute.name: attribute for attribute in item.attributes}
    _validate_intent_channels(operation, attributes, intent)
    return operation


def _validate_intent_channels(
    operation: ResourceOperationSpec,
    attributes: Mapping[str, ResourceAttributeSpec],
    intent: ResourceOperationIntent,
) -> None:
    for name, value in intent.values.items():
        attribute = attributes.get(name)
        channel = _write_channel(operation, name)
        if (
            attribute is None
            or (channel == "generic" and name not in operation.attributes)
            or channel == "secret"
            or attribute.visibility != "public"
            or (value.kind == "null" and not attribute.nullable)
            or value.kind not in {"null", attribute.value_type}
            or (
                channel == "security"
                and isinstance(value, ResourceIntentString)
                and _is_secret_uri(value.value)
            )
        ):
            raise ResourceError("invalid_request")
    for name in intent.secret_refs:
        attribute = attributes.get(name)
        if (
            (name not in operation.secret_attributes and name not in operation.attributes)
            or attribute is None
            or attribute.visibility != "secret"
        ):
            raise ResourceError("invalid_secret")


def materialize_resource_intent(
    spec: ResourceProviderSpec,
    intent: ResourceOperationIntent,
    source_id: UUID,
    observation: ResourceObject | None = None,
) -> ResourceOperationRequest:
    operation = validate_resource_intent(spec, intent)
    if intent.target.ref.source_id != source_id:
        raise ResourceError("invalid_request")
    values = {name: value.model_dump(mode="json")["value"] for name, value in intent.values.items()}
    values.update(intent.secret_refs)
    version = intent.version.version if isinstance(intent.version, ExactVersion) else None
    if isinstance(intent.version, ObserveVersion):
        if observation is None or (
            operation.guarantee in {"backend_atomic", "observed_write"}
            and observation.version is None
        ):
            raise ResourceError("conflict")
        version = observation.version
    expectations = _intent_expectations(operation, values, observation)
    request = ResourceOperationRequest(
        target=intent.target,
        operation=intent.operation,
        required_guarantee=intent.required_guarantee,
        values=values,
        preconditions=ResourcePreconditions(version=version, expectations=expectations),
        destination=intent.destination,
    )
    build_resource_plan(spec, request, observation)
    return request


def _intent_expectations(
    operation: ResourceOperationSpec,
    values: Mapping[str, JsonValue],
    observation: ResourceObject | None,
) -> dict[str, ResourceAttributeExpectation]:
    expectations: dict[str, ResourceAttributeExpectation] = {}
    if operation.guarantee == "observed_precondition":
        if observation is None:
            raise ResourceError("invalid_request")
        for name in values.keys() | set(operation.expectation_attributes):
            if name in observation.redacted_fields or name in observation.unavailable_fields:
                raise ResourceError("conflict")
            expectations[name] = (
                ResourceExpectationPresent(kind="present", value=observation.attributes[name])
                if name in observation.attributes
                else ResourceExpectationAbsent(kind="absent")
            )
    return expectations


def sanitize_operation_result(
    spec: ResourceProviderSpec,
    request: ResourceOperationRequest,
    result: ResourceOperationResult,
) -> ResourceOperationResult:
    """A successful create must identify its backend object; a bad reply proves no safe retry."""
    operation = validate_operation(spec, request)
    target = request.target.ref
    item = resource_type(spec, target.resource_type)
    if (
        len(result.changed_attributes) != len(set(result.changed_attributes))
        or set(result.changed_attributes) - set(_declared_attributes(operation))
        or set(result.changed_attributes) - set(request.values)
    ):
        raise ResourceError("effect_unknown")
    resource = result.resource
    if resource is None:
        if request.target.kind == "collection":
            raise ResourceError("effect_unknown")
        return result
    if (
        resource.ref.source_id != target.source_id
        or resource.ref.resource_type != target.resource_type
    ):
        raise ResourceError("effect_unknown")
    if isinstance(request.target, ResourceObjectTarget) and resource.ref != request.target.ref:
        raise ResourceError("effect_unknown")
    try:
        _live(resource.freshness)
        resource = sanitize_resource(item, resource)
    except ResourceError:
        raise ResourceError("effect_unknown") from None
    return result.model_copy(update={"resource": resource})


def verify_resource_expectations(
    request: ResourceOperationRequest, observation: ResourceObject
) -> None:
    """Compare public observations; this is not a backend compare-and-swap."""
    if (
        not isinstance(request.target, ResourceObjectTarget)
        or observation.ref != request.target.ref
    ):
        raise ResourceError("conflict")
    _live(observation.freshness)
    if (
        request.preconditions.version is not None
        and request.preconditions.version != observation.version
    ):
        raise ResourceError("conflict")
    for name, expected in request.preconditions.expectations.items():
        if name in observation.redacted_fields or name in observation.unavailable_fields:
            raise ResourceError("conflict")
        present = name in observation.attributes
        if isinstance(expected, ResourceExpectationAbsent):
            if present:
                raise ResourceError("conflict")
        elif not present or observation.attributes[name] != expected.value:
            raise ResourceError("conflict")


def verify_resource_readback(
    spec: ResourceProviderSpec,
    request: ResourceOperationRequest,
    observation: ResourceObject,
) -> ResourceObject:
    """Validate a post-write observation; failure cannot prove the effect did not happen."""
    try:
        operation = validate_operation(spec, request)
        if operation.guarantee != "observed_precondition" or not isinstance(
            request.target, ResourceObjectTarget
        ):
            raise ResourceError("invalid_request")
        if observation.ref != request.target.ref:
            raise ResourceError("identity_mismatch")
        _live(observation.freshness)
        projected = sanitize_resource(
            resource_type(spec, observation.ref.resource_type), observation
        )
        for name, expected in request.values.items():
            if (
                name in projected.redacted_fields
                or name in projected.unavailable_fields
                or name not in projected.attributes
                or projected.attributes[name] != expected
            ):
                raise ResourceError("conflict")
        return projected
    except ResourceError:
        raise ResourceError("effect_unknown") from None


def build_resource_plan(
    spec: ResourceProviderSpec,
    request: ResourceOperationRequest,
    observation: ResourceObject | None = None,
) -> ResourcePlan:
    operation = validate_operation(spec, request)
    item = resource_type(spec, request.target.ref.resource_type)
    if isinstance(request.target, ResourceObjectTarget):
        if observation is None or observation.ref != request.target.ref:
            raise ResourceError("invalid_request")
        _live(observation.freshness)
        if (
            observation.attributes.get(item.identity_attribute) != observation.ref.external_id
            or item.identity_attribute in observation.redacted_fields
            or item.identity_attribute in observation.unavailable_fields
        ):
            raise ResourceError("invalid_provider_response")
        if operation.name not in observation.supported_operations:
            raise ResourceError("unsupported")
        if operation.guarantee in {"backend_atomic", "observed_write", "observed_precondition"}:
            verify_resource_expectations(request, observation)
    elif observation is not None:
        raise ResourceError("invalid_request")
    changes = _resource_plan_changes(item, request, observation)
    limitations: list[Literal["external_writer_race", "destination_parent_metadata"]] = []
    if operation.guarantee in {"observed_write", "observed_precondition"}:
        limitations.append("external_writer_race")
    if operation.destination_effect == "operational_metadata":
        limitations.append("destination_parent_metadata")
    return ResourcePlan(
        guarantee=operation.guarantee,
        allowed_attributes=_declared_attributes(operation),
        preconditions=request.preconditions,
        serialization="urm_object"
        if operation.guarantee in {"backend_atomic", "observed_write", "observed_precondition"}
        else "none",
        limitations=tuple(limitations),
        changes=tuple(changes),
        destination=request.destination,
    )


def _resource_plan_changes(
    item: ResourceTypeSpec,
    request: ResourceOperationRequest,
    observation: ResourceObject | None,
) -> list[ResourcePlanChange]:
    attributes = {attribute.name: attribute for attribute in item.attributes}
    changes: list[ResourcePlanChange] = []
    for name, value in request.values.items():
        redacted = attributes[name].visibility != "public"
        if observation is not None and not redacted and _unchanged_value(observation, name, value):
            continue
        changes.append(
            ResourcePlanChange(
                attribute=name,
                before=None
                if redacted or observation is None
                else observation.attributes.get(name),
                after=None if redacted else value,
                redacted=redacted,
            )
        )
    return changes


def _unchanged_value(observation: ResourceObject, name: str, value: JsonValue) -> bool:
    if name in observation.unavailable_fields or name in observation.redacted_fields:
        raise ResourceError("conflict")
    return name in observation.attributes and observation.attributes[name] == value


def sanitize_resource(item: ResourceTypeSpec, resource: ResourceObject) -> ResourceObject:
    """Project declared public values only; never trust a provider's own redaction."""
    attributes = {attribute.name: attribute for attribute in item.attributes}
    supplied = (
        set(resource.attributes) | set(resource.redacted_fields) | set(resource.unavailable_fields)
    )
    operations = {operation.name for operation in item.operations}
    if supplied - attributes.keys() or set(resource.supported_operations) - operations:
        raise ResourceError("invalid_provider_response")
    if resource.ref.resource_type != item.name or (
        resource.attributes.get(item.identity_attribute) != resource.ref.external_id
    ):
        raise ResourceError("invalid_provider_response")
    public: dict[str, JsonValue] = {}
    redacted: list[str] = []
    unavailable: list[str] = []
    for name, attribute in attributes.items():
        if attribute.visibility != "public" or name in resource.redacted_fields:
            redacted.append(name)
        elif name not in resource.attributes or name in resource.unavailable_fields:
            unavailable.append(name)
        elif _valid_value(attribute, resource.attributes[name]):
            public[name] = resource.attributes[name]
        else:
            raise ResourceError("invalid_provider_response")
    if item.identity_attribute not in public:
        raise ResourceError("invalid_provider_response")
    return resource.model_copy(
        update={
            "attributes": public,
            "redacted_fields": tuple(redacted),
            "unavailable_fields": tuple(unavailable),
        }
    )


def _live(freshness: ResourceFreshness) -> None:
    if freshness.origin != "live":
        raise ResourceError("invalid_provider_response")


async def _read(
    provider: Provider,
    ctx: ActionContext,
    config: BaseModel,
    request: ResourceReadRequest,
) -> ResourcePage | ResourceObject | ResourceProbeResult:
    spec = provider.resources
    if spec is None:
        raise ResourceError("unsupported")
    if isinstance(request, ResourceProbeRequest):
        if not spec.probe:
            raise ResourceError("unsupported")
        probe = ResourceProbeResult.model_validate(
            await provider.resource_probe(ctx, config, request)
        )
        _live(probe.freshness)
        return probe
    if isinstance(request, ResourceGetRequest):
        item = resource_type(spec, request.ref.resource_type)
        if not item.read.get:
            raise ResourceError("unsupported")
        resource = ResourceObject.model_validate(await provider.resource_get(ctx, config, request))
        if resource.ref != request.ref:
            raise ResourceError("invalid_provider_response")
        _live(resource.freshness)
        return sanitize_resource(item, resource)
    item = resource_type(spec, request.resource_type)
    if not item.read.list or (request.query is not None and not item.read.search):
        raise ResourceError("unsupported")
    page = ResourcePage.model_validate(await provider.resource_list(ctx, config, request))
    _live(page.freshness)
    return _validate_resource_page(page, item, request)


def _validate_resource_page(
    page: ResourcePage, item: ResourceTypeSpec, request: ResourceListRequest
) -> ResourcePage:
    if len(page.items) > request.limit or (
        page.next_cursor is not None and page.next_cursor == request.cursor
    ):
        raise ResourceError("invalid_provider_response")
    seen: set[str] = set()
    projected: list[ResourceObject] = []
    for resource in page.items:
        if resource.ref.source_id != request.source_id or resource.ref.external_id in seen:
            raise ResourceError("invalid_provider_response")
        seen.add(resource.ref.external_id)
        _live(resource.freshness)
        projected.append(sanitize_resource(item, resource))
    return page.model_copy(update={"items": tuple(projected)})


async def dispatch_resource_read(
    *,
    pin: ResourceProviderPin,
    ctx: ActionContext,
    config: Mapping[str, object],
    request: ResourceReadRequest,
) -> ResourcePage | ResourceObject | ResourceProbeResult:
    """Read via the sole loader and its frozen identity; no API or DB ownership here."""
    # The sole loader imports resource descriptor validation during SDK initialization.
    from urm_worker.plugins.loader import select_resource_provider  # noqa: PLC0415

    provider = select_resource_provider(pin)
    try:
        parsed = provider.config_schema.model_validate(config)
    except ValidationError:
        raise ResourceError("invalid_request") from None
    try:
        return await _read(provider(), ctx, parsed, request)
    except ResourceError:
        raise
    except ValidationError:
        raise ResourceError("invalid_provider_response") from None
    except TimeoutError:
        raise ResourceError("timeout") from None
    except Exception:
        raise ResourceError("unavailable") from None

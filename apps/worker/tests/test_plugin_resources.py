from __future__ import annotations

import asyncio
import json
import shutil
from dataclasses import replace
from datetime import UTC, datetime
from pathlib import Path
from typing import Any
from uuid import UUID

import httpx
import pytest
from pydantic import BaseModel, JsonValue, ValidationError

from urm_worker import resource_reads
from urm_worker.config import WorkerConfig
from urm_worker.internal_api import ClaimedResourceRead, ResourceReadEndpoint, _manifest_payload
from urm_worker.plugins import (
    SECRET_REF_SCHEME,
    ActionContext,
    Provider,
    Secret,
    SecretRef,
    loader,
)
from urm_worker.plugins.loader import ResourceProviderPin
from urm_worker.plugins.resources import (
    ResourceAttributeSpec,
    ResourceCollectionRef,
    ResourceCollectionTarget,
    ResourceDestination,
    ResourceError,
    ResourceFreshness,
    ResourceGetRequest,
    ResourceListRequest,
    ResourceObject,
    ResourceObjectTarget,
    ResourceOperationIntent,
    ResourceOperationRequest,
    ResourceOperationResult,
    ResourceOperationSpec,
    ResourcePage,
    ResourcePlan,
    ResourcePreconditions,
    ResourceProbeRequest,
    ResourceProbeResult,
    ResourceProviderSpec,
    ResourceRef,
    ResourceTypeSpec,
    build_resource_plan,
    dispatch_resource_read,
    materialize_resource_intent,
    sanitize_operation_result,
    sanitize_resource,
    validate_operation,
    validate_resource_actions,
    validate_resource_intent,
    verify_resource_readback,
)

SOURCE = UUID("00000000-0000-0000-0000-000000000001")


def test_resource_plan_initial_account_state_wire_contract() -> None:
    data = {
        "guarantee": "create",
        "allowed_attributes": [],
        "preconditions": {},
        "serialization": "none",
        "limitations": [],
        "changes": [],
    }
    assert ResourcePlan.model_validate(data).initial_account_state is None
    plan = ResourcePlan.model_validate({**data, "initial_account_state": {"enabled": True}})
    assert plan.initial_account_state is not None
    assert plan.initial_account_state.enabled is True
    for invalid in ({"enabled": "true"}, {"enabled": False, "extra": True}):
        with pytest.raises(ValidationError):
            ResourcePlan.model_validate({**data, "initial_account_state": invalid})


REF = ResourceRef(source_id=SOURCE, resource_type="user", external_id="immutable-1")
MOVE_PARENT = {"source_id": str(SOURCE), "resource_type": "ou", "external_id": "immutable-2"}


def _attribute(
    name: str,
    *,
    value_type: str = "string",
    mutation_class: str = "ordinary",
    mutable: bool = False,
    visibility: str = "public",
) -> dict[str, Any]:
    return {
        "name": name,
        "title": name,
        "value_type": value_type,
        "mutation_class": mutation_class,
        "mutable": mutable,
        "visibility": visibility,
    }


IDENTITY = _attribute("id", mutation_class="protected")
LABEL = _attribute("name", mutable=True)
PASSWORD = _attribute("password", mutation_class="protected", mutable=True, visibility="secret")
ENABLED = _attribute("enabled", value_type="boolean", mutation_class="security", mutable=True)
STATE = _attribute("state", mutation_class="security", mutable=True)


def _descriptor(guarantee: str, effect: str, **extra: object) -> dict[str, Any]:
    return {
        "name": "edit",
        "action": "user.edit",
        "permission": "user.edit",
        "target": "object",
        "effect": effect,
        "idempotency": "safe",
        "guarantee": guarantee,
        **extra,
    }


def _channel_spec(
    *operations: dict[str, Any],
    attributes: list[dict[str, Any]] | None = None,
    parent_read: bool = True,
) -> ResourceProviderSpec:
    """One user type carrying every write channel plus an ``ou`` parent type."""
    return ResourceProviderSpec.model_validate(
        {
            "version": 1,
            "types": [
                {
                    "name": "user",
                    "title": "User",
                    "identity_attribute": "id",
                    "attributes": [IDENTITY, LABEL, PASSWORD, ENABLED, STATE]
                    if attributes is None
                    else attributes,
                    "operations": list(operations),
                },
                {
                    "name": "ou",
                    "title": "OU",
                    "identity_attribute": "id",
                    "read": {"get": parent_read},
                    "attributes": [IDENTITY],
                },
            ],
        }
    )


def _observed(*operations: str, attributes: dict[str, JsonValue] | None = None) -> ResourceObject:
    return ResourceObject(
        ref=REF,
        attributes={"id": REF.external_id, **(attributes or {})},
        version="revision-1",
        freshness=ResourceFreshness(origin="live", observed_at=datetime.now(UTC)),
        supported_operations=operations,
    )


def _read_pin() -> ResourceProviderPin:
    plugin = next(p for p in loader.load_manifest().plugins if p.package == "mounted.resources")
    return ResourceProviderPin(
        package=plugin.package, kind="fixture.resources", content_digest=plugin.content_digest
    )


def test_guarantee_observation_and_result_boundary() -> None:
    spec = ResourceProviderSpec.model_validate(
        {
            "version": 1,
            "types": [
                {
                    "name": "user",
                    "title": "User",
                    "identity_attribute": "id",
                    "attributes": [
                        {
                            "name": "id",
                            "title": "ID",
                            "value_type": "string",
                            "mutation_class": "protected",
                        },
                        {
                            "name": "label",
                            "title": "Label",
                            "value_type": "string",
                            "mutation_class": "ordinary",
                            "mutable": True,
                            "nullable": True,
                        },
                    ],
                    "operations": [
                        {
                            "name": "edit",
                            "action": "user.edit",
                            "permission": "user.edit",
                            "target": "object",
                            "effect": "write",
                            "idempotency": "safe",
                            "guarantee": "observed_precondition",
                            "attributes": ["label"],
                        }
                    ],
                }
            ],
        }
    )
    request = ResourceOperationRequest.model_validate(
        {
            "target": {"kind": "object", "ref": REF.model_dump(mode="json")},
            "operation": "edit",
            "required_guarantee": "observed_precondition",
            "values": {"label": "after"},
            "preconditions": {"expectations": {"label": {"kind": "present", "value": None}}},
        }
    )
    observation = ResourceObject(
        ref=REF,
        attributes={"id": REF.external_id, "label": None},
        freshness=ResourceFreshness(origin="live", observed_at=datetime.now(UTC)),
        supported_operations=("edit",),
    )
    plan = build_resource_plan(spec, request, observation)
    intent = ResourceOperationIntent.model_validate(
        {
            "target": request.target.model_dump(mode="json"),
            "operation": "edit",
            "required_guarantee": "observed_precondition",
            "values": {"label": {"kind": "string", "value": "after"}},
        }
    )
    assert materialize_resource_intent(spec, intent, SOURCE, observation) == request
    observe_without_version = ResourceOperationIntent.model_validate(
        {**intent.model_dump(mode="json"), "version": {"kind": "observe"}}
    )
    assert (
        materialize_resource_intent(spec, observe_without_version, SOURCE, observation) == request
    )
    assert plan.serialization == "urm_object"
    assert plan.limitations == ("external_writer_race",)
    assert plan.changes[0].after == "after"
    resource_operation_result = ResourceOperationResult(
        status="applied", changed_attributes=("label", "label")
    )
    with pytest.raises(ResourceError, match="effect_unknown"):
        sanitize_operation_result(
            spec,
            request,
            resource_operation_result,
        )
    observation_copy = observation.model_copy(update={"attributes": {"id": REF.external_id}})
    with pytest.raises(ResourceError, match="conflict"):
        build_resource_plan(spec, request, observation_copy)
    request_copy = request.model_copy(update={"required_guarantee": "backend_atomic"})
    with pytest.raises(ResourceError, match="invalid_request"):
        validate_operation(spec, request_copy)
    request_copy = request.model_copy(update={"preconditions": ResourcePreconditions()})
    with pytest.raises(ResourceError, match="invalid_request"):
        validate_operation(spec, request_copy)
    absent = request.model_copy(
        update={
            "preconditions": ResourcePreconditions.model_validate(
                {"expectations": {"label": {"kind": "absent"}}}
            )
        }
    )
    missing = observation.model_copy(update={"attributes": {"id": REF.external_id}})
    assert build_resource_plan(spec, absent, missing).changes
    with pytest.raises(ResourceError, match="conflict"):
        build_resource_plan(spec, absent, observation)
    missing_copy = missing.model_copy(update={"unavailable_fields": ("label",)})
    with pytest.raises(ResourceError, match="conflict"):
        build_resource_plan(spec, absent, missing_copy)
    missing_copy = missing.model_copy(update={"unavailable_fields": ("label",)})
    with pytest.raises(ResourceError, match="conflict"):
        materialize_resource_intent(spec, intent, SOURCE, missing_copy)
    after = observation.model_copy(update={"attributes": {"id": REF.external_id, "label": "after"}})
    assert verify_resource_readback(spec, request, after).attributes["label"] == "after"
    for invalid in (
        observation,
        missing,
        after.model_copy(update={"redacted_fields": ("label",)}),
        after.model_copy(update={"ref": REF.model_copy(update={"external_id": "other"})}),
    ):
        with pytest.raises(ResourceError, match="effect_unknown"):
            verify_resource_readback(spec, request, invalid)


def test_guarantee_registration_and_input_rejection() -> None:
    descriptor = _descriptor("read_only", "read", expectation_attributes=["id"])
    with pytest.raises(ValidationError):
        ResourceOperationSpec.model_validate(descriptor)
    payload = {
        "name": "user",
        "title": "User",
        "identity_attribute": "id",
        "attributes": [
            {
                "name": "id",
                "title": "ID",
                "value_type": "string",
                "mutation_class": "protected",
            },
            {
                "name": "credential",
                "title": "Credential",
                "value_type": "string",
                "mutation_class": "protected",
                "mutable": True,
            },
        ],
        "operations": [_descriptor("backend_atomic", "write", attributes=["credential"])],
    }
    with pytest.raises(ValidationError):
        ResourceTypeSpec.model_validate(payload)
    read_spec = ResourceProviderSpec.model_validate(
        {
            "version": 1,
            "types": [
                {
                    "name": "user",
                    "title": "User",
                    "identity_attribute": "id",
                    "attributes": [
                        {
                            "name": "id",
                            "title": "ID",
                            "value_type": "string",
                            "mutation_class": "protected",
                        }
                    ],
                    "operations": [_descriptor("read_only", "read")],
                }
            ],
        }
    )
    request = ResourceOperationRequest.model_validate(
        {
            "target": {"kind": "object", "ref": REF.model_dump(mode="json")},
            "operation": "edit",
            "required_guarantee": "read_only",
            "preconditions": {"version": "extra"},
        }
    )
    with pytest.raises(ResourceError, match="invalid_request"):
        validate_operation(read_spec, request)


def _atomic_request(operation: str, values: dict[str, Any]) -> ResourceOperationRequest:
    return ResourceOperationRequest.model_validate(
        {
            "target": {"kind": "object", "ref": REF.model_dump(mode="json")},
            "operation": operation,
            "required_guarantee": "backend_atomic",
            "values": values,
            "preconditions": {"version": "revision-1"},
        }
    )


def test_secret_channel_keeps_values_transport_only() -> None:
    spec = _channel_spec(
        _descriptor("backend_atomic", "write", name="rotate", secret_attributes=["password"])
    )
    assert validate_operation(
        spec, _atomic_request("rotate", {"password": "secret://vault/password"})
    )
    atomic_request = _atomic_request("rotate", {"password": "plaintext-password"})
    with pytest.raises(ResourceError, match="invalid_secret"):
        validate_operation(spec, atomic_request)
    intent = ResourceOperationIntent.model_validate(
        {
            "target": {"kind": "object", "ref": REF.model_dump(mode="json")},
            "operation": "rotate",
            "required_guarantee": "backend_atomic",
            "secret_refs": {"password": "secret://vault/password"},
            "version": {"kind": "exact", "version": "revision-1"},
        }
    )
    observation = _observed("rotate")
    request = materialize_resource_intent(spec, intent, SOURCE, observation)
    assert request.values == {"password": "secret://vault/password"}
    plan = build_resource_plan(spec, request, observation)
    assert plan.allowed_attributes == ("password",)
    assert plan.changes[0].redacted
    assert plan.changes[0].after is None
    payload = {**intent.model_dump(mode="json"), "secret_refs": {"password": "plaintext-password"}}
    with pytest.raises(ValidationError, match="transport URIs"):
        ResourceOperationIntent.model_validate(payload)
    through_values = ResourceOperationIntent.model_validate(
        {
            **intent.model_dump(mode="json"),
            "secret_refs": {},
            "values": {"password": {"kind": "string", "value": "plaintext-password"}},
        }
    )
    with pytest.raises(ResourceError, match="invalid_request"):
        validate_resource_intent(spec, through_values)


def test_secret_name_stays_out_of_the_generic_attribute_channel() -> None:
    for guarantee, effect in (("backend_atomic", "write"), ("observed_precondition", "write")):
        descriptor = _descriptor(guarantee, effect, name="update", attributes=["password"])
        with pytest.raises(ValidationError, match="generic writes require ordinary public"):
            _channel_spec(descriptor)
    created = _channel_spec(
        _descriptor(
            "create",
            "create",
            target="collection",
            name="make",
            attributes=["name", "password"],
        )
    )
    assert created.types[0].operations[0].attributes == ("name", "password")


def test_create_intent_reaches_a_secret_declared_in_attributes() -> None:
    spec = _channel_spec(
        _descriptor(
            "create",
            "create",
            target="collection",
            name="make",
            attributes=["name", "password"],
        )
    )
    intent = ResourceOperationIntent.model_validate(
        {
            "target": {
                "kind": "collection",
                "ref": {"source_id": str(SOURCE), "resource_type": "user"},
            },
            "operation": "make",
            "required_guarantee": "create",
            "secret_refs": {"password": "secret://vault/password"},
        }
    )
    request = materialize_resource_intent(spec, intent, SOURCE)
    assert request.values == {"password": "secret://vault/password"}
    assert validate_operation(spec, request)
    assert build_resource_plan(spec, request).changes[0].redacted
    assert all(
        isinstance(value, str) and value.startswith(SECRET_REF_SCHEME)
        for value in request.values.values()
    )
    public_ref = ResourceOperationIntent.model_validate(
        {**intent.model_dump(mode="json"), "secret_refs": {"name": "secret://vault/name"}}
    )
    with pytest.raises(ResourceError, match="invalid_secret"):
        validate_resource_intent(spec, public_ref)
    undeclared = ResourceOperationIntent.model_validate(
        {**intent.model_dump(mode="json"), "secret_refs": {"id": "secret://vault/id"}}
    )
    with pytest.raises(ResourceError, match="invalid_secret"):
        validate_resource_intent(spec, undeclared)
    request_copy = request.model_copy(update={"values": {"password": "plaintext"}})
    with pytest.raises(ResourceError, match="invalid_secret"):
        validate_operation(spec, request_copy)


@pytest.mark.parametrize(
    "declared",
    [
        _attribute("password", mutation_class="ordinary", mutable=True, visibility="secret"),
        _attribute("password", mutation_class="protected", mutable=True),
        _attribute("password", mutation_class="protected", visibility="secret"),
    ],
)
def test_secret_channel_requires_declared_secret_protected(
    declared: dict[str, Any],
) -> None:
    descriptor = _descriptor(
        "backend_atomic", "write", name="rotate", secret_attributes=["password"]
    )
    with pytest.raises(ValidationError, match="secret attributes must be declared"):
        _channel_spec(
            descriptor,
            attributes=[IDENTITY, declared],
        )


@pytest.mark.parametrize(
    "extra",
    [
        {"attributes": ["name"], "secret_attributes": ["name"]},
        {"expectation_attributes": ["password"], "secret_attributes": ["password"]},
        {"secret_attributes": ["state"], "security_attributes": ["state"]},
    ],
)
def test_write_channels_must_be_disjoint(extra: dict[str, Any]) -> None:
    guarantee = "observed_precondition" if "expectation_attributes" in extra else "backend_atomic"
    descriptor = _descriptor(guarantee, "write", name="update", **extra)
    with pytest.raises(ValidationError, match="write channels must be disjoint"):
        _channel_spec(descriptor)


def test_secret_channel_requires_an_atomic_write_or_a_create() -> None:
    descriptor = _descriptor(
        "observed_precondition", "write", name="rotate", secret_attributes=["password"]
    )
    with pytest.raises(ValidationError, match="secret attributes require an atomic write"):
        _channel_spec(descriptor)
    made = _channel_spec(
        _descriptor(
            "create", "create", target="collection", name="make", secret_attributes=["password"]
        )
    )
    assert made.types[0].operations[0].secret_attributes == ("password",)


def test_security_channel_requires_a_managed_atomic_write() -> None:
    spec = _channel_spec(
        _descriptor("backend_atomic", "write", name="secure", security_attributes=["enabled"])
    )
    operation = validate_operation(spec, _atomic_request("secure", {"enabled": True}))
    assert operation.security_attributes == ("enabled",)
    for guarantee, effect, target in (
        ("observed_precondition", "write", "object"),
        ("create", "create", "collection"),
    ):
        descriptor = _descriptor(
            guarantee,
            effect,
            target=target,
            name="secure",
            security_attributes=["enabled"],
        )
        with pytest.raises(ValidationError, match="security attributes require a managed atomic"):
            _channel_spec(descriptor)


@pytest.mark.parametrize(
    "declared",
    [
        _attribute("enabled", value_type="boolean", mutation_class="security"),
        _attribute(
            "enabled",
            value_type="boolean",
            mutation_class="security",
            mutable=True,
            visibility="redacted",
        ),
    ],
)
def test_security_mutation_class_requires_a_mutable_public_attribute(
    declared: dict[str, Any],
) -> None:
    with pytest.raises(ValidationError, match="security mutation class requires a mutable public"):
        _channel_spec(attributes=[IDENTITY, declared])


@pytest.mark.parametrize(
    ("guarantee", "effect", "target"),
    [
        ("backend_atomic", "write", "object"),
        ("observed_precondition", "write", "object"),
        ("create", "create", "collection"),
    ],
)
def test_security_mutation_class_cannot_enter_the_generic_attribute_channel(
    guarantee: str, effect: str, target: str
) -> None:
    descriptor = _descriptor(
        guarantee, effect, target=target, name="secure", attributes=["enabled"]
    )
    with pytest.raises(ValidationError, match="security mutation class"):
        _channel_spec(descriptor)


def test_security_channel_accepts_typed_values_only() -> None:
    spec = _channel_spec(
        _descriptor("backend_atomic", "write", name="secure", security_attributes=["state"])
    )
    assert validate_operation(spec, _atomic_request("secure", {"state": "active"}))
    atomic_request = _atomic_request("secure", {"state": "secret://vault/state"})
    with pytest.raises(ResourceError, match="invalid_request"):
        validate_operation(spec, atomic_request)
    atomic_request = _atomic_request("secure", {"state": 9})
    with pytest.raises(ResourceError, match="invalid_request"):
        validate_operation(spec, atomic_request)
    request = _atomic_request("secure", {"state": "active"})
    projected = sanitize_operation_result(
        spec, request, ResourceOperationResult(status="applied", changed_attributes=("state",))
    )
    assert projected.changed_attributes == ("state",)
    resource_operation_result = ResourceOperationResult(
        status="applied", changed_attributes=("password",)
    )
    with pytest.raises(ResourceError, match="effect_unknown"):
        sanitize_operation_result(
            spec,
            request,
            resource_operation_result,
        )
    intent = ResourceOperationIntent.model_validate(
        {
            "target": {"kind": "object", "ref": REF.model_dump(mode="json")},
            "operation": "secure",
            "required_guarantee": "backend_atomic",
            "values": {"state": {"kind": "string", "value": "secret://vault/state"}},
            "version": {"kind": "exact", "version": "revision-1"},
        }
    )
    with pytest.raises(ResourceError, match="invalid_request"):
        validate_resource_intent(spec, intent)


def test_plan_lists_every_write_channel_in_declaration_order() -> None:
    spec = _channel_spec(
        _descriptor(
            "backend_atomic",
            "write",
            name="secure",
            attributes=["name"],
            secret_attributes=["password"],
            security_attributes=["state"],
        )
    )
    intent = ResourceOperationIntent.model_validate(
        {
            "target": {"kind": "object", "ref": REF.model_dump(mode="json")},
            "operation": "secure",
            "required_guarantee": "backend_atomic",
            "values": {"state": {"kind": "string", "value": "active"}},
            "version": {"kind": "exact", "version": "revision-1"},
        }
    )
    observation = _observed("secure", attributes={"state": "disabled"})
    request = materialize_resource_intent(spec, intent, SOURCE, observation)
    plan = build_resource_plan(spec, request, observation)
    assert plan.allowed_attributes == ("name", "password", "state")
    assert plan.changes[0].attribute == "state"
    assert plan.changes[0].after == "active"
    assert plan.destination is None
    assert plan.limitations == ()


def test_destination_requires_a_managed_atomic_object_write() -> None:
    moved = _channel_spec(
        _descriptor("backend_atomic", "write", name="move", destination="required")
    )
    assert moved.types[0].operations[0].destination == "required"
    descriptor = _descriptor("observed_precondition", "write", name="move", destination="required")
    with pytest.raises(ValidationError, match="destination requires a managed atomic"):
        _channel_spec(descriptor)
    descriptor = _descriptor(
        "create", "create", target="collection", name="move", destination="required"
    )
    with pytest.raises(ValidationError, match="destination requires a managed atomic"):
        _channel_spec(descriptor)


def test_destination_admission_checks_parent_identity_and_type() -> None:
    spec = _channel_spec(
        _descriptor("backend_atomic", "write", name="move", destination="required")
    )

    def request(
        parent: dict[str, str] | None = None, name: str = "moved"
    ) -> ResourceOperationRequest:
        payload: dict[str, Any] = {
            "target": {"kind": "object", "ref": REF.model_dump(mode="json")},
            "operation": "move",
            "required_guarantee": "backend_atomic",
            "preconditions": {"version": "revision-1"},
        }
        if parent is not None:
            payload["destination"] = {"parent": parent, "name": name}
        return ResourceOperationRequest.model_validate(payload)

    assert validate_operation(spec, request(MOVE_PARENT)).destination is not None
    group_request = request()
    with pytest.raises(ResourceError, match="invalid_request"):
        validate_operation(spec, group_request)
    unmoved = _channel_spec(_descriptor("backend_atomic", "write", name="move"))
    group_request = request(MOVE_PARENT)
    with pytest.raises(ResourceError, match="invalid_request"):
        validate_operation(unmoved, group_request)
    assert validate_operation(spec, request({**MOVE_PARENT, "external_id": "immutable-9"}))
    for parent in (
        {**MOVE_PARENT, "source_id": str(UUID(int=2))},
        REF.model_dump(mode="json"),
        {**MOVE_PARENT, "resource_type": "team"},
    ):
        group_request = request(parent)
        with pytest.raises(ResourceError, match="invalid_request"):
            validate_operation(spec, group_request)
    unreadable = _channel_spec(
        _descriptor("backend_atomic", "write", name="move", destination="required"),
        parent_read=False,
    )
    group_request = request(MOVE_PARENT)
    with pytest.raises(ResourceError, match="invalid_request"):
        validate_operation(unreadable, group_request)
    with pytest.raises(ValidationError, match="destination name must not be blank"):
        request(MOVE_PARENT, name="  ")


def test_destination_accepts_a_nonself_parent_of_the_same_type() -> None:
    spec = ResourceProviderSpec.model_validate(
        {
            "version": 1,
            "types": [
                {
                    "name": "user",
                    "title": "User",
                    "identity_attribute": "id",
                    "read": {"get": True},
                    "attributes": [IDENTITY],
                    "operations": [
                        _descriptor("backend_atomic", "write", name="move", destination="required")
                    ],
                }
            ],
        }
    )
    parent = {"source_id": str(SOURCE), "resource_type": "user", "external_id": "immutable-2"}

    def request(candidate: dict[str, str]) -> ResourceOperationRequest:
        return ResourceOperationRequest.model_validate(
            {
                "target": {"kind": "object", "ref": REF.model_dump(mode="json")},
                "operation": "move",
                "required_guarantee": "backend_atomic",
                "preconditions": {"version": "revision-1"},
                "destination": {"parent": candidate, "name": "moved"},
            }
        )

    moved = request(parent)
    assert validate_operation(spec, moved).destination == "required"
    plan = build_resource_plan(spec, moved, _observed("move"))
    assert plan.destination == ResourceDestination.model_validate(
        {"parent": parent, "name": "moved"}
    )
    group_request = request(REF.model_dump(mode="json"))
    with pytest.raises(ResourceError, match="invalid_request"):
        validate_operation(spec, group_request)


def test_destination_plan_freezes_the_parent_and_adds_no_limitation() -> None:
    spec = _channel_spec(
        _descriptor("backend_atomic", "write", name="move", destination="required")
    )
    intent = ResourceOperationIntent.model_validate(
        {
            "target": {"kind": "object", "ref": REF.model_dump(mode="json")},
            "operation": "move",
            "required_guarantee": "backend_atomic",
            "version": {"kind": "exact", "version": "revision-1"},
            "destination": {"parent": MOVE_PARENT, "name": "moved"},
        }
    )
    observation = _observed("move")
    request = materialize_resource_intent(spec, intent, SOURCE, observation)
    plan = build_resource_plan(spec, request, observation)
    assert plan.destination == ResourceDestination.model_validate(
        {"parent": MOVE_PARENT, "name": "moved"}
    )
    assert plan.changes == ()
    assert plan.allowed_attributes == ()
    assert plan.limitations == ()
    without = ResourceOperationIntent.model_validate(
        {**intent.model_dump(mode="json"), "destination": None}
    )
    with pytest.raises(ResourceError, match="invalid_request"):
        validate_resource_intent(spec, without)


def test_operational_destination_metadata_is_declared_and_planned_typed() -> None:
    descriptor = _descriptor(
        "backend_atomic", "write", name="move", destination_effect="operational_metadata"
    )
    with pytest.raises(ValidationError, match="operational destination metadata"):
        _channel_spec(descriptor)
    spec = _channel_spec(
        _descriptor(
            "backend_atomic",
            "write",
            name="move",
            destination="required",
            destination_effect="operational_metadata",
        )
    )
    intent = ResourceOperationIntent.model_validate(
        {
            "target": {"kind": "object", "ref": REF.model_dump(mode="json")},
            "operation": "move",
            "required_guarantee": "backend_atomic",
            "version": {"kind": "exact", "version": "revision-1"},
            "destination": {"parent": MOVE_PARENT, "name": "moved"},
        }
    )
    observation = _observed("move")
    request = materialize_resource_intent(spec, intent, SOURCE, observation)
    plan = build_resource_plan(spec, request, observation)
    assert plan.limitations == ("destination_parent_metadata",)
    declared = spec.types[0].operations[0]
    assert declared.destination_effect == "operational_metadata"
    assert declared.model_dump(mode="json")["destination_effect"] == "operational_metadata"
    default = _channel_spec(_descriptor("backend_atomic", "write", attributes=["name"]))
    assert default.types[0].operations[0].destination_effect == "none"


def test_plain_destination_and_observed_race_keep_their_own_limitations() -> None:
    plain = _channel_spec(
        _descriptor("backend_atomic", "write", name="move", destination="required")
    )
    plain_intent = ResourceOperationIntent.model_validate(
        {
            "target": {"kind": "object", "ref": REF.model_dump(mode="json")},
            "operation": "move",
            "required_guarantee": "backend_atomic",
            "version": {"kind": "exact", "version": "revision-1"},
            "destination": {"parent": MOVE_PARENT, "name": "moved"},
        }
    )
    plain_request = materialize_resource_intent(plain, plain_intent, SOURCE, _observed("move"))
    assert build_resource_plan(plain, plain_request, _observed("move")).limitations == ()
    observed = _channel_spec(_descriptor("observed_precondition", "write", attributes=["name"]))
    observed_request = ResourceOperationRequest.model_validate(
        {
            "target": {"kind": "object", "ref": REF.model_dump(mode="json")},
            "operation": "edit",
            "required_guarantee": "observed_precondition",
            "values": {"name": "after"},
            "preconditions": {"expectations": {"name": {"kind": "present", "value": "before"}}},
        }
    )
    plan = build_resource_plan(
        observed, observed_request, _observed("edit", attributes={"name": "before"})
    )
    assert plan.limitations == ("external_writer_race",)


def test_declared_writable_names_require_a_supplied_value() -> None:
    for extra in (
        {"attributes": ["name"]},
        {"secret_attributes": ["password"]},
        {"security_attributes": ["enabled"]},
    ):
        spec = _channel_spec(_descriptor("backend_atomic", "write", name="rotate", **extra))
        atomic_request = _atomic_request("rotate", {})
        with pytest.raises(ResourceError, match="invalid_request"):
            validate_operation(spec, atomic_request)
        intent = ResourceOperationIntent.model_validate(
            {
                "target": {"kind": "object", "ref": REF.model_dump(mode="json")},
                "operation": "rotate",
                "required_guarantee": "backend_atomic",
                "version": {"kind": "exact", "version": "revision-1"},
            }
        )
        with pytest.raises(ResourceError, match="invalid_request"):
            validate_resource_intent(spec, intent)


def test_supplied_value_equal_to_the_observation_is_not_an_empty_write() -> None:
    spec = _channel_spec(_descriptor("backend_atomic", "write", attributes=["name"]))
    request = _atomic_request("edit", {"name": "before"})
    plan = build_resource_plan(spec, request, _observed("edit", attributes={"name": "before"}))
    assert plan.changes == ()
    assert plan.allowed_attributes == ("name",)


def test_collection_create_does_not_require_an_existing_external_id() -> None:
    request = ResourceOperationRequest.model_validate(
        {
            "target": {
                "kind": "collection",
                "ref": {"source_id": str(SOURCE), "resource_type": "user"},
            },
            "operation": "create",
            "required_guarantee": "create",
            "values": {"name": "Alice"},
        }
    )
    assert request.model_dump(mode="json")["target"]["ref"] == {
        "source_id": str(SOURCE),
        "resource_type": "user",
    }


@pytest.mark.asyncio
async def test_collection_create_returns_allocated_identity(mounted: Path) -> None:
    assert mounted.is_dir()
    request = ResourceOperationRequest(
        target=ResourceCollectionTarget(
            kind="collection", ref=ResourceCollectionRef(source_id=SOURCE, resource_type="user")
        ),
        operation="create",
        required_guarantee="create",
        values={"name": "Alice"},
    )
    spec = _spec()
    operation = validate_operation(spec, request)
    assert operation.target == "collection"
    result = await loader.find_action(operation.action).invoke(
        ActionContext(secret_resolver=_no_secrets),
        {"request": request.model_dump(mode="json"), "config": {}},
    )
    assert isinstance(result, ResourceOperationResult)
    projected = sanitize_operation_result(spec, request, result)
    assert projected.resource is not None
    assert UUID(projected.resource.ref.external_id)
    assert projected.resource.ref.source_id == SOURCE
    assert "fixture-private-value" not in projected.model_dump_json()
    resource_operation_result = ResourceOperationResult(status="applied")
    with pytest.raises(ResourceError, match="effect_unknown"):
        sanitize_operation_result(spec, request, resource_operation_result)


def test_object_and_collection_targets_are_not_interchangeable(mounted: Path) -> None:
    assert mounted.is_dir()
    spec = _spec()
    resource_operation_request = ResourceOperationRequest(
        target=ResourceObjectTarget(kind="object", ref=REF),
        operation="create",
        required_guarantee="create",
        values={"name": "Alice"},
    )
    with pytest.raises(ResourceError, match="invalid_request"):
        validate_operation(
            spec,
            resource_operation_request,
        )
    payload = {"ref": REF.model_dump(), "operation": "update"}
    with pytest.raises(ValidationError):
        ResourceOperationRequest.model_validate(payload)
    payload = {
        "target": {"kind": "collection", "ref": REF.model_dump()},
        "operation": "create",
    }
    with pytest.raises(ValidationError):
        ResourceOperationRequest.model_validate(payload)


async def _no_secrets(_ref: SecretRef) -> Secret:
    raise AssertionError("read fixture does not resolve credentials")


@pytest.fixture
def mounted(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    monkeypatch.setattr(loader, "_IDENTITIES", loader._IDENTITIES.copy())
    monkeypatch.setattr(loader, "_ROOTS", loader._ROOTS.copy())
    monkeypatch.setattr(loader, "PLUGIN_DIRECTORY", tmp_path)
    package = tmp_path / "resources"
    package.mkdir()
    shutil.copyfile(
        Path(__file__).parent / "fixtures/resource_plugin/__init__.py", package / "__init__.py"
    )
    return package


def _spec() -> ResourceProviderSpec:
    spec = next(
        provider.resources
        for provider in loader.load_manifest().providers
        if provider.kind == "fixture.resources"
    )
    assert spec is not None
    return spec


def test_discovery_registers_resource_facet_without_schema_or_action_forks(mounted: Path) -> None:
    assert mounted.is_dir()
    manifest = loader.load_manifest()
    payload = _manifest_payload(manifest)
    provider = next(
        provider
        for plugin in payload["plugins"]
        for provider in plugin["providers"]
        if provider["kind"] == "fixture.resources"
    )
    assert ResourceProviderSpec.model_validate(provider["resources"]) == _spec()
    assert provider["resources"]["types"][0]["operations"][0]["action"] == "fixture.update"
    facetless = next(
        provider for provider in manifest.providers if provider.kind == "directory.example"
    )
    assert facetless.resources is None
    registered = next(
        provider
        for plugin in payload["plugins"]
        for provider in plugin["providers"]
        if provider["kind"] == facetless.kind
    )
    assert registered["resources"] is None


@pytest.mark.asyncio
async def test_real_loader_dispatch_paginates_searches_and_redacts(mounted: Path) -> None:
    assert mounted.is_dir()
    ctx = ActionContext(secret_resolver=_no_secrets)
    request = ResourceListRequest(source_id=SOURCE, resource_type="user", query="Alice", limit=1)
    page = await dispatch_resource_read(pin=_read_pin(), ctx=ctx, config={}, request=request)
    assert isinstance(page, ResourcePage)
    assert page.items[0].ref == REF
    assert page.items[0].attributes == {"id": "immutable-1", "name": "Alice"}
    assert page.items[0].redacted_fields == ("password",)
    assert "fixture-private-value" not in page.model_dump_json()
    assert page.next_cursor == "second"
    last = await dispatch_resource_read(
        pin=_read_pin(),
        ctx=ctx,
        config={},
        request=request.model_copy(update={"cursor": page.next_cursor}),
    )
    assert isinstance(last, ResourcePage)
    assert last.items == ()
    assert last.next_cursor is None


@pytest.mark.asyncio
async def test_get_probe_and_empty_search_have_explicit_freshness(mounted: Path) -> None:
    assert mounted.is_dir()
    ctx = ActionContext(secret_resolver=_no_secrets)
    result = await dispatch_resource_read(
        pin=_read_pin(),
        ctx=ctx,
        config={},
        request=ResourceGetRequest(ref=REF),
    )
    assert isinstance(result, ResourceObject)
    assert result.freshness.origin == "live"
    probe = await dispatch_resource_read(
        pin=_read_pin(),
        ctx=ctx,
        config={},
        request=ResourceProbeRequest(source_id=SOURCE),
    )
    assert isinstance(probe, ResourceProbeResult)
    assert probe.status == "ok"
    page = await dispatch_resource_read(
        pin=_read_pin(),
        ctx=ctx,
        config={},
        request=ResourceListRequest(source_id=SOURCE, resource_type="user", query="absent"),
    )
    assert isinstance(page, ResourcePage)
    assert page.items == ()
    assert page.freshness.observed_at.utcoffset() is not None


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("config", "cursor", "code"),
    [({}, "bad", "invalid_cursor"), ({"fail": True}, None, "unavailable")],
)
async def test_failure_is_not_an_empty_success_and_does_not_leak(
    mounted: Path,
    config: dict[str, object],
    cursor: str | None,
    code: str,
) -> None:
    assert mounted.is_dir()
    read_pin = _read_pin()
    action_context = ActionContext(secret_resolver=_no_secrets)
    resource_list_request = ResourceListRequest(
        source_id=SOURCE, resource_type="user", cursor=cursor
    )
    with pytest.raises(ResourceError) as error:
        await dispatch_resource_read(
            pin=read_pin,
            ctx=action_context,
            config=config,
            request=resource_list_request,
        )
    assert error.value.code == code
    assert "fixture-private-value" not in str(error.value)


@pytest.mark.asyncio
async def test_read_only_provider_also_obeys_frozen_package_identity(
    mounted: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    manifest = loader.load_manifest()
    read_only = replace(
        manifest, plugins=tuple(replace(plugin, actions=()) for plugin in manifest.plugins)
    )
    monkeypatch.setattr(loader, "load_manifest", lambda: read_only)
    pin = _read_pin()
    source = mounted / "__init__.py"
    source.write_text("raise RuntimeError('changed')\n", encoding="utf-8")
    action_context = ActionContext(secret_resolver=_no_secrets)
    resource_probe_request = ResourceProbeRequest(source_id=SOURCE)
    with pytest.raises(ResourceError, match="identity_mismatch"):
        await dispatch_resource_read(
            pin=pin,
            ctx=action_context,
            config={},
            request=resource_probe_request,
        )


@pytest.mark.parametrize("version", [True, 1.0, "1", 2])
def test_unknown_or_coerced_versions_fail_registration(mounted: Path, version: object) -> None:
    assert mounted.is_dir()
    raw = _spec().model_dump(mode="json")
    raw["version"] = version
    with pytest.raises(ValidationError):
        ResourceProviderSpec.model_validate(raw)


@pytest.mark.parametrize(
    "defect", ["duplicate", "identity", "search", "operation_field", "access_bypass"]
)
def test_invalid_manifest_references_fail_closed(mounted: Path, defect: str) -> None:
    assert mounted.is_dir()
    raw: dict[str, Any] = _spec().model_dump(mode="json")
    item = raw["types"][0]
    match defect:
        case "duplicate":
            raw["types"].append(item)
        case "identity":
            item["attributes"][0]["mutable"] = True
        case "search":
            item["read"]["list"] = False
        case "operation_field":
            item["operations"][0]["attributes"] = ["id"]
        case "access_bypass":
            item["operations"][0]["action"] = "access.grant"
    with pytest.raises(ValidationError):
        ResourceProviderSpec.model_validate(raw)


def test_capability_without_real_async_method_is_not_registered(
    mounted: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert mounted.is_dir()
    provider = next(
        provider
        for provider in loader.load_manifest().providers
        if provider.kind == "fixture.resources"
    )
    monkeypatch.setattr(provider, "resource_probe", Provider.resource_probe)
    with pytest.raises(loader.PluginLoadError, match="resource facet"):
        loader.load_manifest()


@pytest.mark.parametrize(
    "values", [{"id": "changed"}, {"name": 9}, {"password": "plaintext"}, {"unknown": True}]
)
def test_operation_rejects_identity_wrong_types_unknown_fields_and_plaintext(
    mounted: Path,
    values: dict[str, Any],
) -> None:
    assert mounted.is_dir()
    request = ResourceOperationRequest.model_validate(
        {
            "target": {"kind": "object", "ref": REF.model_dump()},
            "operation": "update",
            "required_guarantee": "backend_atomic",
            "values": values,
            "preconditions": {"version": "revision-1"},
        }
    )
    spec = _spec()
    with pytest.raises(ResourceError):
        validate_operation(spec, request)


def test_operation_requires_atomic_version(mounted: Path) -> None:
    assert mounted.is_dir()
    request = ResourceOperationRequest(
        target=ResourceObjectTarget(kind="object", ref=REF),
        operation="update",
        required_guarantee="backend_atomic",
        values={"name": "Alice"},
    )
    spec = _spec()
    with pytest.raises(ResourceError, match="conflict"):
        validate_operation(spec, request)
    raw = request.model_dump(mode="json")
    raw["preconditions"] = {"version": "revision-1"}
    operation = validate_operation(_spec(), ResourceOperationRequest.model_validate(raw))
    assert operation.permission == "sources.manage"


def test_projection_rejects_unknown_fields_and_wrong_identity(mounted: Path) -> None:
    assert mounted.is_dir()
    item = _spec().types[0]
    value = ResourceObject(
        ref=REF,
        attributes={"id": "other"},
        freshness=ResourceFreshness(origin="live", observed_at=datetime.now(UTC)),
    )
    with pytest.raises(ResourceError, match="invalid_provider_response"):
        sanitize_resource(item, value)
    value = value.model_copy(
        update={"attributes": {"id": REF.external_id, "unadvertised": "fixture-private-value"}}
    )
    with pytest.raises(ResourceError, match="invalid_provider_response") as error:
        sanitize_resource(item, value)
    assert "fixture-private-value" not in json.dumps({"error": str(error.value)})


def test_unknown_effect_is_not_retryable() -> None:
    error = ResourceError("effect_unknown")
    assert error.effect == "unknown"
    assert not error.retryable


@pytest.mark.asyncio
async def test_pinned_digest_mismatch_prevents_read(mounted: Path) -> None:
    assert mounted.is_dir()
    resource_provider_pin = ResourceProviderPin(
        package="mounted.resources",
        kind="fixture.resources",
        content_digest="sha256:" + "0" * 64,
    )
    action_context = ActionContext(secret_resolver=_no_secrets)
    resource_probe_request = ResourceProbeRequest(source_id=SOURCE)
    with pytest.raises(ResourceError, match="identity_mismatch"):
        await dispatch_resource_read(
            pin=resource_provider_pin,
            ctx=action_context,
            config={},
            request=resource_probe_request,
        )


@pytest.mark.asyncio
@pytest.mark.parametrize("defect", ["source", "snapshot", "identity"])
async def test_get_rejects_foreign_objects_and_snapshot_fallback(
    mounted: Path,
    monkeypatch: pytest.MonkeyPatch,
    defect: str,
) -> None:
    assert mounted.is_dir()
    provider = next(
        provider
        for provider in loader.load_manifest().providers
        if provider.kind == "fixture.resources"
    )
    original = provider().resource_get

    async def wrong_response(
        _self: Provider,
        ctx: ActionContext,
        config: BaseModel,
        request: ResourceGetRequest,
    ) -> ResourceObject:
        result = await original(ctx, config, request)
        if defect == "source":
            return result.model_copy(
                update={"ref": REF.model_copy(update={"source_id": UUID(int=2)})}
            )
        if defect == "identity":
            return result.model_copy(
                update={"ref": REF.model_copy(update={"external_id": "another"})}
            )
        return result.model_copy(
            update={"freshness": result.freshness.model_copy(update={"origin": "snapshot"})}
        )

    monkeypatch.setattr(provider, "resource_get", wrong_response)
    read_pin = _read_pin()
    action_context = ActionContext(secret_resolver=_no_secrets)
    resource_get_request = ResourceGetRequest(ref=REF)
    with pytest.raises(ResourceError, match="invalid_provider_response"):
        await dispatch_resource_read(
            pin=read_pin,
            ctx=action_context,
            config={},
            request=resource_get_request,
        )


def test_unknown_action_reference_cannot_be_registered(
    mounted: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    assert mounted.is_dir()
    provider = next(
        provider
        for provider in loader.load_manifest().providers
        if provider.kind == "fixture.resources"
    )
    raw = _spec().model_dump(mode="json")
    raw["types"][0]["operations"][0]["action"] = "missing.action"
    monkeypatch.setattr(provider, "resources", ResourceProviderSpec.model_validate(raw))
    with pytest.raises(loader.PluginLoadError, match="action mapping"):
        loader.load_manifest()


def test_action_output_contract_is_checked_before_registration(mounted: Path) -> None:
    assert mounted.is_dir()
    manifest = loader.load_manifest()
    plugins = tuple(
        replace(
            plugin,
            actions=tuple(
                replace(action, outputs=ResourceProbeResult)
                if action.name == "fixture.update"
                else action
                for action in plugin.actions
            ),
        )
        for plugin in manifest.plugins
    )
    replace_value = replace(manifest, plugins=plugins)
    with pytest.raises(ValueError, match="owning typed resource action"):
        validate_resource_actions(replace_value)


@pytest.mark.parametrize(
    ("value_type", "value", "valid"),
    [
        ("string", "text", True),
        ("string", False, False),
        ("integer", 3, True),
        ("integer", True, False),
        ("integer", 3.5, False),
        ("number", 3.5, True),
        ("number", True, False),
        ("boolean", True, True),
        ("boolean", "true", False),
        ("datetime", "2026-11-04T12:00:00Z", True),
        ("datetime", "2026-11-04", False),
        ("string_list", ["a", "b"], True),
        ("string_list", [1], False),
        ("reference", REF.model_dump(mode="json"), True),
        ("reference", {"external_id": "dn-only"}, False),
        ("reference_list", [REF.model_dump(mode="json")], True),
    ],
)
def test_attribute_values_are_typed_without_coercion(
    value_type: str,
    value: JsonValue,
    *,
    valid: bool,
) -> None:
    attr = ResourceAttributeSpec.model_validate(
        {"name": "value", "title": "Value", "value_type": value_type, "mutation_class": "ordinary"}
    )
    item = ResourceTypeSpec(
        name="user",
        title="User",
        identity_attribute="id",
        attributes=(
            ResourceAttributeSpec(
                name="id", title="ID", value_type="string", mutation_class="protected"
            ),
            attr,
        ),
    )
    resource = ResourceObject(
        ref=REF,
        attributes={"id": REF.external_id, "value": value},
        freshness=ResourceFreshness(origin="live", observed_at=datetime.now(UTC)),
    )
    if valid:
        assert sanitize_resource(item, resource).attributes["value"] == value
    else:
        with pytest.raises(ResourceError, match="invalid_provider_response"):
            sanitize_resource(item, resource)


def _read_claim() -> ClaimedResourceRead:
    manifest = loader.load_manifest()
    plugin = next(plugin for plugin in manifest.plugins if plugin.package == "mounted.resources")
    return ClaimedResourceRead.model_validate(
        {
            "id": str(UUID(int=10)),
            "lease_id": str(UUID(int=11)),
            "source_id": str(SOURCE),
            "package": plugin.package,
            "resource_spec": _spec().model_dump(mode="json"),
            "kind": "fixture.resources",
            "config": {},
            "content_digest": plugin.content_digest,
            "request": {
                "kind": "list",
                "source_id": str(SOURCE),
                "resource_type": "user",
                "limit": 1,
            },
        }
    )


@pytest.mark.parametrize("missing", ["package", "resource_spec"])
def test_read_claim_requires_full_provider_identity(mounted: Path, missing: str) -> None:
    assert mounted.is_dir()
    payload = _read_claim().model_dump(mode="json")
    del payload[missing]
    with pytest.raises(ValidationError):
        ClaimedResourceRead.model_validate(payload)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("defect", "code"),
    [
        ("package", "unsupported"),
        ("digest", "identity_mismatch"),
        ("malformed_digest", "identity_mismatch"),
        ("spec", "identity_mismatch"),
    ],
)
async def test_read_claim_identity_mismatch_stops_before_io(
    mounted: Path,
    monkeypatch: pytest.MonkeyPatch,
    defect: str,
    code: str,
) -> None:
    assert mounted.is_dir()
    claim = _read_claim().model_copy(update={"request": ResourceProbeRequest(source_id=SOURCE)})
    if defect == "package":
        claim = claim.model_copy(update={"package": "mounted.missing"})
    elif defect == "digest":
        claim = claim.model_copy(update={"content_digest": "sha256:" + "0" * 64})
    elif defect == "malformed_digest":
        claim = claim.model_copy(update={"content_digest": "bad"})
    else:
        claim = claim.model_copy(
            update={"resource_spec": claim.resource_spec.model_copy(update={"probe": False})}
        )
    provider = next(p for p in loader.load_manifest().providers if p.kind == claim.kind)
    calls: list[str] = []

    async def probe(
        _self: Provider, _ctx: ActionContext, _config: BaseModel, _request: ResourceProbeRequest
    ) -> ResourceProbeResult:
        calls.append("provider")
        raise AssertionError("identity mismatch must precede provider I/O")

    def handle(request: httpx.Request) -> httpx.Response:
        if request.url.path.startswith("/internal/secrets/"):
            calls.append("secret")
            return httpx.Response(500)
        calls.append(json.loads(request.content)["error"]["code"])
        return httpx.Response(204)

    monkeypatch.setattr(provider, "resource_probe", probe)
    endpoint = ResourceReadEndpoint("http://api", "fixture-token", httpx.MockTransport(handle))
    assert await resource_reads.execute_resource_read(claim, endpoint)
    assert calls == [code]


@pytest.mark.asyncio
async def test_read_activity_records_redacted_result_through_internal_transport(
    mounted: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    assert mounted.is_dir()
    claim = _read_claim()
    completions: list[dict[str, Any]] = []

    def handle(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/claim"):
            return httpx.Response(200, json={"items": [claim.model_dump(mode="json")]})
        assert request.url.path == f"/internal/resource-reads/{claim.id}/complete"
        completions.append(json.loads(request.content))
        return httpx.Response(204)

    endpoint = ResourceReadEndpoint("http://api", "fixture-token", httpx.MockTransport(handle))
    claims = await endpoint.claim()
    assert await resource_reads.execute_resource_read(claims[0], endpoint)
    assert completions[0]["lease_id"] == str(claim.lease_id)
    assert completions[0]["error"] is None
    assert completions[0]["result"]["items"][0]["ref"]["external_id"] == REF.external_id
    assert "fixture-private-value" not in json.dumps(completions)
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "fixture-token")
    monkeypatch.setattr(resource_reads, "ResourceReadEndpoint", lambda **_kwargs: endpoint)
    assert await resource_reads.ResourceReadActivities(WorkerConfig()).apply_resource_reads() == 1


@pytest.mark.asyncio
async def test_read_activity_deadline_is_failure_not_empty_result(
    mounted: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    assert mounted.is_dir()
    completions: list[dict[str, Any]] = []

    async def blocked(**_kwargs: object) -> ResourceProbeResult:
        await asyncio.Event().wait()
        raise AssertionError("unreachable")

    def handle(request: httpx.Request) -> httpx.Response:
        completions.append(json.loads(request.content))
        return httpx.Response(204)

    monkeypatch.setattr(resource_reads, "dispatch_resource_read", blocked)
    monkeypatch.setattr(resource_reads, "_READ_TIMEOUT_SECONDS", 0.001)
    endpoint = ResourceReadEndpoint("http://api", "fixture-token", httpx.MockTransport(handle))
    assert await resource_reads.execute_resource_read(_read_claim(), endpoint)
    assert completions[0]["result"] is None
    assert completions[0]["error"] == {"code": "timeout"}


@pytest.mark.asyncio
async def test_invalid_secret_is_a_safe_read_failure(
    mounted: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    assert mounted.is_dir()
    claim = _read_claim().model_copy(update={"request": ResourceProbeRequest(source_id=SOURCE)})
    provider = next(
        provider for provider in loader.load_manifest().providers if provider.kind == claim.kind
    )
    completions: list[dict[str, Any]] = []

    async def probe(
        _self: Provider,
        ctx: ActionContext,
        _config: BaseModel,
        _request: ResourceProbeRequest,
    ) -> ResourceProbeResult:
        await ctx.secret(SecretRef("missing"))
        raise AssertionError("unreachable")

    def handle(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/internal/secrets/missing":
            return httpx.Response(404, text="private-backend-error")
        completions.append(json.loads(request.content))
        return httpx.Response(204)

    monkeypatch.setattr(provider, "resource_probe", probe)
    endpoint = ResourceReadEndpoint("http://api", "fixture-token", httpx.MockTransport(handle))
    assert await resource_reads.execute_resource_read(claim, endpoint)
    assert completions[0]["error"] == {"code": "invalid_secret"}
    assert "private-backend-error" not in json.dumps(completions)

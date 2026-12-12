"""Schema selection and safe output transport at the owning activity boundary."""

from __future__ import annotations

import json
from copy import deepcopy
from pathlib import Path
from typing import Any

import pytest
from pydantic import BaseModel, Field, SecretStr, field_serializer

from urm_worker import template_activities
from urm_worker.internal_api import InternalApiError, StepSecretWrite
from urm_worker.plugins import ActionContext, ActionSpec, load_manifest


def test_nullable_closed_object_redacts_nested_secrets() -> None:
    schema: dict[str, Any] = {
        "type": "object",
        "properties": {
            "destination": {"anyOf": [{"$ref": "#/$defs/Destination"}, {"type": "null"}]}
        },
        "$defs": {
            "Destination": {
                "type": "object",
                "additionalProperties": False,
                "properties": {
                    "name": {"type": "string"},
                    "credential": {"type": "string", "writeOnly": True},
                },
            }
        },
    }
    sanitize = template_activities.sanitize_schema_inputs
    _assert_matches(
        sanitize(schema, {"destination": {"name": "visible", "credential": "sensitive"}}),
        {"destination": {"name": "visible", "credential": "[redacted]"}},
    )
    _assert_matches(sanitize(schema, {"destination": None}), {"destination": None})
    _assert_matches(sanitize(schema, {"destination": "sensitive"}), {"destination": "[redacted]"})
    open_schema = deepcopy(schema)
    del open_schema["$defs"]["Destination"]["additionalProperties"]
    _assert_matches(
        sanitize(open_schema, {"destination": {"name": "visible"}}), {"destination": "[redacted]"}
    )
    ambiguous = deepcopy(schema)
    ambiguous["properties"]["destination"]["anyOf"].append(
        {
            "type": "object",
            "additionalProperties": False,
            "properties": {"name": {"type": "string"}},
        }
    )
    _assert_matches(
        sanitize(ambiguous, {"destination": {"name": "visible"}}), {"destination": "[redacted]"}
    )


def test_nullable_closed_object_uses_registered_resource_schema() -> None:
    spec = next(action for action in load_manifest().actions if action.name == "resource.plan")
    schema = spec.inputs.model_json_schema()
    destination = {
        "parent": {
            "source_id": "11111111-1111-4111-8111-111111111111",
            "resource_type": "ou",
            "external_id": "example",
        },
        "name": "example",
    }
    result = template_activities.sanitize_schema_inputs(schema, {"destination": destination})
    _assert_matches(result, {"destination": destination})


@pytest.mark.asyncio
async def test_nullable_closed_object_stores_nested_output_secret(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    schema = {
        "type": "object",
        "additionalProperties": False,
        "properties": {
            "name": {"type": "string"},
            "body": {"type": "string", "writeOnly": True},
        },
    }
    union = {"anyOf": [schema, {"type": "null"}]}
    stored: list[str] = []

    async def store(_step_id: str, write: StepSecretWrite, **_kwargs: object) -> None:
        stored.append(write.name)

    monkeypatch.setattr(template_activities, "store_step_secret", store)
    writer = template_activities._SecretOutputWriter(
        root=union,
        step_id="recorded-step",
        attempt=1,
        token="step",
        api_url="http://api",
        internal_token="fixture",
    )
    result = await writer.transform(
        {"name": "visible", "body": "sensitive"}, union, "payload", "payload"
    )
    assert isinstance(result, dict)
    assert result["name"] == "visible"
    assert isinstance(result["body"], str)
    assert result["body"].startswith("secret://")
    assert stored == ["step-payload.body"]


@pytest.mark.parametrize(
    "recipients",
    [
        {"kind": "holder"},
        {"kind": "manager"},
        {"kind": "addresses", "addresses": ["qa@example.org"]},
    ],
)
def test_registered_access_notice_policy_keeps_typed_tagged_values(
    recipients: dict[str, object],
) -> None:
    spec = next(action for action in load_manifest().actions if action.name == "access.grant")
    raw = {
        "person_id": "11111111-1111-4111-8111-111111111111",
        "account_id": "22222222-2222-4222-8222-222222222222",
        "group_id": "33333333-3333-4333-8333-333333333333",
        "expires_at": "2031-01-01T00:00:00Z",
        "notice_policy": {
            "stages": [
                {
                    "id": "early",
                    "timing": {"kind": "before_expiry", "offset_seconds": 86400},
                    "source_id": "44444444-4444-4444-8444-444444444444",
                    "recipients": recipients,
                    "subject": "Access expiry",
                    "body": "Access expires on {expiry}.",
                },
                {
                    "id": "expired",
                    "timing": {"kind": "expired"},
                    "source_id": "44444444-4444-4444-8444-444444444444",
                    "recipients": {"kind": "manager"},
                    "subject": "Access expired",
                    "body": "Closed.",
                },
            ]
        },
    }
    typed = spec.inputs.model_validate(raw)
    schema = spec.inputs.model_json_schema()
    _assert_matches(template_activities.sanitize_schema_inputs(schema, raw), raw)
    _assert_matches(
        template_activities._sanitize_value(typed, schema, schema, drop_refs=False),
        raw,
    )


@pytest.mark.parametrize("location", ["direct", "reference", "intermediate"])
@pytest.mark.parametrize(
    "marker", [{"writeOnly": True}, {"format": "password"}, {"format": "urm-secret-ref"}]
)
def test_secret_discriminator_masks_whole_value_idempotently(
    location: str,
    marker: dict[str, object],
) -> None:
    schema = _tagged_schema()
    properties = schema["$defs"]["public"]["properties"]
    if location == "direct":
        properties["kind"].update(marker)
    else:
        schema["$defs"]["public_tag"] = properties["kind"]
        properties["kind"] = {"$ref": "#/$defs/public_tag"}
        if location == "reference":
            properties["kind"].update(marker)
        else:
            schema["$defs"]["tag_wrapper"] = {"$ref": "#/$defs/public_tag", **marker}
            properties["kind"] = {"$ref": "#/$defs/tag_wrapper"}
    union = schema["properties"]["payload"]
    assert template_activities._schema_is_secret(union, schema) is None
    raw = {"kind": "public", "body": "synthetic-schema-canary"}
    first = template_activities._sanitize_value(raw, union, schema, drop_refs=False)
    _assert_matches(first, "[redacted]")
    _assert_matches(
        template_activities._sanitize_value(first, union, schema, drop_refs=False), first
    )
    _assert_matches(
        template_activities.sanitize_schema_inputs(schema, {"payload": raw}),
        {"payload": "[redacted]"},
    )


def test_nonsecret_local_tag_reference_uses_frozen_root() -> None:
    schema = _tagged_schema()
    public = schema["$defs"]["public"]
    schema["$defs"]["tag"] = public["properties"]["kind"]
    public["properties"]["kind"] = {"$ref": "#/$defs/tag"}
    public["$defs"] = {"tag": {"type": "string", "const": "wrong"}}
    raw = {"payload": {"kind": "public", "body": "synthetic-schema-canary"}}
    _assert_matches(template_activities.sanitize_schema_inputs(schema, raw), raw)


@pytest.mark.parametrize(
    "name",
    [
        "password_kind",
        "passwd_kind",
        "secret_kind",
        "token_kind",
        "credential_kind",
        "private_key_kind",
        "api_key_kind",
        "apikey_kind",
        "PaSsWoRd_kind",
        "kind_ref",
    ],
)
def test_masked_discriminator_names_refuse_tagged_unions(name: str) -> None:
    schema = _tagged_schema()
    union = schema["properties"]["payload"]
    union["discriminator"]["propertyName"] = name
    for branch in schema["$defs"].values():
        branch["properties"][name] = branch["properties"].pop("kind")
        branch["required"] = [name]
    assert template_activities._schema_is_secret(union, schema) is None
    raw = {"payload": {name: "public", "body": "ordinary"}}
    first = template_activities.sanitize_schema_inputs(schema, raw)
    _assert_matches(first, {"payload": "[redacted]"})
    _assert_matches(template_activities.sanitize_schema_inputs(schema, first), first)


@pytest.mark.parametrize(
    "tag", ["secret://schema-fixture", "prefix secret://schema-fixture suffix"]
)
def test_transport_reference_literal_tags_refuse_tagged_unions(tag: str) -> None:
    schema = _tagged_schema()
    schema["$defs"]["public"]["properties"]["kind"]["const"] = tag
    union = schema["properties"]["payload"]
    assert template_activities._schema_is_secret(union, schema) is None
    raw = {"payload": {"kind": tag, "body": "ordinary"}}
    first = template_activities.sanitize_schema_inputs(schema, raw)
    _assert_matches(first, {"payload": "[redacted]"})
    _assert_matches(template_activities.sanitize_schema_inputs(schema, first), first)


def test_tagged_union_unknown_branch_takes_priority_over_secret(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    schema = _tagged_schema()
    union = schema["properties"]["payload"]
    unknown = union["oneOf"][0]

    def classify(branch: object, _root: object, _depth: int = 0) -> bool | None:
        return None if branch is unknown else True

    monkeypatch.setattr(template_activities, "_schema_is_secret", classify)
    assert template_activities._union_secrecy(union, [union["oneOf"]], schema, 0) is None


def _tagged_schema() -> dict[str, Any]:
    return {
        "type": "object",
        "$defs": {
            "public": {
                "type": "object",
                "required": ["kind"],
                "properties": {
                    "kind": {"type": "string", "const": "public"},
                    "body": {"type": "string"},
                },
            },
            "private": {
                "type": "object",
                "required": ["kind"],
                "properties": {
                    "kind": {"type": "string", "const": "private"},
                    "body": {"type": "string", "writeOnly": True},
                },
            },
        },
        "properties": {
            "payload": {
                "oneOf": [{"$ref": "#/$defs/public"}, {"$ref": "#/$defs/private"}],
                "discriminator": {"propertyName": "kind"},
            }
        },
    }


@pytest.mark.parametrize("reverse", [False, True])
@pytest.mark.parametrize("kind", ["public", "private"])
def test_tagged_branch_selection_does_not_use_first_branch(kind: str, reverse: bool) -> None:
    schema = _tagged_schema()
    if reverse:
        schema["properties"]["payload"]["oneOf"].reverse()
    actual = template_activities.sanitize_schema_inputs(
        schema,
        {"payload": {"kind": kind, "body": "synthetic-schema-canary"}},
    )
    _assert_matches(
        actual,
        {
            "payload": {
                "kind": kind,
                "body": "[redacted]" if kind == "private" else "synthetic-schema-canary",
            }
        },
    )


def test_selected_branch_references_stay_anchored_to_the_frozen_root() -> None:
    schema = _tagged_schema()
    schema["$defs"]["body"] = {"type": "string", "writeOnly": True}
    private = schema["$defs"]["private"]
    private["$defs"] = {"body": {"type": "string"}}
    private["properties"]["body"] = {"$ref": "#/$defs/body"}
    _assert_matches(
        template_activities.sanitize_schema_inputs(
            schema,
            {"payload": {"kind": "private", "body": "synthetic-schema-canary"}},
        ),
        {"payload": {"kind": "private", "body": "[redacted]"}},
    )


@pytest.mark.parametrize("tag", [None, "unknown", 0, False, ["private"]])
def test_missing_or_unknown_tag_masks_the_whole_value(tag: object) -> None:
    schema = _tagged_schema()
    value: dict[str, object] = {"body": "synthetic-schema-canary"}
    if tag is not None:
        value["kind"] = tag
    assert not template_activities._schema_matches(value, schema["properties"]["payload"], schema)
    _assert_matches(
        template_activities.sanitize_schema_inputs(schema, {"payload": value}),
        {"payload": "[redacted]"},
    )


@pytest.mark.parametrize(
    "marker", [{"writeOnly": True}, {"format": "password"}, {"format": "urm-secret-ref"}]
)
@pytest.mark.parametrize("where", ["parent", "second_branch", "reference"])
def test_union_checks_all_whole_branch_and_parent_secret_markers(
    marker: dict[str, object],
    where: str,
) -> None:
    schema = _tagged_schema()
    union = schema["properties"]["payload"]
    if where == "parent":
        union.update(marker)
    elif where == "reference":
        union["oneOf"][1].update(marker)
    else:
        schema["$defs"]["private"].update(marker)
    assert template_activities._schema_is_secret(union, schema) is True
    _assert_matches(
        template_activities.sanitize_schema_inputs(
            schema,
            {"payload": {"kind": "public", "body": "synthetic-schema-canary"}},
        ),
        {"payload": "[redacted]"},
    )


@pytest.mark.parametrize(
    "invalid",
    [
        "no_discriminator",
        "empty_name",
        "nonstring_name",
        "duplicate_tag",
        "nonstring_const",
        "missing_required_tag",
        "anyof",
        "both_unions",
        "mixed",
        "external_ref",
        "missing_ref",
        "ref_siblings",
        "allof",
        "branch_union",
        "invalid_type",
        "cycle",
        "depth",
        "parent_properties",
        "marked_mixed",
        "marked_composition",
        "ref_discriminator_sibling",
        "ref_required_sibling",
        "tag_type_mismatch",
    ],
)
def test_unsupported_tagged_shapes_remain_unknown_and_masked(invalid: str) -> None:
    schema = _tagged_schema()
    union = schema["properties"]["payload"]
    private = schema["$defs"]["private"]
    changes = {
        "empty_name": (union, {"discriminator": {"propertyName": ""}}),
        "nonstring_name": (union, {"discriminator": {"propertyName": 0}}),
        "duplicate_tag": (private["properties"]["kind"], {"const": "public"}),
        "nonstring_const": (private["properties"]["kind"], {"const": 0}),
        "missing_required_tag": (private, {"required": []}),
        "both_unions": (union, {"anyOf": deepcopy(union["oneOf"])}),
        "mixed": (union, {"oneOf": [{"$ref": "#/$defs/public"}, {"type": "string"}]}),
        "ref_siblings": (
            union,
            {
                "oneOf": [
                    {"$ref": "#/$defs/public"},
                    {"$ref": "#/$defs/private", "properties": private["properties"]},
                ]
            },
        ),
        "allof": (private, {"allOf": [{"type": "object"}]}),
        "branch_union": (private, {"oneOf": [{"type": "object"}]}),
        "invalid_type": (private, {"type": 0}),
        "parent_properties": (union, {"properties": {"body": {"writeOnly": True}}}),
        "marked_mixed": (
            union,
            {"oneOf": [{"$ref": "#/$defs/public"}, {"type": "string", "writeOnly": True}]},
        ),
        "marked_composition": (private, {"writeOnly": True, "allOf": [{"type": "object"}]}),
        "ref_discriminator_sibling": (
            union,
            {
                "oneOf": [
                    {"$ref": "#/$defs/public"},
                    {"$ref": "#/$defs/private", "discriminator": {"propertyName": "kind"}},
                ]
            },
        ),
        "tag_type_mismatch": (private["properties"]["kind"], {"type": "integer"}),
        "ref_required_sibling": (
            union,
            {
                "oneOf": [
                    {"$ref": "#/$defs/public"},
                    {"$ref": "#/$defs/private", "required": ["kind"]},
                ]
            },
        ),
    }
    if invalid == "no_discriminator":
        union.pop("discriminator")
    elif invalid == "anyof":
        union["anyOf"] = union.pop("oneOf")
    elif invalid in changes:
        changed_node, fields = changes[invalid]
        changed_node.update(fields)
    else:
        reference = {
            "external_ref": "https://example.org/schema",
            "missing_ref": "#/$defs/missing",
            "cycle": "#/$defs/cycle",
            "depth": "#/$defs/deep0",
        }[invalid]
        schema["$defs"]["cycle"] = {"$ref": "#/$defs/cycle"}
        for index in range(template_activities._SCHEMA_MAX_DEPTH + 1):
            schema["$defs"][f"deep{index}"] = {"$ref": f"#/$defs/deep{index + 1}"}
        schema["$defs"][f"deep{template_activities._SCHEMA_MAX_DEPTH + 1}"] = private
        union["oneOf"][1] = {"$ref": reference}
    assert template_activities._schema_is_secret(union, schema) is None
    _assert_matches(
        template_activities.sanitize_schema_inputs(
            schema,
            {"payload": {"kind": "public", "body": "synthetic-schema-canary"}},
        ),
        {"payload": "[redacted]"},
    )


class _TaggedValue(BaseModel):
    kind: str
    body: str


class _TaggedResult(BaseModel):
    payload: _TaggedValue


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ["public", "private"])
@pytest.mark.parametrize("reverse", [False, True])
async def test_structured_outputs_select_the_actual_branch_before_storing_children(
    monkeypatch: pytest.MonkeyPatch,
    kind: str,
    reverse: bool,
) -> None:
    schema = _tagged_schema()
    if reverse:
        schema["properties"]["payload"]["oneOf"].reverse()
    stored: list[str] = []

    async def store(_step_id: str, write: StepSecretWrite, **_kwargs: object) -> None:
        stored.append(write.name)

    monkeypatch.setattr(template_activities, "store_step_secret", store)
    writer = template_activities._SecretOutputWriter(
        root=schema,
        step_id="recorded-step",
        attempt=1,
        token="step",
        api_url="http://api",
        internal_token="fixture",
    )
    actual = await writer.outputs(
        _TaggedResult(
            payload=_TaggedValue(
                kind=kind,
                body="synthetic-schema-canary",
            )
        )
    )
    _assert_matches(
        actual,
        {
            "payload": {
                "kind": kind,
                "body": "secret://step-payload.body"
                if kind == "private"
                else "synthetic-schema-canary",
            }
        },
    )
    assert stored == (["step-payload.body"] if kind == "private" else [])


@pytest.mark.asyncio
async def test_unknown_tagged_outputs_are_masked_without_creating_a_secret(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    schema = _tagged_schema()

    async def forbidden(*_args: object, **_kwargs: object) -> None:
        message = "unknown output schema must not become a stored secret"
        raise AssertionError(message)

    monkeypatch.setattr(template_activities, "store_step_secret", forbidden)
    writer = template_activities._SecretOutputWriter(
        root=schema,
        step_id="recorded-step",
        attempt=1,
        token="step",
        api_url="http://api",
        internal_token="fixture",
    )
    actual = await writer.outputs(
        _TaggedResult(
            payload=_TaggedValue(
                kind="unknown",
                body="synthetic-schema-canary",
            )
        )
    )
    _assert_matches(actual, {"payload": "[redacted]"})


@pytest.mark.asyncio
async def test_unselected_whole_secret_branch_stores_the_entire_output_union(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    schema = _tagged_schema()
    schema["properties"]["payload"]["oneOf"][1]["writeOnly"] = True
    stored: list[str] = []

    async def store(_step_id: str, write: StepSecretWrite, **_kwargs: object) -> None:
        stored.append(write.name)

    monkeypatch.setattr(template_activities, "store_step_secret", store)
    writer = template_activities._SecretOutputWriter(
        root=schema,
        step_id="recorded-step",
        attempt=1,
        token="step",
        api_url="http://api",
        internal_token="fixture",
    )
    actual = await writer.outputs(
        _TaggedResult(
            payload=_TaggedValue(
                kind="public",
                body="synthetic-schema-canary",
            )
        )
    )
    _assert_matches(actual, {"payload": "secret://step-payload"})
    assert stored == ["step-payload"]


def _assert_matches(actual: object, expected: object) -> None:
    matches = actual == expected
    assert matches, "schema redaction result differs"


def test_shared_schema_redaction_fixture() -> None:
    fixture = Path(__file__).resolve().parents[2] / (
        "api/crates/urm-api/tests/fixtures/schema_redaction.json"
    )
    cases = json.loads(fixture.read_text())
    for case in cases:
        actual = template_activities.sanitize_schema_inputs(case["schema"], case["input"])
        _assert_matches(actual, case["expected"])


def test_schema_selection_rejects_cycles_composition_and_ref_siblings() -> None:
    root = {"$defs": {"loop": {"$ref": "#/$defs/loop"}}}
    schema: object
    for schema in (
        {"$ref": "#/$defs/loop"},
        {"$ref": "#/missing"},
        {"$ref": "https://example.test/schema.json"},
        {"allOf": [{"type": "string"}]},
        {"type": "string", "$dynamicRef": "#/$defs/hidden"},
        {"type": "string", "$recursiveRef": "#/$defs/hidden"},
        {
            "type": "object",
            "dependencies": {
                "opaque": {
                    "properties": {"opaque": {"writeOnly": True}},
                }
            },
        },
        {"$ref": "#/$defs/loop", "properties": {}},
        {"type": []},
        {"type": None, "properties": {"opaque": {"type": "string"}}},
        {"type": 7, "properties": {"opaque": {"type": "string"}}},
        {"type": 7, "anyOf": [{"type": "string"}]},
        {"type": "opaque-kind", "oneOf": [{"type": "string"}]},
        True,
        False,
        {},
    ):
        assert template_activities._schema_is_secret(schema, root) is None


def test_additional_properties_and_unknown_values_are_masked() -> None:
    schema: dict[str, Any] = {
        "type": "object",
        "properties": {
            "records": {
                "type": "object",
                "additionalProperties": {"type": "string", "format": "password"},
            },
            "count": {"type": "integer"},
            "flag": {"type": "boolean"},
        },
    }
    actual = template_activities.sanitize_schema_inputs(
        schema,
        {
            "records": {"opaque": "private-value"},
            "count": 0,
            "flag": False,
            "unknown": "private-value",
        },
    )
    _assert_matches(
        actual,
        {"records": {"opaque": "[redacted]"}, "count": 0, "flag": False, "unknown": "[redacted]"},
    )
    _assert_matches(
        template_activities.sanitize_untyped_inputs({"opaque": 0}), {"opaque": "[redacted]"}
    )


def test_union_cannot_override_explicit_base_kind() -> None:
    property_schema = {"type": "object", "anyOf": [{"type": "string"}]}
    assert not template_activities._schema_matches("private-value", property_schema, {})
    schema = {"type": "object", "properties": {"opaque": property_schema}}
    _assert_matches(
        template_activities.sanitize_schema_inputs(schema, {"opaque": "private-value"}),
        {"opaque": "[redacted]"},
    )
    _assert_matches(
        template_activities.sanitize_schema_inputs(
            {**property_schema, "properties": {"opaque": {"type": "string"}}},
            {"opaque": "private-value"},
        ),
        {"opaque": "[redacted]"},
    )


@pytest.mark.parametrize("keyword", ["contains", "unevaluatedItems", "additionalItems"])
def test_unsupported_array_constraints_mask_the_entire_value(keyword: str) -> None:
    schema = {
        "type": "object",
        "properties": {
            "values": {
                "type": "array",
                "items": {"type": "string"},
                keyword: {"type": "string", "writeOnly": True},
            }
        },
    }
    actual = template_activities.sanitize_schema_inputs(schema, {"values": ["private-value"]})
    _assert_matches(actual, {"values": "[redacted]"})


# ---------------------------------------------------------------------------
# Secret output writer: решения о секретности и замене
# ---------------------------------------------------------------------------


@pytest.mark.asyncio
async def test_writer_masks_unknown_and_stores_dictionary_and_array_secrets(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    schema: dict[str, Any] = {
        "type": "object",
        "properties": {
            "records": {
                "type": "object",
                "additionalProperties": {
                    "type": "string",
                    "writeOnly": True,
                },
            },
            "items": {"type": "array", "items": {"format": "password"}},
            "count": {"type": "integer"},
            "flag": {"type": "boolean"},
        },
    }
    stored_paths: list[str] = []

    async def store(step_id: str, write: StepSecretWrite, **_kwargs: object) -> None:
        assert step_id == "recorded-step"
        assert write.attempt == expected_attempt
        stored_paths.append(write.name)

    monkeypatch.setattr(template_activities, "store_step_secret", store)
    expected_attempt = 2
    writer = template_activities._SecretOutputWriter(
        root=schema,
        step_id="recorded-step",
        attempt=2,
        token="step",
        api_url="http://api",
        internal_token="fixture",
    )
    actual = await writer.transform(
        {
            "records": {"opaque": "private-value"},
            "items": ["private-value"],
            "unknown": "private-value",
            "count": 0,
            "flag": False,
        },
        schema,
        "",
        "",
    )
    _assert_matches(
        actual,
        {
            "records": {"opaque": "secret://step-records.opaque"},
            "items": ["secret://step-items.0"],
            "unknown": "[redacted]",
            "count": 0,
            "flag": False,
        },
    )
    assert stored_paths == ["step-records.opaque", "step-items.0"]


class _RootSecretOutput(BaseModel):
    model_config = {"json_schema_extra": {"writeOnly": True}}
    opaque: str
    count: int


class _UnknownOutput(BaseModel):
    opaque: Any
    count: int
    flag: bool


class _SerializedSecretOutput(BaseModel):
    opaque: SecretStr

    @field_serializer("opaque")
    def serialize_opaque(self, value: SecretStr) -> str:
        return value.get_secret_value()


def test_root_secret_unknown_summary_and_typed_values() -> None:
    result = _RootSecretOutput(opaque="private-value", count=0)
    _assert_matches(
        template_activities.redact_outputs(_spec(_RootSecretOutput), result),
        {"opaque": "[redacted]", "count": "[redacted]"},
    )
    assert template_activities.summarize(_spec(_RootSecretOutput), result) == "tests.secret: ok"
    unknown = _UnknownOutput(opaque="private-value", count=0, flag=False)
    assert template_activities.summarize(_spec(_UnknownOutput), unknown) == (
        "tests.secret: count: 0, flag: False"
    )
    _assert_matches(
        template_activities.sanitize_schema_inputs(
            {"type": "object", "properties": {"opaque": {"type": "string"}}},
            {"opaque": SecretStr("private-value")},
        ),
        {"opaque": "[redacted]"},
    )
    typed = _SerializedSecretOutput(opaque=SecretStr("private-value"))
    _assert_matches(
        template_activities.redact_outputs(_spec(_SerializedSecretOutput), typed),
        {"opaque": "[redacted]"},
    )
    assert (
        template_activities.summarize(_spec(_SerializedSecretOutput), typed) == "tests.secret: ok"
    )


@pytest.mark.asyncio
async def test_root_secret_writer_preserves_dictionary_shape(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    stored: list[str] = []

    async def store(step_id: str, write: StepSecretWrite, **_kwargs: object) -> None:
        assert step_id == "recorded-step"
        assert write.attempt == expected_attempt
        stored.append(write.name)

    monkeypatch.setattr(template_activities, "store_step_secret", store)
    result = _RootSecretOutput(opaque="private-value", count=0)
    expected_attempt = 2
    actual = await template_activities._SecretOutputWriter(
        root=_RootSecretOutput.model_json_schema(),
        step_id="recorded-step",
        attempt=2,
        token="step",
        api_url="http://api",
        internal_token="fixture",
    ).outputs(result)
    _assert_matches(actual, {"opaque": "secret://step-opaque", "count": "secret://step-count"})
    assert stored == ["step-opaque", "step-count"]


class _Credential(BaseModel):
    user: str
    recovery: str = Field(json_schema_extra={"writeOnly": True})
    password: SecretStr
    password_ref: str | None = None


class _AccountOutput(BaseModel):
    account: _Credential
    tags: list[_Credential]
    count: int


class _MarkerOutput(BaseModel):
    api_key: str
    label: str
    note: str


class _PlainOutput(BaseModel):
    plain: str


async def _noop(_ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
    return _PlainOutput(plain="unused")


def _spec(outputs: type[BaseModel]) -> ActionSpec:
    return ActionSpec(name="tests.secret", inputs=_PlainOutput, outputs=outputs, handler=_noop)


@pytest.mark.asyncio
async def test_store_secret_outputs_stores_nested_and_list_secrets(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    stored: list[tuple[str, str]] = []

    async def _record(step_id: str, write: StepSecretWrite, **_: str) -> None:
        assert step_id == "recorded-step"
        assert write.attempt == expected_attempt
        stored.append((write.name, write.value.get_secret_value()))

    monkeypatch.setattr(template_activities, "store_step_secret", _record)
    result = _AccountOutput(
        account=_Credential(
            user="jdoe",
            recovery="recovery-code",
            password=SecretStr("s3cret"),
            password_ref="secret://old",
        ),
        tags=[_Credential(user="ops", recovery="ops-code", password=SecretStr("other"))],
        count=2,
    )

    expected_attempt = 2
    outputs = await template_activities._SecretOutputWriter(
        root=_AccountOutput.model_json_schema(),
        step_id="recorded-step",
        attempt=2,
        token="step-1",
        api_url="http://api",
        internal_token="token-value",
    ).outputs(result)

    dumped = json.dumps(outputs, default=str)
    assert "s3cret" not in dumped
    assert "recovery-code" not in dumped
    assert "other" not in dumped
    assert outputs["account"]["user"] == "jdoe"
    assert "password_ref" not in outputs["account"]
    assert outputs["account"]["recovery"].startswith("secret://")
    assert outputs["account"]["password"].startswith("secret://")
    assert outputs["tags"][0]["password"].startswith("secret://")
    assert outputs["count"] == result.count
    assert ("step-1-account.recovery", "recovery-code") in stored
    assert ("step-1-account.password", "s3cret") in stored
    assert ("step-1-tags.0.password", "other") in stored


@pytest.mark.asyncio
async def test_store_secret_outputs_stores_marker_named_field(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Секретность по имени ключа (``api_key``) не требует ``writeOnly`` в схеме."""
    stored: list[tuple[str, str]] = []

    async def _record(step_id: str, write: StepSecretWrite, **_: str) -> None:
        assert step_id == "recorded-step"
        assert write.attempt == expected_attempt
        stored.append((write.name, write.value.get_secret_value()))

    monkeypatch.setattr(template_activities, "store_step_secret", _record)
    result = _MarkerOutput(api_key="key-123", label="visible", note="also-visible")

    expected_attempt = 2
    outputs = await template_activities._SecretOutputWriter(
        root=_MarkerOutput.model_json_schema(),
        step_id="recorded-step",
        attempt=2,
        token="step-2",
        api_url="http://api",
        internal_token="token-value",
    ).outputs(result)

    assert outputs["api_key"].startswith("secret://")
    assert outputs["label"] == "visible"
    assert outputs["note"] == "also-visible"
    assert ("step-2-api_key", "key-123") in stored


def test_secret_output_writer_repr_hides_the_internal_token() -> None:
    """Внутренний токен не попадает в ``repr``: поле исключено, не замаскировано.

    ``repr`` dataclass'а уходит в логи и отчёты; значение токена живёт только в
    ``internal_token`` и печататься не должно.
    """
    writer = template_activities._SecretOutputWriter(
        root={},
        step_id="recorded-step",
        attempt=2,
        token="step-1",
        api_url="http://api",
        internal_token="tok-live",
    )

    assert "tok-live" not in repr(writer)


@pytest.mark.asyncio
async def test_secret_outputs_without_a_recorded_step_fail_before_storage(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    async def must_not_store(*_args: object, **_kwargs: object) -> None:
        pytest.fail("an output without a recorded step must not reach storage")

    monkeypatch.setattr(template_activities, "store_step_secret", must_not_store)
    writer = template_activities._SecretOutputWriter(
        root=_RootSecretOutput.model_json_schema(),
        step_id=None,
        attempt=1,
        token="step",
        api_url="http://api",
        internal_token="fixture",
    )
    result = _RootSecretOutput(opaque="synthetic-output", count=0)
    with pytest.raises(InternalApiError, match="recorded journal step"):
        await writer.outputs(result)

"""Person identifiers in launch form defaults and submitted values."""

from typing import Any

import pytest
from pydantic import ValidationError

from urm_worker.template_contract import LaunchFormSchema

PERSON = "11111111-1111-4111-8111-111111111111"
ALTERNATE = "22222222222242228222222222222222"


def schema(prop: dict[str, Any]) -> LaunchFormSchema:
    return LaunchFormSchema.model_validate(
        {
            "type": "object",
            "title": "Launch",
            "properties": {"person": prop},
            "required": [],
            "additionalProperties": False,
        }
    )


@pytest.mark.parametrize("array", [False, True])
def test_person_defaults_and_inputs(array: bool) -> None:
    prop = (
        {
            "type": "array",
            "title": "People",
            "items": {"type": "string", "format": "urm-person-id"},
            "uniqueItems": True,
        }
        if array
        else {"type": "string", "title": "Person", "format": "urm-person-id"}
    )
    default = [PERSON] if array else PERSON
    alternate = [ALTERNATE] if array else ALTERNATE
    form = schema({**prop, "default": default})
    assert form.validate_variables({}) == {"person": default}
    assert form.validate_variables({"person": alternate}) == {"person": alternate}
    invalid_values: list[Any] = [
        ["invalid"] if array else "invalid",
        42,
        [42] if array else [PERSON],
    ]
    for invalid in invalid_values:
        with pytest.raises(ValueError, match=r"form|person"):
            form.validate_variables({"person": invalid})
        with pytest.raises(ValidationError):
            schema({**prop, "default": invalid})


def test_person_list_constraints_and_plain_strings() -> None:
    items = {"type": "string", "format": "urm-person-id", "enum": [PERSON, ALTERNATE]}
    prop = {
        "type": "array",
        "title": "People",
        "items": items,
        "uniqueItems": True,
        "minItems": 1,
        "maxItems": 2,
    }
    form = schema(prop)
    for invalid in (
        [],
        [PERSON, PERSON],
        [PERSON, ALTERNATE, PERSON],
        ["33333333-3333-4333-8333-333333333333"],
    ):
        with pytest.raises(ValueError, match="list form"):
            form.validate_variables({"person": invalid})
    unrestricted = schema(
        {**prop, "items": {"type": "string", "format": "urm-person-id"}, "maxItems": 100}
    )
    with pytest.raises(ValueError, match="exceed 100"):
        unrestricted.validate_variables({"person": [f"{i:032x}" for i in range(101)]})
    with pytest.raises(ValidationError):
        schema({**prop, "format": "urm-person-id"})
    assert schema({"type": "string", "title": "Text"}).validate_variables(
        {"person": "not-a-uuid"}
    ) == {"person": "not-a-uuid"}


def test_person_identity_cannot_be_secret() -> None:
    prop = {"type": "string", "title": "Person", "format": "urm-person-id"}
    with pytest.raises(ValidationError, match=r"person.*secret"):
        schema({**prop, "writeOnly": True})
    form = schema({**prop, "writeOnly": False})
    assert form.validate_variables({"person": PERSON}) == {"person": PERSON}


@pytest.mark.parametrize("kind", ["account", "group"])
@pytest.mark.parametrize("array", [False, True])
def test_entity_defaults_and_inputs(kind: str, array: bool) -> None:
    fmt = f"urm-{kind}-id"
    prop = (
        {
            "type": "array",
            "title": "Entities",
            "items": {"type": "string", "format": fmt},
            "uniqueItems": True,
        }
        if array
        else {"type": "string", "title": "Entity", "format": fmt}
    )
    default = [PERSON] if array else PERSON
    alternate = [ALTERNATE] if array else ALTERNATE
    form = schema({**prop, "default": default})
    assert form.validate_variables({}) == {"person": default}
    assert form.validate_variables({"person": alternate}) == {"person": alternate}
    invalid_values: list[Any] = [
        ["invalid"] if array else "invalid",
        42,
        [42] if array else [PERSON],
    ]
    for value in invalid_values:
        with pytest.raises(ValueError, match=r"form|value"):
            form.validate_variables({"person": value})
        with pytest.raises(ValidationError):
            schema({**prop, "default": value})
    if array:
        with pytest.raises(ValidationError):
            schema({**prop, "format": fmt})
    else:
        with pytest.raises(ValidationError, match="secret"):
            schema({**prop, "writeOnly": True})
        schema({**prop, "writeOnly": False})


@pytest.mark.parametrize("kind", ["account", "group"])
def test_entity_list_constraints(kind: str) -> None:
    items = {"type": "string", "format": f"urm-{kind}-id", "enum": [PERSON, ALTERNATE]}
    prop = {
        "type": "array",
        "title": "Entities",
        "items": items,
        "uniqueItems": True,
        "minItems": 1,
        "maxItems": 2,
    }
    form = schema(prop)
    for value in (
        [],
        [PERSON, PERSON],
        [PERSON, ALTERNATE, PERSON],
        ["33333333-3333-4333-8333-333333333333"],
    ):
        with pytest.raises(ValueError, match="list form"):
            form.validate_variables({"person": value})
    unrestricted = schema(
        {**prop, "items": {"type": "string", "format": f"urm-{kind}-id"}, "maxItems": 100}
    )
    with pytest.raises(ValueError, match="exceed 100"):
        unrestricted.validate_variables({"person": [f"{i:032x}" for i in range(101)]})

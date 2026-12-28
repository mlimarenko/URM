"""Контракт запуска шаблона: имена и модели, общие для воркфлоу и activities.

Отдельный модуль по той же причине, что ``sync_contract`` и ``run_contract``:
sandbox воркфлоу переимпортирует модуль, в котором объявлен воркфлоу, и
запрещает недетерминированные модули. Здесь только константы, ``datetime``,
pydantic-модели, валидатор плоской схемы и модель графа — сеть живёт в ``template_activities.py``,
который sandbox не трогает.

Единственный путь исполнения — граф (``graph.Graph``): тело заявки, которое
хранит API, разбирается в граф в activity разбора заявок, а воркфлоу получает
уже валидированную модель. Линейного формата v1 больше нет.
"""

from __future__ import annotations

import hashlib
import json
import math
import re
from collections.abc import Mapping
from datetime import datetime, timedelta
from typing import Annotated, Any, Literal, Self, cast
from unicodedata import category
from uuid import UUID

from pydantic import (
    AfterValidator,
    BaseModel,
    ConfigDict,
    Field,
    StrictBool,
    StrictInt,
    StrictStr,
    ValidationError,
    field_validator,
    model_validator,
)
from temporalio import workflow

from urm_worker.graph import (
    ActionNode,
    FormNode,
    Graph,
    InlineFormDefinition,
    SubflowNode,
    step_binding_sites,
)
from urm_worker.run_contract import DryRunResult

# Defaults are validated again when inline graph payloads decode in a workflow.
# Reuse the host-loaded validator: its import-time platform probes are not
# workflow operations; validation of our closed scalar-or-string-list schema is
# deterministic. `ExpressionEngine` (and its jinja2 environment, which builds a
# threading lock) must be host-loaded too: the Temporal sandbox forbids creating
# that lock inside a workflow, so it is imported under the same pass-through as
# `run_template` does.
with workflow.unsafe.imports_passed_through():
    from jsonschema import Draft202012Validator, FormatChecker

    from urm_worker.expressions import EXPRESSION_ENGINE_VERSION, PRODUCT_FILTERS, ExpressionEngine

#: Имя воркфлоу одного прогона шаблона — одновременно значение
#: ``run.workflow_type`` у API.
RUN_TEMPLATE_WORKFLOW = "urm.run-template"

#: Имя короткого расписания, которое разбирает непогашенные заявки на запуск.
DRAIN_TEMPLATE_RUNS_WORKFLOW = "urm.drain-template-runs"

#: Идентификатор расписания разбора заявок — фиксирован, как у расписаний
#: синхронизации и жизненного цикла.
DRAIN_TEMPLATE_RUNS_SCHEDULE_ID = "urm-template-run-drain"

#: Секундный тик оставляет запас для интерактивного приёма заявки; это не SLA.
#: Цена — до 60 тиков в минуту, включая разбор пустой очереди.
DEFAULT_TEMPLATE_RUN_DRAIN_INTERVAL = timedelta(seconds=1)

# Heartbeats carry no payload; they deliver cancellation to asynchronous actions.
ACTION_HEARTBEAT_INTERVAL = timedelta(seconds=5)
ACTION_HEARTBEAT_TIMEOUT = ACTION_HEARTBEAT_INTERVAL * 4

FormScalar = (
    StrictStr | StrictBool | StrictInt | Annotated[float, Field(strict=True, allow_inf_nan=False)]
)
FormValue = FormScalar | list[StrictStr]
MAX_FORM_PROPERTIES = 100
MAX_FORM_SCHEMA_BYTES = 64 * 1024
MAX_FORM_ENUM_VALUES = 100
MAX_ROLE_GROUP_ROLES = 32
MAX_ROLE_GROUP_TOKENS = 16
MAX_ROLE_GROUP_TOKEN_LENGTH = 300
_SECRET_REFERENCE_PREFIX = "secret://"
_NULL_LIST_ITEMS_CONSTRAINT = "null list items constraint"
MAX_ENUM_LABEL_LENGTH = 160


def _validate_enum(values: list[str]) -> None:
    """Enum: nonempty, unique, at most 100 values, without secret references."""
    if not values or len(values) > MAX_FORM_ENUM_VALUES or len(set(values)) != len(values):
        raise ValueError("form enum must be nonempty and unique")
    if any(_SECRET_REFERENCE_PREFIX in item for item in values):
        raise ValueError("secret reference in form enum")


def _validate_enum_labels(enum: list[str] | None, labels: list[str] | None) -> None:
    """Author labels: exactly one per enum value, nonblank, plain, bounded."""
    if labels is None:
        return
    if enum is None:
        raise ValueError("enum labels require an enum")
    if len(labels) != len(enum):
        raise ValueError("enum labels must match enum length")
    for label in labels:
        if (
            not label.strip()
            or len(label) > MAX_ENUM_LABEL_LENGTH
            or any(category(character) == "Cc" for character in label)
        ):
            raise ValueError(
                "enum labels must be nonblank strings without controls, at most 160 characters"
            )


RegistryIdFormat = Literal["urm-person-id", "urm-account-id", "urm-group-id"]
_REGISTRY_ID_FORMATS = frozenset({"urm-person-id", "urm-account-id", "urm-group-id"})


class ArrayFormItems(BaseModel):
    """Items of a string list, with optional registry format and enum."""

    model_config = ConfigDict(extra="forbid")

    type: Literal["string"]
    format: RegistryIdFormat | None = None
    enum: list[StrictStr] | None = None
    enum_labels: list[StrictStr] | None = Field(default=None, alias="x-urm-enum-labels")

    @model_validator(mode="after")
    def _canonical(self) -> Self:
        if "format" in self.model_fields_set and self.format is None:
            raise ValueError(_NULL_LIST_ITEMS_CONSTRAINT)
        if "enum" in self.model_fields_set and self.enum is None:
            raise ValueError(_NULL_LIST_ITEMS_CONSTRAINT)
        if "enum_labels" in self.model_fields_set and self.enum_labels is None:
            raise ValueError(_NULL_LIST_ITEMS_CONSTRAINT)
        if self.enum is not None:
            _validate_enum(self.enum)
        _validate_enum_labels(self.enum, self.enum_labels)
        return self


def _form_title(value: str) -> str:
    if not value.strip():
        raise ValueError("blank form title")
    return value


FormTitle = Annotated[str, Field(min_length=1, max_length=160), AfterValidator(_form_title)]

_VISIBILITY_EXPRESSIONS = {
    "==": "controller == literal",
    "!=": "controller != literal",
    ">": "controller > literal",
    ">=": "controller >= literal",
    "<": "controller < literal",
    "<=": "controller <= literal",
    "in": "literal in controller",
    "not in": "literal not in controller",
}
MAX_PREDICATE_NUMBER = 2**53 - 1


class FormPredicate(BaseModel):
    """Closed typed predicate, lowered only to fixed existing-engine expressions."""

    model_config = ConfigDict(extra="forbid")
    field: StrictStr
    operator: Literal["==", "!=", ">", ">=", "<", "<=", "in", "not in"]
    literal: FormScalar


def _predicate_number(value: object, kind: str) -> bool:
    if not isinstance(value, (int, float)) or isinstance(value, bool) or not math.isfinite(value):
        return False
    # A compared `number` keeps its full finite binary64 range; an `integer`
    # controller and its literals must stay exact safe mathematical integers.
    if kind == "number":
        return True
    return abs(value) <= MAX_PREDICATE_NUMBER


class LaunchFormProperty(BaseModel):
    """Canonical flat form property; never interpret unknown schema keywords."""

    model_config = ConfigDict(extra="forbid")
    type: Literal["string", "boolean", "number", "integer", "array"]
    title: FormTitle
    visible_if: FormPredicate | None = Field(default=None, alias="x-urm-visible-if")
    required_if: FormPredicate | None = Field(default=None, alias="x-urm-required-if")
    description: str | None = Field(default=None, max_length=1000)
    format: Literal["email", "date", "password"] | RegistryIdFormat | None = None
    write_only: StrictBool | None = Field(default=None, alias="writeOnly")
    read_only: StrictBool | None = Field(default=None, alias="readOnly")
    enum: list[StrictStr] | None = None
    enum_labels: list[StrictStr] | None = Field(default=None, alias="x-urm-enum-labels")
    source_kind: StrictStr | None = Field(default=None, alias="x-urm-source-kind", max_length=100)
    managed_group_source: StrictStr | None = Field(
        default=None, alias="x-urm-managed-group-source", min_length=1, max_length=80
    )
    compute: StrictStr | None = Field(default=None, alias="x-urm-compute", max_length=2000)
    role_groups: dict[StrictStr, StrictStr | list[StrictStr]] | None = Field(
        default=None, alias="x-urm-role-groups"
    )
    multiline: StrictBool | None = Field(default=None, alias="x-urm-multiline")
    single: StrictBool | None = Field(default=None, alias="x-urm-single")
    default: FormValue | None = None
    min_length: StrictInt | None = Field(default=None, alias="minLength", ge=0)
    max_length: StrictInt | None = Field(default=None, alias="maxLength", ge=0)
    minimum: StrictInt | Annotated[float, Field(strict=True, allow_inf_nan=False)] | None = None
    maximum: StrictInt | Annotated[float, Field(strict=True, allow_inf_nan=False)] | None = None
    items: ArrayFormItems | None = None
    unique_items: StrictBool | None = Field(default=None, alias="uniqueItems")
    min_items: StrictInt | None = Field(
        default=None, alias="minItems", ge=0, le=MAX_FORM_ENUM_VALUES
    )
    max_items: StrictInt | None = Field(
        default=None, alias="maxItems", ge=0, le=MAX_FORM_ENUM_VALUES
    )

    @field_validator(
        "description",
        "visible_if",
        "required_if",
        "format",
        "write_only",
        "read_only",
        "enum",
        "enum_labels",
        "source_kind",
        "managed_group_source",
        "compute",
        "role_groups",
        "multiline",
        "single",
        "default",
        "min_length",
        "max_length",
        "minimum",
        "maximum",
        "items",
        "unique_items",
        "min_items",
        "max_items",
        mode="before",
    )
    @classmethod
    def _no_null_constraints(cls, value: object) -> object:
        if value is None:
            raise ValueError("null form constraint")
        return value

    @property
    def secret(self) -> bool:
        return self.format == "password" or self.write_only is True

    @model_validator(mode="after")
    def _canonical(self) -> Self:
        self._validate_constraints()
        if self.enum is not None:
            _validate_enum(self.enum)
        _validate_enum_labels(self.enum, self.enum_labels)
        self._validate_bounds()
        if self.secret and self.model_fields_set & {"default", "enum"}:
            raise ValueError("secret form properties cannot have defaults or enums")
        if self.secret and self.read_only is True:
            raise ValueError("secret form properties cannot be readOnly")
        self._validate_role_groups()
        if self.type != "string" and (
            self.source_kind is not None
            or self.compute is not None
            or self.multiline is not None
            or self.single is not None
        ):
            raise ValueError("string-only form annotations")
        if (
            self.source_kind is not None
            and re.fullmatch(r"[a-z][a-z0-9_-]*(?:\.[a-z][a-z0-9_-]*)*(?:\.\*)?", self.source_kind)
            is None
        ):
            raise ValueError("invalid source kind")
        if "default" in self.model_fields_set:
            self.validate_value(self.default)
        return self

    def _validate_role_groups(self) -> None:
        if self.role_groups is None:
            return
        if (
            self.type != "string"
            or not self.role_groups
            or len(self.role_groups) > MAX_ROLE_GROUP_ROLES
        ):
            raise ValueError("role groups require a non-empty string property mapping")
        for groups in self.role_groups.values():
            tokens = [groups] if isinstance(groups, str) else groups
            if not tokens or len(tokens) > MAX_ROLE_GROUP_TOKENS:
                raise ValueError("role group list is empty or too long")
            for token in tokens:
                if not token.strip() or len(token) > MAX_ROLE_GROUP_TOKEN_LENGTH:
                    raise ValueError("role group token is blank or too long")

    def _validate_constraints(self) -> None:
        if self.format in _REGISTRY_ID_FORMATS and self.secret:
            raise ValueError(f"{self.format[4:-3]} identity cannot be secret")
        string_keys = {"format", "enum", "enum_labels", "min_length", "max_length"}
        number_keys = {"minimum", "maximum"}
        list_keys = {"items", "unique_items", "min_items", "max_items"}
        present = self.model_fields_set
        if self.type == "array":
            if "write_only" in present:
                raise ValueError("array form properties forbid writeOnly")
            if present & (string_keys | number_keys):
                raise ValueError("array form properties take no scalar constraints")
            self._canonical_list()
            return
        if present & list_keys:
            raise ValueError("list constraints require an array property")
        if self.type != "string" and present & string_keys:
            raise ValueError("string-only form constraints")
        if self.type not in {"number", "integer"} and present & number_keys:
            raise ValueError("number-only form constraints")
        if self.secret and self.type != "string":
            raise ValueError("secret form properties must be strings")

    def _canonical_list(self) -> None:
        """A string list: string items, ``uniqueItems``, bounds, no secrets."""
        if "items" not in self.model_fields_set or self.items is None:
            raise ValueError("array form property requires string items")
        if self.unique_items is not True:
            raise ValueError("array form property requires uniqueItems: true")
        if (
            self.min_items is not None
            and self.max_items is not None
            and self.min_items > self.max_items
        ):
            raise ValueError("inverted form bounds")

    def _validate_bounds(self) -> None:
        for lower, upper in [(self.min_length, self.max_length), (self.minimum, self.maximum)]:
            if lower is not None and upper is not None and lower > upper:
                raise ValueError("inverted form bounds")

    def validate_value(self, value: object, *, internal: bool = False) -> None:
        """Errors exclude values; stored secret references bypass plaintext constraints."""
        if self.type == "array":
            self._validate_list_value(value)
            return
        if self.secret and internal:
            if (
                not isinstance(value, str)
                or re.fullmatch(r"secret://[A-Za-z0-9._-]+", value) is None
            ):
                raise ValueError("secret form property requires a secret reference")
            return
        if isinstance(value, str) and _SECRET_REFERENCE_PREFIX in value:
            raise ValueError("secret reference in a normal form property")
        if not isinstance(value, (str, bool, int, float)) or (
            isinstance(value, float) and not math.isfinite(value)
        ):
            raise ValueError("invalid form property type")
        validator = Draft202012Validator(
            self.model_dump(by_alias=True, exclude_unset=True), format_checker=FormatChecker()
        )
        if not validator.is_valid(value):
            raise ValueError("form value outside schema bounds, enum, type or format")
        if self.format in _REGISTRY_ID_FORMATS:
            self._validate_registry_id(value, self.format)

    @staticmethod
    def _validate_registry_id(value: object, format: str) -> None:
        message = f"{format[4:-3]} value must be a UUID"
        if not isinstance(value, str):
            raise ValueError(message)
        try:
            UUID(value)
        except ValueError as error:
            raise ValueError(message) from error

    def _validate_list_value(self, value: object) -> None:
        """A list value: unique strings, enum, bounds, no secret references."""
        if not isinstance(value, list) or any(not isinstance(item, str) for item in value):
            raise ValueError("list form property requires a list of strings")
        if len(set(value)) != len(value):
            raise ValueError("list form values must be unique")
        if len(value) > MAX_FORM_ENUM_VALUES:
            raise ValueError("list form values exceed 100")
        if self.min_items is not None and len(value) < self.min_items:
            raise ValueError("list form value below minItems")
        if self.max_items is not None and len(value) > self.max_items:
            raise ValueError("list form value above maxItems")
        self._validate_list_enum(value)
        if any(_SECRET_REFERENCE_PREFIX in item for item in value):
            raise ValueError("secret reference in a list form value")
        if self.items is not None and self.items.format is not None:
            for item in value:
                self._validate_registry_id(item, self.items.format)

    def _validate_list_enum(self, value: list[str]) -> None:
        if self.items is not None and self.items.enum is not None:
            allowed = self.items.enum
            if any(item not in allowed for item in value):
                raise ValueError("list form value outside enum")


def _validate_predicate_controller(
    predicate: FormPredicate, controller: LaunchFormProperty, *, code: str
) -> None:
    operators = {"==", "!="}
    if controller.type == "array":
        operators = {"in", "not in"}
    elif controller.type in {"number", "integer"}:
        operators = {"==", "!=", ">", ">=", "<", "<="}
    if predicate.operator not in operators:
        raise ValueError(f"{code}_operator: incompatible controller")
    literal = predicate.literal
    if controller.type in {"number", "integer"}:
        _validate_numeric_controller_literal(controller, literal, code=code)
    elif controller.type == "boolean":
        if type(literal) is not bool:
            raise ValueError(f"{code}_literal: boolean literal required")
    elif not isinstance(literal, str) or _SECRET_REFERENCE_PREFIX in literal:
        raise ValueError(f"{code}_literal: non-secret string literal required")
    enum = controller.items.enum if controller.items is not None else controller.enum
    if enum is not None and literal not in enum:
        raise ValueError(f"{code}_literal: literal outside controller enum")


def _validate_numeric_controller_literal(
    controller: LaunchFormProperty, literal: object, *, code: str
) -> None:
    if not isinstance(literal, (int, float)) or not _predicate_number(literal, controller.type):
        raise ValueError(f"{code}_numeric_range: unsafe numeric literal")
    if controller.type == "integer" and int(literal) != literal:
        raise ValueError(f"{code}_literal: integer literal required")
    if controller.default is not None and not _predicate_number(
        controller.default, controller.type
    ):
        raise ValueError(f"{code}_numeric_range: unsafe controller default")


class LaunchFormSchema(BaseModel):
    model_config = ConfigDict(extra="forbid")
    type: Literal["object"]
    title: FormTitle
    description: str | None = Field(default=None, max_length=1000)
    properties: dict[str, LaunchFormProperty]
    required: list[str]
    additional_properties: Literal[False] = Field(alias="additionalProperties")
    order: list[StrictStr] | None = Field(default=None, alias="x-urm-order")

    @field_validator("description", mode="before")
    @classmethod
    def _string_description(cls, value: object) -> object:
        if not isinstance(value, str):
            raise ValueError("form description must be a string")
        return value

    @field_validator("additional_properties", mode="before")
    @classmethod
    def _closed_object(cls, value: object) -> object:
        if value is not False:
            raise ValueError("launch form must forbid additional properties")
        return value

    @model_validator(mode="after")
    def _canonical(self) -> Self:
        self._validate_property_names()
        self._validate_order()
        self._validate_property_defaults()
        self._validate_visibility_references()
        self._validate_required_if_references()
        self._validate_role_groups()
        self.dependency_order()
        return self

    def _validate_property_names(self) -> None:
        if len(self.properties) > MAX_FORM_PROPERTIES or any(
            re.fullmatch(r"[A-Za-z_]\w{0,79}", name, flags=re.ASCII) is None
            for name in self.properties
        ):
            raise ValueError("invalid form property names or count")
        if (
            len(set(self.required)) != len(self.required)
            or set(self.required) - self.properties.keys()
        ):
            raise ValueError("invalid required form properties")

    def _validate_order(self) -> None:
        if "order" in self.model_fields_set and self.order is None:
            raise ValueError("null form order")
        if self.order is not None and (
            len(set(self.order)) != len(self.order) or set(self.order) != self.properties.keys()
        ):
            raise ValueError("x-urm-order must name every property exactly once")

    def _validate_property_defaults(self) -> None:
        for name, prop in self.properties.items():
            if self._is_source_field(name, prop) and "default" in prop.model_fields_set:
                self._validate_source_id(prop.default)
            managed_source = prop.managed_group_source
            if managed_source is not None:
                self._validate_managed_group(name, prop, managed_source)

    def _validate_managed_group(
        self, name: str, prop: LaunchFormProperty, managed_source: str
    ) -> None:
        source = self.properties.get(managed_source)
        if (
            prop.format != "urm-group-id"
            or prop.type != "string"
            or managed_source == name
            or managed_source not in self.required
            or source is None
            or source.source_kind != "idp.keycloak"
            or source.secret
            or source.visible_if is not None
            or source.required_if is not None
        ):
            raise ValueError("managed group requires a mandatory Keycloak source")

    @staticmethod
    def _is_source_field(name: str, prop: LaunchFormProperty) -> bool:
        return prop.type == "string" and (
            prop.source_kind is not None
            or ((name == "source" or name.endswith("_source")) and prop.enum is None)
        )

    @staticmethod
    def _validate_source_id(value: object) -> None:
        if not isinstance(value, str):
            raise ValueError("source value must be a UUID")
        try:
            UUID(value)
        except ValueError as error:
            raise ValueError("source value must be a UUID") from error

    def _validate_role_groups(self) -> None:
        selector = self.properties.get("role")
        roles = (
            set(selector.enum or [])
            if selector is not None and selector.type == "string"
            else set()
        )
        for prop in self.properties.values():
            if prop.role_groups is not None and not set(prop.role_groups) <= roles:
                raise ValueError("role_groups_role: undeclared role")

    def _validate_visibility_references(self) -> None:
        for prop in self.properties.values():
            predicate = prop.visible_if
            if predicate is not None:
                self._validate_predicate_reference(predicate, code="visibility")

    def _validate_required_if_references(self) -> None:
        """A conditional requirement narrows one listed `required` entry."""
        for name, prop in self.properties.items():
            predicate = prop.required_if
            if predicate is None:
                continue
            if name not in self.required:
                raise ValueError("required_if_unlisted: property must be listed in required")
            self._validate_predicate_reference(predicate, code="required_if")

    def _validate_predicate_reference(self, predicate: FormPredicate, *, code: str) -> None:
        controller = self.properties.get(predicate.field)
        if controller is None:
            raise ValueError(f"{code}_reference: unknown controller")
        if predicate.field.startswith("__"):
            raise ValueError(f"{code}_reference: reserved controller name")
        if controller.secret:
            raise ValueError(f"{code}_secret_reference: secret controller")
        _validate_predicate_controller(predicate, controller, code=code)

    def dependency_order(self) -> list[str]:
        """Controller-first order over every predicate; presentation never matters."""
        ordered: list[str] = []
        active: set[str] = set()

        def visit(name: str) -> None:
            if name in active:
                raise ValueError("visibility_cycle: cyclic controllers")
            if name in ordered:
                return
            active.add(name)
            prop = self.properties[name]
            for predicate in (prop.visible_if, prop.required_if):
                if predicate is not None:
                    visit(predicate.field)
            active.remove(name)
            ordered.append(name)

        for name in self.properties:
            visit(name)
        return ordered

    def _predicate_matches(
        self, predicate: FormPredicate, result: Mapping[str, FormValue], engine: ExpressionEngine
    ) -> bool:
        if predicate.field not in result:
            return False
        controller = result[predicate.field]
        literal = predicate.literal
        # Rust compares `number` operands through f64; normalize here too so a
        # JSON integer above 2**53 rounds identically on both sides. `integer`
        # controllers keep exact mathematical integers.
        if self.properties[predicate.field].type == "number":
            if not isinstance(controller, (int, float)) or isinstance(controller, bool):
                raise ValueError("visibility_reference: number controller requires a numeric value")
            if not isinstance(literal, (int, float)) or isinstance(literal, bool):
                raise ValueError("visibility_literal: number literal required")
            controller = float(controller)
            literal = float(literal)
        return engine.condition(
            _VISIBILITY_EXPRESSIONS[predicate.operator],
            {"controller": controller, "literal": literal},
        )

    def validate_variables(self, variables: Mapping[str, FormValue]) -> dict[str, FormValue]:
        if variables.keys() - self.properties.keys():
            raise ValueError("unknown launch form properties")
        # Validate supplied transport/reference constraints even for hidden keys.
        for name, value in variables.items():
            prop = self.properties[name]
            prop.validate_value(value, internal=True)
            if self._is_source_field(name, prop):
                self._validate_source_id(value)
        result: dict[str, FormValue] = {}
        engine = ExpressionEngine(salt="form-visibility")
        controllers = {
            predicate.field
            for prop in self.properties.values()
            for predicate in (prop.visible_if, prop.required_if)
            if predicate is not None
        }
        for name in self.dependency_order():
            prop = self.properties[name]
            predicate = prop.visible_if
            if predicate is not None and not self._predicate_matches(predicate, result, engine):
                if name in variables:
                    raise ValueError("hidden launch form property supplied")
                continue
            if name in variables:
                result[name] = variables[name]
            elif "default" in prop.model_fields_set:
                assert prop.default is not None
                result[name] = prop.default
            self._validate_resolved_value(name, result, controllers, engine)
        return result

    def _validate_resolved_value(
        self,
        name: str,
        result: Mapping[str, FormValue],
        controllers: set[str],
        engine: ExpressionEngine,
    ) -> None:
        prop = self.properties[name]
        if name in result:
            prop.validate_value(result[name], internal=True)
            if (
                name in controllers
                and prop.type in {"number", "integer"}
                and not _predicate_number(result[name], prop.type)
            ):
                raise ValueError("visibility_numeric_range: unsafe controller value")
        elif name in self.required and (
            prop.required_if is None or self._predicate_matches(prop.required_if, result, engine)
        ):
            raise ValueError("required launch form property absent")


class ActionExecutable(BaseModel):
    """Publication-owned executable and schemas, never selected by the activity."""

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    name: str
    package: str
    content_digest: str = Field(pattern=r"^sha256:[0-9a-f]{64}$")
    inputs_schema: dict[str, Any]
    outputs_schema: dict[str, Any]
    # Every frozen executable declares capability; obsolete pins cannot execute.
    form_check: bool = Field(strict=True)

    def _validate_mutating_capability(self) -> Self:
        if self.form_check and self.name in {
            "access.grant",
            "access.adopt",
            "access.renew",
            "access.revoke",
        }:
            raise ValueError("mutating access executable cannot be a form check")
        return self

    _mutating_capability = model_validator(mode="after")(_validate_mutating_capability)


class ActionPin(ActionExecutable):
    undo: ActionExecutable | None


class InlineFormOrigin(BaseModel):
    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    kind: Literal["inline"]


class CatalogFormOrigin(BaseModel):
    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    kind: Literal["catalog"]
    name: StrictStr = Field(pattern=r"^[a-z0-9]+(?:-[a-z0-9]+)*$", min_length=1, max_length=80)
    revision: StrictInt = Field(gt=0, le=2**63 - 1)


FormOrigin = Annotated[InlineFormOrigin | CatalogFormOrigin, Field(discriminator="kind")]


class PinnedExecutionManifest(BaseModel):
    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    state: Literal["pinned"] = "pinned"
    actions: list[ActionPin]
    launch_form: dict[str, Any]
    launch_form_origin: FormOrigin
    late_forms: dict[str, dict[str, Any]]
    late_form_origins: dict[str, FormOrigin]
    #: Замороженные дети по идентификатору узла ``subflow``. Публикация
    #: фиксирует их вместе с родителем; воркер не ищет шаблон по имени.
    subflows: dict[str, SubflowPin] = Field(default_factory=dict)

    @model_validator(mode="after")
    def _matching_form_origins(self) -> Self:
        if self.late_forms.keys() != self.late_form_origins.keys():
            raise ValueError("late form origins do not match frozen schemas")
        return self

    @field_validator("actions")
    @classmethod
    def _unique_sorted_actions(cls, actions: list[ActionPin]) -> list[ActionPin]:
        names = [pin.name for pin in actions]
        if names != sorted(set(names)):
            raise ValueError("execution_manifest actions must be unique and sorted")
        return actions


class SubflowPin(BaseModel):
    """Один замороженный ребёнок: идентичность, тело, манифест и схемы.

    ``body`` — снимок графа ребёнка, ``execution_manifest`` — его собственный
    закреплённый манифест (рекурсивно, включая внуков). ``inputs_schema`` —
    замороженная форма запуска ребёнка, ``outputs_schema`` — закрытая схема его
    выходов (пустая, если выходов нет).
    """

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    template_id: str = Field(
        pattern=r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    )
    template_name: str = Field(min_length=1)
    template_revision: StrictInt = Field(gt=0, le=2**63 - 1)
    body: Graph
    execution_manifest: PinnedExecutionManifest
    inputs_schema: dict[str, Any]
    outputs_schema: dict[str, Any]

    @model_validator(mode="after")
    def _frozen_child_contract(self) -> Self:
        if self.inputs_schema != self.execution_manifest.launch_form:
            raise ValueError("frozen child inputs differ from its manifest")
        if self.outputs_schema != _child_outputs_schema(self.body):
            raise ValueError("frozen child outputs differ from its body")
        return self


ExecutionManifest = PinnedExecutionManifest

SubflowPin.model_rebuild()
PinnedExecutionManifest.model_rebuild()


def _child_outputs_schema(body: Graph) -> dict[str, Any]:
    """Closed outputs schema of a child body, with the API's empty default."""
    if body.outputs_schema is not None:
        return body.outputs_schema
    return {
        "type": "object",
        "title": "Outputs",
        "additionalProperties": False,
        "properties": {},
        "required": [],
    }


def action_pin(manifest: ExecutionManifest, name: str) -> ActionPin:
    """Resolve only an explicitly pinned executable."""
    for pin in manifest.actions:
        if pin.name == name:
            return pin
    raise ValueError("Код действия не закреплён за процессом; опубликуйте процесс.")


def validate_execution_manifest(
    graph: Graph, manifest: ExecutionManifest, *, ancestors: tuple[str, ...] = ()
) -> None:
    names = {node.action for node in graph.nodes if isinstance(node, ActionNode)}
    names.update(
        check.action for node in graph.nodes if isinstance(node, FormNode) for check in node.checks
    )
    if sorted(names) != [pin.name for pin in manifest.actions]:
        raise ValueError("Закреплённый манифест не соответствует действиям графа.")
    _validate_frozen_form_schema(manifest.launch_form, "launch")
    graph.validate_resource_context_form(manifest.launch_form)
    forms = {node.id: node for node in graph.nodes if isinstance(node, FormNode)}
    if set(forms) != set(manifest.late_forms):
        raise ValueError("Frozen late forms do not match graph form nodes")
    for node_id, schema in manifest.late_forms.items():
        _validate_frozen_form_schema(schema, "late")
        definition = forms[node_id].form
        if isinstance(definition, InlineFormDefinition) and definition.schema_ != schema:
            raise ValueError("Frozen late form does not match inline graph form")
        for check in forms[node_id].checks:
            pin = action_pin(manifest, check.action)
            if pin is None or not pin.form_check or pin.undo is not None:
                raise ValueError("form check requires a pinned read-only capability")
    _validate_subflow_pins(graph, manifest, ancestors)


#: Потолок вложенности подпроцессов: тот же, что у публикационного валидатора API.
MAX_SUBFLOW_DEPTH = 32


def _validate_subflow_pins(
    graph: Graph, manifest: ExecutionManifest, ancestors: tuple[str, ...]
) -> None:
    """Проверить закреплённых детей против узлов и рекурсивно весь замороженный граф.

    Непустой снимок обязан закрепить каждого ребёнка: отсутствие пина не
    означает «искать шаблон по имени». Цикл и превышение глубины отвергаются до
    исполнения.
    """
    nodes = {node.id: node for node in graph.nodes if isinstance(node, SubflowNode)}
    if set(nodes) != set(manifest.subflows):
        raise ValueError("Frozen subflow pins do not match graph subflow nodes")
    for node_id, pin in manifest.subflows.items():
        node = nodes[node_id]
        if pin.template_name != node.template:
            raise ValueError("Frozen subflow name differs from graph template")
        if pin.template_name in ancestors or len(ancestors) >= MAX_SUBFLOW_DEPTH:
            raise ValueError(f"Subflow cycle or maximum depth at '{pin.template_name}'")
        _validate_frozen_form_schema(pin.inputs_schema, "subflow input")
        _validate_frozen_form_schema(pin.outputs_schema, "subflow output")
        _reject_secret_child_schema(pin.inputs_schema, "inputs")
        _reject_secret_child_schema(pin.outputs_schema, "outputs")
        validate_execution_manifest(
            pin.body, pin.execution_manifest, ancestors=(*ancestors, pin.template_name)
        )


def _reject_secret_child_schema(schema: dict[str, Any], kind: str) -> None:
    """Секрет не пересекает границу подпроцесса: ни вход, ни выход ребёнка."""
    parsed = LaunchFormSchema.model_validate(schema)
    if any(prop.secret for prop in parsed.properties.values()):
        raise ValueError(f"secret subflow {kind} are unsupported")


def _validate_frozen_form_schema(schema: dict[str, Any], kind: str) -> None:
    if (
        len(json.dumps(schema, ensure_ascii=False, separators=(",", ":")).encode())
        > MAX_FORM_SCHEMA_BYTES
    ):
        raise ValueError(f"Frozen {kind} form exceeds 64 KiB")
    try:
        LaunchFormSchema.model_validate(schema)
    except ValidationError:
        raise ValueError(f"Invalid frozen {kind} form schema") from None


#: Activity узла действия: резолвит названный источник, вызывает действие
#: плагина и возвращает безопасную сводку и безопасные выходы.
EXECUTE_ACTION_ACTIVITY = "urm.execute-action"

#: Activity компенсации: вызывает объявленное манифестом ``undo``-действие узла
#: с теми же входами и отдельным ключом идемпотентности. Действия без ``undo``
#: не компенсируются — это видимый итог, а не тихий пропуск.
COMPENSATE_ACTION_ACTIVITY = "urm.compensate-action"

#: Activity разбора заявок: стартует воркфлоу каждого непогашенного запроса.
APPLY_TEMPLATE_RUN_REQUESTS_ACTIVITY = "urm.apply-template-run-requests"

#: Activity фиксации исхода заявки (``/internal/template-runs/{id}/finished``).
FINISH_TEMPLATE_RUN_ACTIVITY = "urm.finish-template-run"

OPEN_RUN_FORM_ACTIVITY = "open_run_form"
GET_RUN_FORM_ACTIVITY = "get_run_form"
COMPLETE_RUN_FORM_ACTIVITY = "complete_run_form"

#: Durable decision wait: approval (approve/reject) and paused action
#: (resume/skip). The API owns the wait, its deadline and the decision; the
#: workflow only opens it, reads it and acknowledges consumption.
OPEN_RUN_DECISION_ACTIVITY = "open_run_decision"
GET_RUN_DECISION_ACTIVITY = "get_run_decision"
COMPLETE_RUN_DECISION_ACTIVITY = "complete_run_decision"

#: Materialisation of a frozen child: the API creates or returns the one child
#: request for ``(parent, node, occurrence)`` and inherits the frozen install
#: vars. The workflow then starts the deterministic child itself.
MATERIALIZE_SUBFLOW_ACTIVITY = "materialize_subflow"

#: Child-owned request completion of its own start (same endpoint the drain uses).
MARK_TEMPLATE_RUN_STARTED_ACTIVITY = "mark_template_run_started"

#: Bounded poll interval of a durable decision wait. The timer is deterministic
#: workflow time, so a worker restart replays the same wakeups; a decision is
#: still read from the API, never inferred from the timer.
#: Fallback wait interval inside ``RunTemplate._await_decision`` when the
#: ``decision_changed`` signal arrives cleanly or is delayed.
DECISION_SIGNAL_FALLBACK_INTERVAL = timedelta(minutes=5)
DECISION_POLL_INTERVAL = timedelta(seconds=2)

DecisionKind = Literal["approval", "pause"]
DecisionStatus = Literal["waiting", "decided", "completed", "canceled", "expired"]
DecisionAction = Literal["approve", "reject", "resume", "skip"]
DecisionOutcome = Literal["consumed", "canceled", "expired"]

#: Потолок сериализованного снимка запуска. Temporal режет payload около 2 МиБ;
#: снимок проверяется до старта воркфлоу, чтобы шаблон со справочником внутри
#: графа отвергался понятной ошибкой, а не падением воркфлоу на истории.
TEMPORAL_PAYLOAD_LIMIT_BYTES = 2 * 1024 * 1024


#: Фаза шага: прямое исполнение узла или компенсация того же узла. Один и тот
#: же opaque ``node_id`` встречается в обеих фазах, поэтому фаза входит в
#: канонический токен.
RunStepPhase = Literal["execution", "compensation"]

#: Префикс канонического токена идемпотентности/секретного вывода. Значение
#: видит внешний обработчик; оно детерминировано и не зависит от server UUID.
STEP_IDEMPOTENCY_PREFIX = "urm-step:sha256:"


def step_idempotency_token(
    *, temporal_run_id: str, node_id: str, phase: RunStepPhase, occurrence: int = 1
) -> str:
    """Канонический токен одного шага: ``urm-step:sha256:<hex>``.

    Единый formatter для ключа идемпотентности ``ActionContext`` и имени
    сохранённого секретного вывода. SHA-256 берётся от UTF-8 канонического
    JSON объекта ``{temporal_run_id, node_id, phase}`` для первого визита;
    для последующих добавляется ``occurrence`` (``sort_keys``,
    ``separators=(',', ':')``, ``ensure_ascii=False``): тот же шаг при повторе
    ретрая даёт тот же токен, а разные фазы/узлы — разные. ``node_id`` не
    нормализуется. ``attempt`` не входит: повтор того же side effect переиспользует
    токен, поэтому обработчик обязан переживать повтор.
    """
    identity: dict[str, str | int] = {
        "temporal_run_id": temporal_run_id,
        "node_id": node_id,
        "phase": phase,
    }
    if occurrence < 1:
        raise ValueError("occurrence must be positive")
    if occurrence > 1:
        identity["occurrence"] = occurrence
    canonical = json.dumps(
        identity,
        sort_keys=True,
        separators=(",", ":"),
        ensure_ascii=False,
    ).encode("utf-8")
    return STEP_IDEMPOTENCY_PREFIX + hashlib.sha256(canonical).hexdigest()


class MaterializeSubflow(BaseModel):
    """Materialise one frozen child request for a parent node occurrence."""

    model_config = ConfigDict(extra="forbid")
    parent_id: str = Field(min_length=1)
    node_id: str = Field(min_length=1)
    occurrence: StrictInt = Field(ge=1)
    variables: dict[str, FormValue]


class TemplateRunStarted(BaseModel):
    """Fix the child's own Temporal run on its API request."""

    model_config = ConfigDict(extra="forbid")
    run_id: str = Field(min_length=1)
    temporal_run_id: str = Field(min_length=1)


class TemplateRunRequest(BaseModel):
    """Один непогашенный запрос на запуск из
    ``GET /internal/template-runs/pending`` — зеркало ответа API поле в поле.
    ``body`` — снимок тела шаблона (он же снимок графа); ``variables`` —
    типизированные значения формы на момент запуска. Секретные свойства несут
    только ссылки ``secret://``; plaintext остаётся у внутреннего API.

    ``id`` — неизменяемая идентичность заявки и её снимка. ``install_vars``
    и ``execution_manifest.launch_form`` заморожены в снимке: он не читает
    позднейшую правку шаблона или каталога форм."""

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    id: str = Field(min_length=1)
    template_name: str
    template_revision: int = Field(strict=True, ge=1)
    body: dict[str, Any]
    variables: Mapping[str, FormValue] = Field(default_factory=dict)
    #: Установочные переменные на момент старта — уровень ``vars`` в контексте.
    #: Поле обязательно: API всегда присылает замороженный снимок (исторические
    #: строки несут ``{}`` из default базы), поэтому отсутствие поля — признак
    #: сломанной интеграции, а не повод молча подставить пустой уровень.
    install_vars: dict[str, Any]
    #: Расписание, которым порождён запуск, или ``None`` для ручного запуска.
    schedule_id: str | None = None
    #: W3C ``traceparent`` запроса из API: воркфлоу продолжает его трейс.
    traceparent: str | None = None
    #: ``true`` — заявка на dry-run: воркер исполняет её тем же ядром
    #: интерпретатора в процессе, но без вызова обработчиков действий.
    dry_run: bool = False
    #: Идентификатор прогона, который API завёл для dry-run заранее; ``None``
    #: у настоящей заявки, где его выдаёт Temporal после старта воркфлоу.
    temporal_run_id: str | None = None
    execution_manifest: ExecutionManifest
    dry_result: DryRunResult | None = None


class ExecuteActionInput(BaseModel):
    """Вход одного узла действия: имя действия, вычисленные входы и явная
    идентичность узла. Секретов здесь нет — только ссылки, которые резолвит
    activity уже при вызове плагина.

    ``node_id``, закреплённый код и предел попыток обязательны на границе
    декодирования. ``phase`` различает прямое исполнение и компенсацию.
    """

    model_config = ConfigDict(extra="forbid")

    action: str
    inputs: dict[str, Any]
    attempt_offset: int = Field(default=0, ge=0)
    #: Explicit total allowance from the workflow policy, not activity.Info.
    max_attempts: int = Field(ge=1, strict=True)
    pin: ActionPin
    node_id: str = Field(min_length=1, strict=True)
    occurrence: StrictInt = Field(ge=1)
    phase: RunStepPhase = "execution"
    #: Literal label from the immutable graph; never part of executable identity.
    name: str | None = None
    #: Forward step outputs supplied only to compensation handlers.
    prior_outputs: dict[str, Any] | None = None


class JournalStepOpen(BaseModel):
    """Тело ``POST /internal/runs/{temporal_run_id}/journal/open``.

    Идентичность обязательна: ``node_id`` — непрозрачная строка (не
    нормализуется), ``phase`` — фаза, ``name`` — только отображаемая подпись.
    ``attempt``/``max_attempts`` — попытка и предел узла; ``detail``/``inputs`` —
    уже безопасные payload'ы.
    """

    node_id: str
    occurrence: StrictInt = Field(default=1, ge=1)
    accepted_inputs: dict[str, Any] | None = None
    phase: RunStepPhase
    name: str
    attempt: int = Field(ge=1, strict=True)
    max_attempts: int | None = Field(ge=1, strict=True)
    started_at: datetime
    detail: str | None = None
    inputs: dict[str, Any] | None = None

    def _validate_attempt_limit(self) -> Self:
        if self.max_attempts is not None and self.attempt > self.max_attempts:
            raise ValueError("attempt exceeds its recorded limit")
        return self

    _attempt_limit = model_validator(mode="after")(_validate_attempt_limit)


class JournalStepOpened(BaseModel):
    """Ответ ``journal/open``: серверный step/attempt UUID и durable-курсоры.

    ``next_seq`` — следующий свободный 1-based ``seq`` строк лога,
    ``next_invocation`` — следующий свободный 1-based номер вызова инструмента.
    Collector продолжает нумерацию с них, а потолки уменьшаются на уже
    сохранённые ординалы.
    """

    step_id: str
    attempt_id: str
    next_seq: int
    next_invocation: int
    artifact_bytes: int = Field(ge=0)


class JournalAttemptClose(BaseModel):
    """Тело ``POST /internal/journal/steps/{step_id}/attempts/{attempt}/close``.

    ``planned`` закрывает dry-run снимок; ``succeeded``/``failed`` — исход
    настоящей попытки.
    """

    status: Literal["succeeded", "failed", "planned"]
    finished_at: datetime | None = None
    detail: str | None = None
    inputs: dict[str, Any] | None = None
    outputs: dict[str, Any] | None = None


class ExecuteActionResult(BaseModel):
    """Итог узла действия: безопасная сводка и безопасные выходы.

    ``outputs`` содержит безопасные свойства и ``secret://<name>`` для
    произведённых секретов. Значение секрета структурно не попадает ни в отчёт
    о шаге, ни в историю воркфлоу, а следующий action разрешает ссылку перед
    вызовом обработчика.

    ``attempt`` — номер попытки в истории узла: смещение повторных входов плюс
    ``activity.info().attempt``. Сигнал resume не переиспользует ключи старых логов.
    """

    detail: str
    outputs: dict[str, Any]
    attempt: int = 1


class ExpressionEngineVersion(BaseModel):
    """Версия движка выражений и набор его фильтров в снимке запуска."""

    version: str
    filters: list[str]


class RunTemplateSnapshot(BaseModel):
    """Замороженный снимок заявки, исполняемой прогоном.

    Снимок — обязательный вход воркфлоу. Он несёт не только тело графа, но и
    всё, от чего зависит его смысл: ``template_run_request_id``, манифесты
    названных действий, версию движка выражений с фильтрами, установочные
    ``install_vars`` и ``execution_manifest.launch_form``. Правка шаблона, манифеста или
    набора фильтров после старта прогон не меняет.
    """

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    template_run_request_id: str = Field(min_length=1)
    graph: Graph
    execution_manifest: ExecutionManifest
    expression_engine: ExpressionEngineVersion
    install_vars: dict[str, Any] = Field(default_factory=dict)

    @model_validator(mode="after")
    def _validate_execution(self) -> Self:
        validate_execution_manifest(self.graph, self.execution_manifest)
        step_binding_sites(self.graph)
        if (
            self.expression_engine.version != EXPRESSION_ENGINE_VERSION
            or self.expression_engine.filters != list(PRODUCT_FILTERS)
        ):
            raise ValueError("unsupported snapshot expression engine")
        return self


class RunTemplateInput(BaseModel):
    """Вход воркфлоу одного прогона: обязательный снимок заявки и форма запуска.

    Граф и закреплённые манифесты уже собраны activity разбора заявок в
    ``RunTemplateSnapshot``, поэтому воркфлоу не разбирает тело повторно, не
    читает шаблон по имени и остаётся детерминированным. Отсутствие снимка —
    ошибка разбора входа, а не «пустой прогон».
    """

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    id: str = Field(min_length=1)
    template_name: str
    template_revision: int = Field(strict=True, ge=1)
    snapshot: RunTemplateSnapshot
    variables: Mapping[str, FormValue] = Field(default_factory=dict)
    schedule_id: str | None = None
    #: Родительская заявка для материализованного ребёнка. Ребёнок сам отмечает
    #: свою заявку запущенной; верхнеуровневый прогон этого не делает — его
    #: отмечает разбор непогашенных заявок.
    parent_request_id: str | None = None

    @model_validator(mode="after")
    def _matching_request_snapshot(self) -> Self:
        if self.id != self.snapshot.template_run_request_id:
            raise ValueError("execution snapshot belongs to another request")
        return self


def frozen_child_input(
    pin: SubflowPin,
    *,
    request_id: str,
    variables: Mapping[str, FormValue],
    install_vars: Mapping[str, Any],
    parent_request_id: str | None = None,
) -> RunTemplateInput:
    """Собрать вход ребёнка только из закреплённого пина родителя.

    Тело, манифест, ревизия и схемы берутся у пина, а не из живого каталога;
    входы проверяются замороженной схемой ребёнка до материализации.
    """
    schema = LaunchFormSchema.model_validate(pin.inputs_schema)
    typed = schema.validate_variables(variables)
    snapshot = RunTemplateSnapshot(
        template_run_request_id=request_id,
        graph=pin.body,
        execution_manifest=pin.execution_manifest,
        expression_engine=ExpressionEngineVersion(
            version=EXPRESSION_ENGINE_VERSION, filters=list(PRODUCT_FILTERS)
        ),
        install_vars=dict(install_vars),
    )
    return RunTemplateInput(
        id=request_id,
        template_name=pin.template_name,
        template_revision=pin.template_revision,
        snapshot=snapshot,
        variables=typed,
        parent_request_id=parent_request_id,
    )


def evaluate_graph_outputs(
    graph: Graph,
    engine: ExpressionEngine,
    context: Mapping[str, object],
) -> dict[str, FormValue]:
    """Вычислить выходы графа и проверить их замороженной схемой.

    Пустые выходы — пустой результат без схемы. Непустые обязаны пройти
    закрытую ``outputs_schema``: несовпадение типа — отказ, а не свободный JSON.
    """
    if not graph.outputs:
        return {}
    if graph.outputs_schema is None:
        raise ValueError("nonempty outputs require outputs_schema")
    schema = LaunchFormSchema.model_validate(graph.outputs_schema)
    rendered = {name: engine.render(value, context) for name, value in graph.outputs.items()}
    return schema.validate_variables(cast("Mapping[str, FormValue]", rendered))


#: Состояния узла в трассе прогона. Шире, чем ``RunStepStatus``: ``skipped``
#: отмечает узел, пропущенный по сигналу после паузы, ``compensated`` — шаг,
#: откатанный ``undo`` при ``rollback``/``cancel``. Эти состояния живут только
#: в трассе воркфлоу и порталу не отправляются, поэтому набор API не расширяют.
TraceStatus = Literal["succeeded", "failed", "skipped", "compensated", "planned"]


class StepTrace(BaseModel):
    """Один узел в трассе прогона: вид, состояние, сводка и payload'ы шага.

    ``inputs`` — вычисленные входы узла (для ``action``/``subflow`` — рендер
    ``inputs``, для ``set`` — значения, для ``condition`` — выбранная ветвь,
    для ``wait`` — вычисленный момент, для ``approval`` — согласующие); dry-run
    отдаёт их как трассу с вычисленными входами каждого шага. ``outputs`` —
    выход шага: у обучающего прогона пусто, у dry-run равен ``example_output``
    манифеста. Оба — уже безопасные (секреты заменены) payload'ы.
    """

    node_id: str
    node_type: str
    status: TraceStatus
    name: str | None = None
    detail: str | None = None
    inputs: dict[str, Any] | None = None
    outputs: dict[str, Any] | None = None


class RunTemplateResult(BaseModel):
    """Итог прогона: терминальное состояние, трасса и типизированные выходы.

    ``canceled`` — отмена сигналом ``cancel``: прогон остановлен и
    компенсирован как при ``rollback``, но исход отличается от ``failed``.
    ``outputs`` — вычисленные выходы замороженного графа (пусто, если их нет);
    ``error`` — терминальный текст отказа, который получил и API.
    """

    status: Literal["succeeded", "failed", "canceled"]
    trace: list[StepTrace] = Field(default_factory=list)
    outputs: dict[str, FormValue] = Field(default_factory=dict)
    error: str | None = None


class TemplateRunStartResult(BaseModel):
    """Итог одного разбора заявок: сколько воркфлоу стартовало, сколько уже
    было запущено и сколько не поднялось. Сбой одной заявки не останавливает
    остальные — он виден в счётчике и в логе."""

    started: int = 0
    already_started: int = 0
    failed: int = 0


class FinishTemplateRun(BaseModel):
    """Тело фиксации исхода заявки: терминальное состояние и текст ошибки,
    который воркфлоу уже записал в ``run.error``."""

    run_id: str
    status: Literal["succeeded", "failed", "canceled"]
    error: str | None = None


class OpenRunForm(BaseModel):
    """Open the single durable form attempt; run_id is the Temporal run ID."""

    model_config = ConfigDict(extra="forbid")
    run_id: str
    node_id: str
    name: str
    initial_values: dict[str, Any] = Field(default_factory=dict)


class CompleteRunForm(BaseModel):
    """Accept only the authoritative submitted revision."""

    model_config = ConfigDict(extra="forbid")
    wait_id: str
    revision: StrictInt = Field(ge=1)
    node: FormNode | None = None
    manifest: ExecutionManifest | None = None
    context: dict[str, Any] = Field(default_factory=dict)
    expression_salt: str = ""


class OpenRunDecision(BaseModel):
    """Open one durable decision wait; run_id is the Temporal run ID.

    The occurrence is the node visit counter: the API makes
    ``(run, node, occurrence, kind)`` unique, so a retried open returns the same
    wait and a later visit of the same node cannot consume an earlier decision.
    """

    model_config = ConfigDict(extra="forbid")
    run_id: str
    node_id: str
    occurrence: StrictInt = Field(ge=1)
    kind: DecisionKind
    assignees: str = ""
    timeout_seconds: float | None = Field(default=None, ge=0, allow_inf_nan=False, strict=True)


class CompleteRunDecision(BaseModel):
    """Acknowledge a decision wait; replay returns the stored result."""

    model_config = ConfigDict(extra="forbid")
    wait_id: str
    revision: StrictInt = Field(ge=1)
    outcome: DecisionOutcome


class RunDecisionState(BaseModel):
    """Mirror of the internal decision response field for field.

    Extra server fields (for example actor metadata) are ignored: the workflow
    is not allowed to depend on them, but their presence must not break a read.
    """

    wait_id: str
    run_id: str
    node_id: str
    occurrence: StrictInt = Field(ge=1)
    kind: DecisionKind
    status: DecisionStatus
    revision: StrictInt = Field(ge=1)
    action: DecisionAction | None = None
    opened_at: datetime
    deadline_at: datetime | None = None

"""Запуск шаблона воркером: activities разбора заявок, узла действия и отчёта.

Воркфлоу ``urm.run-template`` живёт в ``run_template.py`` и остаётся
детерминированным; здесь — всё, что касается сети и плагинов. Activity заявок
стартует по воркфлоу на каждый непогашенный запрос (детерминированный id
``template-run-{id}``): тело заявки разбирается в ``Graph``, сбой одной заявки
не останавливает остальные. Activity узла резолвит названный источник по имени
(``GET /internal/sources`` — тот же вызов, что у ``sync.read_directory``),
    вызывает действие плагина и возвращает безопасную сводку и безопасные выходы.
    В реальном запуске секретные выходы сохраняются и заменяются ссылками
    ``secret://<name>``, которые activity разрешает непосредственно перед вызовом
    обработчика. ``redact_outputs`` заменяет секреты плейсхолдером только в
    dry-run и отчёте; входы отчёта очищаются по закреплённой схеме публикации.
"""

from __future__ import annotations

import asyncio
import logging
import re
from collections.abc import Awaitable, Callable, Coroutine, Mapping, Sequence
from contextlib import suppress
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from functools import wraps
from types import TracebackType
from typing import Any, Literal, Self, cast
from uuid import UUID, uuid4

import httpx
from jsonschema import Draft202012Validator
from pydantic import BaseModel, Field, SecretStr, StrictInt, StrictStr, TypeAdapter, model_validator
from pydantic_core import to_jsonable_python
from temporalio import activity
from temporalio.api.schedule.v1 import Schedule as ScheduleProto
from temporalio.api.schedule.v1 import ScheduleSpec as ScheduleSpecProto
from temporalio.api.workflowservice.v1 import DescribeScheduleRequest, UpdateScheduleRequest
from temporalio.client import (
    Client,
    Schedule,
    ScheduleActionStartWorkflow,
    ScheduleAlreadyRunningError,
    ScheduleIntervalSpec,
    ScheduleOverlapPolicy,
    SchedulePolicy,
    ScheduleSpec,
)
from temporalio.exceptions import ApplicationError, WorkflowAlreadyStartedError
from temporalio.service import RPCError, RPCStatusCode

from urm_worker.access_actions import ProcessAccessAction
from urm_worker.access_resolution import ProcessAccountResolution
from urm_worker.config import WorkerConfig
from urm_worker.dry_run import DryRunOutcome, run_dry_run
from urm_worker.expressions import (
    EXPRESSION_ENGINE_VERSION,
    PRODUCT_FILTERS,
    ExpressionEngine,
    answer_references,
    step_references,
    variable_references,
)
from urm_worker.graph import (
    ActionNode,
    FormCheck,
    FormNode,
    Graph,
    InlineFormDefinition,
    Node,
    StepBindingSite,
    SubflowNode,
    _string_paths,
    step_binding_sites,
)
from urm_worker.internal_api import (
    AccessAccountResolutionEndpoint,
    AccessActionEndpoint,
    InternalApiError,
    JournalCloseError,
    ResourceOperationEndpoint,
    ResourcePlanningEndpoint,
    StepSecretWrite,
    _Endpoint,
    close_journal_attempt,
    freeze_dry_run_result,
    list_pending_template_runs,
    list_sources,
    mark_template_run_finished,
    mark_template_run_started,
    open_journal_step,
    path_segment,
    report_run,
    report_run_steps,
    report_step_logs,
    report_step_tools,
    secret_resolver,
    store_step_secret,
)
from urm_worker.logging import request_id_scope
from urm_worker.plugins import (
    ActionContext,
    ActionSpec,
    FormCheckResult,
    SecretRef,
    SecretResolver,
    find_action,
    secret_ref,
    secret_ref_name,
)
from urm_worker.plugins.loader import PluginLoadError
from urm_worker.plugins.resources import ResourceOperationIntent
from urm_worker.resource_operations import (
    RESOURCE_EXECUTE_ACTION,
    RESOURCE_PLAN_ACTION,
    ProcessResourceOperation,
    ProcessResourcePlanning,
    require_managed_resource_action,
)
from urm_worker.run_contract import (
    DryRunResult,
    RunReport,
    RunStep,
    RunStepsReport,
    RunStepStatus,
    StepLogBatch,
    StepLogLine,
    ToolResultBatch,
)
from urm_worker.step_logs import (
    REDACTED,
    PostLines,
    StepLogCollector,
    capture_step_logs,
    journal_action_context,
)
from urm_worker.telemetry import parent_context, span
from urm_worker.template_contract import (
    ACTION_HEARTBEAT_INTERVAL,
    APPLY_TEMPLATE_RUN_REQUESTS_ACTIVITY,
    COMPENSATE_ACTION_ACTIVITY,
    COMPLETE_RUN_DECISION_ACTIVITY,
    COMPLETE_RUN_FORM_ACTIVITY,
    DEFAULT_TEMPLATE_RUN_DRAIN_INTERVAL,
    DRAIN_TEMPLATE_RUNS_SCHEDULE_ID,
    DRAIN_TEMPLATE_RUNS_WORKFLOW,
    EXECUTE_ACTION_ACTIVITY,
    FINISH_TEMPLATE_RUN_ACTIVITY,
    GET_RUN_DECISION_ACTIVITY,
    GET_RUN_FORM_ACTIVITY,
    MARK_TEMPLATE_RUN_STARTED_ACTIVITY,
    MATERIALIZE_SUBFLOW_ACTIVITY,
    OPEN_RUN_DECISION_ACTIVITY,
    OPEN_RUN_FORM_ACTIVITY,
    RUN_TEMPLATE_WORKFLOW,
    TEMPORAL_PAYLOAD_LIMIT_BYTES,
    ActionExecutable,
    ActionPin,
    CompleteRunDecision,
    CompleteRunForm,
    ExecuteActionInput,
    ExecuteActionResult,
    ExecutionManifest,
    ExpressionEngineVersion,
    FinishTemplateRun,
    FormValue,
    JournalAttemptClose,
    JournalStepOpen,
    LaunchFormSchema,
    MaterializeSubflow,
    OpenRunDecision,
    OpenRunForm,
    PinnedExecutionManifest,
    RunDecisionState,
    RunStepPhase,
    RunTemplateInput,
    RunTemplateSnapshot,
    SubflowPin,
    TemplateRunRequest,
    TemplateRunStarted,
    TemplateRunStartResult,
    step_idempotency_token,
    validate_execution_manifest,
)
from urm_worker.tool_results import PostToolResults, ToolResultCollector

_LOGGER = logging.getLogger(__name__)
_RUN_FORM_HINT_BATCH_LIMIT = 100

#: Схема ссылки на секрет: единственная форма, которую несёт ``secret://``.
_SECRET_URI_MARKER = "secret://"

#: Один и тот же отказ: путь привязки проходит через секретное или скрытое поле.
_SECRET_PATH_REJECTED = "output path cannot traverse a secret or redacted object"
_SECRET_REF_PATTERN = re.compile(r"secret://([^\s]+)")


class SnapshotUnavailableError(RuntimeError):
    """Снимок заявки не содержит пригодных для исполнения закреплений."""


class SnapshotTooLargeError(RuntimeError):
    """Снимок не влезает в лимит payload Temporal.

    Проверяется до старта воркфлоу: шаблон с большим справочником внутри графа
    должен быть отвергнут понятной ошибкой, а не уронить воркфлоу на истории.
    """


def build_snapshot(
    graph: Graph,
    *,
    template_run_request_id: str,
    execution_manifest: ExecutionManifest,
    install_vars: Mapping[str, Any] | None = None,
) -> RunTemplateSnapshot:
    """Собрать замороженный снимок заявки и проверить его размер.

    Идентичность действий приходит из публикации, а не из живого реестра.
    Размер проверяется здесь, потому что
    ``workflow.patched`` и реплей бессильны против payload'а, который Temporal
    отказывается записать в историю до первого события.
    """
    if not template_run_request_id:
        message = "запуск не называет template_run_request_id: снимок заявки не собрать"
        raise SnapshotUnavailableError(message)
    try:
        validate_execution_manifest(graph, execution_manifest)
        _validate_output_bindings(graph, execution_manifest)
    except ValueError as error:
        raise SnapshotUnavailableError(str(error)) from error
    snapshot = RunTemplateSnapshot(
        template_run_request_id=template_run_request_id,
        graph=graph,
        execution_manifest=execution_manifest.model_copy(deep=True),
        expression_engine=ExpressionEngineVersion(
            version=EXPRESSION_ENGINE_VERSION, filters=list(PRODUCT_FILTERS)
        ),
        install_vars=dict(install_vars) if install_vars is not None else {},
    )
    size = len(snapshot.model_dump_json().encode())
    if size > TEMPORAL_PAYLOAD_LIMIT_BYTES:
        message = (
            f"снимок заявки {snapshot.template_run_request_id} занимает {size} байт, "
            f"предел payload Temporal — {TEMPORAL_PAYLOAD_LIMIT_BYTES}"
        )
        raise SnapshotTooLargeError(message)
    return snapshot


@dataclass(frozen=True)
class _OutputType:
    """The native shapes actually promised by frozen output classification."""

    kinds: frozenset[str]
    items: frozenset[str] = frozenset()
    secret: bool = False


def _prefill_value(schema: dict[str, Any], name: str, value: object) -> FormValue:
    prop = dict(schema["properties"].get(name, {}))
    if not prop or _schema_is_secret(prop, schema) is not False:
        raise ValueError("prefill must target a declared nonsecret field")
    prop.pop("x-urm-visible-if", None)
    sparse = LaunchFormSchema.model_validate(
        {
            "type": "object",
            "title": "Prefill",
            "properties": {name: prop},
            "required": [],
            "additionalProperties": False,
        }
    )
    sparse.properties[name].validate_value(value, internal=True)
    return cast("FormValue", value)


def evaluate_form_prefill(
    node: FormNode, schema: dict[str, Any], engine: ExpressionEngine, context: Mapping[str, object]
) -> dict[str, FormValue]:
    """Compute a sparse nonsecret proposal with the ordinary run engine."""
    rendered = engine.render(node.prefill, context)
    if not isinstance(rendered, dict):
        raise ValueError("prefill must be a sparse map")
    values = {name: _prefill_value(schema, name, value) for name, value in rendered.items()}
    sparse = LaunchFormSchema.model_validate(schema).model_copy(update={"required": []})
    return sparse.validate_variables(values)


def evaluate_form_check(
    check: FormCheck,
    schema: dict[str, Any],
    engine: ExpressionEngine,
    context: Mapping[str, object],
    candidate: Mapping[str, FormValue],
) -> dict[str, Any] | None:
    """Render one candidate check; invoking its pinned plugin belongs to activities."""
    contract = LaunchFormSchema.model_validate(schema)
    public = {
        name: value
        for name, value in candidate.items()
        if name in contract.properties and not contract.properties[name].secret
    }
    scoped = {**context, "answer": public}
    if check.when is not None and not engine.condition(check.when, scoped):
        return None
    rendered = engine.render(check.inputs, scoped)
    if not isinstance(rendered, dict):
        raise ValueError("form check inputs must be an object")
    return rendered


_ANSWER_SCOPE_ERROR = "answer is scoped to form checks"


def _validate_form_node_checks(
    node: FormNode, schema: dict[str, Any] | None, pins: Mapping[str, ActionPin]
) -> None:
    if schema is None:
        raise ValueError("form schema is not pinned")
    _validate_prefill_literals(node, schema)
    for check in node.checks:
        pin = pins[check.action]
        if not pin.form_check or pin.undo is not None:
            raise ValueError("form check requires explicit read-only capability")
        _validate_check_inputs(check.inputs, pin.inputs_schema)


def _validate_node_answer_bindings(node: Node, manifest: PinnedExecutionManifest) -> None:
    for path, text in _string_paths(node.model_dump(mode="json", by_alias=True)):
        bare = isinstance(node, FormNode) and path[0] == "checks" and path[-1] == "when"
        reads = answer_references(text, expression=bare)
        if not reads.paths:
            continue
        if (
            not isinstance(node, FormNode)
            or path[0] != "checks"
            or not (bare or path[2] == "inputs")
        ):
            raise ValueError(_ANSWER_SCOPE_ERROR)
        site = StepBindingSite("/".join(path), reads, node, path)
        _validate_candidate_binding(site, manifest)


def _validate_form_bindings(graph: Graph, manifest: PinnedExecutionManifest) -> None:
    pins = {pin.name: pin for pin in manifest.actions}
    for node in graph.nodes:
        schema = manifest.late_forms.get(node.id)
        if isinstance(node, FormNode):
            _validate_form_node_checks(node, schema, pins)
        _validate_node_answer_bindings(node, manifest)
    for edge in graph.edges:
        if edge.when is not None and answer_references(edge.when, expression=True).paths:
            raise ValueError(_ANSWER_SCOPE_ERROR)
    for _, text in _string_paths(
        graph.model_dump(mode="json", by_alias=True, exclude={"nodes", "edges"})
    ):
        if answer_references(text).paths:
            raise ValueError(_ANSWER_SCOPE_ERROR)


def _validate_candidate_binding(site: StepBindingSite, manifest: PinnedExecutionManifest) -> None:
    assert isinstance(site.node, FormNode)
    schema = manifest.late_forms[site.node.id]
    expected, target = _binding_destination(
        site, {pin.name: pin for pin in manifest.actions}, manifest
    )
    for candidate_path in site.references.paths:
        prop = _binding_property(schema, candidate_path, require_presence=True, form=True)
        source = _binding_type(prop, schema)
        if source is None or _schema_is_secret(prop, schema) is not False:
            raise ValueError("answer checks cannot consume secret or unsupported fields")
        _check_output_binding(site, candidate_path, source, expected, target)


def _validate_prefill_literals(node: FormNode, schema: dict[str, Any]) -> None:
    for name, value in node.prefill.items():
        prop = schema["properties"].get(name)
        if prop is None or _schema_is_secret(prop, schema) is not False:
            raise ValueError("prefill must target a declared nonsecret field")
        if not isinstance(value, str) or not ("{{" in value or "{%" in value):
            _prefill_value(schema, name, value)


def _check_input_kind(value: object) -> str:
    # bool is an int subclass, but form contracts distinguish them.
    for kind, value_type in (
        ("boolean", bool),
        ("integer", int),
        ("number", float),
        ("string", str),
        ("array", list),
    ):
        if isinstance(value, value_type):
            return kind
    return "null" if value is None else "object"


def _validate_check_input_value(value: object, proof: _OutputType) -> None:
    if isinstance(value, str) and ("{{" in value or "{%" in value):
        return
    kind = _check_input_kind(value)
    if kind not in proof.kinds and not (kind == "integer" and "number" in proof.kinds):
        raise ValueError("form check input has wrong type")
    if isinstance(value, list) and any(not isinstance(item, str) for item in value):
        raise ValueError("form check input must be a string list")


def _validate_check_inputs(inputs: dict[str, Any], root: dict[str, Any]) -> None:
    if set(root.get("required", [])) - inputs.keys():
        raise ValueError("missing required form check input")
    for name, value in inputs.items():
        if name == "source":
            if not isinstance(value, str):
                raise ValueError("form check source must be a name")
            continue
        prop = _binding_property(root, (name,), require_presence=False)
        proof = _binding_type(prop, root)
        if proof is None:
            raise ValueError("unclassified form check input")
        _validate_check_input_value(value, proof)


def _validate_output_bindings(graph: Graph, manifest: PinnedExecutionManifest) -> None:
    pins = {pin.name: pin for pin in manifest.actions}
    _validate_form_bindings(graph, manifest)
    for site in step_binding_sites(graph):
        try:
            expected, secret_target = _binding_destination(site, pins, manifest)
            for path in sorted(site.references.paths):
                source = _binding_output(graph, manifest, path)
                _check_output_binding(site, path, source, expected, secret_target)
        except ValueError as error:
            raise ValueError(f"{site.pointer}: steps_reference: {error}") from None


def _form_binding_destination(
    site: StepBindingSite, pins: Mapping[str, ActionPin], manifest: PinnedExecutionManifest
) -> tuple[_OutputType | None, bool]:
    assert isinstance(site.node, FormNode)
    assert site.input_path is not None
    path = site.input_path
    if path[0] == "prefill":
        root = manifest.late_forms[site.node.id]
        fields = path[1:]
    elif path[0] == "checks" and path[2] == "inputs":
        root = pins[site.node.checks[int(path[1])].action].inputs_schema
        fields = path[3:]
    else:
        return None, False
    if fields == ("source",) and path[0] == "checks":
        return _OutputType(frozenset({"string"})), False
    prop = _binding_property(root, fields, require_presence=False)
    secret = _schema_is_secret(prop, root)
    proof = _binding_type(prop, root)
    if secret is None or proof is None or (path[0] == "prefill" and secret):
        raise ValueError("unsupported or secret form binding destination")
    return proof, secret


def _binding_destination(
    site: StepBindingSite, pins: Mapping[str, ActionPin], manifest: PinnedExecutionManifest
) -> tuple[_OutputType | None, bool]:
    if isinstance(site.node, FormNode) and site.input_path is not None:
        return _form_binding_destination(site, pins, manifest)
    if site.input_path is None:
        return None, False
    if isinstance(site.node, SubflowNode):
        root = manifest.subflows[site.node.id].inputs_schema
        property_schema = _binding_property(root, site.input_path, require_presence=False)
        secret = _schema_is_secret(property_schema, root)
        if secret is None:
            raise ValueError("subflow destination has no supported classification")
        expected = _binding_type(property_schema, root)
        if expected is None:
            raise ValueError("subflow destination must be a supported scalar or string list")
        return expected, secret
    if not isinstance(site.node, ActionNode):
        return None, False
    root = pins[site.node.action].inputs_schema
    if site.input_path == ("source",):
        return _OutputType(frozenset({"string"})), False
    property_schema = _binding_property(
        root, site.input_path, require_presence=False, instance=site.node.inputs
    )
    secret = _schema_is_secret(property_schema, root)
    if secret is None:
        raise ValueError("action destination has no supported classification")
    expected = _binding_type(property_schema, root)
    if expected is None:
        raise ValueError("action destination must be a supported scalar or string list")
    return expected, secret


def _binding_output(
    graph: Graph, manifest: PinnedExecutionManifest, path: tuple[str, ...]
) -> _OutputType:
    node = graph.node(path[0])
    fields = path[2:]
    form = path[0] in manifest.late_forms
    subflow = path[0] in manifest.subflows
    if form:
        if len(fields) != 1:
            raise ValueError("late form outputs are flat fields")
        root = manifest.late_forms[path[0]]
    elif subflow:
        root = manifest.subflows[path[0]].outputs_schema
    else:
        assert isinstance(node, ActionNode)
        root = next(pin.outputs_schema for pin in manifest.actions if pin.name == node.action)
    if not form and any(name.endswith("_ref") for name in fields):
        raise ValueError("dropped reference fields are not action outputs")
    property_schema = _binding_property(root, fields, require_presence=True, form=form)
    classified = _schema_is_secret(property_schema, root)
    if classified is None:
        raise ValueError("output has no supported runtime classification")
    secret = classified or (not form and any(_is_secret_name(name) for name in fields))
    proof = _binding_type(property_schema, root)
    if proof is None:
        raise ValueError("output must be a supported scalar or string list")
    if secret and proof.kinds != {"string"}:
        raise ValueError("only secret string outputs have a native binding")
    return _OutputType(proof.kinds, proof.items, secret)


def _check_binding_presence(
    node: Mapping[str, Any],
    name: str,
    schema: object,
    *,
    allow_default: bool,
    forbidden_secret: bool,
) -> None:
    # Only late form defaults are validated and applied before outputs are written.
    default_applied = allow_default and isinstance(schema, Mapping) and "default" in schema
    # A conditional field can be hidden by its controller, so neither `required`
    # nor a default promises a value on every path.
    conditional = isinstance(schema, Mapping) and "x-urm-visible-if" in schema
    if conditional or (name not in node.get("required", []) and not default_applied):
        raise ValueError("output field is optional; a naked read requires presence")
    if forbidden_secret and _is_secret_name(name):
        raise ValueError("output path cannot traverse a secret object")


def _binding_property(
    root: Mapping[str, Any],
    fields: tuple[str, ...],
    *,
    require_presence: bool,
    form: bool = False,
    instance: object = None,
) -> object:
    schema: object = root
    for index, name in enumerate(fields):
        if "{{" in name or "{%" in name:
            raise ValueError("binding keys must be literal")
        patterns, clean = _binding_step_schemas(schema, root)
        selected = _binding_schema(clean, root)
        node = selected[0] if selected is not None else None
        if node is not None and "oneOf" in node and instance is not None:
            node = _value_schema(instance, node, root)
        if node is not None and _schema_kind(node) == "array":
            schema, instance = _binding_array_element(
                node,
                name,
                clean=clean,
                root=root,
                instance=instance,
                require_presence=require_presence,
            )
            continue
        schema, instance = _binding_object_step(
            node,
            patterns,
            clean,
            root,
            name,
            instance=instance,
            require_presence=require_presence,
            allow_default=(form and index == 0),
            forbid_secret=(index + 1 < len(fields) and not form),
        )
    return schema


def _binding_step_schemas(schema: object, root: Mapping[str, Any]) -> tuple[object, object]:
    """Resolve one reference step: pattern properties and the schema to walk.

    A secret-marked node is refused before and after ``$ref`` resolution, so a
    reference cannot hide a secret behind a pointer.
    """
    raw = schema
    if isinstance(raw, Mapping) and _secret_marker(raw):
        raise ValueError(_SECRET_PATH_REJECTED)
    if isinstance(raw, Mapping) and "$ref" in raw:
        raw = _follow_schema_reference(raw["$ref"], root, set())
    if isinstance(raw, Mapping) and _secret_marker(raw):
        raise ValueError(_SECRET_PATH_REJECTED)
    patterns = raw.get("patternProperties") if isinstance(raw, Mapping) else None
    clean = dict(raw) if isinstance(raw, Mapping) and patterns is not None else schema
    if isinstance(clean, dict) and patterns is not None:
        clean.pop("patternProperties")
    return patterns, clean


def _binding_array_element(  # noqa: PLR0913 — один шаг обхода, все значения связаны
    node: Mapping[str, Any],
    name: str,
    *,
    clean: object,
    root: Mapping[str, Any],
    instance: object,
    require_presence: bool,
) -> tuple[object, object]:
    """The item schema and value for one literal index of a string array."""
    items = node.get("items")
    if (
        require_presence
        or not isinstance(instance, list)
        or not name.isascii()
        or not name.isdecimal()
        or str(int(name)) != name
        or int(name) >= len(instance)
        or "prefixItems" in node
        or any(keyword in node for keyword in ("anyOf", "oneOf", "allOf"))
        or not isinstance(items, Mapping)
        or _schema_kind(items) != "string"
        or any(keyword in items for keyword in ("anyOf", "oneOf", "allOf"))
        or _schema_is_secret(clean, root) is not False
        or _schema_is_secret(items, root) is not False
    ):
        raise ValueError("binding path requires a literal homogeneous string array")
    return items, instance[int(name)]


def _binding_object_step(  # noqa: PLR0913 — один шаг обхода, значения связаны
    node: Mapping[str, Any] | None,
    patterns: object,
    clean: object,
    root: Mapping[str, Any],
    name: str,
    *,
    instance: object,
    require_presence: bool,
    allow_default: bool,
    forbid_secret: bool,
) -> tuple[object, object]:
    """One object-key step: narrow the node, then resolve and check the member."""
    if (
        node is None
        or _schema_kind(node) != "object"
        or any(keyword in node for keyword in ("anyOf", "oneOf"))
    ):
        node = _narrowed_object_node(node, root, instance)
        clean = node
    if _schema_is_secret(clean, root) is not False:
        raise ValueError(_SECRET_PATH_REJECTED)
    schema = _binding_member(node, patterns, name, require_presence=require_presence)
    next_instance = instance.get(name) if isinstance(instance, Mapping) else None
    if require_presence:
        _check_binding_presence(
            node,
            name,
            schema,
            allow_default=allow_default,
            forbidden_secret=forbid_secret,
        )
    return schema, next_instance


_NULLABLE_UNION_BRANCHES = 2


def _narrowed_object_node(
    node: Mapping[str, Any] | None, root: Mapping[str, Any], instance: object
) -> dict[str, Any]:
    """Object node for the path or the refusal that always applied before."""
    narrowed = _consumer_object_branch(node, root, instance)
    if narrowed is None:
        raise ValueError("output path requires supported non-null objects")
    return narrowed


def _consumer_object_branch(
    node: Mapping[str, Any] | None, root: Mapping[str, Any], instance: object
) -> dict[str, Any] | None:
    """Narrow `object | null` for a container the author supplies as an object.

    Only an unambiguous union of exactly two branches with one object branch and
    one ``null`` branch qualifies. The author's literal mapping proves presence,
    so no producer output is ever assumed non-null.
    """
    if node is None or not isinstance(instance, Mapping):
        return None
    branch = _nullable_object_branch(node)
    if branch is None:
        return None
    selected = _binding_schema(branch, root)
    if selected is None:
        return None
    candidate = selected[0]
    if _schema_kind(candidate) != "object" or "anyOf" in candidate or "oneOf" in candidate:
        return None
    return candidate


def _nullable_object_branch(node: Mapping[str, Any]) -> Mapping[str, Any] | None:
    """The single object branch beside one ``null`` branch, without ambiguity."""
    branches: object = None
    for keyword in ("anyOf", "oneOf"):
        if keyword in node:
            if branches is not None:
                return None
            branches = node[keyword]
    if not isinstance(branches, list) or len(branches) != _NULLABLE_UNION_BRANCHES:
        return None
    objects = [branch for branch in branches if branch != {"type": "null"}]
    if len(objects) != 1 or not isinstance(objects[0], Mapping):
        return None
    return objects[0]


def _binding_member(
    node: Mapping[str, Any], patterns: object, name: str, *, require_presence: bool
) -> object:
    properties = node.get("properties")
    _require_binding_key(node.get("propertyNames"), name)
    matches = _pattern_properties(patterns, name)
    declared = properties[name] if isinstance(properties, Mapping) and name in properties else None
    if len(matches) > 1 or (matches and declared is not None):
        raise ValueError("ambiguous binding property")
    if matches:
        return matches[0]
    if declared is not None:
        return declared
    if not require_presence and isinstance(node.get("additionalProperties"), Mapping):
        return node["additionalProperties"]
    raise ValueError("binding references an undeclared field")


def _require_binding_key(names: object, name: str) -> None:
    """Refuse a key the schema's own ``propertyNames`` does not admit."""
    if names is not None and (
        not isinstance(names, Mapping) or not Draft202012Validator(names).is_valid(name)
    ):
        raise ValueError("invalid binding key")


def _pattern_properties(patterns: object, name: str) -> list[object]:
    """Every ``patternProperties`` entry that admits ``name``."""
    if patterns is None:
        return []
    if not isinstance(patterns, Mapping) or len(name) > _BINDING_KEY_LIMIT:
        raise ValueError("unsupported pattern properties")
    try:
        return [value for pattern, value in patterns.items() if re.search(pattern, name)]
    except (TypeError, re.error):
        raise ValueError("invalid property pattern") from None


_BINDING_KEY_LIMIT = 2048


def _binding_schema(
    schema: object, root: Mapping[str, Any], depth: int = 0
) -> tuple[dict[str, Any], int] | None:
    """Typed proof counts reference and union visits within the same budget.

    Selection and reference lookup remain owned by the runtime classifier; this
    intake-only proof cannot use a secret marker to skip its structural budget.
    """
    node = _select_schema(schema, root, stop_at_secret=False) if depth < _SCHEMA_MAX_DEPTH else None
    if node is None:
        return None
    if isinstance(schema, Mapping) and "$ref" in schema:
        target = _follow_schema_reference(schema["$ref"], root, set())
        return _binding_schema(target, root, depth + 1)
    return node, depth


def _binding_type(schema: object, root: Mapping[str, Any], depth: int = 0) -> _OutputType | None:
    selected = _binding_schema(schema, root, depth)
    if selected is None:
        return None
    node, depth = selected
    unions = [node[key] for key in ("anyOf", "oneOf") if key in node]
    if unions:
        return _binding_union_type(node, unions, root, depth)
    kind = _schema_kind(node)
    if kind in _SCHEMA_SCALARS:
        assert kind is not None
        return _OutputType(frozenset({kind}))
    if kind == "array":
        items = _binding_type(node.get("items"), root, depth + 1)
        if (
            items is not None
            and items.kinds == {"string"}
            and not items.items
            and _schema_is_secret(node.get("items"), root) is False
        ):
            return _OutputType(frozenset({"array"}), items.kinds)
    return None


def _binding_union_type(
    node: Mapping[str, Any], unions: list[Any], root: Mapping[str, Any], depth: int
) -> _OutputType | None:
    if len(unions) != 1 or not isinstance(unions[0], list) or not unions[0]:
        return None
    kinds: set[str] = set()
    for branch in unions[0]:
        proof = _binding_type(branch, root, depth + 1)
        # A union branch must be a scalar: any container kind (array/object)
        # makes the composed output unrepresentable. `issubset` is the correct
        # partial-order check; `proof.kinds > _SCHEMA_SCALARS` would only match a
        # strict superset and wrongly accept `{"array"}`.
        if proof is None or not proof.kinds.issubset(_SCHEMA_SCALARS):
            return None
        kinds.update(proof.kinds)
    base = _schema_kind(node)
    if "type" in node and (base is None or not kinds <= {base}):
        return None
    return _OutputType(frozenset(kinds))


def _check_output_binding(
    site: StepBindingSite,
    path: tuple[str, ...],
    source: _OutputType,
    expected: _OutputType | None,
    secret_target: bool,
) -> None:
    direct = site.references.direct == path
    if source.secret and not (secret_target and direct):
        raise ValueError("secret outputs require direct classified secret action inputs")
    if secret_target and not source.secret:
        raise ValueError("secret action inputs require classified secret outputs")
    if site.references.native and not direct:
        raise ValueError("computed native step expressions are not supported")
    if source.items and not direct:
        raise ValueError("string list outputs require direct bindings")
    if expected is None:
        return
    actual = source if direct else _OutputType(frozenset({"string"}))
    compatible = all(
        kind in expected.kinds or (kind == "integer" and "number" in expected.kinds)
        for kind in actual.kinds
    )
    if not compatible or actual.items != expected.items:
        raise ValueError("output type does not fit the action input type")


def validate_launch_variables(request: TemplateRunRequest, graph: Graph) -> dict[str, FormValue]:
    """New intake uses only the publication-owned frozen form, never live metadata."""
    manifest = request.execution_manifest
    if graph.launch_form is None:
        raise SnapshotUnavailableError("Process launch_form metadata is absent")
    if (
        isinstance(graph.launch_form, InlineFormDefinition)
        and graph.launch_form.schema_ != manifest.launch_form
    ):
        raise SnapshotUnavailableError("Inline launch form differs from publication")
    try:
        schema = LaunchFormSchema.model_validate(manifest.launch_form)
        variables = schema.validate_variables(request.variables)
        _validate_form_secret_usage(graph, manifest, schema)
    except ValueError:
        raise SnapshotUnavailableError("Invalid launch form input or secret usage") from None
    return variables


@dataclass(frozen=True)
class _FormReadPolicy:
    """Namespace-aware gate for executable reads of launch form and set vars.

    ``form.<name>`` reads the accepted launch form; an unassigned ``vars.<name>``
    is an install/runtime variable, not a form alias. Only ``form`` names are
    checked against ``declared``/``secrets``; ``vars`` still participates in the
    dynamic-reference fail-closed check and in recursive set provenance through
    the node's own assignment expression.
    """

    declared: frozenset[str]
    secrets: frozenset[str]

    def check(
        self,
        value: object,
        secret_target: bool = False,
        *,
        expression: bool = False,
    ) -> None:
        # Nested values never inherit a top-level action input's secret classification.
        if isinstance(value, dict):
            for child in value.values():
                self.check(child)
        elif isinstance(value, list):
            for child in value:
                self.check(child)
        elif isinstance(value, str):
            self._check_string(value, secret_target, expression=expression)

    def _check_string(self, value: str, secret_target: bool, *, expression: bool) -> None:
        refs = variable_references(value, "form", expression=expression)
        var_refs = variable_references(value, "vars", expression=expression)
        if refs is None or var_refs is None:
            raise ValueError("Dynamic or whole-object variable references are forbidden")
        if refs - self.declared:
            raise ValueError("Undeclared launch form field")
        if _SECRET_URI_MARKER in value and (
            not secret_target or _SECRET_REF_PATTERN.fullmatch(value) is None
        ):
            raise ValueError("Literal secret reference requires a direct secret action input")
        if secret_target and var_refs:
            # Runtime vars, including set chains, do not establish secret
            # provenance. Separately classified form, credential and step-output
            # paths retain their own guards.
            raise ValueError("Secret action input cannot read runtime vars")
        if secret_target and refs - self.secrets:
            raise ValueError("Normal form field cannot flow to a secret input")
        if not refs & self.secrets:
            return
        allowed = any(
            re.fullmatch(r"\s*\{\{\s*form\." + re.escape(name) + r"\s*\}\}\s*", value)
            for name in self.secrets
        )
        if expression or not allowed or not secret_target:
            raise ValueError("Secret form reads require a direct secret action input")

    def check_metadata(self, node: BaseModel) -> None:
        for key, value in node.model_dump().items():
            if key in {"until", "values", "inputs", "assignees", "prefill"}:
                self.check(value)


def _check_nested_action_input(
    value: object,
    path: tuple[str, ...],
    root: Mapping[str, Any],
    node: ActionNode,
    policy: _FormReadPolicy,
) -> None:
    """Walk one nested action input, refusing a non-literal binding key."""
    if isinstance(value, dict):
        for key, child in value.items():
            if "{{" in key or "{%" in key:
                raise ValueError("Binding keys must be literal")
            _check_nested_action_input(child, (*path, key), root, node, policy)
    elif isinstance(value, str):
        _check_action_binding(value, path, root, node, policy)
    else:
        policy.check(value)


def _check_action_binding(
    value: str,
    path: tuple[str, ...],
    root: Mapping[str, Any],
    node: ActionNode,
    policy: _FormReadPolicy,
) -> None:
    """Classify one string input against the frozen schema, or refuse it.

    A value that is not a supported binding is handed to the policy as plain
    text; a binding-shaped value must resolve, and a secret reference must be a
    direct ``form.*``/``steps.*.output`` read or the canonical ``secret://``.
    """
    binding = "{{" in value or "{%" in value or _SECRET_URI_MARKER in value
    try:
        prop = _binding_property(root, path, require_presence=False, instance=node.inputs)
    except ValueError:
        if binding:
            raise
        policy.check(value)
        return
    secrecy = _schema_is_secret(prop, root)
    if secrecy is None and binding:
        raise ValueError("Action binding has no supported classification")
    selected = _select_schema(prop, root)
    secret_ref = (
        secrecy is True and selected is not None and selected.get("format") == "urm-secret-ref"
    )
    if secret_ref:
        _require_direct_secret_reference(value)
    policy.check(value, secret_ref)


def _require_direct_secret_reference(value: str) -> None:
    """A secret reference input accepts only a direct reference, never a splice."""
    form_refs = variable_references(value, "form")
    direct_form = form_refs is not None and any(
        re.fullmatch(r"\s*\{\{\s*form\." + re.escape(name) + r"\s*\}\}\s*", value)
        for name in form_refs
    )
    step = step_references(value).direct
    direct_step = step is not None and step[1:2] == ("output",) and bool(step[2:])
    if not (direct_form or direct_step or _SECRET_REF_PATTERN.fullmatch(value)):
        raise ValueError("Secret reference input requires a direct reference")


def _check_action_form_reads(node: ActionNode, pin: ActionPin, policy: _FormReadPolicy) -> None:
    root = pin.inputs_schema
    root_secrecy = _schema_is_secret(root, root)

    for name, value in node.inputs.items():
        secrecy = (
            True
            if root_secrecy is True
            else _schema_is_secret(_property_schema(root, root, name), root)
        )
        if isinstance(value, dict) and root_secrecy is not True:
            _check_nested_action_input(value, (name,), root, node, policy)
        else:
            policy.check(value, secrecy is True)


def _check_subflow_form_reads(node: SubflowNode, pin: SubflowPin, policy: _FormReadPolicy) -> None:
    """Classify ``form.*`` by the frozen child's declared input destination.

    The source is still the parent launch form (``policy.declared``); the pinned
    child ``inputs_schema`` supplies only the destination's secret
    classification, so nonsecret references keep their normal type/secret rules
    and no live catalog is consulted for a child that the snapshot pinned.
    """
    root = pin.inputs_schema
    root_secrecy = _schema_is_secret(root, root)
    for name, value in node.inputs.items():
        property_schema = _property_schema(root, root, name)
        if property_schema is None:
            raise ValueError("Subflow input is not declared by the frozen child")
        secrecy = True if root_secrecy is True else _schema_is_secret(property_schema, root)
        policy.check(value, secrecy is True)


def _check_candidate_form_reads(node: FormNode, policy: _FormReadPolicy) -> None:
    for check in node.checks:
        for value in check.inputs.values():
            policy.check(value)
        if check.when is not None:
            policy.check(check.when, expression=True)


def _validate_form_secret_usage(
    graph: Graph, manifest: PinnedExecutionManifest, schema: LaunchFormSchema
) -> None:
    policy = _FormReadPolicy(
        declared=frozenset(schema.properties),
        secrets=frozenset(name for name, prop in schema.properties.items() if prop.secret),
    )
    pins = {pin.name: pin for pin in manifest.actions}
    for node in graph.nodes:
        if isinstance(node, ActionNode):
            _check_action_form_reads(node, pins[node.action], policy)
        elif isinstance(node, SubflowNode):
            pin = manifest.subflows.get(node.id)
            if pin is None:
                raise ValueError("Subflow form input has no frozen child pin")
            _check_subflow_form_reads(node, pin, policy)
        else:
            policy.check_metadata(node)
        if isinstance(node, FormNode):
            _check_candidate_form_reads(node, policy)
    for edge in graph.edges:
        if edge.when is not None:
            policy.check(edge.when, expression=True)


#: Ключ входа действия, которым шаг называет настроенный источник.
_SOURCE_KEY = "source"

#: Плейсхолдер вместо секретного значения: ключ остаётся виден, значение — нет.
#: Значение — общее с редактированием строк лога (``step_logs.REDACTED``).
_REDACTED = REDACTED

#: Подстроки в имени ключа, по которым вход и выход распознаются как секретные.
#: Тот же консервативный набор применяется на любой глубине payload'а.
_SECRET_MARKERS = (
    "password",
    "passwd",
    "secret",
    "token",
    "credential",
    "private_key",
    "api_key",
    "apikey",
)


def _form_issue_fields(
    check: FormCheck, result: FormCheckResult, schema: dict[str, Any]
) -> list[dict[str, str]]:
    issues = []
    for issue in result.issues:
        authored: Any = check.inputs
        for part in issue.input_path.removeprefix("/").split("/"):
            key = part.replace("~1", "/").replace("~0", "~")
            authored = authored[int(key)] if isinstance(authored, list) else authored[key]
        reads = answer_references(authored) if isinstance(authored, str) else None
        if reads is None or len(reads.paths) != 1 or reads.direct is None or len(reads.direct) != 1:
            raise ValueError("form issue must map to a direct candidate field")
        prop = LaunchFormSchema.model_validate(schema).properties.get(reads.direct[0])
        if prop is None or prop.secret:
            raise ValueError("form issue must target a declared public field")
        issues.append({"field": reads.direct[0], "reason_code": issue.reason_code})
    return issues


class _FormAuthorityChangedError(Exception):
    def __init__(self, state: dict[str, Any]) -> None:
        super().__init__("form authority changed")
        self.state = state


def _activity_request_id[**P, R](
    fn: Callable[P, Awaitable[R]],
) -> Callable[P, Coroutine[Any, Any, R]]:
    """Все записи activity несут ``request_id`` — id workflow-запуска Temporal.

    Одна точка на весь класс: каждая activity получает его из
    ``activity.info()``, а вложенные вызовы (форма, решение, журнал) добавляют
    свой. Воркфлоу и записи вне activity поля не получают — пустой строки нет.
    """

    @wraps(fn)
    async def scoped(*args: P.args, **kwargs: P.kwargs) -> R:
        with request_id_scope(activity.info().workflow_run_id):
            return await fn(*args, **kwargs)

    return scoped


@dataclass(frozen=True)
class TemplateActivities:
    """Activities запуска шаблона, связанные с конфигурацией процесса.

    Адрес API и внутренний токен приходят из конфигурации, а не из аргументов
    воркфлоу: они не должны попадать в историю воркфлоу — тот же принцип, что
    у ``sync.SyncActivities``.
    """

    config: WorkerConfig

    def _internal_token(self) -> str:
        token = self.config.internal_token
        if token is None:
            message = "запуск шаблона требует URM_INTERNAL_WORKER_TOKEN"
            raise RuntimeError(message)
        return token

    @activity.defn(name=APPLY_TEMPLATE_RUN_REQUESTS_ACTIVITY)
    @_activity_request_id
    async def apply_template_run_requests(self) -> TemplateRunStartResult:
        """Разобрать непогашенные заявки на запуск шаблона.

        Клиент Temporal берётся у воркера (``activity.client()``): стартовать
        воркфлоу можно только клиентом, а activity — единственное место в
        воркфлоу-контуре, где допустимо внешнее взаимодействие.
        """
        client = activity.client()
        delivery = TemplateRunStartResult()
        if self.config.internal_token is not None:
            _, result = await asyncio.gather(
                _deliver_run_form_hints(client, self.config, delivery),
                start_pending_template_runs(client, self.config),
            )
        else:
            result = await start_pending_template_runs(client, self.config)
        result.failed += delivery.failed
        return result

    @activity.defn(name=OPEN_RUN_FORM_ACTIVITY)
    @_activity_request_id
    async def open_run_form(self, request: OpenRunForm) -> dict[str, Any]:
        """Journal one durable attempt; the API owns its eventual closure."""
        token = self._internal_token()
        opened = await open_journal_step(
            request.run_id,
            JournalStepOpen(
                node_id=request.node_id,
                phase="execution",
                name=request.name,
                attempt=1,
                max_attempts=None,
                started_at=activity.info().scheduled_time,
            ),
            api_url=str(self.config.api_url),
            internal_token=token,
        )
        return await self._form_request(
            "POST",
            f"/internal/runs/{path_segment(request.run_id)}/forms/open",
            {"step_id": opened.step_id, "attempt": 1, "initial_values": request.initial_values},
        )

    @activity.defn(name=GET_RUN_FORM_ACTIVITY)
    @_activity_request_id
    async def get_run_form(self, wait_id: str) -> dict[str, Any]:
        """Fetch authoritative state, including API terminal outcomes."""
        return await self._get_run_form(wait_id)

    async def _get_run_form(self, wait_id: str) -> dict[str, Any]:
        return await self._form_request("GET", f"/internal/run-forms/{path_segment(wait_id)}")

    @activity.defn(name=COMPLETE_RUN_FORM_ACTIVITY)
    @_activity_request_id
    async def complete_run_form(self, request: CompleteRunForm) -> dict[str, Any]:
        """The API atomically accepts the revision and closes the attempt."""
        state = await self.get_run_form(request.wait_id)
        if state["wait_id"] != request.wait_id:
            raise ValueError("form readback identity mismatch")
        if state["revision"] != request.revision:
            return state
        if state["status"] != "submitted":
            return state
        try:
            checks = await self._form_checks(request, state)
        except _FormAuthorityChangedError as changed:
            return changed.state
        except Exception:
            try:
                current = await self.get_run_form(request.wait_id)
            except Exception:
                current = None
            if current is not None and (
                current["status"] != "submitted" or current["revision"] != state["revision"]
            ):
                return current
            raise ApplicationError(
                "Form availability check failed.", type="FormCheckUnavailable", non_retryable=True
            ) from None
        return await self._form_request(
            "POST",
            f"/internal/run-forms/{path_segment(request.wait_id)}/complete",
            {"revision": request.revision, "checks": checks},
            refresh_on_conflict=True,
        )

    async def _form_checks(
        self, request: CompleteRunForm, state: dict[str, Any]
    ) -> list[dict[str, Any]]:
        node = request.node
        if node is None or not node.checks:
            return []
        manifest = request.manifest
        if manifest is None or node.id != state["node_id"]:
            raise ValueError("form checks require a pinned manifest and actual form identity")
        if not request.expression_salt or manifest.late_forms.get(node.id) != state["schema"]:
            raise ValueError("form checks require the original engine and pinned schema")
        engine = ExpressionEngine(salt=request.expression_salt)
        receipts = []
        for check in node.checks:
            current = await self.get_run_form(request.wait_id)
            if any(
                current[key] != state[key]
                for key in ("wait_id", "step_id", "attempt", "revision", "status", "outcome")
            ):
                raise _FormAuthorityChangedError(current)
            issues = await self._checked_form_issues(check, engine, request, state, current)
            receipts.append({"check_id": check.id, "valid": not issues, "issues": issues})
        current = await self.get_run_form(request.wait_id)
        if current["status"] != "submitted" or current["revision"] != state["revision"]:
            raise _FormAuthorityChangedError(current)
        return receipts

    async def _checked_form_issues(
        self,
        check: FormCheck,
        engine: ExpressionEngine,
        request: CompleteRunForm,
        state: dict[str, Any],
        current: dict[str, Any],
    ) -> list[dict[str, str]]:
        if request.manifest is None:
            raise ValueError("form check requires a pinned manifest")
        pin = next((pin for pin in request.manifest.actions if pin.name == check.action), None)
        if pin is None or not pin.form_check or pin.undo is not None:
            raise ValueError("form check is not pinned read-only")
        spec = find_action(check.action, expected=pin)
        if not spec.form_check:
            raise ValueError("loaded action is not a form check")
        rendered = evaluate_form_check(
            check, state["schema"], engine, request.context, state["values"]
        )
        if rendered is None:
            return []
        result = await self._invoke_form_check(spec, rendered, current, check.id)
        if not isinstance(result, FormCheckResult):
            raise ValueError("invalid form check result")
        result = FormCheckResult.model_validate(result.model_dump())
        return _form_issue_fields(check, result, state["schema"])

    async def _invoke_form_check(
        self, spec: ActionSpec, rendered: dict[str, Any], state: dict[str, Any], check_id: str
    ) -> BaseModel:
        cursor = state["journal"]
        api_url = str(self.config.api_url)
        token = self._internal_token()
        step = state["step_id"]
        attempt = state["attempt"]
        collector = StepLogCollector(
            post=_step_log_post(step, attempt=attempt, api_url=api_url, internal_token=token),
            provider=spec.provider,
            seq_offset=cursor["next_seq"] - 1,
        )
        tools = ToolResultCollector(
            attempt=attempt,
            post=_tool_result_post(step, api_url=api_url, internal_token=token),
            provider=spec.provider,
            sensitive_values=collector.sensitive_values,
            invocation_offset=cursor["next_invocation"] - 1,
            artifact_bytes=cursor["artifact_bytes"],
        )
        ctx = journal_action_context(
            collector,
            tools,
            resolver=secret_resolver(api_url=api_url, internal_token=token),
            token=f"urm-form-check:{step}:{attempt}:{check_id}",
        )
        try:
            with capture_step_logs(collector):
                resolved = await resolve_action_inputs(
                    rendered,
                    resolve_source=_source_config_resolver(api_url=api_url, internal_token=token),
                    secret_resolver=ctx.secret_resolver,
                )
                collector.append(message=f"form check {check_id}", level="info")
                return await spec.invoke(ctx, resolved)
        finally:
            await collector.aclose()
            await tools.aclose()
            if (
                collector.delivery_incomplete
                or tools.delivery_incomplete
                or tools.discarded_by_cleanup
            ):
                raise ValueError("form check journal delivery failed")

    async def _form_request(
        self,
        method: str,
        path: str,
        payload: dict[str, Any] | None = None,
        *,
        refresh_on_conflict: bool = False,
    ) -> dict[str, Any]:
        endpoint = _Endpoint(str(self.config.api_url), self._internal_token())
        refresh = False
        try:
            response = await endpoint.request(method, path, json=payload)
            data = response.json()
            state = _RunFormState.model_validate(data)
            assert isinstance(data, dict)
            data["values"] = state.values
            return data
        except httpx.HTTPStatusError as error:
            refresh = refresh_on_conflict and error.response.status_code == httpx.codes.CONFLICT
        except (httpx.HTTPError, ValueError):
            # Validation exceptions contain input values; never serialize their chain to Temporal.
            pass
        if refresh:
            return await self._form_request("GET", path.removesuffix("/complete"))
        raise InternalApiError("run form request failed")

    @activity.defn(name=OPEN_RUN_DECISION_ACTIVITY)
    @_activity_request_id
    async def open_run_decision(self, request: OpenRunDecision) -> dict[str, Any]:
        """Open the durable wait; a retried open returns the same wait."""
        return await self._decision_request(
            "POST",
            f"/internal/runs/{path_segment(request.run_id)}/decisions/open",
            {
                "node_id": request.node_id,
                "occurrence": request.occurrence,
                "kind": request.kind,
                "assignees": request.assignees,
                "timeout_seconds": request.timeout_seconds,
            },
        )

    @activity.defn(name=GET_RUN_DECISION_ACTIVITY)
    @_activity_request_id
    async def get_run_decision(self, wait_id: str) -> dict[str, Any]:
        """Read the authoritative wait state; the API fences deadline, cancel and run."""
        return await self._decision_request(
            "GET", f"/internal/run-decisions/{path_segment(wait_id)}"
        )

    @activity.defn(name=COMPLETE_RUN_DECISION_ACTIVITY)
    @_activity_request_id
    async def complete_run_decision(self, request: CompleteRunDecision) -> dict[str, Any]:
        """Acknowledge the wait; a replayed completion returns the stored result."""
        return await self._decision_request(
            "POST",
            f"/internal/run-decisions/{path_segment(request.wait_id)}/complete",
            {"revision": request.revision, "outcome": request.outcome},
            refresh_on_conflict=True,
        )

    async def _decision_request(
        self,
        method: str,
        path: str,
        payload: dict[str, Any] | None = None,
        *,
        refresh_on_conflict: bool = False,
    ) -> dict[str, Any]:
        """One decision call; a stale-revision conflict re-reads the stored state."""
        endpoint = _Endpoint(str(self.config.api_url), self._internal_token())
        refresh = False
        try:
            response = await endpoint.request(method, path, json=payload)
            state = RunDecisionState.model_validate(response.json())
            return state.model_dump(mode="json")
        except httpx.HTTPStatusError as error:
            refresh = refresh_on_conflict and error.response.status_code == httpx.codes.CONFLICT
        except (httpx.HTTPError, ValueError):
            # Validation exceptions may quote the payload; never chain them to Temporal.
            pass
        if refresh:
            return await self._decision_request("GET", path.removesuffix("/complete"))
        raise InternalApiError("run decision request failed")

    @activity.defn(name=EXECUTE_ACTION_ACTIVITY)
    @_activity_request_id
    async def execute_action(self, request: ExecuteActionInput) -> ExecuteActionResult:
        """Выполнить узел действия и вернуть безопасную сводку и выходы.

        Журнал попытки принадлежит activity: она открывает шаг фазы
        ``execution``, привязывает stdout/tool-результаты к серверному step UUID
        и закрывает попытку честным исходом. Payload проверен при декодировании.
        """
        info = activity.info()
        attempt = request.attempt_offset + info.attempt
        heartbeat = asyncio.create_task(_heartbeat_action(), name="urm-action-heartbeat")
        try:
            return await _journaled_action(
                request,
                info=info,
                attempt=attempt,
                max_attempts=request.max_attempts,
                api_url=str(self.config.api_url),
                internal_token=self._internal_token(),
                phase="execution",
            )
        finally:
            heartbeat.cancel()
            with suppress(asyncio.CancelledError):
                await heartbeat

    @activity.defn(name=COMPENSATE_ACTION_ACTIVITY)
    @_activity_request_id
    async def compensate_action(self, request: ExecuteActionInput) -> ExecuteActionResult:
        """Выполнить компенсацию узла: вызвать объявленное манифестом ``undo``.

        Отдельная фаза ``compensation`` того же opaque ``node_id``: собственные
        attempt/collector/tools/secret masking. Исход ``failed`` закрывается до
        re-raise, чтобы отказ отката не выглядел успехом.
        """
        info = activity.info()
        return await _journaled_action(
            request,
            info=info,
            attempt=info.attempt,
            max_attempts=request.max_attempts,
            api_url=str(self.config.api_url),
            internal_token=self._internal_token(),
            phase="compensation",
            compensate=True,
        )

    @activity.defn(name=MATERIALIZE_SUBFLOW_ACTIVITY)
    @_activity_request_id
    async def materialize_subflow(self, request: MaterializeSubflow) -> dict[str, Any]:
        """Create or return the one frozen child request for this occurrence."""
        endpoint = _Endpoint(str(self.config.api_url), self._internal_token())
        try:
            response = await endpoint.request(
                "POST",
                f"/internal/template-runs/{path_segment(request.parent_id)}/children",
                json={
                    "node_id": request.node_id,
                    "occurrence": request.occurrence,
                    "variables": dict(request.variables),
                },
            )
            child = TemplateRunRequest.model_validate(response.json())
        except (httpx.HTTPError, ValueError):
            # Validation exceptions may quote supplied values; never chain them.
            raise InternalApiError("subflow materialization failed") from None
        return child.model_dump(mode="json")

    @activity.defn(name=MARK_TEMPLATE_RUN_STARTED_ACTIVITY)
    @_activity_request_id
    async def mark_child_started(self, started: TemplateRunStarted) -> None:
        """Let the child own its request start, exactly like the drain does."""
        await mark_template_run_started(
            started.run_id,
            temporal_run_id=started.temporal_run_id,
            api_url=str(self.config.api_url),
            internal_token=self._internal_token(),
        )

    @activity.defn(name=FINISH_TEMPLATE_RUN_ACTIVITY)
    @_activity_request_id
    async def finish_template_run(self, finish: FinishTemplateRun) -> None:
        """Зафиксировать терминальный исход заявки в API."""
        await mark_template_run_finished(
            finish.run_id,
            status=finish.status,
            error=finish.error,
            api_url=str(self.config.api_url),
            internal_token=self._internal_token(),
        )


async def _heartbeat_action() -> None:
    while True:
        activity.heartbeat()
        await asyncio.sleep(ACTION_HEARTBEAT_INTERVAL.total_seconds())


def _masked_step_inputs(request: ExecuteActionInput) -> dict[str, Any] | None:
    """Очистить входы по закреплённой схеме, не перечитывая установленный код."""
    return sanitize_schema_inputs(request.pin.inputs_schema, request.inputs)


def _error_summary(error: BaseException) -> str:
    """Короткий нормализованный текст отказа для ``close.detail``."""
    # Exception messages may quote secrets or provider responses. Persist the
    # safe application error type when the worker raised one; otherwise only the
    # exception category. Masked provider detail stays in the action logger.
    if isinstance(error, ApplicationError) and error.type:
        return f"Действие не завершилось: {error.type}"
    return f"Действие не завершилось: {type(error).__name__}"


async def _journaled_action(  # noqa: PLR0913 — сигнатуру задаёт identity/journal-контракт
    request: ExecuteActionInput,
    *,
    info: activity.Info,
    attempt: int,
    max_attempts: int,
    api_url: str,
    internal_token: str,
    phase: RunStepPhase,
    compensate: bool = False,
) -> ExecuteActionResult:
    """Журналируемое действие внутри спана ``action.execute``."""
    with span(
        "action.execute",
        {
            "urm.phase": phase,
            "urm.node_id": request.node_id,
            "urm.action": request.action,
            "urm.attempt": attempt,
            "urm.compensate": compensate,
        },
    ):
        return await _run_journaled_action(
            request,
            info=info,
            attempt=attempt,
            max_attempts=max_attempts,
            api_url=api_url,
            internal_token=internal_token,
            phase=phase,
            compensate=compensate,
        )


async def _run_journaled_action(  # noqa: PLR0913 — сигнатуру задаёт identity/journal-контракт
    request: ExecuteActionInput,
    *,
    info: activity.Info,
    attempt: int,
    max_attempts: int,
    api_url: str,
    internal_token: str,
    phase: RunStepPhase,
    compensate: bool = False,
) -> ExecuteActionResult:
    """Открыть журнальный шаг, выполнить действие, закрыть попытку честным исходом.

    Открытие идёт до inputs/обработчика: нет записанного ``node_id`` —
    non-retryable ``JournalIdentityUnavailable``. Канонический токен
    (``temporal_run_id``, ``node_id``, ``phase``) связывает ключ идемпотентности
    ``ActionContext`` и имя сохранённого секретного вывода; от попытки он не
    зависит, поэтому повтор ретрая переиспользует его. Сбой доставки закрытия —
    телеметрический разрыв: он логируется, но не повторяет уже выполненный
    внешний обработчик. Без настоящей идентичности воркфлоу вызов запрещён.
    """
    temporal_run_id = info.workflow_run_id
    node_id = request.node_id
    if not temporal_run_id or not node_id.strip():
        raise ApplicationError(
            "Идентичность узла не записана: журналировать шаг нельзя.",
            type="JournalIdentityUnavailable",
            non_retryable=True,
        )
    if max_attempts < attempt:
        raise ApplicationError(
            "Предел попыток узла не записан или меньше номера попытки.",
            type="JournalAttemptInvalid",
            non_retryable=True,
        )
    token = step_idempotency_token(
        temporal_run_id=temporal_run_id, node_id=node_id, phase=phase, occurrence=request.occurrence
    )
    masked_inputs = _masked_step_inputs(request)
    accepted_inputs = None
    if request.action == RESOURCE_PLAN_ACTION and phase == "execution":
        try:
            accepted_inputs = ResourceOperationIntent.model_validate(request.inputs).model_dump(
                mode="json"
            )
            if _contains_secret_uri(accepted_inputs["values"]):
                raise ValueError("public intent values must not contain secret references")
        except ValueError:
            raise ApplicationError(
                "Invalid resource intent.", type="InvalidResourceIntent", non_retryable=True
            ) from None
    # Только обёртка операции в фазе исполнения: API сверяет записанный вход
    # открытия шага с operation_id claim'а, поэтому отрисованный вход едет в
    # журнал до вызова. Прочие действия и компенсация открывают шаг как раньше.
    recorded_inputs = (
        masked_inputs
        if request.action == RESOURCE_EXECUTE_ACTION and phase == "execution"
        else None
    )
    opened = await open_journal_step(
        temporal_run_id,
        JournalStepOpen(
            node_id=node_id,
            occurrence=request.occurrence,
            accepted_inputs=accepted_inputs,
            phase=phase,
            name=request.name or request.action,
            attempt=attempt,
            max_attempts=max_attempts,
            started_at=info.started_time,
            inputs=recorded_inputs,
        ),
        api_url=api_url,
        internal_token=internal_token,
    )
    seq_offset = max(opened.next_seq - 1, 0)
    invocation_offset = max(opened.next_invocation - 1, 0)
    try:
        result = await _invoke_action(
            request,
            compensate=compensate,
            api_url=api_url,
            internal_token=internal_token,
            attempt=attempt,
            temporal_run_id=temporal_run_id,
            step_id=opened.step_id,
            token=token,
            seq_offset=seq_offset,
            invocation_offset=invocation_offset,
            artifact_bytes=opened.artifact_bytes,
        )
    except (Exception, asyncio.CancelledError) as error:
        await _close_attempt_quietly(
            opened.step_id,
            attempt,
            status="failed",
            detail=_error_summary(error),
            inputs=masked_inputs,
            api_url=api_url,
            internal_token=internal_token,
        )
        raise
    closing = asyncio.create_task(
        _close_attempt_quietly(
            opened.step_id,
            attempt,
            status="succeeded",
            detail=result.detail,
            inputs=masked_inputs,
            outputs=result.outputs,
            api_url=api_url,
            internal_token=internal_token,
        )
    )
    async with _CompletedActionDelivery(result=result, closing=closing) as completed:
        await asyncio.shield(completed.closing)
    return completed.result


def _contains_secret_uri(value: object) -> bool:
    if isinstance(value, str):
        return _SECRET_URI_MARKER in value
    if isinstance(value, Mapping):
        return any(_contains_secret_uri(child) for child in value.values())
    if isinstance(value, list):
        return any(_contains_secret_uri(child) for child in value)
    return False


@dataclass
class _CompletedActionDelivery:
    """Own an already completed effect until its success journal is delivered.

    One cancellation during shielded delivery waits for the close and delivers
    the honest result for compensation. Cancellation of that subsequent wait
    propagates; a result-delivery cancellation must not become a success.
    """

    result: ExecuteActionResult
    closing: asyncio.Task[None]

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(
        self,
        _error_type: type[BaseException] | None,
        error: BaseException | None,
        _traceback: TracebackType | None,
    ) -> bool:
        if isinstance(error, asyncio.CancelledError):
            await self.closing
            return True
        return False


async def _invoke_action(  # noqa: PLR0913 — сигнатуру задаёт identity/journal-контракт
    request: ExecuteActionInput,
    *,
    compensate: bool,
    api_url: str,
    internal_token: str,
    attempt: int,
    temporal_run_id: str | None,
    step_id: str | None,
    token: str,
    seq_offset: int,
    invocation_offset: int,
    artifact_bytes: int = 0,
) -> ExecuteActionResult:
    """Вызвать ``run_compensation`` или ``run_action`` одним путём."""
    if compensate:
        return await run_compensation(
            request,
            api_url=api_url,
            internal_token=internal_token,
            attempt=attempt,
            temporal_run_id=temporal_run_id,
            step_id=step_id,
            token=token,
            seq_offset=seq_offset,
            invocation_offset=invocation_offset,
            artifact_bytes=artifact_bytes,
        )
    return await run_action(
        request,
        api_url=api_url,
        internal_token=internal_token,
        attempt=attempt,
        temporal_run_id=temporal_run_id,
        step_id=step_id,
        token=token,
        seq_offset=seq_offset,
        invocation_offset=invocation_offset,
        artifact_bytes=artifact_bytes,
    )


async def _close_attempt_quietly(  # noqa: PLR0913 — сигнатуру задаёт контракт доставки
    step_id: str,
    attempt: int,
    *,
    status: Literal["succeeded", "failed"],
    detail: str | None = None,
    inputs: dict[str, Any] | None = None,
    outputs: dict[str, Any] | None = None,
    api_url: str,
    internal_token: str,
) -> None:
    """Закрыть попытку, не превращая сбой доставки в повтор обработчика.

    Исход уже определён; недоступный API закрытия оставляет попытку открытой
    (честный unknown), а разрыв виден в логе, а не выдаётся за успех или отказ.
    """
    try:
        await close_journal_attempt(
            step_id,
            attempt,
            JournalAttemptClose(
                status=status,
                finished_at=datetime.now(tz=UTC),
                detail=detail,
                inputs=inputs,
                outputs=outputs,
            ),
            api_url=api_url,
            internal_token=internal_token,
        )
    except JournalCloseError:
        _LOGGER.warning(
            "journal close delivery gap for step %s attempt %d; outcome stays unknown",
            step_id,
            attempt,
        )


def _install_action_context(  # noqa: PLR0913 — те же identity-параметры, что у run_action
    ctx: ActionContext,
    request: ExecuteActionInput,
    *,
    attempt: int,
    api_url: str,
    internal_token: str,
    temporal_run_id: str | None,
    step_id: str | None,
) -> None:
    """Attach the managed-run endpoint the action needs, or refuse without one.

    Each managed action family needs the opened activity step; a direct unit
    call without one is refused with the same non-retryable error per family.
    """

    if request.action == "access.resolve_account":
        if temporal_run_id is None or step_id is None:
            raise ApplicationError(
                "Account resolution requires an opened activity step.",
                type="AccessActivityRequired",
                non_retryable=True,
            )
        ctx.account_resolution = ProcessAccountResolution(
            AccessAccountResolutionEndpoint(
                temporal_run_id=temporal_run_id,
                step_id=step_id,
                attempt=attempt,
                pin=request.pin,
                api_url=api_url,
                internal_token=internal_token,
            ),
            ctx,
        )
    elif request.action.startswith("access."):
        if temporal_run_id is None or step_id is None:
            raise ApplicationError(
                "Access actions require an opened activity step.",
                type="AccessActivityRequired",
                non_retryable=True,
            )
        ctx.access_action = ProcessAccessAction(
            AccessActionEndpoint(
                temporal_run_id=temporal_run_id,
                step_id=step_id,
                attempt=attempt,
                pin=request.pin,
                api_url=api_url,
                internal_token=internal_token,
            )
        )
    elif request.action == RESOURCE_PLAN_ACTION:
        if temporal_run_id is None or step_id is None:
            raise ApplicationError(
                "Resource planning requires an opened activity step.",
                type="ResourceActivityRequired",
                non_retryable=True,
            )
        ctx.resource_plan = ProcessResourcePlanning(
            ResourcePlanningEndpoint(
                temporal_run_id=temporal_run_id,
                step_id=step_id,
                attempt=attempt,
                pin=request.pin,
                api_url=api_url,
                internal_token=internal_token,
            )
        )
    elif request.action == RESOURCE_EXECUTE_ACTION:
        if temporal_run_id is None or step_id is None:
            raise ApplicationError(
                "Resource operations require an opened activity step.",
                type="ResourceActivityRequired",
                non_retryable=True,
            )
        ctx.resource_operation = ProcessResourceOperation(
            ResourceOperationEndpoint(
                temporal_run_id=temporal_run_id,
                step_id=step_id,
                attempt=attempt,
                pin=request.pin,
                api_url=api_url,
                internal_token=internal_token,
            ),
            ctx,
        )


async def run_action(  # noqa: PLR0913 — identity/journal-контракт вызова действия
    request: ExecuteActionInput,
    *,
    api_url: str,
    internal_token: str,
    attempt: int = 1,
    temporal_run_id: str | None = None,
    step_id: str | None = None,
    token: str,
    seq_offset: int = 0,
    invocation_offset: int = 0,
    artifact_bytes: int = 0,
) -> ExecuteActionResult:
    """Резолвить источник, вызвать действие плагина, описать безопасный итог.

    Источник ищется по имени: конфигурация (со ссылками на секреты, не
    значениями) приезжает из ``GET /internal/sources`` и подставляется во вход
    действия. Ключ идемпотентности — канонический ``token`` от activity:
    действие обязано переживать повтор, иначе ретрай сделает двойную работу.

    Во время резолва и вызова включён :func:`capture_step_logs`: строки лога
    уезжают пачками в ``/internal/journal/steps/{step_id}/logs``. ``step_id`` —
    серверный UUID шага, ``seq_offset``/``invocation_offset`` продолжают
    durable-нумерацию уже сохранённых ординалов. ``temporal_run_id=None`` или
    ``step_id=None`` (прямой вызов в юнит-тесте) оставляет сбор без доставки.
    ``attempt`` — номер попытки Temporal, которой отчитается шаг.
    """
    spec = await _pinned_action_async(request)
    post: PostLines | None = None
    post_tools: PostToolResults | None = None
    if temporal_run_id is not None and step_id is not None:
        post = _step_log_post(
            step_id,
            attempt=attempt,
            api_url=api_url,
            internal_token=internal_token,
        )
        post_tools = _tool_result_post(
            step_id,
            api_url=api_url,
            internal_token=internal_token,
        )
    collector = StepLogCollector(post=post, provider=spec.provider, seq_offset=seq_offset)
    tools = ToolResultCollector(
        attempt=attempt,
        post=post_tools,
        provider=spec.provider,
        sensitive_values=collector.sensitive_values,
        invocation_offset=invocation_offset,
        artifact_bytes=artifact_bytes,
    )
    ctx = journal_action_context(
        collector,
        tools,
        resolver=secret_resolver(api_url=api_url, internal_token=internal_token),
        token=token,
    )
    _install_action_context(
        ctx,
        request,
        attempt=attempt,
        api_url=api_url,
        **{"internal_token": internal_token},
        temporal_run_id=temporal_run_id,
        step_id=step_id,
    )
    try:
        with capture_step_logs(collector):
            inputs = await resolve_action_inputs(
                request.inputs,
                resolve_source=_source_config_resolver(
                    api_url=api_url, internal_token=internal_token
                ),
                secret_resolver=None
                if request.action == RESOURCE_PLAN_ACTION
                else ctx.secret_resolver,
            )
            spec = await _pinned_action_async(request)
            result = await spec.invoke(ctx, inputs)
            outputs = await _SecretOutputWriter(
                root=spec.outputs.model_json_schema(),
                step_id=step_id,
                attempt=attempt,
                token=token,
                api_url=api_url,
                internal_token=internal_token,
            ).outputs(result)
    finally:
        try:
            await collector.aclose()
        finally:
            await tools.aclose()
    detail = summarize(spec, result)
    if collector.delivery_incomplete or tools.delivery_incomplete:
        detail += "; журнал шага доставлен не полностью"
    elif tools.discarded_by_cleanup:
        detail += "; результаты инструментов отброшены после очистки попытки"
    return ExecuteActionResult(
        detail=detail,
        outputs=outputs,
        attempt=attempt,
    )


def _step_log_post(
    step_id: str,
    *,
    attempt: int,
    api_url: str,
    internal_token: str,
) -> PostLines:
    """Связать доставку пачки лога с серверным UUID шага и номером попытки."""

    async def post(lines: Sequence[StepLogLine]) -> None:
        await report_step_logs(
            step_id,
            StepLogBatch(attempt=attempt, lines=list(lines)),
            api_url=api_url,
            internal_token=internal_token,
        )

    return post


def _tool_result_post(
    step_id: str,
    *,
    api_url: str,
    internal_token: str,
) -> PostToolResults:
    """Связать доставку пачки результатов с серверным UUID шага."""

    async def post(batch: ToolResultBatch) -> None:
        await report_step_tools(
            step_id,
            batch,
            api_url=api_url,
            internal_token=internal_token,
        )

    return post


async def _pinned_action_async(request: ExecuteActionInput) -> ActionSpec:
    """Resolve and verify a pinned forward action without blocking the event loop."""
    _require_process_action(request.action)
    if request.pin.name != request.action:
        raise ApplicationError(
            "Код действия не закреплён за снимком заявки.",
            type="ExecutableIdentityUnavailable",
            non_retryable=True,
        )
    try:
        spec = await asyncio.to_thread(find_action, request.action, expected=request.pin)
    except (LookupError, PluginLoadError) as error:
        raise ApplicationError(
            "Код или схема действия отличаются от снимка заявки.",
            type="ExecutableIdentityMismatch",
            non_retryable=True,
        ) from error
    require_managed_resource_action(spec)
    return spec


async def run_compensation(  # noqa: PLR0913 — сигнатуру задаёт identity/journal-контракт
    request: ExecuteActionInput,
    *,
    api_url: str,
    internal_token: str,
    attempt: int = 1,
    temporal_run_id: str | None = None,
    step_id: str | None = None,
    token: str,
    seq_offset: int = 0,
    invocation_offset: int = 0,
    artifact_bytes: int = 0,
) -> ExecuteActionResult:
    """Выполнить компенсацию узла: ``undo``-действие с тем же входом.

    Компенсация объявлена манифестом (``ActionSpec.undo`` — имя другого
    действия), а не отдельным полем графа. Источник резолвится так же, как в
    ``run_action``, а ключ идемпотентности — канонический ``token`` фазы
    ``compensation``: тот же opaque ``node_id``, что у шага, но другая фаза,
    поэтому ключ отличается. Компенсация пишет собственные лог и результаты
    инструментов в отдельном attempt. Действие без ``undo`` не компенсируется —
    это видимый итог, а не тихий пропуск.
    """
    _require_process_action(request.action)
    if request.pin.name != request.action:
        raise ApplicationError(
            "Код компенсации не закреплён за снимком заявки.",
            type="ExecutableIdentityUnavailable",
            non_retryable=True,
        )
    if request.pin.undo is None:
        raise ApplicationError(
            "Для действия не закреплена компенсация; откат не выполнен.",
            type="CompensationUnavailable",
            non_retryable=True,
        )
    undo_spec = await _pinned_undo_async(request.pin.undo)
    post: PostLines | None = None
    post_tools: PostToolResults | None = None
    if temporal_run_id is not None and step_id is not None:
        post = _step_log_post(
            step_id,
            attempt=attempt,
            api_url=api_url,
            internal_token=internal_token,
        )
        post_tools = _tool_result_post(
            step_id,
            api_url=api_url,
            internal_token=internal_token,
        )
    collector = StepLogCollector(post=post, provider=undo_spec.provider, seq_offset=seq_offset)
    tools = ToolResultCollector(
        attempt=attempt,
        post=post_tools,
        provider=undo_spec.provider,
        sensitive_values=collector.sensitive_values,
        invocation_offset=invocation_offset,
        artifact_bytes=artifact_bytes,
    )
    ctx = journal_action_context(
        collector,
        tools,
        resolver=secret_resolver(api_url=api_url, internal_token=internal_token),
        token=token,
    )
    ctx.prior_outputs = request.prior_outputs
    try:
        with capture_step_logs(collector):
            inputs = await resolve_action_inputs(
                request.inputs,
                resolve_source=_source_config_resolver(
                    api_url=api_url, internal_token=internal_token
                ),
                secret_resolver=ctx.secret_resolver,
            )
            result = await undo_spec.invoke(ctx, inputs)
            outputs = await _SecretOutputWriter(
                root=undo_spec.outputs.model_json_schema(),
                step_id=step_id,
                attempt=attempt,
                token=token,
                api_url=api_url,
                internal_token=internal_token,
            ).outputs(result)
    finally:
        try:
            await collector.aclose()
        finally:
            await tools.aclose()
    detail = summarize(undo_spec, result)
    if collector.delivery_incomplete or tools.delivery_incomplete:
        detail += "; журнал компенсации доставлен не полностью"
    return ExecuteActionResult(
        detail=detail,
        outputs=outputs,
        attempt=attempt,
    )


async def _pinned_undo_async(expected: ActionExecutable) -> ActionSpec:
    """Resolve and verify a pinned compensation action without blocking the event loop."""
    _require_process_action(expected.name)
    try:
        spec = await asyncio.to_thread(find_action, expected.name, expected=expected)
    except (LookupError, PluginLoadError) as error:
        raise ApplicationError(
            "Код компенсации отличается от снимка заявки.",
            type="ExecutableIdentityMismatch",
            non_retryable=True,
        ) from error
    require_managed_resource_action(spec)
    return spec


def _require_process_action(name: str) -> None:
    if name in {"directory.add_to_groups", "directory.remove_from_groups"}:
        raise ApplicationError(
            "Членства изменяются только действиями access через управляемый доступ.",
            type="ManagedAccessRequired",
            non_retryable=True,
        )


async def _resolve_source(
    source_id: str,
    *,
    api_url: str,
    internal_token: str,
) -> dict[str, Any]:
    """Конфигурация источника по неизменяемому UUID.

    Отсутствие источника — отказ узла: действие, которому нужен
    каталог, не должно получить пустую конфигурацию.
    """
    try:
        parsed_id = UUID(source_id)
    except ValueError as error:
        raise RuntimeError("идентификатор источника должен быть UUID") from error
    sources = await list_sources(api_url=api_url, internal_token=internal_token)
    for source in sources:
        if source.id == str(parsed_id):
            return dict(source.config)
    message = f"источник '{source_id}' не найден среди настроенных"
    raise RuntimeError(message)


#: Резолвер настроенного источника: UUID → конфигурация источника.
#: Конфигурация несёт только ссылки на секреты (`*_ref`), не значения.
SourceConfigResolver = Callable[[str], Awaitable[Mapping[str, Any]]]


def _source_config_resolver(*, api_url: str, internal_token: str) -> SourceConfigResolver:
    """Связать ``GET /internal/sources`` с границей вызова действия.

    Возвращает функцию «UUID источника → конфигурация», которой пользуется
    единственная граница [`resolve_action_inputs`]. Адрес API и внутренний
    токен остаются в замыкании: аргументами воркфлоу/activity они не едут.
    """

    async def resolve(source_id: str) -> Mapping[str, Any]:
        return await _resolve_source(source_id, api_url=api_url, internal_token=internal_token)

    return resolve


async def resolve_action_inputs(
    inputs: Mapping[str, Any],
    *,
    resolve_source: SourceConfigResolver | None,
    secret_resolver: SecretResolver | None,
) -> dict[str, Any]:
    """Единственная worker-side граница перед ``ActionSpec.invoke``.

    Каталожная форма передаёт UUID настроенного источника (``source``), а вход
    действия требует типизированную конфигурацию. Здесь UUID резолвится в
    конфигурацию источника — со ссылками на секреты, не значениями, — и только
    здесь: UUID едет через API/Temporal строкой, конфигурация не покидает воркер.
    Боевой вызов передаёт ``secret_resolver``: transport-ссылки значений входа
    разрешаются перед обработчиком. Конфигурация ``source`` остаётся непрозрачной:
    её ``SecretRef`` разрешает сам provider через ``ActionContext.secret``.
    Dry-run передаёт ``None``: обработчики не
    вызываются, поэтому ни одно значение секрета не резолвится.

    Источник, названный шагом, но не настроенный, — отказ с именем источника, а
    не пустая конфигурация. ``source``, уже пришедший объектом (внутренний
    вызов), проходит без изменений. ``resolve_source=None`` при строковом
    ``source`` — тоже отказ, а не тихий пропуск: граница не имеет права отдать
    строку в типизированную схему действия.
    """
    resolved = dict(inputs)
    source = resolved.get(_SOURCE_KEY)
    if isinstance(source, str):
        if resolve_source is None:
            message = f"шаг называет источник {source!r}, но резолвер источника не передан"
            raise RuntimeError(message)
        resolved[_SOURCE_KEY] = dict(await resolve_source(source))
    if secret_resolver is not None:
        values = {key: value for key, value in resolved.items() if key != _SOURCE_KEY}
        values = await resolve_secret_references(values, secret_resolver)
        resolved.update(values)
    return resolved


def summarize(spec: ActionSpec, result: BaseModel) -> str:
    """Короткая фактическая сводка ``"<action>: <outcome>"``.

    Названы только счётчики и идентификаторы: свойства результата, помеченные
    секретными (``writeOnly`` или ``format: password``), а также любые ``*_ref``
    пропускаются, значения ``SecretStr`` не рендерятся. Секретность свойства
    читается из локальных ``$ref`` и скалярных ``anyOf``/``oneOf``, а не только из
    верхнеуровневого узла схемы. Никакого payload и текста чужой системы здесь
    нет.
    """
    data = _model_values(result)
    root = spec.outputs.model_json_schema()
    parts: list[str] = []
    if _schema_is_secret(root, root) is not False:
        return f"{spec.name}: ok"
    for name, prop in _schema_properties(root, root).items():
        if name.endswith("_ref") or _is_secret_name(name):
            continue
        if _schema_is_secret(prop, root) is not False:
            continue
        value = data.get(name)
        if value is None or isinstance(value, SecretStr) or not _schema_matches(value, prop, root):
            continue
        parts.append(f"{name}: {_render(value)}")
    if not parts:
        return f"{spec.name}: ok"
    return f"{spec.name}: {', '.join(parts)}"


def redact_outputs(spec: ActionSpec, result: BaseModel) -> dict[str, Any]:
    """Безопасные выходы узла: то, что можно вернуть в воркфлоу.

    Граница секрета проходит по всей схеме выхода, а не только по её верхнему
    уровню: ``writeOnly``, ``format: password``, имена с маркером секрета
    (``_SECRET_MARKERS``), поля ``*_ref`` и значения ``SecretStr``
    распознаются на любой глубине. ``$ref``/``$defs``, ``properties``,
    ``items`` и ``additionalProperties`` задают локальный обход; скалярные
    ``anyOf``/``oneOf`` классифицируются без выбора первой ветви. Неизвестные
    или неподдержанные фрагменты маскируются. Значения
    секретных полей заменяются ``[redacted]``, ключи остаются видимыми.
    Остальные значения приводятся к JSON-совместимому виду, чтобы их принял
    конвертер Temporal и прочитали выражения следующих узлов.
    """
    root = spec.outputs.model_json_schema()
    return _sanitize_mapping(_model_values(result), root, root, drop_refs=True)


async def resolve_secret_references(
    inputs: Mapping[str, Any],
    resolver: SecretResolver,
) -> dict[str, Any]:
    """Resolve every transport reference only in the activity just before invoke."""

    async def resolve_value(value: object) -> object:
        if isinstance(value, str):
            return await _resolve_secret_text(value, resolver)
        if isinstance(value, Mapping):
            return {str(key): await resolve_value(child) for key, child in value.items()}
        if isinstance(value, list):
            return [await resolve_value(child) for child in value]
        return value

    resolved = await resolve_value(dict(inputs))
    return resolved if isinstance(resolved, dict) else {}


async def _resolve_secret_text(
    text: str,
    resolver: SecretResolver,
) -> str:
    """Подставить значения ссылок ``secret://`` в одну строку."""
    parts: list[str] = []
    position = 0
    for match in _SECRET_REF_PATTERN.finditer(text):
        parts.append(text[position : match.start()])
        secret_value = (
            await resolver(SecretRef(secret_ref_name(match.group(0))))
        ).get_secret_value()
        parts.append(secret_value)
        position = match.end()
    if not parts:
        return text
    parts.append(text[position:])
    return "".join(parts)


@dataclass(frozen=True)
class _SecretOutputWriter:
    """Безопасные выходы узла: секрет заменяется ссылкой на сохранённое значение.

    Обход идёт по схеме выхода: секретное поле (``writeOnly``, ``format:
    password``, маркер в имени, значение ``SecretStr``) сохраняется в хранилище
    и заменяется ссылкой ``secret://``; поля ``*_ref`` — уже ссылки, а не
    значения, поэтому из выходов убираются. Остальные значения приводятся к
    JSON-совместимому виду.
    """

    root: Mapping[str, Any]
    step_id: str | None
    attempt: int
    #: Канонический токен шага (``step_idempotency_token``): тот же, что у
    #: ключа идемпотентности ``ActionContext``. Разные фазы дают разные имена.
    token: str
    api_url: str
    internal_token: str = field(repr=False)

    async def outputs(self, result: BaseModel) -> dict[str, Any]:
        """Replace produced secrets by references owned by the recorded attempt."""
        data = _model_values(result)
        transformed: object
        if _schema_is_secret(self.root, self.root) is not False:
            transformed = await self._transform_mapping(
                data, {"type": "object", "additionalProperties": self.root}, ""
            )
        else:
            transformed = await self.transform(data, self.root, "", "")
        return transformed if isinstance(transformed, dict) else {}

    async def transform(self, value: object, schema: object, path: str, name: str) -> object:
        """Разобрать одно значение по его схеме и позиции в результате."""
        if name.endswith("_ref"):
            return None
        if self._is_secret(schema, name, value):
            return await self._store(value, path)
        if _schema_is_secret(schema, self.root) is not False or not _schema_matches(
            value, schema, self.root
        ):
            return _REDACTED
        if isinstance(value, BaseModel):
            value = _model_values(value)
        schema = _value_schema(value, schema, self.root)
        if isinstance(value, Mapping):
            return await self._transform_mapping(value, schema, path)
        if isinstance(value, list):
            return await self._transform_list(value, schema, path)
        return to_jsonable_python(value)

    def _is_secret(self, schema: object, name: str, value: object) -> bool:
        """Секрет ли поле по схеме, имени или типу значения."""
        return (
            _schema_is_secret(schema, self.root) is True
            or (_schema_is_secret(schema, self.root) is False and _is_secret_name(name))
            or isinstance(value, SecretStr)
        )

    async def _store(self, value: object, path: str) -> str:
        """Сохранить значение и вернуть ссылку ``secret://`` на него."""
        if self.step_id is None:
            raise InternalApiError("secret output requires a recorded journal step")
        secret_value = value.get_secret_value() if isinstance(value, SecretStr) else value
        stored_name = _secret_store_name(self.token, path)
        await store_step_secret(
            self.step_id,
            StepSecretWrite(
                attempt=self.attempt, name=stored_name, value=SecretStr(str(secret_value))
            ),
            api_url=self.api_url,
            internal_token=self.internal_token,
        )
        return str(secret_ref(stored_name))

    async def _transform_mapping(
        self, value: Mapping[Any, Any], schema: object, path: str
    ) -> dict[str, Any]:
        """Обойти поля объекта, отбросив ссылки ``*_ref`` и сохранив секреты."""
        output: dict[str, Any] = {}
        for key, child in value.items():
            child_name = str(key)
            child_path = f"{path}.{child_name}" if path else child_name
            transformed = await self.transform(
                child, _property_schema(schema, self.root, child_name), child_path, child_name
            )
            if transformed is not None or not child_name.endswith("_ref"):
                output[child_name] = transformed
        return output

    async def _transform_list(self, value: list[Any], schema: object, path: str) -> list[Any]:
        """Обойти элементы списка той же схемой элемента."""
        item_schema = _schema_items(schema, self.root)
        return [
            await self.transform(child, item_schema, f"{path}.{index}", str(index))
            for index, child in enumerate(value)
        ]


def _secret_store_name(token: str, path: str) -> str:
    raw = f"{token}-{path}"
    return re.sub(r"[^A-Za-z0-9._-]", "-", raw)


def sanitize_schema_inputs(schema: dict[str, Any], inputs: Mapping[str, Any]) -> dict[str, Any]:
    """Frozen publication schemas remain usable when the installed code drifts."""
    return _sanitize_mapping(dict(inputs), schema, schema, drop_refs=False)


def sanitize_untyped_inputs(inputs: Mapping[str, Any]) -> dict[str, Any]:
    """Без схемы ни одно сырое значение не считается безопасным."""
    return _sanitize_mapping(inputs, None, {}, drop_refs=False)


def _sanitize_mapping(
    data: Mapping[Any, Any],
    schema: object,
    root: Mapping[str, Any],
    *,
    drop_refs: bool,
) -> dict[str, Any]:
    """Заменить секретные значения словаря, сверяясь со схемой ``schema``.

    ``drop_refs`` убирает поля ``*_ref`` (выходы): это ссылки на секрет, а не
    его значение. Свойство без явной схемы или схемы ``additionalProperties``
    маскируется: отсутствие классификации не разрешает открытое значение.
    """
    classified = _schema_is_secret(schema, root)
    matches = classified is False and _schema_matches(data, schema, root)
    selected = _value_schema(data, schema, root)
    sanitized: dict[str, Any] = {}
    for key, value in data.items():
        name = str(key)
        if drop_refs and name.endswith("_ref"):
            continue
        prop = _property_schema(selected, root, name)
        if not matches or _is_secret_name(name):
            sanitized[name] = _REDACTED
            continue
        sanitized[name] = _sanitize_value(value, prop, root, drop_refs=drop_refs)
    return sanitized


def _sanitize_value(
    value: object,
    schema: object,
    root: Mapping[str, Any],
    *,
    drop_refs: bool,
) -> object:
    """Очистить значение, форму которого задаёт ``schema``."""
    if isinstance(value, SecretStr):
        return _REDACTED
    if _schema_is_secret(schema, root) is not False or not _schema_matches(value, schema, root):
        return _REDACTED
    if isinstance(value, BaseModel):
        value = _model_values(value)
    schema = _value_schema(value, schema, root)
    if isinstance(value, str):
        return _SECRET_REF_PATTERN.sub(_REDACTED, value)
    if isinstance(value, Mapping):
        return _sanitize_mapping(value, schema, root, drop_refs=drop_refs)
    if isinstance(value, list):
        item_schema = _schema_items(schema, root)
        return [_sanitize_value(item, item_schema, root, drop_refs=drop_refs) for item in value]
    return to_jsonable_python(value)


def _model_values(value: BaseModel) -> dict[str, Any]:
    """Inspect typed values before serializers can erase SecretStr boundaries."""
    return {
        **{name: getattr(value, name) for name in type(value).model_fields},
        **(value.model_extra or {}),
    }


def _schema_matches(value: object, schema: object, root: Mapping[str, Any]) -> bool:
    node = _value_schema(value, schema, root)
    if node is None:
        return False
    kind = _schema_kind(node)
    if "type" in node and kind is None:
        return False
    matches = {
        "object": isinstance(value, (Mapping, BaseModel)),
        "array": isinstance(value, list),
        "string": isinstance(value, str)
        or (isinstance(value, UUID) and node.get("format") == "uuid"),
        "boolean": isinstance(value, bool),
        "integer": isinstance(value, int) and not isinstance(value, bool),
        "number": isinstance(value, (int, float)) and not isinstance(value, bool),
        "null": value is None,
    }
    base_matches = matches.get(kind, False) if kind is not None else "type" not in node
    for keyword in ("anyOf", "oneOf"):
        if keyword in node:
            return base_matches and any(
                _schema_matches(value, branch, root) for branch in node[keyword]
            )
    return kind is not None and base_matches


def _schema_properties(schema: object, root: Mapping[str, Any]) -> dict[str, Any]:
    node = _select_schema(schema, root)
    properties = node.get("properties") if node is not None else None
    return dict(properties) if isinstance(properties, Mapping) else {}


def _property_schema(schema: object, root: Mapping[str, Any], name: str) -> object:
    node = _select_schema(schema, root)
    if node is None:
        return None
    properties = _schema_properties(node, root)
    if name in properties:
        return properties[name]
    additional = node.get("additionalProperties")
    return additional if isinstance(additional, Mapping) else None


def _schema_items(schema: object, root: Mapping[str, Any]) -> object:
    node = _select_schema(schema, root)
    return node.get("items") if node is not None else None


_SCHEMA_UNSUPPORTED = frozenset(
    {
        "allOf",
        "patternProperties",
        "unevaluatedProperties",
        "dependentSchemas",
        "dependencies",
        "$dynamicRef",
        "$recursiveRef",
        "additionalItems",
        "prefixItems",
        "contains",
        "unevaluatedItems",
        "if",
        "then",
        "else",
        "not",
    }
)
_SCHEMA_REF_SIBLINGS = _SCHEMA_UNSUPPORTED | {
    "anyOf",
    "oneOf",
    "properties",
    "items",
    "additionalProperties",
    "discriminator",
}
_SCHEMA_SCALARS = frozenset({"string", "null", "boolean", "integer", "number"})
_SCHEMA_MAX_DEPTH = 8


def _schema_kind(node: Mapping[str, Any]) -> str | None:
    """Recognize the local base kind; only absent type permits object inference."""
    if "type" not in node and isinstance(node.get("properties"), Mapping):
        return "object"
    kind = node.get("type")
    return kind if isinstance(kind, str) and kind in _SCHEMA_SCALARS | {"object", "array"} else None


def _secret_marker(schema: Mapping[str, Any]) -> bool:
    return schema.get("writeOnly") is True or schema.get("format") in ("password", "urm-secret-ref")


def _select_schema(
    schema: object,
    root: Mapping[str, Any],
    *,
    stop_at_secret: bool = True,
) -> dict[str, Any] | None:
    """Select one root-anchored local node; never merge composition branches."""
    seen: set[str] = set()
    reference_kinds: set[str] = set()
    unsupported = False
    for _ in range(_SCHEMA_MAX_DEPTH + 1):
        if not isinstance(schema, Mapping):
            return None
        node = dict(schema)
        if stop_at_secret and _secret_marker(node):
            return node
        unsupported = unsupported or _schema_node_unsupported(node)
        if "$ref" not in node:
            return _terminal_schema(node, reference_kinds, unsupported)
        if not _record_reference_kind(node, reference_kinds):
            return None
        unsupported = unsupported or bool(_SCHEMA_REF_SIBLINGS.intersection(node))
        if not stop_at_secret:
            unsupported = unsupported or any(key in node for key in ("required", "const", "enum"))
        schema = _follow_schema_reference(node["$ref"], root, seen)
    return None


def _terminal_schema(
    node: dict[str, Any], reference_kinds: set[str], unsupported: bool
) -> dict[str, Any] | None:
    mismatched = bool(reference_kinds) and reference_kinds != {_schema_kind(node)}
    return None if unsupported or mismatched else node


def _schema_node_unsupported(node: Mapping[str, Any]) -> bool:
    return bool(_SCHEMA_UNSUPPORTED.intersection(node)) or (
        "writeOnly" in node and not isinstance(node["writeOnly"], bool)
    )


def _record_reference_kind(node: Mapping[str, Any], kinds: set[str]) -> bool:
    if "type" not in node:
        return True
    kind = _schema_kind(node)
    if kind is None:
        return False
    kinds.add(kind)
    return True


def _follow_schema_reference(ref: object, root: Mapping[str, Any], seen: set[str]) -> object:
    if not isinstance(ref, str) or ref in seen or len(seen) >= _SCHEMA_MAX_DEPTH:
        return None
    seen.add(ref)
    return _resolve_ref(ref, root)


def _schema_is_secret(
    schema: object,
    root: Mapping[str, Any],
    depth: int = 0,
) -> bool | None:
    """Local tri-state secrecy: unknown is never permission to emit plaintext."""
    node = _select_schema(schema, root) if depth < _SCHEMA_MAX_DEPTH else None
    if node is None:
        return None
    if _secret_marker(node):
        return True
    kind = _schema_kind(node)
    if "type" in node and kind is None:
        return None
    unions = [node[key] for key in ("anyOf", "oneOf") if key in node]
    if unions:
        return _union_secrecy(node, unions, root, depth)
    if kind is None:
        return None
    return False


def _scalar_union_secrecy(
    unions: list[Any],
    root: Mapping[str, Any],
    depth: int,
) -> bool | None:
    if len(unions) != 1 or not isinstance(unions[0], list) or not unions[0]:
        return None
    secret = False
    for branch in unions[0]:
        selected = _select_schema(branch, root)
        kind = _schema_kind(selected) if selected is not None else None
        if kind not in _SCHEMA_SCALARS:
            return None
        classified = _schema_is_secret(branch, root, depth + 1)
        if classified is None:
            return None
        secret = secret or classified
    return secret


def _union_secrecy(
    node: Mapping[str, Any],
    unions: list[Any],
    root: Mapping[str, Any],
    depth: int,
) -> bool | None:
    scalar = _scalar_union_secrecy(unions, root, depth)
    if scalar is not None:
        return scalar
    nullable = _nullable_closed_object(node, root)
    if nullable is not None:
        classified = [_schema_is_secret(branch, root, depth + 1) for branch in nullable]
        return None if any(secret is None for secret in classified) else any(classified)
    if _tagged_object_branches(node, root) is None:
        return None
    # Inspect original branches so annotations on reference wrappers keep
    # their existing precedence; selecting an object must not erase a marker.
    classified = [_schema_is_secret(branch, root, depth + 1) for branch in unions[0]]
    if any(secret is None for secret in classified):
        return None
    return any(secret is True for secret in classified)


def _nullable_closed_object(
    node: Mapping[str, Any], root: Mapping[str, Any]
) -> tuple[object, object] | None:
    """Choose only one closed object and one null, with no intersecting wrapper."""
    branches = node.get("anyOf")
    pair_size = 2
    if (
        not isinstance(branches, list)
        or len(branches) != pair_size
        or set(node)
        - {"anyOf", "title", "description", "default", "examples", "deprecated", "$comment"}
    ):
        return None
    selected = [_select_schema(branch, root, stop_at_secret=False) for branch in branches]
    if any(branch is None for branch in selected):
        return None
    for index in (0, 1):
        obj, null = selected[index], selected[1 - index]
        if (
            obj is not None
            and null is not None
            and _schema_kind(obj) == "object"
            and obj.get("additionalProperties") is False
            and isinstance(obj.get("properties"), Mapping)
            and not {"anyOf", "oneOf", "patternProperties"}.intersection(obj)
            and _schema_kind(null) == "null"
            and not {"anyOf", "oneOf"}.intersection(null)
        ):
            return branches[index], branches[1 - index]
    return None


def _tagged_object_discriminator(node: Mapping[str, Any]) -> str | None:
    """Only a single object oneOf has a usable string discriminator."""
    discriminator = node.get("discriminator")
    branches = node.get("oneOf")
    if (
        "anyOf" in node
        or not isinstance(discriminator, Mapping)
        or not isinstance(branches, list)
        or not branches
        or {"properties", "items", "additionalProperties"}.intersection(node)
        or ("type" in node and _schema_kind(node) != "object")
    ):
        return None
    name = discriminator.get("propertyName")
    if not isinstance(name, str) or not name or _is_secret_name(name) or name.endswith("_ref"):
        return None
    return name


def _tagged_object_branches(
    node: Mapping[str, Any],
    root: Mapping[str, Any],
) -> tuple[str, dict[str, dict[str, Any]]] | None:
    """Recognize only unique required string-const tags on plain object branches."""
    name = _tagged_object_discriminator(node)
    if name is None:
        return None
    tagged: dict[str, dict[str, Any]] = {}
    for branch in node["oneOf"]:
        # Shape validation follows references even through secret annotations;
        # secrecy is still read separately from the original branch wrappers.
        selected = _select_schema(branch, root, stop_at_secret=False)
        if (
            selected is None
            or _schema_kind(selected) != "object"
            or "anyOf" in selected
            or "oneOf" in selected
        ):
            return None
        properties, required = selected.get("properties"), selected.get("required")
        if (
            not isinstance(properties, Mapping)
            or not isinstance(required, list)
            or not all(isinstance(key, str) for key in required)
            or name not in required
        ):
            return None
        tag = _select_schema(properties.get(name), root, stop_at_secret=False)
        if (
            _schema_is_secret(properties.get(name), root) is not False
            or tag is None
            or _schema_kind(tag) != "string"
            or not isinstance(tag.get("const"), str)
            or _SECRET_URI_MARKER in tag["const"]
            or "anyOf" in tag
            or "oneOf" in tag
            or tag["const"] in tagged
        ):
            return None
        tagged[tag["const"]] = selected
    return name, tagged


def _value_schema(
    value: object,
    schema: object,
    root: Mapping[str, Any],
) -> dict[str, Any] | None:
    """Select by the actual tag, anchored to the frozen root, never by branch order."""
    node = _select_schema(schema, root)
    if node is None:
        return None
    unions = [node[key] for key in ("anyOf", "oneOf") if key in node]
    if not unions:
        return node
    nullable = _nullable_closed_object(node, root)
    if nullable is not None:
        branch = nullable[1] if value is None else nullable[0]
        return _select_schema(branch, root)
    tagged = _tagged_object_branches(node, root)
    if tagged is None:
        return node if _scalar_union_secrecy(unions, root, 0) is not None else None
    values = _model_values(value) if isinstance(value, BaseModel) else value
    if not isinstance(values, Mapping):
        return None
    tag = values.get(tagged[0])
    return tagged[1].get(tag) if isinstance(tag, str) else None


def _resolve_ref(ref: str, root: Mapping[str, Any]) -> dict[str, Any] | None:
    """Узел локальной JSON-схемы по ``#/...``; внешняя или битая ссылка — ``None``."""
    if not ref.startswith("#/"):
        return None
    node: Any = root
    for raw in ref[2:].split("/"):
        part = raw.replace("~1", "/").replace("~0", "~")
        if not isinstance(node, Mapping) or part not in node:
            return None
        node = node[part]
    return dict(node) if isinstance(node, Mapping) else None


def _is_secret_name(name: str) -> bool:
    lowered = name.lower()
    return any(marker in lowered for marker in _SECRET_MARKERS)


def _render(value: object) -> str:
    if isinstance(value, BaseModel):
        return str(len(_model_values(value)))
    if isinstance(value, list):
        return str(len(value))
    if isinstance(value, dict):
        return str(len(value))
    return str(value)


async def start_pending_template_runs(
    client: Client,
    config: WorkerConfig,
) -> TemplateRunStartResult:
    """Стартовать воркфлоу для каждой непогашенной заявки и погасить её.

    Тело заявки разбирается в граф здесь, до старта: невалидный граф — это
    ``failed``, и заявка остаётся непогашенной, чтобы ошибку было видно. Сбой
    одной заявки не отменяет остальные: ошибка старта или фиксации попадает в
    счётчик и в лог, а цикл идёт дальше. ``WorkflowAlreadyStartedError`` — не
    ошибка: воркфлоу уже стартовал (например, реплика воркера успела раньше),
    заявку он погасит своим отчётом.
    """
    if config.internal_token is None:
        _LOGGER.warning("pending template runs skipped: no internal token configured")
        return TemplateRunStartResult()

    internal_token = config.internal_token
    requests = await list_pending_template_runs(
        api_url=str(config.api_url),
        internal_token=internal_token,
    )
    result = TemplateRunStartResult()
    for request in requests:
        if request.dry_run:
            await _apply_dry_run_request(
                request, config=config, internal_token=internal_token, result=result
            )
            continue
        await _start_template_run(client, config, request, result, internal_token)
    return result


class _RunFormHint(BaseModel):
    wait_id: StrictStr = Field(min_length=1)
    revision: StrictInt = Field(ge=1)
    delivery_revision: StrictInt = Field(ge=0)
    temporal_workflow_id: StrictStr = Field(min_length=1)
    temporal_run_id: StrictStr = Field(min_length=1)
    status: Literal["waiting", "submitted", "cleared"]


class _RunFormState(_RunFormHint):
    schema_: LaunchFormSchema = Field(alias="schema")
    values: dict[str, FormValue] | None
    outcome: str | None = None

    @model_validator(mode="after")
    def _safe_values(self) -> Self:
        if self.values is not None:
            self.values = self.schema_.validate_variables(self.values)
        return self


async def _run_form_delivery_state(forms: TemplateActivities, hint: _RunFormHint) -> _RunFormHint:
    # Cleared is irreversible. Its delivery metadata needs no replay of values,
    # which correctly remains fenced when the parent execution has ended.
    if hint.status == "cleared":
        return hint
    state = _RunFormState.model_validate(await forms._get_run_form(hint.wait_id))
    if (state.wait_id, state.temporal_workflow_id, state.temporal_run_id) != (
        hint.wait_id,
        hint.temporal_workflow_id,
        hint.temporal_run_id,
    ):
        raise ValueError("form hint identity mismatch")
    return state


async def _signal_run_form_hint(client: Client, state: _RunFormHint) -> None:
    handle = client.get_workflow_handle(state.temporal_workflow_id, run_id=state.temporal_run_id)
    try:
        await handle.signal("form_changed", {"wait_id": state.wait_id, "revision": state.revision})
    except RPCError as error:
        # No active wait is discarded when its exact workflow cannot be found.
        # A cleared wait needs no wakeup after that workflow has already closed.
        if state.status != "cleared" or error.status != RPCStatusCode.NOT_FOUND:
            raise


async def _deliver_run_form_hints(
    client: Client, config: WorkerConfig, result: TemplateRunStartResult
) -> None:
    """One bounded batch alongside launches; leases rotate failed hints fairly."""
    forms = TemplateActivities(config)
    endpoint = _Endpoint(str(config.api_url), forms._internal_token())
    try:
        response = await endpoint.request("GET", "/internal/run-forms/due")
        hints = TypeAdapter(list[_RunFormHint]).validate_python(response.json())
        if len(hints) > _RUN_FORM_HINT_BATCH_LIMIT:
            raise ValueError("form hint batch exceeds the API limit")
    except (httpx.HTTPError, ValueError):
        result.failed += 1
        _LOGGER.warning("failed to fetch run form hints; launch queue continues")
        return
    states: list[_RunFormHint] = []
    for hint in hints:
        try:
            state = await _run_form_delivery_state(forms, hint)
            # Acknowledged waiting hints still recheck rights, but unchanged
            # authority needs neither a signal nor another acknowledgement write.
            if state.revision > state.delivery_revision:
                states.append(state)
        except (InternalApiError, ValueError):
            result.failed += 1
            _LOGGER.warning("run form hint fetch failed; the batch continues")
    for state in states:
        try:
            await _signal_run_form_hint(client, state)
            await endpoint.request(
                "POST",
                f"/internal/run-forms/{path_segment(state.wait_id)}/ack",
                json={"revision": state.revision},
            )
        except (InternalApiError, httpx.HTTPError, ValueError, RPCError):
            result.failed += 1
            _LOGGER.warning("run form hint delivery failed; the batch continues")


async def deliver_run_form_hints(client: Client, config: WorkerConfig) -> int:
    """Deliver pending run form hints via workflow signals and return failure count."""
    if config.internal_token is None:
        return 0
    summary = TemplateRunStartResult()
    await _deliver_run_form_hints(client, config, summary)
    return summary.failed


async def _apply_dry_run_request(
    request: TemplateRunRequest,
    *,
    config: WorkerConfig,
    internal_token: str,
    result: TemplateRunStartResult,
) -> None:
    """Провести dry-run в трассе принявшей его заявки."""
    with span(
        "template_run.dry_run",
        {"urm.template_run_request_id": request.id, "urm.template_name": request.template_name},
        context=parent_context(request.traceparent),
    ):
        await _deliver_dry_run_request(
            request,
            config=config,
            internal_token=internal_token,
            result=result,
        )


async def _deliver_dry_run_request(
    request: TemplateRunRequest,
    *,
    config: WorkerConfig,
    internal_token: str,
    result: TemplateRunStartResult,
) -> None:
    """Freeze once before reporting; pending retries deliver only API-owned data."""
    frozen = request.dry_result
    try:
        if frozen is None:
            if request.temporal_run_id is None:
                result.failed += 1
                _LOGGER.warning("dry-run request %s has no run id", request.id)
                return
            proposal = await _compute_dry_run_result(request, config, internal_token)
            frozen = await freeze_dry_run_result(
                request.id,
                proposal,
                api_url=str(config.api_url),
                internal_token=internal_token,
            )
        await report_run(frozen.run, api_url=str(config.api_url), internal_token=internal_token)
        await report_run_steps(
            frozen.steps, api_url=str(config.api_url), internal_token=internal_token
        )
        await mark_template_run_finished(
            request.id,
            status=frozen.run.status,
            error=frozen.run.error,
            api_url=str(config.api_url),
            internal_token=internal_token,
        )
    except InternalApiError:
        result.failed += 1
        _LOGGER.warning("failed to deliver dry-run request %s; the batch continues", request.id)
        return
    if frozen.run.status == "failed":
        result.failed += 1
    else:
        result.started += 1


async def _compute_dry_run_result(
    request: TemplateRunRequest, config: WorkerConfig, internal_token: str
) -> DryRunResult:
    """Compute a safe final proposal, including rejection as an empty failed trace."""
    now = datetime.now(UTC)
    steps: list[RunStep] = []
    outcome = DryRunOutcome("failed", [], None, now, now)
    try:
        graph = Graph.model_validate(request.body)
        snapshot = build_snapshot(
            graph,
            template_run_request_id=request.id,
            execution_manifest=request.execution_manifest,
            install_vars=request.install_vars,
        )
        variables = validate_launch_variables(request, graph)
        run_input = RunTemplateInput(
            id=request.id,
            template_name=request.template_name,
            template_revision=request.template_revision,
            snapshot=snapshot,
            variables=variables,
            schedule_id=request.schedule_id,
        )
        outcome = await run_dry_run(
            run_input,
            resolve_source=_source_config_resolver(
                api_url=str(config.api_url), internal_token=internal_token
            ),
        )
        steps = _dry_run_steps(outcome, graph)
    except (ValueError, SnapshotUnavailableError, SnapshotTooLargeError):
        # Rejected graph/pins/form never persist exception text or input body.
        _LOGGER.warning("dry-run request %s rejected before execution", request.id)
    assert request.temporal_run_id is not None
    return DryRunResult(
        run=RunReport(
            temporal_workflow_id=f"dry-run/{request.temporal_run_id}",
            temporal_run_id=request.temporal_run_id,
            workflow_type=RUN_TEMPLATE_WORKFLOW,
            status=outcome.status,
            started_at=outcome.started_at,
            finished_at=outcome.finished_at,
            error="Dry run failed" if outcome.status == "failed" else None,
            is_dry_run=True,
            template_name=request.template_name,
            template_revision=request.template_revision,
            template_run_request_id=request.id,
            schedule_id=request.schedule_id,
        ),
        steps=RunStepsReport(temporal_run_id=request.temporal_run_id, steps=steps),
    )


def _dry_run_steps(outcome: DryRunOutcome, graph: Graph) -> list[RunStep]:
    """Шаги трассы dry-run в форме отчёта API: по шагу на посещённый узел.

    Порядок обхода сохраняется возрастающими метками: ``run_step`` читается по
    ``started_at, name``, а одна транзакция API дала бы равные времена и
    потеряла бы порядок шаблона.
    """
    steps: list[RunStep] = []
    names = {node.id: node.name for node in graph.nodes}
    for index, step in enumerate(outcome.trace):
        moment = outcome.started_at + timedelta(microseconds=index)
        status: RunStepStatus = "failed" if step.status == "failed" else "succeeded"
        if step.status == "planned":
            detail = "Dry run step planned"
        elif status == "failed":
            detail = "Dry run step failed"
        else:
            detail = "Dry run step completed"
        steps.append(
            RunStep(
                name=names[step.node_id] or step.node_id,
                node_id=step.node_id,
                status=status,
                started_at=moment,
                finished_at=moment,
                detail=detail,
                inputs=(
                    sanitize_untyped_inputs(step.inputs)
                    if step.node_type != "action" and step.inputs is not None
                    else step.inputs
                ),
                outputs=(
                    sanitize_untyped_inputs(step.outputs)
                    if step.node_type != "action" and step.outputs is not None
                    else step.outputs
                ),
            )
        )
    return steps


async def _start_template_run(  # noqa: PLR0911 — каждая ветка отказа гасит счётчик по-своему
    client: Client,
    config: WorkerConfig,
    request: TemplateRunRequest,
    result: TemplateRunStartResult,
    internal_token: str,
) -> None:
    """Стартовать воркфлоу одной заявки и погасить её, записав исход в ``result``.

    Невалидное тело — ``failed`` без старта: заявку нельзя гасить, пока прогон
    не начался, иначе ошибка графа потеряется. Сбой старта или фиксации не
    отменяет остальные заявки; ``WorkflowAlreadyStartedError`` — не ошибка.
    """
    try:
        graph = Graph.model_validate(request.body)
    except Exception:  # невалидный граф — failed; до правки тела повтор не поможет
        result.failed += 1
        _LOGGER.warning("template run %s has an invalid graph; the batch continues", request.id)
        return
    try:
        snapshot = build_snapshot(
            graph,
            template_run_request_id=request.id,
            execution_manifest=request.execution_manifest,
            install_vars=request.install_vars,
        )
        variables = validate_launch_variables(request, graph)
    except (SnapshotUnavailableError, SnapshotTooLargeError) as error:
        # Снимок не собрался (манифест действия разошёлся, размер
        # выше лимита): запуск не стартует, заявка завершается failed.
        result.failed += 1
        _LOGGER.warning("template run %s has no usable snapshot; the batch continues", request.id)
        try:
            await mark_template_run_finished(
                request.id,
                status="failed",
                error=str(error),
                api_url=str(config.api_url),
                internal_token=internal_token,
            )
        except InternalApiError:
            _LOGGER.warning("failed to finish rejected template run %s", request.id)
        return
    run_input = RunTemplateInput(
        id=request.id,
        template_name=request.template_name,
        template_revision=request.template_revision,
        snapshot=snapshot,
        variables=variables,
        schedule_id=request.schedule_id,
    )
    try:
        with span(
            "template_run.start",
            {"urm.template_run_request_id": request.id, "urm.template_name": request.template_name},
            context=parent_context(request.traceparent),
        ) as start_span:
            try:
                handle = await client.start_workflow(
                    RUN_TEMPLATE_WORKFLOW,
                    run_input,
                    id=_workflow_id(request),
                    task_queue=config.task_queue,
                )
            except WorkflowAlreadyStartedError as error:
                # Ожидаемый дедуп не ошибка: повторный разбор уже стартовавшей
                # заявки не должен красить trace и слать exception event.
                start_span.set_attribute("urm.workflow.already_started", True)
                result.already_started += 1
                if error.run_id is None:
                    _LOGGER.debug("template run %s is already started", request.id)
                    return
                # Воркфлоу уже стартовал раньше (реплика успела первой): заявку
                # всё равно надо погасить, иначе она будет вечно висеть в pending.
                if not await _mark_started(request.id, error.run_id, config, internal_token):
                    result.failed += 1
                return
    except Exception:  # одна заявка не должна останавливать разбор остальных
        result.failed += 1
        _LOGGER.warning("failed to start template run %s; the batch continues", request.id)
        return
    temporal_run_id = handle.result_run_id
    if temporal_run_id is None:
        # У стартовавшего воркфлоу run id всегда есть; ``None`` здесь —
        # несостоявшийся старт, и заявку гасить нельзя.
        result.failed += 1
        _LOGGER.warning("template run %s started without a run id", request.id)
        return
    if not await _mark_started(request.id, temporal_run_id, config, internal_token):
        result.failed += 1
        return
    result.started += 1


async def _mark_started(
    request_id: str,
    temporal_run_id: str,
    config: WorkerConfig,
    internal_token: str,
) -> bool:
    """Погасить заявку в API; ``False`` — фиксация не прошла (уже залогировано)."""
    try:
        await mark_template_run_started(
            request_id,
            temporal_run_id=temporal_run_id,
            api_url=str(config.api_url),
            internal_token=internal_token,
        )
    except InternalApiError:
        _LOGGER.warning("failed to mark template run %s started; the batch continues", request_id)
        return False
    return True


def _workflow_id(request: TemplateRunRequest) -> str:
    """Детерминированный id воркфлоу: повторный разбор той же заявки не
    запускает второй прогон."""
    return f"template-run-{request.id}"


async def reconcile_template_run_drain_schedule(client: Client, config: WorkerConfig) -> bool:
    """Сверить единственное расписание разбора, сохранив политику и паузу оператора."""
    if config.internal_token is None:
        _LOGGER.warning("template run schedule skipped: no internal token configured")
        return False

    desired = Schedule(
        action=ScheduleActionStartWorkflow(
            DRAIN_TEMPLATE_RUNS_WORKFLOW,
            id=f"{DRAIN_TEMPLATE_RUNS_SCHEDULE_ID}-run",
            task_queue=config.task_queue,
        ),
        spec=ScheduleSpec(
            intervals=[ScheduleIntervalSpec(every=DEFAULT_TEMPLATE_RUN_DRAIN_INTERVAL)],
        ),
        # A busy drain skips overlapping ticks rather than creating concurrent drains.
        policy=SchedulePolicy(overlap=ScheduleOverlapPolicy.SKIP),
    )
    try:
        await client.create_schedule(
            DRAIN_TEMPLATE_RUNS_SCHEDULE_ID,
            desired,
            trigger_immediately=True,
        )
    except ScheduleAlreadyRunningError:
        return await _reconcile_existing_template_run_drain(client, config)

    _LOGGER.info("scheduled the template run drain")
    return True


_TEMPLATE_DRAIN_CAS_UPDATES = 3
_SCHEDULE_CONFLICT_TOKEN_BYTES = 8


async def _reconcile_existing_template_run_drain(client: Client, config: WorkerConfig) -> bool:
    """Token-protect each write and verify: Temporal 1.29.3 silently drops conflicts."""
    for attempt in range(_TEMPLATE_DRAIN_CAS_UPDATES + 1):
        described = await client.workflow_service.describe_schedule(
            DescribeScheduleRequest(
                namespace=client.namespace, schedule_id=DRAIN_TEMPLATE_RUNS_SCHEDULE_ID
            ),
            retry=False,
        )
        reconciled = _reconciled_template_run_drain(described.schedule, config.task_queue)
        if reconciled is None:
            return attempt > 0
        if attempt == _TEMPLATE_DRAIN_CAS_UPDATES:
            break
        # The configured server treats fewer than eight bytes as unconditional.
        if len(described.conflict_token) < _SCHEDULE_CONFLICT_TOKEN_BYTES:
            raise RuntimeError("template run schedule describe lacks a usable conflict token")
        await client.workflow_service.update_schedule(
            UpdateScheduleRequest(
                namespace=client.namespace,
                schedule_id=DRAIN_TEMPLATE_RUNS_SCHEDULE_ID,
                schedule=reconciled,
                conflict_token=described.conflict_token,
                identity=client.identity,
                request_id=str(uuid4()),
            ),
            retry=False,
        )
    raise RuntimeError("template run schedule reconciliation was not confirmed after three updates")


def _drain_spec_matches(spec: ScheduleSpecProto) -> bool:
    """Compare interval semantics, accepting server defaults but no extra firing rules."""
    if len(spec.interval) != 1:
        return False
    interval = spec.interval[0]
    if (
        interval.interval.seconds != int(DEFAULT_TEMPLATE_RUN_DRAIN_INTERVAL.total_seconds())
        or interval.interval.nanos
        or interval.phase.seconds
        or interval.phase.nanos
    ):
        return False
    remaining = ScheduleSpecProto()
    remaining.CopyFrom(spec)
    remaining.ClearField("interval")
    if not remaining.jitter.seconds and not remaining.jitter.nanos:
        remaining.ClearField("jitter")
    if remaining.timezone_name in {"", "UTC"}:
        remaining.ClearField("timezone_name")
    return remaining.ByteSize() == 0


def _reconciled_template_run_drain(current: ScheduleProto, task_queue: str) -> ScheduleProto | None:
    """Project only owned spec/action fields; retain all fresh state and policies verbatim."""
    action = current.action.start_workflow
    same_action = (
        action.workflow_type.name == DRAIN_TEMPLATE_RUNS_WORKFLOW
        and action.workflow_id == f"{DRAIN_TEMPLATE_RUNS_SCHEDULE_ID}-run"
        and action.task_queue.name == task_queue
    )
    if _drain_spec_matches(current.spec) and same_action:
        return None
    reconciled = ScheduleProto()
    reconciled.CopyFrom(current)
    reconciled.spec.Clear()
    reconciled.spec.interval.add().interval.seconds = int(
        DEFAULT_TEMPLATE_RUN_DRAIN_INTERVAL.total_seconds(),
    )
    action = reconciled.action.start_workflow
    action.workflow_type.name = DRAIN_TEMPLATE_RUNS_WORKFLOW
    action.workflow_id = f"{DRAIN_TEMPLATE_RUNS_SCHEDULE_ID}-run"
    action.task_queue.name = task_queue
    return reconciled

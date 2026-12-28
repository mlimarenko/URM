//! Structural validation of a template body in the graph form
//! (`docs/en/workflows.md`), mirroring the worker's `Graph.model_validate`
//! (`apps/worker/src/urm_worker/graph.py`) so a body this accepts is one the
//! worker accepts.
//!
//! This is the enforcement point: the API rejects an invalid graph at **create**,
//! **edit** and **publish**, returning every violation it found at once,
//! each with a JSON-Pointer address the editor can point at. Nothing is written
//! when the gate refuses it.
//!
//! The layer covers node/edge shape, required fields per node type, identifier
//! uniqueness, references between nodes, reachability, the terminal-reachability
//! (no closed cycle) rule, the outgoing default-edge rule, the action-name check
//! and the JSON-schema checks on an action node's literal inputs (its
//! `required` properties, their declared `type`, and the secret-literal rule)
//! against a caller-supplied [`ActionCatalog`], start-based `steps` availability,
//! and static scalar/list binding proof against action and resolved form outputs.
//!
//! # Expression boundary
//!
//! `MiniJinja` is parser-only: the exact pinned AST extracts actual `steps` reads,
//! not strings/comments resembling references. The existing bounded delimiter
//! and forbidden-token policy remains layered on parsing. No expressions are
//! evaluated in the API; Python Jinja owns execution. Only classified direct
//! native bindings and mixed string templates receive static output type proof;
//! this is not general inference for form/vars or computed Jinja values.
//!
//! [`validate`] is the catalog-less structural gate; it has no action catalog
//! and therefore cannot check action names or secret fields.
//! [`validate_with_catalog`] adds those two checks and is what both the save
//! routes and the run planner (`template_runs::prepare_run`) call — a run
//! must fail closed on an action `plugin_manifest` no longer carries, rather
//! than let [`secret_form_variables`] silently skip it (URM-103). On success
//! both return the ordered action nodes a dry run materialises;
//! [`validate`] itself now has no production caller left and exists for the
//! crate's own tests to exercise the structural checks independently of a
//! catalog.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use uuid::Uuid;

#[path = "graph_expressions.rs"]
mod expressions;

/// One rejected rule: a stable machine code, the JSON-Pointer address, and the
/// human message. The code and address are the frozen cross-language contract
/// (`apps/worker/tests/fixtures/graph_diagnostics.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Violation {
    pub(crate) code: &'static str,
    pub(crate) path: String,
    pub(crate) message: String,
}

#[derive(Debug)]
pub(crate) enum RenameError {
    Input(&'static str),
    Expressions(Vec<Violation>),
}

fn validate_rename_inputs<'a>(
    body: &'a Value,
    old: &str,
    next: &str,
) -> Result<(usize, &'a [Value]), RenameError> {
    if old.is_empty() || !rename_identifier(next) {
        return Err(RenameError::Input("rename requires a valid node identifier"));
    }
    let nodes = body
        .get("nodes")
        .and_then(Value::as_array)
        .filter(|_| body.is_object())
        .ok_or(RenameError::Input("body must be a graph object with a nodes array"))?;
    if nodes.iter().any(|node| !node.is_object() || node["id"].as_str().is_none()) {
        return Err(RenameError::Input("graph nodes must be objects with string identifiers"));
    }
    let sources: Vec<_> = nodes.iter().enumerate().filter(|(_, node)| node["id"] == old).collect();
    if sources.len() != 1 {
        return Err(RenameError::Input("rename requires exactly one source node"));
    }
    if old != next && nodes.iter().any(|node| node["id"] == next) {
        return Err(RenameError::Input("next identifier is already used"));
    }
    if body.get("edges").is_some_and(|edges| {
        !edges.is_array()
            || edges.as_array().is_some_and(|edges| edges.iter().any(|edge| !edge.is_object()))
    }) {
        return Err(RenameError::Input("graph edges must be an array of objects"));
    }
    Ok((sources[0].0, nodes.as_slice()))
}

struct RenameEdits<'a> {
    names: (&'a str, &'a str),
    edits: Vec<(String, String)>,
    violations: Vec<Violation>,
}

impl RenameEdits<'_> {
    fn collect_value(&mut self, value: &Value, pointer: &str, bare: bool) {
        let mut strings = Vec::new();
        collect_strings(value, pointer, &mut strings);
        for (text, pointer) in strings {
            collect_rename_edit(
                &text,
                bare,
                pointer,
                self.names,
                &mut self.edits,
                &mut self.violations,
            );
        }
    }

    fn collect_nodes(&mut self, nodes: &[Value]) {
        for (index, node) in nodes.iter().enumerate() {
            for key in rename_expression_fields(node) {
                if let Some(value) = node.get(key) {
                    self.collect_value(value, &format!("/nodes/{index}/{key}"), false);
                }
            }
        }
    }

    fn collect_form_checks(&mut self, nodes: &[Value]) {
        for (index, node) in nodes.iter().enumerate().filter(|(_, node)| node["type"] == "form") {
            for (check_index, check) in node["checks"].as_array().into_iter().flatten().enumerate()
            {
                for (key, bare) in [("inputs", false), ("when", true)] {
                    self.collect_value(
                        &check[key],
                        &format!("/nodes/{index}/checks/{check_index}/{key}"),
                        bare,
                    );
                }
            }
        }
    }

    fn collect_edges(&mut self, body: &Value) {
        for (index, edge) in body["edges"].as_array().into_iter().flatten().enumerate() {
            if let Some(text) = edge["when"].as_str() {
                collect_rename_edit(
                    text,
                    true,
                    format!("/edges/{index}/when"),
                    self.names,
                    &mut self.edits,
                    &mut self.violations,
                );
            }
        }
    }
}

fn collect_all_rename_edits(
    body: &Value,
    nodes: &[Value],
    old: &str,
    next: &str,
) -> Result<Vec<(String, String)>, RenameError> {
    let mut collected =
        RenameEdits { names: (old, next), edits: Vec::new(), violations: Vec::new() };
    collected.collect_nodes(nodes);
    collected.collect_form_checks(nodes);
    collected.collect_edges(body);
    if !collected.violations.is_empty() {
        return Err(RenameError::Expressions(collected.violations));
    }
    Ok(collected.edits)
}

/// Pure draft transformation: no catalog, publication validation or side effects.
pub(crate) fn rename_node(body: &Value, old: &str, next: &str) -> Result<Value, RenameError> {
    let (source_index, nodes) = validate_rename_inputs(body, old, next)?;
    let edits = collect_all_rename_edits(body, nodes, old, next)?;
    let mut renamed = body.clone();
    renamed["nodes"][source_index]["id"] = Value::String(next.to_owned());
    if renamed["start"] == old {
        renamed["start"] = Value::String(next.to_owned());
    }
    for edge in renamed.get_mut("edges").and_then(Value::as_array_mut).into_iter().flatten() {
        for endpoint in ["from", "to"] {
            if edge[endpoint] == old {
                edge[endpoint] = Value::String(next.to_owned());
            }
        }
    }
    for (pointer, text) in edits {
        *renamed.pointer_mut(&pointer).ok_or(RenameError::Input("invalid expression address"))? =
            Value::String(text);
    }
    Ok(renamed)
}

fn rename_identifier(id: &str) -> bool {
    let mut chars = id.chars();
    chars.next().is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        && !id.contains("__")
}

fn rename_expression_fields(node: &Value) -> &'static [&'static str] {
    match node["type"].as_str() {
        Some("action" | "subflow") => &["inputs"],
        Some("set") => &["values"],
        Some("wait") => &["until"],
        Some("approval") => &["assignees"],
        Some("form") => &["prefill"],
        _ => &[],
    }
}

fn collect_rename_edit(
    text: &str,
    bare: bool,
    pointer: String,
    identifiers: (&str, &str),
    edits: &mut Vec<(String, String)>,
    violations: &mut Vec<Violation>,
) {
    match expressions::rename_step(text, bare, identifiers.0, identifiers.1) {
        Ok(renamed) => edits.push((pointer, renamed)),
        Err(_) => violations.push(violation(
            "rename_expression",
            pointer,
            "expression cannot be safely renamed",
        )),
    }
}

const BODY_NOT_OBJECT: &str = "body_not_object";
const UNKNOWN_TOP_LEVEL_KEY: &str = "unknown_top_level_key";
const SCHEMA_VERSION: &str = "schema_version";
const NODES_NOT_ARRAY: &str = "nodes_not_array";
const EDGES_NOT_ARRAY: &str = "edges_not_array";
const NODE_NOT_OBJECT: &str = "node_not_object";
const NODE_MISSING_ID: &str = "node_missing_id";
const DUPLICATE_NODE_ID: &str = "duplicate_node_id";
const NODE_UNKNOWN_KEY: &str = "node_unknown_key";
const UNKNOWN_NODE_TYPE: &str = "unknown_node_type";
const NODE_MISSING_FIELD: &str = "node_missing_field";
const FIELD_NOT_OBJECT: &str = "field_not_object";
const INVALID_TIMEOUT: &str = "invalid_timeout";
const FORM_DEFINITION: &str = "form_definition";
const INVALID_ON_FAIL: &str = "invalid_on_fail";
const INVALID_RETRY: &str = "invalid_retry";
const INVALID_UI: &str = "invalid_ui";
const INVALID_NODE_NAME: &str = "invalid_node_name";
const UNKNOWN_ACTION: &str = "unknown_action";
const REQUIRED_INPUT: &str = "required_input";
const INPUT_TYPE: &str = "input_type";
/// The one reserved action input: its authoring shape is a configured source
/// *name* (or a template resolving to one), never the source configuration
/// itself. The worker substitutes the configured source's `config` at its own
/// boundary (`resolve_action_inputs`), so the save gate validates the value as a
/// string even when the manifest declares the property as that configuration
/// object or a `$ref` to it. Mirrors the web inspector's
/// `RESERVED_SOURCE_INPUT` (`apps/web/src/components/urm/canvas/inspector/action-inputs.ts`).
const RESERVED_SOURCE_INPUT: &str = "source";
const STEPS_REFERENCE: &str = "steps_reference";
const SECRET_LITERAL: &str = "secret_literal";
const EXPRESSION_SYNTAX: &str = "expression_syntax";
const EDGE_NOT_OBJECT: &str = "edge_not_object";
const EDGE_UNKNOWN_KEY: &str = "edge_unknown_key";
const INVALID_EDGE_WHEN: &str = "invalid_edge_when";
const UNKNOWN_EDGE_SOURCE: &str = "unknown_edge_source";
const UNKNOWN_EDGE_TARGET: &str = "unknown_edge_target";
const UNKNOWN_START: &str = "unknown_start";
const EDGE_MISSING_TARGET: &str = "edge_missing_target";
const INVALID_EDGE_TO: &str = "invalid_edge_to";
const UNREACHABLE_NODE: &str = "unreachable_node";
const CLOSED_CYCLE: &str = "closed_cycle";
const MISSING_DEFAULT_EDGE: &str = "missing_default_edge";
const MULTIPLE_DEFAULT_EDGES: &str = "multiple_default_edges";

/// Notification-rule checks (URM-161). A rule array is optional on the body;
/// when present, every entry is validated before the version is written.
const NOTIFICATIONS_NOT_ARRAY: &str = "notifications_not_array";
const TOO_MANY_NOTIFICATIONS: &str = "too_many_notifications";
const NOTIFICATION_NOT_OBJECT: &str = "notification_not_object";
const NOTIFICATION_UNKNOWN_KEY: &str = "notification_unknown_key";
const NOTIFICATION_MISSING_FIELD: &str = "notification_missing_field";
const INVALID_NOTIFICATION_ID: &str = "invalid_notification_id";
const INVALID_NOTIFICATION_EVENT: &str = "invalid_notification_event";
const INVALID_NOTIFICATION_TEXT: &str = "invalid_notification_text";
const INVALID_NOTIFICATION_RECIPIENTS: &str = "invalid_notification_recipients";
const INVALID_NOTIFICATION_CHANNELS: &str = "invalid_notification_channels";
/// `channels` selects `smtp` but the rule carries no `smtp` config.
const NOTIFICATION_SMTP_MISSING: &str = "notification_smtp_missing";
/// The rule carries `smtp` config but `channels` does not select `smtp`.
const NOTIFICATION_SMTP_UNUSED: &str = "notification_smtp_unused";
/// The `smtp` object's shape or its explicit email recipients are invalid.
const INVALID_NOTIFICATION_SMTP: &str = "invalid_notification_smtp";

/// At most this many rules per body.
const MAX_NOTIFICATION_RULES: usize = 20;
/// The readable, opaque rule id bound.
const MAX_NOTIFICATION_ID_CHARS: usize = 64;
/// The literal subject bound.
const MAX_NOTIFICATION_SUBJECT_CHARS: usize = 160;
/// The literal body bound.
const MAX_NOTIFICATION_BODY_CHARS: usize = 4000;
/// Explicit recipients one rule may name.
const MAX_NOTIFICATION_RECIPIENTS: usize = 100;
/// Explicit SMTP email recipients one rule may name.
const MAX_NOTIFICATION_SMTP_RECIPIENTS: usize = 100;
/// The conservative bound on one plain email address (RFC 5321 path limit).
const MAX_NOTIFICATION_EMAIL_CHARS: usize = 254;

/// The only keys a rule may carry.
const NOTIFICATION_KEYS: [&str; 7] =
    ["id", "event", "subject", "body", "recipients", "channels", "smtp"];

/// The delivery channels a rule may select. `portal` is the default; `smtp`
/// requires the explicit `smtp` config below.
const NOTIFICATION_CHANNELS: [&str; 2] = ["portal", "smtp"];

/// The terminal run events a rule may match. Frozen here, in
/// `migrations/0001_init.sql` and in the worker model.
const NOTIFICATION_EVENTS: [&str; 3] = ["run.succeeded", "run.failed", "run.canceled"];

/// Every diagnostic code this validator can emit, as one slice. Unit tests pin
/// set equality with the codes the frozen fixture carries, so a code added here
/// without a fixture case (or vice versa) is a red test.
// Only the tests read the whole list; the validator emits each code directly.
#[allow(dead_code)]
pub(crate) const DIAGNOSTIC_CODES: &[&str] = &[
    BODY_NOT_OBJECT,
    UNKNOWN_TOP_LEVEL_KEY,
    SCHEMA_VERSION,
    NODES_NOT_ARRAY,
    EDGES_NOT_ARRAY,
    NODE_NOT_OBJECT,
    NODE_MISSING_ID,
    DUPLICATE_NODE_ID,
    NODE_UNKNOWN_KEY,
    UNKNOWN_NODE_TYPE,
    NODE_MISSING_FIELD,
    FIELD_NOT_OBJECT,
    INVALID_TIMEOUT,
    FORM_DEFINITION,
    INVALID_ON_FAIL,
    INVALID_RETRY,
    INVALID_UI,
    INVALID_NODE_NAME,
    UNKNOWN_ACTION,
    REQUIRED_INPUT,
    INPUT_TYPE,
    STEPS_REFERENCE,
    SECRET_LITERAL,
    EXPRESSION_SYNTAX,
    EDGE_NOT_OBJECT,
    EDGE_UNKNOWN_KEY,
    INVALID_EDGE_WHEN,
    UNKNOWN_EDGE_SOURCE,
    UNKNOWN_EDGE_TARGET,
    UNKNOWN_START,
    EDGE_MISSING_TARGET,
    INVALID_EDGE_TO,
    UNREACHABLE_NODE,
    CLOSED_CYCLE,
    MISSING_DEFAULT_EDGE,
    MULTIPLE_DEFAULT_EDGES,
    NOTIFICATIONS_NOT_ARRAY,
    TOO_MANY_NOTIFICATIONS,
    NOTIFICATION_NOT_OBJECT,
    NOTIFICATION_UNKNOWN_KEY,
    NOTIFICATION_MISSING_FIELD,
    INVALID_NOTIFICATION_ID,
    INVALID_NOTIFICATION_EVENT,
    INVALID_NOTIFICATION_TEXT,
    INVALID_NOTIFICATION_RECIPIENTS,
    INVALID_NOTIFICATION_CHANNELS,
    NOTIFICATION_SMTP_MISSING,
    NOTIFICATION_SMTP_UNUSED,
    INVALID_NOTIFICATION_SMTP,
];

/// The node `type` values the graph form defines (`docs/en/workflows.md`).
const KNOWN_TYPES: [&str; 9] =
    ["action", "condition", "wait", "set", "subflow", "approval", "form", "parallel", "join"];

/// The allowed top-level keys; anything else is a typo the caller must see.
const ALLOWED_TOP_LEVEL: [&str; 10] = [
    "schema_version",
    "start",
    "nodes",
    "edges",
    "launch_form",
    "resource_context",
    "launch_checks",
    "notifications",
    "outputs",
    "outputs_schema",
];

/// The refusal every acceptance boundary returns for a body whose
/// [`secret_form_variables`] classification is `Err` (URM-128): a secret-marked
/// input reads a run variable through an expression the classifier cannot reduce
/// to a flat name, so the variable it needs substituted cannot be named.
pub(crate) const UNCLASSIFIABLE_FORM_MESSAGE: &str = "шаблон читает переменную запуска способом, который нельзя классифицировать по секретности (подстановка, вызов или обращение ко всему пространству имён); запуск отвергнут, чтобы секретное значение не сохранилось открытым";

/// The action names and secret names the save gate resolves against. The action
/// set is the API's own `plugin_manifest` rows the worker registers at startup
/// through `POST /internal/plugins/manifest`; the secret set is the `secret`
/// table's names. [`Default`] is empty: an unknown action is then reported,
/// which is the honest answer when no worker has registered anything yet.
#[derive(Default, Clone)]
pub(crate) struct ActionCatalog {
    actions: BTreeMap<String, ActionSchemas>,
    secret_names: BTreeSet<String>,
    form_checks: BTreeSet<String>,
}

#[derive(Clone)]
pub(crate) struct ActionSchemas {
    pub(crate) inputs: Value,
    pub(crate) outputs: Value,
}

impl ActionCatalog {
    /// Both publication-owned schemas are required; consuming expressions never infer outputs.
    pub(crate) fn new(
        actions: BTreeMap<String, ActionSchemas>,
        secret_names: BTreeSet<String>,
    ) -> Self {
        Self { actions, secret_names, form_checks: BTreeSet::new() }
    }

    pub(crate) fn with_form_checks(mut self, names: BTreeSet<String>) -> Self {
        self.form_checks = names;
        self
    }
}

/// A validated graph, reduced to what the planner consumes: the action nodes
/// in declaration order.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct GraphPlan {
    pub(crate) action_nodes: Vec<ActionNode>,
}

/// One action node: its id and the action it calls.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ActionNode {
    pub(crate) id: String,
    pub(crate) action: String,
}

/// A node as far as this layer needs it: identity, original position and (for
/// actions) the action name.
struct ParsedNode {
    id: String,
    index: usize,
    node_type: String,
    action: Option<String>,
}

/// A resolved edge: `from` names an existing node and `to` is either another
/// existing node or `None` for the terminal (`to: null`), together with whether
/// the edge is the unconditional default.
struct ParsedEdge {
    from: String,
    to: Option<String>,
    unconditional: bool,
}

/// The first violation's message, or a generic fallback for an empty list.
pub(crate) fn violations_message(violations: &[Violation]) -> String {
    violations.first().map_or_else(
        || "template body is not valid".to_owned(),
        |violation| violation.message.clone(),
    )
}

/// Validates `body` structurally, without an action catalog.
///
/// # Errors
///
/// Returns every structural violation found, not just the first; an accepted
/// body yields a [`GraphPlan`] whose `action_nodes` are in node declaration
/// order.
///
/// `template_runs::prepare_run` is the production caller: it gates every start
/// structurally, and the catalog-dependent fail-closed check (an action whose
/// schema vanished, URM-103) lives in `reference_secret_variables` where a
/// missing schema would actually let substitution skip a secret input.
pub(crate) fn validate(body: &Value) -> Result<GraphPlan, Vec<Violation>> {
    validate_inner(body, None)
}

/// Validates `body` structurally and against `catalog` — the save-time gate the
/// create, version and publish routes call.
///
/// # Errors
///
/// Returns every violation found, including `unknown_action` and
/// `secret_literal`; an accepted body yields a [`GraphPlan`].
pub(crate) fn validate_with_catalog(
    body: &Value,
    catalog: &ActionCatalog,
) -> Result<GraphPlan, Vec<Violation>> {
    validate_inner(body, Some(catalog))
}

fn validate_inner(
    body: &Value,
    catalog: Option<&ActionCatalog>,
) -> Result<GraphPlan, Vec<Violation>> {
    let Some(object) = body.as_object() else {
        return Err(vec![violation(BODY_NOT_OBJECT, "/", "template body must be a JSON object")]);
    };

    // The four "cannot descend" branches return exactly one violation: without
    // the arrays there is nothing under them to address.
    let Some(nodes) =
        object.get("nodes").and_then(Value::as_array).filter(|nodes| !nodes.is_empty())
    else {
        return Err(vec![violation(
            NODES_NOT_ARRAY,
            "/nodes",
            "graph nodes must be a non-empty array",
        )]);
    };
    let Some(edges) = object.get("edges").and_then(Value::as_array) else {
        return Err(vec![violation(EDGES_NOT_ARRAY, "/edges", "graph edges must be an array")]);
    };

    let mut violations = Vec::new();

    if let Err(message) = validate_graph_outputs(body) {
        violations.push(violation(INPUT_TYPE, "/outputs", message));
    }

    if let Some(definition) = object.get("launch_form")
        && let Err(message) = crate::form_schema::form_definition(definition)
    {
        violations.push(violation("launch_form", "/launch_form", message));
    }
    if let Some(checks) = object.get("launch_checks") {
        validate_launch_checks(checks, object.get("launch_form"), &mut violations);
    }
    if let Err(message) = crate::resource_operations::launch_context::validate_structure(body) {
        violations.push(violation("resource_context", "/resource_context", message));
    }

    for key in object.keys() {
        if !ALLOWED_TOP_LEVEL.contains(&key.as_str()) {
            violations.push(violation(
                UNKNOWN_TOP_LEVEL_KEY,
                format!("/{}", escape_pointer(key)),
                format!("template body has unknown key '{key}'"),
            ));
        }
    }
    if object.get("schema_version").and_then(Value::as_i64) != Some(1) {
        violations.push(violation(
            SCHEMA_VERSION,
            "/schema_version",
            "template body schema_version must be 1",
        ));
    }

    let parsed_nodes = parse_nodes(nodes, catalog, &mut violations);
    let parsed_edges = {
        let node_ids: BTreeSet<&str> = parsed_nodes.iter().map(|node| node.id.as_str()).collect();
        parse_edges(edges, &node_ids, &mut violations)
    };
    let start = object.get("start").and_then(Value::as_str).unwrap_or_default();
    check_graph_rules(&parsed_nodes, &parsed_edges, start, &mut violations);
    check_steps_references(body, &mut violations);
    if let Some(notifications) = object.get("notifications") {
        check_notifications(notifications, &mut violations);
    }

    if violations.is_empty() {
        let action_nodes = parsed_nodes
            .into_iter()
            .filter_map(|node| node.action.map(|action| ActionNode { id: node.id, action }))
            .collect();
        Ok(GraphPlan { action_nodes })
    } else {
        Err(violations)
    }
}

/// Parses every node, recording a violation and skipping a node that is not an
/// object or has no usable id. `number` in the messages is 1-based.
fn parse_nodes(
    nodes: &[Value],
    catalog: Option<&ActionCatalog>,
    violations: &mut Vec<Violation>,
) -> Vec<ParsedNode> {
    let mut seen_ids: BTreeSet<String> = BTreeSet::new();
    let mut parsed = Vec::with_capacity(nodes.len());
    for (index, node) in nodes.iter().enumerate() {
        if let Some(parsed_node) = parse_node(node, index, &mut seen_ids, catalog, violations) {
            parsed.push(parsed_node);
        }
    }
    parsed
}

fn parse_node(
    value: &Value,
    index: usize,
    seen_ids: &mut BTreeSet<String>,
    catalog: Option<&ActionCatalog>,
    violations: &mut Vec<Violation>,
) -> Option<ParsedNode> {
    let number = index + 1;
    let Some(object) = value.as_object() else {
        violations.push(violation(
            NODE_NOT_OBJECT,
            format!("/nodes/{index}"),
            format!("node {number} must be a JSON object"),
        ));
        return None;
    };
    let Some(id) = non_empty_str(object.get("id")) else {
        violations.push(violation(
            NODE_MISSING_ID,
            format!("/nodes/{index}/id"),
            format!("node {number} id must be a non-empty string"),
        ));
        return None;
    };
    let id = id.to_owned();
    if !seen_ids.insert(id.clone()) {
        violations.push(violation(
            DUPLICATE_NODE_ID,
            format!("/nodes/{index}"),
            format!("duplicate node id '{id}'"),
        ));
        return None;
    }

    // An unknown type has no per-type keys; only `id`/`type` and the optional
    // visual `ui` are allowed, so the unknown-type message wins for a node that
    // only carries `type`.
    let node_type = object.get("type").and_then(Value::as_str).unwrap_or_default().to_owned();
    let allowed = allowed_keys(&node_type);
    for key in object.keys() {
        if !matches!(key.as_str(), "id" | "type" | "ui" | "name")
            && !allowed.contains(&key.as_str())
        {
            violations.push(violation(
                NODE_UNKNOWN_KEY,
                format!("/nodes/{index}/{}", escape_pointer(key)),
                format!("node '{id}' has unknown key '{key}'"),
            ));
        }
    }

    if !KNOWN_TYPES.contains(&node_type.as_str()) {
        violations.push(violation(
            UNKNOWN_NODE_TYPE,
            format!("/nodes/{index}/type"),
            format!(
                "node '{id}' has unknown type '{node_type}'; known types: {}",
                KNOWN_TYPES.join(", ")
            ),
        ));
    }

    if let Some(field) = required_field(&node_type)
        && non_empty_str(object.get(field)).is_none()
    {
        violations.push(violation(
            NODE_MISSING_FIELD,
            format!("/nodes/{index}/{}", escape_pointer(field)),
            format!("node '{id}' of type {node_type} requires a non-empty \"{field}\""),
        ));
    }

    check_node_fields(&id, index, &node_type, object, catalog, violations);

    let action = object.get("action").and_then(Value::as_str).map(str::to_owned);
    Some(ParsedNode { id, index, node_type, action })
}

/// The per-type field checks [`parse_node`] runs after identity is established:
/// the object shape of `inputs`/`values`, `timeout`, `on_fail`, `retry`, the
/// bounded expression checks, and the `unknown_action`/`secret_literal` checks
/// against `catalog`. Violations are pushed in the order the caller expects.
fn check_node_fields(
    id: &str,
    index: usize,
    node_type: &str,
    object: &serde_json::Map<String, Value>,
    catalog: Option<&ActionCatalog>,
    violations: &mut Vec<Violation>,
) {
    check_node_ui(id, index, object, violations);
    check_node_name(id, index, object, violations);
    if node_type == "form" {
        check_form_node(id, index, object, violations);
        check_form_extensions(id, index, object, catalog, violations);
    }

    if node_type == "join"
        && let Some(wait_for) = object.get("wait_for")
        && wait_for.as_str() != Some("all")
    {
        violations.push(violation(
            INPUT_TYPE,
            format!("/nodes/{index}/wait_for"),
            format!("node '{id}': join wait_for must be 'all'"),
        ));
    }

    for field in ["inputs", "values"] {
        if let Some(value) = object.get(field)
            && !value.is_object()
        {
            violations.push(violation(
                FIELD_NOT_OBJECT,
                format!("/nodes/{index}/{field}"),
                format!("node '{id}': \"{field}\" must be a JSON object"),
            ));
        }
    }

    if let Some(timeout) = object.get("timeout")
        && node_type != "form"
        && !timeout.is_string()
        && !timeout.is_null()
    {
        violations.push(violation(
            INVALID_TIMEOUT,
            format!("/nodes/{index}/timeout"),
            format!("node '{id}': timeout must be a string or null"),
        ));
    }

    if let Some(on_fail) = object.get("on_fail")
        && !matches!(on_fail.as_str(), Some("rollback" | "pause" | "continue" | "fail"))
    {
        violations.push(violation(
            INVALID_ON_FAIL,
            format!("/nodes/{index}/on_fail"),
            format!("node '{id}': on_fail must be one of rollback, pause, continue, fail"),
        ));
    }
    if let Some(retry) = object.get("retry") {
        check_retry(id, index, retry, violations);
    }

    check_node_expressions(id, index, node_type, object, violations);

    let action = object.get("action").and_then(Value::as_str);
    if let Some(catalog) = catalog
        && node_type == "action"
        && let Some(action_name) = action
    {
        match catalog.actions.get(action_name).map(|schemas| &schemas.inputs) {
            None | Some(Value::Null) => violations.push(violation(
                UNKNOWN_ACTION,
                format!("/nodes/{index}/action"),
                format!("node '{id}' names unknown action '{action_name}'"),
            )),
            Some(schema) => {
                if !classifiable_action_schema(schema, object.get("inputs")) {
                    violations.push(violation(
                        UNKNOWN_ACTION,
                        format!("/nodes/{index}/action"),
                        format!("node '{id}' has no classifiable input schema for action '{action_name}'"),
                    ));
                    return;
                }
                check_secret_inputs(id, index, schema, object.get("inputs"), catalog, violations);
                check_action_inputs(
                    id,
                    index,
                    action_name,
                    schema,
                    object.get("inputs"),
                    violations,
                );
            }
        }
    }
}

/// `launch_checks` are preflight declarations: a small closed vocabulary of
/// registry lookups, not arbitrary plugin calls. The API executes them before a
/// run is enqueued, so a conflict never creates a run.
fn validate_launch_checks(
    checks: &Value,
    launch_form: Option<&Value>,
    violations: &mut Vec<Violation>,
) {
    let Some(checks) = checks.as_array().filter(|checks| checks.len() <= 32) else {
        violations.push(violation(
            "launch_checks",
            "/launch_checks",
            "launch_checks must be an array of at most 32 declarations",
        ));
        return;
    };
    let properties = launch_form
        .and_then(|form| form.get("schema"))
        .and_then(|schema| schema.get("properties"))
        .and_then(Value::as_object);
    let mut ids = BTreeSet::new();
    for (index, check) in checks.iter().enumerate() {
        let pointer = format!("/launch_checks/{index}");
        let id = check.get("id").and_then(Value::as_str).unwrap_or_default();
        let field = check.get("field").and_then(Value::as_str).unwrap_or_default();
        let kind = check.get("kind").and_then(Value::as_str).unwrap_or_default();
        let known_kind = matches!(kind, "account_login" | "account_mail");
        let field_ok = properties.is_some_and(|properties| {
            properties.get(field).is_some_and(|property| {
                property.get("type").and_then(Value::as_str) == Some("string")
            })
        });
        if id.is_empty()
            || id.len() > 80
            || !id.as_bytes()[0].is_ascii_lowercase()
            || !id.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-'
            })
            || !ids.insert(id)
            || field.is_empty()
            || !known_kind
            || !field_ok
        {
            violations.push(violation(
                "launch_checks",
                pointer,
                "launch check needs a unique id, a declared string field and kind account_login or account_mail",
            ));
        }
    }
}

fn check_form_extensions(
    id: &str,
    index: usize,
    object: &serde_json::Map<String, Value>,
    catalog: Option<&ActionCatalog>,
    violations: &mut Vec<Violation>,
) {
    if object.get("prefill").is_some_and(|value| !value.is_object()) {
        violations.push(violation(
            FORM_DEFINITION,
            format!("/nodes/{index}/prefill"),
            "prefill must be a sparse object",
        ));
    }
    let Some(checks) = object.get("checks") else { return };
    let Some(checks) = checks.as_array().filter(|checks| checks.len() <= 32) else {
        violations.push(violation(
            FORM_DEFINITION,
            format!("/nodes/{index}/checks"),
            "checks must be an array of at most 32 declarations",
        ));
        return;
    };
    let mut ids = BTreeSet::new();
    for (ordinal, check) in checks.iter().enumerate() {
        let pointer = format!("/nodes/{index}/checks/{ordinal}");
        if !valid_form_check_declaration(check, &mut ids) {
            violations.push(violation(
                FORM_DEFINITION,
                pointer,
                "invalid form check declaration or duplicate id",
            ));
            continue;
        }
        if check["action"].as_str().is_none_or(str::is_empty) {
            violations.push(violation(FORM_DEFINITION, pointer, "form check action is required"));
            continue;
        }
        if let Some(catalog) = catalog {
            check_form_check_action(id, index, check, &pointer, catalog, violations);
        }
    }
}

fn valid_form_check_declaration<'a>(check: &'a Value, ids: &mut BTreeSet<&'a str>) -> bool {
    let valid_id = check["id"].as_str().is_some_and(|key| {
        !key.is_empty()
            && key.len() <= 80
            && key.as_bytes()[0].is_ascii_lowercase()
            && key
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
            && ids.insert(key)
    });
    valid_id
        && check.is_object()
        && !check.as_object().is_some_and(|object| {
            object.keys().any(|key| !matches!(key.as_str(), "id" | "action" | "inputs" | "when"))
        })
        && check.get("inputs").is_none_or(Value::is_object)
        && !check
            .get("when")
            .is_some_and(|value| value.as_str().is_none_or(|text| text.trim().is_empty()))
}

fn check_form_check_action(
    id: &str,
    index: usize,
    check: &Value,
    pointer: &str,
    catalog: &ActionCatalog,
    violations: &mut Vec<Violation>,
) {
    let action = check["action"].as_str().expect("validated check action");
    if !catalog.form_checks.contains(action) {
        violations.push(violation(
            UNKNOWN_ACTION,
            format!("{pointer}/action"),
            "form check requires explicit read-only capability",
        ));
        return;
    }
    let Some(schema) = catalog.actions.get(action).map(|schemas| &schemas.inputs) else { return };
    if !classifiable_action_schema(schema, check.get("inputs")) {
        violations.push(violation(
            UNKNOWN_ACTION,
            format!("{pointer}/action"),
            "form check has no classifiable input schema",
        ));
        return;
    }
    for field in check["inputs"].as_object().into_iter().flatten().map(|(field, _)| field) {
        if field != RESERVED_SOURCE_INPUT && schema["properties"].get(field).is_none() {
            violations.push(violation(
                INPUT_TYPE,
                format!("{pointer}/inputs/{}", escape_pointer(field)),
                "undeclared form check input",
            ));
        }
    }
    let start = violations.len();
    check_secret_inputs(id, index, schema, check.get("inputs"), catalog, violations);
    check_action_inputs(id, index, action, schema, check.get("inputs"), violations);
    for finding in &mut violations[start..] {
        finding.path = finding.path.replacen(
            &format!("/nodes/{index}/inputs"),
            &format!("{pointer}/inputs"),
            1,
        );
    }
}

fn check_form_node(
    id: &str,
    index: usize,
    object: &serde_json::Map<String, Value>,
    violations: &mut Vec<Violation>,
) {
    match object.get("form") {
        Some(definition) => {
            if let Err(message) = crate::form_schema::form_definition(definition) {
                violations.push(violation(
                    FORM_DEFINITION,
                    format!("/nodes/{index}/form"),
                    message,
                ));
            }
        }
        None => violations.push(violation(
            FORM_DEFINITION,
            format!("/nodes/{index}/form"),
            format!("node '{id}': form definition is required"),
        )),
    }
    if let Some(timeout) = object.get("timeout")
        && timeout.as_str().and_then(form_timeout_duration).is_none()
    {
        violations.push(violation(
            INVALID_TIMEOUT,
            format!("/nodes/{index}/timeout"),
            format!("node '{id}': timeout must be a positive literal duration"),
        ));
    }
}

/// The duration subset used by wait nodes: days/hours/minutes/seconds, or a
/// short `s`/`m`/`h`/`d` literal. Bound to Python's timedelta representation.
pub(crate) fn form_timeout_duration(text: &str) -> Option<time::Duration> {
    let seconds = if let Some(rest) = text.strip_prefix('P') {
        iso_duration_seconds(rest)?
    } else {
        short_duration_seconds(text)?
    };
    if !seconds.is_finite() || seconds <= 0.000_000_5 || seconds >= 86_400_000_000_000.0 {
        return None;
    }
    Some(time::Duration::seconds_f64(seconds))
}

fn iso_duration_seconds(mut rest: &str) -> Option<f64> {
    let mut total = 0.0;
    let mut time = false;
    let mut previous = 0;
    let mut components = 0;
    while !rest.is_empty() {
        if let Some(next) = rest.strip_prefix('T') {
            if time || next.is_empty() {
                return None;
            }
            time = true;
            rest = next;
            continue;
        }
        let end = rest.find(|char: char| !char.is_ascii_digit() && char != '.')?;
        let number = duration_number(&rest[..end])?;
        let (order, factor) = iso_duration_component(time, rest.as_bytes()[end])?;
        if order <= previous {
            return None;
        }
        previous = order;
        components += 1;
        total += number * factor;
        rest = &rest[end + 1..];
    }
    if components == 0 {
        return None;
    }
    Some(total)
}

fn iso_duration_component(time: bool, unit: u8) -> Option<(u8, f64)> {
    match (time, unit) {
        (false, b'D') => Some((1, 86_400.0)),
        (true, b'H') => Some((2, 3_600.0)),
        (true, b'M') => Some((3, 60.0)),
        (true, b'S') => Some((4, 1.0)),
        _ => None,
    }
}

fn short_duration_seconds(text: &str) -> Option<f64> {
    let (last, number) = text.as_bytes().split_last()?;
    let factor = match last {
        b'd' => 86_400.0,
        b'h' => 3_600.0,
        b'm' => 60.0,
        b's' => 1.0,
        _ => return None,
    };
    Some(duration_number(std::str::from_utf8(number).ok()?)? * factor)
}

fn duration_number(text: &str) -> Option<f64> {
    let mut parts = text.split('.');
    let integer = parts.next()?;
    if integer.is_empty() || !integer.bytes().all(|char| char.is_ascii_digit()) {
        return None;
    }
    if let Some(fraction) = parts.next()
        && (fraction.is_empty() || !fraction.bytes().all(|char| char.is_ascii_digit()))
    {
        return None;
    }
    if parts.next().is_some() {
        return None;
    }
    text.parse().ok()
}

/// Names are literal labels, independent of node identity and expressions.
fn check_node_name(
    id: &str,
    index: usize,
    object: &serde_json::Map<String, Value>,
    violations: &mut Vec<Violation>,
) {
    let Some(value) = object.get("name") else { return };
    let valid = value.as_str().is_some_and(|name| {
        !name.trim().is_empty()
            && name.chars().count() <= 160
            && !name.chars().any(char::is_control)
    });
    if !valid {
        violations.push(violation(
            INVALID_NODE_NAME,
            format!("/nodes/{index}/name"),
            format!("node '{id}': name must be a non-blank string of at most 160 characters without control characters"),
        ));
    }
}

/// The keys a node of `node_type` may carry beyond `id`/`type`; an unknown
/// type has none.
fn allowed_keys(node_type: &str) -> &'static [&'static str] {
    match node_type {
        "action" => &["action", "inputs", "on_fail", "retry"],
        "wait" => &["until"],
        "set" => &["values"],
        "subflow" => &["template", "inputs"],
        "approval" => &["assignees", "timeout"],
        "form" => &["form", "timeout", "prefill", "checks"],
        "join" => &["wait_for"],
        _ => &[],
    }
}

/// The one required non-empty string field of a node type, if any.
fn required_field(node_type: &str) -> Option<&'static str> {
    match node_type {
        "action" => Some("action"),
        "wait" => Some("until"),
        "subflow" => Some("template"),
        "approval" => Some("assignees"),
        _ => None,
    }
}

/// Validates a node's optional visual position `ui`: an object carrying exactly
/// the finite numeric coordinates `x` and `y`.
///
/// The position is **visual only**: it never takes part in execution and never
/// reorders `nodes`, whose declaration order stays the `steps.<id>` contract.
/// JSON cannot carry a non-finite number (`serde_json` refuses an out-of-range
/// literal), so in practice the finite test rejects a missing or non-numeric
/// coordinate; the `is_finite` guard keeps the rule exact rather than relying on
/// that parse limit.
fn check_node_ui(
    id: &str,
    index: usize,
    object: &serde_json::Map<String, Value>,
    violations: &mut Vec<Violation>,
) {
    let Some(ui) = object.get("ui") else {
        return;
    };
    let path = format!("/nodes/{index}/ui");
    let Some(position) = ui.as_object() else {
        violations.push(violation(
            INVALID_UI,
            path,
            format!("node '{id}': \"ui\" must be a JSON object"),
        ));
        return;
    };
    for key in position.keys() {
        if !matches!(key.as_str(), "x" | "y") {
            violations.push(violation(
                INVALID_UI,
                path.clone(),
                format!("node '{id}': \"ui\" has unknown key '{key}'"),
            ));
        }
    }
    for axis in ["x", "y"] {
        if !position.get(axis).and_then(Value::as_f64).is_some_and(f64::is_finite) {
            violations.push(violation(
                INVALID_UI,
                path.clone(),
                format!("node '{id}': \"ui\" requires a finite numeric \"{axis}\""),
            ));
        }
    }
}

/// Validates an action node's `retry` object: only `attempts`/`backoff`, a
/// positive integer attempt count and a nullable string backoff. Every failure
/// carries the same code and address, as the fixture contract requires.
fn check_retry(id: &str, index: usize, retry: &Value, violations: &mut Vec<Violation>) {
    let path = format!("/nodes/{index}/retry");
    let Some(object) = retry.as_object() else {
        violations.push(violation(
            INVALID_RETRY,
            path,
            format!("node '{id}': retry must be a JSON object"),
        ));
        return;
    };
    for key in object.keys() {
        if !matches!(key.as_str(), "attempts" | "backoff") {
            violations.push(violation(
                INVALID_RETRY,
                path.clone(),
                format!("node '{id}': retry has unknown key '{key}'"),
            ));
        }
    }
    if let Some(attempts) = object.get("attempts")
        && attempts.as_i64().is_none_or(|value| value <= 0)
    {
        violations.push(violation(
            INVALID_RETRY,
            path.clone(),
            format!("node '{id}': retry.attempts must be a positive integer"),
        ));
    }
    if let Some(backoff) = object.get("backoff")
        && !backoff.is_string()
        && !backoff.is_null()
    {
        violations.push(violation(
            INVALID_RETRY,
            path,
            format!("node '{id}': retry.backoff must be a string or null"),
        ));
    }
}

/// Runs the bounded syntactic expression check over the expression-bearing
/// fields of one node: `until`, `assignees`, and every string under
/// `inputs`/`values`, recursively.
fn check_node_expressions(
    id: &str,
    index: usize,
    node_type: &str,
    object: &serde_json::Map<String, Value>,
    violations: &mut Vec<Violation>,
) {
    match node_type {
        "wait" => {
            check_expression_field(id, index, "until", object.get("until"), false, violations);
        }
        "approval" => {
            check_expression_field(
                id,
                index,
                "assignees",
                object.get("assignees"),
                false,
                violations,
            );
        }
        _ => {}
    }
    for field in ["inputs", "values", "prefill"] {
        if let Some(value) = object.get(field) {
            check_expression_tree(id, index, field, value, "", violations);
        }
    }
    for (ordinal, check) in
        object.get("checks").and_then(Value::as_array).into_iter().flatten().enumerate()
    {
        check_expression_tree(
            id,
            index,
            "checks",
            &check["inputs"],
            &format!("/{ordinal}/inputs"),
            violations,
        );
        if let Some(when) = check["when"].as_str()
            && let Some(detail) = check_expression(when, true)
        {
            violations.push(violation(
                EXPRESSION_SYNTAX,
                format!("/nodes/{index}/checks/{ordinal}/when"),
                detail,
            ));
        }
    }
}

/// Checks one designated expression field. A non-string value is left to the
/// type-specific rule that already rejects it.
fn check_expression_field(
    id: &str,
    index: usize,
    field: &str,
    value: Option<&Value>,
    bare: bool,
    violations: &mut Vec<Violation>,
) {
    if let Some(Value::String(text)) = value
        && let Some(detail) = check_expression(text, bare)
    {
        violations.push(violation(
            EXPRESSION_SYNTAX,
            format!("/nodes/{index}/{}", escape_pointer(field)),
            format!("node '{id}' has a malformed expression: {detail}"),
        ));
    }
}

/// Walks every string leaf of an `inputs`/`values` subtree, addressing each by
/// its JSON Pointer suffix.
fn check_expression_tree(
    id: &str,
    index: usize,
    field: &str,
    value: &Value,
    pointer_suffix: &str,
    violations: &mut Vec<Violation>,
) {
    match value {
        Value::String(text) => {
            if let Some(detail) = check_expression(text, false) {
                violations.push(violation(
                    EXPRESSION_SYNTAX,
                    format!("/nodes/{index}/{field}{pointer_suffix}"),
                    format!("node '{id}' has a malformed expression: {detail}"),
                ));
            }
        }
        Value::Object(map) => {
            for (key, nested) in map {
                check_expression_tree(
                    id,
                    index,
                    field,
                    nested,
                    &format!("{pointer_suffix}/{}", escape_pointer(key)),
                    violations,
                );
            }
        }
        Value::Array(items) => {
            for (position, nested) in items.iter().enumerate() {
                check_expression_tree(
                    id,
                    index,
                    field,
                    nested,
                    &format!("{pointer_suffix}/{position}"),
                    violations,
                );
            }
        }
        _ => {}
    }
}

/// The bounded syntactic pre-check: balanced `{{`/`}}` and `{%`/`%}`, a
/// non-blank designated bare expression, and no `__` token inside a template
/// body or a bare expression. Full Jinja2 parsing is the worker's job.
fn check_expression(text: &str, bare: bool) -> Option<&'static str> {
    if text.matches("{{").count() != text.matches("}}").count() {
        return Some("unbalanced '{{' and '}}' delimiters");
    }
    if text.matches("{%").count() != text.matches("%}").count() {
        return Some("unbalanced '{%' and '%}' delimiters");
    }
    if bare && text.trim().is_empty() {
        return Some("expression must not be blank");
    }
    if bare && ["{{", "}}", "{%", "%}"].iter().any(|delimiter| text.contains(delimiter)) {
        return Some("edge guards must be bare expressions without template delimiters");
    }
    if has_forbidden_token(text, bare) {
        return Some("forbidden token '__' in expression");
    }
    None
}

fn has_forbidden_token(text: &str, bare: bool) -> bool {
    if bare {
        return text.contains("__");
    }
    for (open, close) in [("{{", "}}"), ("{%", "%}")] {
        let mut rest = text;
        while let Some(start) = rest.find(open) {
            let after = &rest[start + open.len()..];
            let Some(end) = after.find(close) else { break };
            if after[..end].contains("__") {
                return true;
            }
            rest = &after[end + close.len()..];
        }
    }
    false
}

/// Checks an action node's inputs against the action's `inputs_schema`: a
/// property marked secret (`writeOnly`, `format: password` or
/// `format: urm-secret-ref`, after resolving a local `$ref`) may only be a
/// template reference or an existing secret name, never a plain literal.
fn check_secret_inputs(
    id: &str,
    index: usize,
    schema: &Value,
    inputs: Option<&Value>,
    catalog: &ActionCatalog,
    violations: &mut Vec<Violation>,
) {
    let Some(inputs) = inputs.and_then(Value::as_object) else {
        return;
    };
    for (field, value) in inputs {
        if !is_secret_property(schema, field) {
            continue;
        }
        let allowed = value
            .as_str()
            .is_some_and(|text| text.contains("{{") || catalog.secret_names.contains(text));
        if !allowed {
            violations.push(violation(
                SECRET_LITERAL,
                format!("/nodes/{index}/inputs/{}", escape_pointer(field)),
                format!("node '{id}': field '{field}' is a secret reference; a plain literal is not allowed"),
            ));
        }
    }
    let whole = Value::Object(inputs.clone());
    if has_dynamic_input_key(&whole) {
        violations.push(violation(
            SECRET_LITERAL,
            format!("/nodes/{index}/inputs"),
            format!("node '{id}': input keys must be literal"),
        ));
    }
    let mut leaves = Vec::new();
    input_leaves(&whole, &mut Vec::new(), &mut leaves);
    for (path, value) in leaves {
        let Ok(property) = binding_input_property(schema, &path, &whole) else { continue };
        let property = resolve_ref(schema, property);
        if !(path.len() == 1 && path[0] == RESERVED_SOURCE_INPUT)
            && is_expression_value(value)
            && object_binding_schema(schema, property)
        {
            violations.push(violation(
                INPUT_TYPE,
                format!(
                    "/nodes/{index}/inputs/{}",
                    path.iter().map(|part| escape_pointer(part)).collect::<Vec<_>>().join("/")
                ),
                format!("node '{id}': object inputs require literal keys"),
            ));
        }
        if path.len() == 1 {
            continue;
        }
        if property.get("format").and_then(Value::as_str) != Some("urm-secret-ref") {
            continue;
        }
        let direct = value.as_str().is_some_and(|text| {
            if expressions::step_references(text, false).is_ok_and(|references| {
                references.direct.is_some_and(|path| path.len() >= 3 && path[1] == "output")
            }) {
                return true;
            }
            let trimmed = text.trim();
            trimmed.strip_prefix("{{").and_then(|text| text.strip_suffix("}}")).is_some_and(
                |expression| {
                    let expression = expression.trim();
                    expression.starts_with("form.")
                        && expression.split('.').all(|part| {
                            !part.is_empty()
                                && part.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                        })
                },
            )
        });
        if !direct {
            violations.push(violation(
                SECRET_LITERAL,
                format!(
                    "/nodes/{index}/inputs/{}",
                    path.iter().map(|part| escape_pointer(part)).collect::<Vec<_>>().join("/")
                ),
                format!("node '{id}': secret references require a direct binding"),
            ));
        }
    }
}

fn has_dynamic_input_key(value: &Value) -> bool {
    match value {
        Value::Object(fields) => fields.iter().any(|(key, child)| {
            key.contains("{{") || key.contains("{%") || has_dynamic_input_key(child)
        }),
        Value::Array(items) => items.iter().any(has_dynamic_input_key),
        _ => false,
    }
}

fn input_leaves<'a>(
    value: &'a Value,
    path: &mut Vec<String>,
    output: &mut Vec<(Vec<String>, &'a Value)>,
) {
    if let Value::Object(fields) = value
        && !fields.is_empty()
    {
        for (name, child) in fields {
            path.push(name.clone());
            input_leaves(child, path, output);
            path.pop();
        }
    } else {
        output.push((path.clone(), value));
    }
}

/// Every run variable a body's secret-marked action inputs can consume, given
/// `catalog`'s action schemas (URM-103, URM-128), or `Err` when that cannot be
/// decided. [`crate::template_runs::reference_secret_variables`] replaces
/// exactly these run variables with a stored transport reference before the
/// request is persisted (`template_run_request.variables`) or enqueued for
/// Temporal; every acceptance boundary (the run form,
/// [`crate::template_runs::prepare_run`], `reference_secret_variables`) refuses
/// an `Err` body rather than persist a secret unsubstituted.
///
/// A secret-marked input reads a run variable either directly
/// (`{{ form.<name> }}`) or through a `set` node's `vars` (`{{ vars.<name> }}`,
/// assigned from a `form` value). A `vars.<name>` no `set` assigns is an
/// install/runtime variable, not a form alias, and is refused as secret input
/// provenance. The walk follows assigned `set` values
/// transitively and, when either namespace is
/// used in a form it cannot reduce to a flat `<namespace>.<name>` — a subscript,
/// a call, a dotted path beyond the name, or the bare namespace — returns `Err`
/// instead of a partial set: a partial set would leave a secret unsubstituted and
/// its plaintext persisted (URM-128).
///
/// The caller must have checked [`missing_actions`] against this exact
/// `catalog` first: an action this walk cannot find in `catalog.actions` is
/// silently skipped below, so a body whose action is missing from
/// `plugin_manifest` must never reach this function, or a secret-marked input
/// on that action would go unsubstituted and its plaintext would be persisted
/// (URM-103, MAJOR finding; closed by
/// `template_runs::reference_secret_variables` refusing a body
/// [`missing_actions`] names before it calls this walk).
///
/// Walks the raw `body["nodes"]` directly rather than [`GraphPlan`]'s
/// resolved `action_nodes`, which discard `inputs`: the caller here has
/// already validated `body` as a graph (or is about to), so this is a
/// best-effort second pass over the same JSON, not a validator of its own.
pub(crate) fn secret_form_variables(
    body: &Value,
    catalog: &ActionCatalog,
) -> Result<BTreeSet<String>, ()> {
    let Some(nodes) = body.get("nodes").and_then(Value::as_array) else {
        return Ok(BTreeSet::new());
    };
    let defined = set_variables(body);
    let mut references = RunVariableReferences::default();
    collect_action_secret_references(nodes, catalog, &mut references);
    let (names, undecided) = resolve_run_variable_names(&defined, &references);
    if undecided { Err(()) } else { Ok(names) }
}

/// Publication and intake share the same declared-input and secret-flow gate.
/// Secrets may only be passed directly to a secret action input: expressions,
/// concatenation, set aliases and trace-bearing non-action nodes are refused.
pub(crate) fn validate_launch_form_flows(
    body: &Value,
    schema: &Value,
    catalog: &ActionCatalog,
) -> Result<(), String> {
    crate::form_schema::validate_form_schema(schema)
        .map_err(|_| "launch form schema is unavailable".to_owned())?;
    if subflow_form_variables(body).is_err() {
        return Err("subflow launch references cannot be classified".to_owned());
    }
    let properties = schema["properties"].as_object().expect("validated properties");
    let secrets = crate::form_schema::secret_fields(schema);
    let references = launch_references(body, &secrets)?;
    check_declared_launch_references(references, properties)?;
    let consumed = secret_form_variables(body, catalog)
        .map_err(|()| UNCLASSIFIABLE_FORM_MESSAGE.to_owned())?;
    for name in consumed {
        if !secrets.contains(&name) {
            return Err(format!(
                "field '{name}' flows to a secret action input but is not declared secret"
            ));
        }
    }
    if let Some(nodes) = body.get("nodes").and_then(Value::as_array) {
        for (index, node) in nodes.iter().enumerate() {
            check_launch_node_secret_uses(node, index, &secrets, catalog)?;
        }
    }
    Ok(())
}

/// Collect executable reads, checking edge secret uses before declaration
/// errors, just as at the publication and intake boundary.
fn launch_references(
    body: &Value,
    secrets: &BTreeSet<String>,
) -> Result<RunVariableReferences, String> {
    let mut references = RunVariableReferences::default();
    for node in body.get("nodes").and_then(Value::as_array).into_iter().flatten() {
        for key in ["inputs", "values", "until", "assignees", "prefill", "checks"] {
            if let Some(value) = node.get(key) {
                collect_launch_references(value, false, &mut references);
            }
        }
        for check in node["checks"].as_array().into_iter().flatten() {
            collect_launch_references(&check["when"], true, &mut references);
        }
    }
    for edge in body.get("edges").and_then(Value::as_array).into_iter().flatten() {
        if let Some(value) = edge.get("when") {
            collect_launch_references(value, true, &mut references);
            check_launch_secret_use(value, secrets, false, true)?;
        }
    }
    Ok(references)
}

/// Only `form.<name>` reads are launch-form declarations. An unassigned
/// `vars.<name>` is an install/runtime variable: it is not an alias for a
/// launch field, so it must not be required in the launch schema. Form reads
/// carried through `set` assignments are still collected from the assignment
/// expression itself, which keeps declared/secret checks on the real source.
fn check_declared_launch_references(
    references: RunVariableReferences,
    properties: &serde_json::Map<String, Value>,
) -> Result<(), String> {
    if references.undecided {
        return Err(UNCLASSIFIABLE_FORM_MESSAGE.to_owned());
    }
    for name in references.form {
        if !properties.contains_key(&name) {
            return Err(format!("graph references undeclared launch form field '{name}'"));
        }
    }
    Ok(())
}

fn check_launch_node_secret_uses(
    node: &Value,
    index: usize,
    secrets: &BTreeSet<String>,
    catalog: &ActionCatalog,
) -> Result<(), String> {
    let action_schema = if node["type"] == "action" {
        node["action"]
            .as_str()
            .and_then(|name| catalog.actions.get(name))
            .map(|schemas| &schemas.inputs)
    } else {
        None
    };
    // A frozen graph can outlive credential deletion or contain an older
    // payload literal. Intake must enforce the same credential gate as saving.
    if let Some(schema) = action_schema {
        let mut violations = Vec::new();
        check_secret_inputs(
            node["id"].as_str().unwrap_or_default(),
            index,
            schema,
            node.get("inputs"),
            catalog,
            &mut violations,
        );
        if !violations.is_empty() {
            return Err(violations_message(&violations));
        }
    }
    for (key, value) in node.as_object().into_iter().flatten() {
        if !matches!(
            key.as_str(),
            "inputs" | "values" | "until" | "assignees" | "prefill" | "checks"
        ) {
            continue;
        }
        if key == "inputs" && value.is_object() {
            let mut leaves = Vec::new();
            input_leaves(value, &mut Vec::new(), &mut leaves);
            for (path, input) in leaves {
                let secret_input = action_schema
                    .and_then(|schema| {
                        binding_input_property(schema, &path, value)
                            .ok()
                            .and_then(|property| schema_secrecy(schema, property, 0))
                    })
                    .unwrap_or(false);
                check_launch_secret_use(input, secrets, secret_input, false)?;
            }
        } else {
            check_launch_secret_use(value, secrets, false, false)?;
        }
    }
    for check in node["checks"].as_array().into_iter().flatten() {
        check_launch_secret_use(&check["when"], secrets, false, true)?;
    }
    Ok(())
}

fn check_launch_secret_use(
    value: &Value,
    secrets: &BTreeSet<String>,
    secret_input: bool,
    bare: bool,
) -> Result<(), String> {
    if contains_secret_transport_reference(value) {
        return Err(
            "graph literals must not contain API-minted secret transport references".to_owned()
        );
    }
    let mut references = RunVariableReferences::default();
    collect_launch_references(value, bare, &mut references);
    // Only a form read can be a launch secret; an unassigned `vars` name is an
    // install/runtime variable even when it shares a name with a form field.
    for name in &references.form {
        if !secrets.contains(name) {
            continue;
        }
        let direct = value.as_str().is_some_and(|text| {
            text.trim()
                .strip_prefix("{{")
                .and_then(|text| text.strip_suffix("}}"))
                .is_some_and(|expr| expr.trim() == format!("form.{name}"))
        });
        if !(secret_input && direct) {
            return Err(format!(
                "secret field '{name}' may only be a direct form reference in a secret action input"
            ));
        }
    }
    Ok(())
}

/// The single action/form output binding gate, also when no late forms exist.
pub(crate) fn validate_graph_outputs(body: &Value) -> Result<(), String> {
    let outputs = body.get("outputs").cloned().unwrap_or_else(|| json!({}));
    let values = outputs.as_object().ok_or("outputs must be an object")?;
    let Some(schema) = body.get("outputs_schema") else {
        return if values.is_empty() {
            Ok(())
        } else {
            Err("nonempty outputs require outputs_schema".into())
        };
    };
    crate::form_schema::validate_form_schema(schema).map_err(|_| "invalid outputs_schema")?;
    if !crate::form_schema::secret_fields(schema).is_empty() {
        return Err("secret outputs are unsupported".into());
    }
    let properties = schema["properties"].as_object().ok_or("invalid outputs properties")?;
    for (field, value) in values {
        let property = properties.get(field).ok_or("undeclared output")?;
        if !is_expression_value(value) {
            let sparse = json!({"type":"object", "title":"Output", "additionalProperties":false, "properties":{field:property}, "required":[]});
            crate::form_schema::validate_inputs(
                &sparse,
                &json!({field:value}),
                crate::form_schema::InputPolicy::Public,
            )?;
        }
    }
    for required in schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if !values.contains_key(required) {
            return Err(format!("required output '{required}' is missing"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod subflow_contract_tests {
    use super::validate_graph_outputs;
    use serde_json::json;

    #[test]
    fn outputs_require_matching_nonsecret_schema() {
        let schema = json!({"type":"object","title":"Outputs","additionalProperties":false,
            "properties":{"count":{"type":"integer","title":"Count"}},"required":["count"]});
        assert!(
            validate_graph_outputs(&json!({"outputs":{"count":2},"outputs_schema":schema})).is_ok()
        );
        assert!(validate_graph_outputs(&json!({"outputs":{"count":2}})).is_err());
        assert!(
            validate_graph_outputs(&json!({"outputs":{"count":"wrong"},"outputs_schema":schema}))
                .is_err()
        );
        assert!(validate_graph_outputs(&json!({"outputs":{},"outputs_schema":schema})).is_err());
    }
}

pub(crate) fn validate_subflow_bindings(
    body: &Value,
    forms: &BTreeMap<String, Value>,
    catalog: &ActionCatalog,
    pins: &Value,
    launch: &Value,
) -> Result<(), String> {
    validate_graph_outputs(body)?;
    for (field, value) in body["outputs"].as_object().into_iter().flatten() {
        validate_boundary_launch_binding(value, &body["outputs_schema"], field, launch)?;
    }
    let mut transformed = body.clone();
    let mut catalog = catalog.clone();
    for node in transformed["nodes"].as_array_mut().into_iter().flatten() {
        if node["type"] != "subflow" {
            continue;
        }
        let id = node["id"].as_str().ok_or("missing subflow id")?.to_owned();
        let pin = pins.get(&id).ok_or("missing frozen subflow")?;
        let inputs = pin.get("inputs_schema").ok_or("missing child inputs")?;
        let empty = serde_json::Map::new();
        let values = match node.get("inputs") {
            Some(value) => value.as_object().ok_or("subflow inputs must be an object")?,
            None => &empty,
        };
        let properties = inputs["properties"].as_object().ok_or("invalid child inputs")?;
        for (field, value) in values {
            let property = properties.get(field).ok_or("undeclared child input")?;
            validate_boundary_launch_binding(value, inputs, field, launch)?;
            if !is_expression_value(value) {
                let sparse = json!({"type":"object", "title":"Input", "additionalProperties":false, "properties":{field:property}, "required":[]});
                crate::form_schema::validate_inputs(
                    &sparse,
                    &json!({field:value}),
                    crate::form_schema::InputPolicy::Public,
                )?;
            }
        }
        for required in
            inputs["required"].as_array().into_iter().flatten().filter_map(Value::as_str)
        {
            if !values.contains_key(required) && properties[required].get("default").is_none() {
                return Err(format!("required child input '{required}' is missing"));
            }
        }
        let synthetic = format!("__subflow_{id}");
        catalog.actions.insert(
            synthetic.clone(),
            ActionSchemas { inputs: inputs.clone(), outputs: pin["outputs_schema"].clone() },
        );
        node["type"] = json!("action");
        node["action"] = json!(synthetic);
    }
    validate_output_bindings(&transformed, forms, &catalog)
        .map_err(|violations| violations_message(&violations))
}

fn validate_boundary_launch_binding(
    value: &Value,
    destination: &Value,
    field: &str,
    launch: &Value,
) -> Result<(), String> {
    let mut references = RunVariableReferences::default();
    collect_launch_references(value, false, &mut references);
    if references.undecided {
        return Err("unclassifiable boundary expression".into());
    }
    let secrets = crate::form_schema::secret_fields(launch);
    if references.form.iter().any(|name| launch["properties"].get(name).is_none()) {
        return Err("boundary expression references an undeclared launch field".into());
    }
    if references.form.iter().any(|name| secrets.contains(name)) {
        return Err("secret values cannot cross subflow or output boundaries".into());
    }
    if references.form.is_empty() {
        return Ok(());
    }
    let text = value.as_str().ok_or("invalid boundary binding")?.trim();
    let payload = text.strip_prefix("{{").and_then(|s| s.strip_suffix("}}"));
    if let Some(payload) = payload {
        if references.form.len() == 1
            && payload.trim()
                == format!("form.{}", references.form.iter().next().expect("one form reference"))
        {
            let source =
                &launch["properties"][references.form.iter().next().expect("one form reference")];
            let target = &destination["properties"][field];
            let source =
                binding_type(launch, source, 0).ok_or("unsupported launch binding type")?;
            let target =
                binding_type(destination, target, 0).ok_or("unsupported boundary binding type")?;
            return check_binding_type_compatibility(&source, &target);
        }
        return Err(
            "computed native launch bindings are not supported at subflow boundaries".into()
        );
    }
    let target = binding_type(destination, &destination["properties"][field], 0)
        .ok_or("unsupported boundary binding type")?;
    check_binding_type_compatibility(
        &BindingType { kinds: BTreeSet::from(["string".into()]), items: BTreeSet::new() },
        &target,
    )
}

pub(crate) fn validate_output_bindings(
    body: &Value,
    forms: &BTreeMap<String, Value>,
    catalog: &ActionCatalog,
) -> Result<(), Vec<Violation>> {
    validate_output_bindings_phase(body, forms, catalog, false)
}

/// Drafts do not yet have frozen child output schemas. All other bindings,
/// including known secret outputs targeting a child input, remain checked.
pub(crate) fn validate_draft_output_bindings(
    body: &Value,
    forms: &BTreeMap<String, Value>,
    catalog: &ActionCatalog,
) -> Result<(), Vec<Violation>> {
    validate_output_bindings_phase(body, forms, catalog, true)
}

fn validate_output_bindings_phase(
    body: &Value,
    forms: &BTreeMap<String, Value>,
    catalog: &ActionCatalog,
    defer_child_outputs: bool,
) -> Result<(), Vec<Violation>> {
    let sites = binding_sites(body)?;
    let mut violations = Vec::new();
    check_form_bindings(body, forms, catalog, &mut violations);
    for site in sites {
        if let Err(message) = check_output_site(body, forms, catalog, &site, defer_child_outputs) {
            violations.push(violation(STEPS_REFERENCE, site.pointer, message));
        }
    }
    if violations.is_empty() { Ok(()) } else { Err(violations) }
}

struct BindingType {
    kinds: BTreeSet<String>,
    items: BTreeSet<String>,
}

fn form_binding_destination(
    site: &BindingSite<'_>,
    forms: &BTreeMap<String, Value>,
    catalog: &ActionCatalog,
) -> Result<Option<(BindingType, bool)>, String> {
    let Some(node) = site.node.filter(|node| node["type"] == "form") else { return Ok(None) };
    let suffix = &site.pointer_suffix;
    let (root, fields) = if let Some(field) = suffix.strip_prefix("/prefill/") {
        (
            forms
                .get(node["id"].as_str().unwrap_or_default())
                .ok_or("form has no pinned schema")?,
            vec![unescape_pointer(field)],
        )
    } else if let Some(rest) = suffix.strip_prefix("/checks/") {
        let Some((ordinal, fields)) = rest.split_once("/inputs/") else { return Ok(None) };
        let check = &node["checks"][ordinal.parse::<usize>().map_err(|_| "invalid check index")?];
        let root = &catalog
            .actions
            .get(check["action"].as_str().unwrap_or_default())
            .ok_or("check has no pinned input schema")?
            .inputs;
        let fields = fields.split('/').map(unescape_pointer).collect();
        (root, fields)
    } else {
        return Ok(None);
    };
    if fields == [RESERVED_SOURCE_INPUT] && suffix.starts_with("/checks/") {
        return Ok(Some((
            BindingType { kinds: BTreeSet::from(["string".into()]), items: BTreeSet::new() },
            false,
        )));
    }
    let property = binding_property(root, &fields, false, false)?;
    let secret =
        schema_secrecy(root, property, 0).ok_or("unclassified form binding destination")?;
    if suffix.starts_with("/prefill/") && secret {
        return Err("prefill cannot target secret fields".into());
    }
    Ok(Some((binding_type(root, property, 0).ok_or("unsupported form binding type")?, secret)))
}

fn binding_input_property<'a>(
    root: &'a Value,
    fields: &[String],
    input: &Value,
) -> Result<&'a Value, String> {
    let mut property = root;
    let mut value = input;
    for field in fields {
        if field.contains("{{") || field.contains("{%") {
            return Err("binding keys must be literal".to_owned());
        }
        let resolved = resolve_ref(root, property);
        if secret_marker(property) || secret_marker(resolved) {
            return Err("binding path cannot traverse secret or unclassified objects".to_owned());
        }
        let mut clean = resolved.clone();
        if let Some(object) = clean.as_object_mut() {
            object.remove("patternProperties");
        }
        if schema_secrecy(root, &clean, 0) != Some(false) {
            return Err("binding path cannot traverse secret or unclassified objects".to_owned());
        }
        let object = if resolved.get("patternProperties").is_some() {
            resolved
        } else {
            schema_for_value(root, property, value).ok_or("unclassified binding object")?
        };
        if schema_kind(object) == Some("array") {
            let index = field.parse::<usize>().map_err(|_| "invalid binding array index")?;
            let values = value.as_array().ok_or("binding array must be literal")?;
            let items = object.get("items").ok_or("binding array has no item schema")?;
            if index.to_string() != *field
                || index >= values.len()
                || object.get("prefixItems").is_some()
                || ["anyOf", "oneOf", "allOf"].iter().any(|key| object.get(key).is_some())
                || schema_kind(items) != Some("string")
                || ["anyOf", "oneOf", "allOf"].iter().any(|key| items.get(key).is_some())
                || schema_secrecy(root, items, 0) != Some(false)
            {
                return Err("binding path requires a literal homogeneous string array".to_owned());
            }
            property = items;
            value = &values[index];
            continue;
        }
        if schema_kind(object) != Some("object")
            || object.get("oneOf").is_some()
            || object.get("anyOf").is_some()
        {
            return Err("binding path requires a literal tagged object".to_owned());
        }
        let explicit = object.get("properties").and_then(|properties| properties.get(field));
        let mut pattern_match = None;
        if let Some(patterns) = object.get("patternProperties") {
            let patterns = patterns.as_object().ok_or("invalid property patterns")?;
            if field.len() > 2048 {
                return Err("binding key too long".to_owned());
            }
            for (pattern, candidate) in patterns {
                let filter = json!({"type":"string", "pattern":pattern});
                let validator =
                    jsonschema::options().build(&filter).map_err(|_| "invalid property pattern")?;
                if validator.is_valid(&Value::String(field.clone())) {
                    if pattern_match.is_some() || explicit.is_some() {
                        return Err("ambiguous binding property".to_owned());
                    }
                    pattern_match = Some(candidate);
                }
            }
        }
        if let Some(names) = object.get("propertyNames") {
            let validator =
                jsonschema::options().build(names).map_err(|_| "invalid property names")?;
            if !validator.is_valid(&Value::String(field.clone())) {
                return Err("invalid binding key".to_owned());
            }
        }
        property = pattern_match
            .or(explicit)
            .or_else(|| object.get("additionalProperties").filter(|schema| schema.is_object()))
            .ok_or("binding references an undeclared field")?;
        value = value.get(field).unwrap_or(&Value::Null);
    }
    Ok(property)
}

fn check_prefill_literals(
    node: &Value,
    index: usize,
    schema: Option<&Value>,
    violations: &mut Vec<Violation>,
) {
    for (field, value) in node["prefill"].as_object().into_iter().flatten() {
        let pointer = format!("/nodes/{index}/prefill/{}", escape_pointer(field));
        let Some(property) = schema.and_then(|schema| schema["properties"].get(field)) else {
            violations.push(violation(
                FORM_DEFINITION,
                pointer,
                "prefill references an undeclared field",
            ));
            continue;
        };
        let root = schema.expect("property requires schema");
        if schema_secrecy(root, property, 0) != Some(false)
            || contains_secret_transport_reference(value)
        {
            violations.push(violation(FORM_DEFINITION, pointer, "prefill must be nonsecret"));
            continue;
        }
        if !is_expression_value(value) {
            let mut property = property.clone();
            property.as_object_mut().expect("validated field").remove("x-urm-visible-if");
            let sparse = json!({"type":"object", "title":"Prefill", "properties":{field:property}, "required":[], "additionalProperties":false});
            if crate::form_schema::validate_inputs(
                &sparse,
                &json!({field:value}),
                crate::form_schema::InputPolicy::Public,
            )
            .is_err()
            {
                violations.push(violation(
                    INPUT_TYPE,
                    pointer,
                    "prefill literal does not fit the declared field",
                ));
            }
        }
    }
}

fn check_form_bindings(
    body: &Value,
    forms: &BTreeMap<String, Value>,
    catalog: &ActionCatalog,
    violations: &mut Vec<Violation>,
) {
    for (index, node) in body["nodes"].as_array().into_iter().flatten().enumerate() {
        let schema = forms.get(node["id"].as_str().unwrap_or_default());
        if node["type"] == "form"
            && let Some(object) = node.as_object()
        {
            check_form_extensions(
                node["id"].as_str().unwrap_or_default(),
                index,
                object,
                Some(catalog),
                violations,
            );
        }
        check_prefill_literals(node, index, schema, violations);
        let mut strings = Vec::new();
        collect_strings(node, "", &mut strings);
        for (text, suffix) in strings {
            let bare = node["type"] == "form"
                && suffix.starts_with("/checks/")
                && suffix.ends_with("/when");
            let result = check_answer_site(&text, bare, node, &suffix, forms, catalog);
            if let Err(message) = result {
                violations.push(violation(
                    FORM_DEFINITION,
                    format!("/nodes/{index}{suffix}"),
                    message,
                ));
            }
        }
    }
    check_answer_scope_outside_nodes(body, violations);
}

fn check_answer_scope_outside_nodes(body: &Value, violations: &mut Vec<Violation>) {
    for (index, edge) in body["edges"].as_array().into_iter().flatten().enumerate() {
        if let Some(text) = edge["when"].as_str()
            && !expressions::answer_references(text, true).is_ok_and(|reads| reads.paths.is_empty())
        {
            violations.push(violation(
                FORM_DEFINITION,
                format!("/edges/{index}/when"),
                "answer is scoped to form checks",
            ));
        }
    }
    for (key, value) in body
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| !matches!(key.as_str(), "nodes" | "edges"))
    {
        let mut strings = Vec::new();
        collect_strings(value, &format!("/{}", escape_pointer(key)), &mut strings);
        for (text, pointer) in strings {
            if !expressions::answer_references(&text, false)
                .is_ok_and(|reads| reads.paths.is_empty())
            {
                violations.push(violation(
                    FORM_DEFINITION,
                    pointer,
                    "answer is scoped to form checks",
                ));
            }
        }
    }
}

fn check_answer_site(
    text: &str,
    bare: bool,
    node: &Value,
    suffix: &str,
    forms: &BTreeMap<String, Value>,
    catalog: &ActionCatalog,
) -> Result<(), String> {
    let reads = expressions::answer_references(text, bare).map_err(str::to_owned)?;
    if reads.paths.is_empty() {
        return Ok(());
    }
    if node["type"] != "form"
        || !suffix.starts_with("/checks/")
        || !(suffix.contains("/inputs/") || bare)
    {
        return Err("answer is scoped to form checks".into());
    }
    let root = forms
        .get(node["id"].as_str().unwrap_or_default())
        .ok_or("answer requires a pinned form schema")?;
    let site = BindingSite {
        pointer: String::new(),
        pointer_suffix: suffix.to_owned(),
        node: Some(node),
        references: reads,
    };
    let expected = form_binding_destination(&site, forms, catalog)?;
    for field in &site.references.paths {
        let property = binding_property(root, field, true, true)?;
        if schema_secrecy(root, property, 0) != Some(false) {
            return Err("answer checks cannot consume secret fields".into());
        }
        let proof = binding_type(root, property, 0).ok_or("unsupported answer field type")?;
        check_binding_shape(&site, field, &proof, false, expected.as_ref())?;
    }
    Ok(())
}

fn binding_destination(
    site: &BindingSite<'_>,
    catalog: &ActionCatalog,
) -> Result<Option<(BindingType, bool)>, String> {
    let Some(node) = site
        .node
        .filter(|node| node["type"] == "action")
        .filter(|_| site.pointer_suffix.starts_with("/inputs/"))
    else {
        return Ok(None);
    };
    let root = &catalog
        .actions
        .get(node["action"].as_str().unwrap_or_default())
        .ok_or("action destination has no frozen schema")?
        .inputs;
    let fields: Vec<_> =
        site.pointer_suffix["/inputs/".len()..].split('/').map(unescape_pointer).collect();
    if fields == [RESERVED_SOURCE_INPUT] {
        return Ok(Some((
            BindingType { kinds: BTreeSet::from(["string".to_owned()]), items: BTreeSet::new() },
            false,
        )));
    }
    let property = binding_input_property(root, &fields, &node["inputs"])?;
    let secret = schema_secrecy(root, property, 0)
        .ok_or("action destination has no supported classification")?;
    Ok(Some((
        binding_type(root, property, 0)
            .ok_or("action destination must be a supported scalar or string list")?,
        secret,
    )))
}

fn check_output_site(
    body: &Value,
    forms: &BTreeMap<String, Value>,
    catalog: &ActionCatalog,
    site: &BindingSite<'_>,
    defer_child_outputs: bool,
) -> Result<(), String> {
    let expected = if let Some(field) = site.pointer.strip_prefix("/outputs/") {
        let root = &body["outputs_schema"];
        let property = binding_property(root, &[unescape_pointer(field)], false, false)?;
        Some((binding_type(root, property, 0).ok_or("unsupported output type")?, false))
    } else {
        form_binding_destination(site, forms, catalog)?.or(binding_destination(site, catalog)?)
    };
    for path in &site.references.paths {
        let producer = body["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|node| node["id"].as_str() == Some(path[0].as_str()))
            .ok_or("unknown output producer")?;
        if defer_child_outputs && producer["type"] == "subflow" {
            continue;
        }
        let form = forms.get(&path[0]);
        let root = if let Some(form) = form {
            form
        } else {
            &catalog
                .actions
                .get(producer["action"].as_str().unwrap_or_default())
                .ok_or("producer has no frozen output schema")?
                .outputs
        };
        let fields = &path[2..];
        if form.is_some() && fields.len() != 1 {
            return Err("late form outputs are flat fields".to_owned());
        }
        if form.is_none() && fields.iter().any(|name| name.ends_with("_ref")) {
            return Err("dropped reference fields are not action outputs".to_owned());
        }
        let property = binding_property(root, fields, true, form.is_some())?;
        let secret = schema_secrecy(root, property, 0)
            .ok_or("output has no supported runtime classification")?
            || (form.is_none() && fields.iter().any(|name| secret_field_name(name)));
        let proof = binding_type(root, property, 0)
            .ok_or("output must be a supported scalar or string list")?;
        if secret && proof.kinds != BTreeSet::from(["string".to_owned()]) {
            return Err("only secret string outputs have a native binding".to_owned());
        }
        check_binding_shape(site, path, &proof, secret, expected.as_ref())?;
    }
    Ok(())
}

fn check_binding_type_compatibility(
    actual: &BindingType,
    expected: &BindingType,
) -> Result<(), String> {
    if actual.items != expected.items
        || !actual.kinds.iter().all(|kind| {
            expected.kinds.contains(kind) || kind == "integer" && expected.kinds.contains("number")
        })
    {
        return Err("output type does not fit the action input type".to_owned());
    }
    Ok(())
}

fn check_binding_shape(
    site: &BindingSite<'_>,
    path: &[String],
    source: &BindingType,
    secret: bool,
    expected: Option<&(BindingType, bool)>,
) -> Result<(), String> {
    let direct = site.references.direct.as_deref() == Some(path);
    let secret_target = expected.is_some_and(|(_, secret)| *secret);
    if secret && !(direct && secret_target) {
        return Err("secret outputs require direct classified secret action inputs".to_owned());
    }
    if secret_target && !secret {
        return Err("secret action inputs require classified secret outputs".to_owned());
    }
    if site.references.native && !direct {
        return Err("computed native step expressions are not supported".to_owned());
    }
    if !source.items.is_empty() && !direct {
        return Err("string list outputs require direct bindings".to_owned());
    }
    if let Some((expected_type, _)) = expected {
        let text =
            BindingType { kinds: BTreeSet::from(["string".to_owned()]), items: BTreeSet::new() };
        let actual = if direct { source } else { &text };
        check_binding_type_compatibility(actual, expected_type)?;
    }
    Ok(())
}

fn binding_property<'a>(
    root: &'a Value,
    fields: &[String],
    required: bool,
    form: bool,
) -> Result<&'a Value, String> {
    let mut property = root;
    for (index, field) in fields.iter().enumerate() {
        let object = binding_object(root, property)?;
        property = object
            .get("properties")
            .and_then(|properties| properties.get(field))
            .ok_or("binding references an undeclared field")?;
        let present = object["required"]
            .as_array()
            .is_some_and(|fields| fields.iter().any(|name| name.as_str() == Some(field)));
        let default = form && index == 0 && property.get("default").is_some();
        if required && !present && !default {
            return Err("output field is optional; a naked read requires presence".to_owned());
        }
        // A conditional field may be hidden by its controller, so neither
        // `required` nor a default promises a value on every path.
        if required && property.get("x-urm-visible-if").is_some() {
            return Err("output field is conditional; a naked read requires presence".to_owned());
        }
        if required && !form && index + 1 < fields.len() && secret_field_name(field) {
            return Err("output path cannot traverse a secret object".to_owned());
        }
    }
    Ok(property)
}

fn binding_object<'a>(root: &'a Value, property: &'a Value) -> Result<&'a Value, String> {
    if schema_secrecy(root, property, 0) != Some(false) {
        return Err("output path cannot traverse a secret or redacted object".to_owned());
    }
    let object =
        binding_schema(root, property).ok_or("output path requires a supported object schema")?;
    if schema_kind(object) != Some("object")
        || ["anyOf", "oneOf"].iter().any(|key| object.get(*key).is_some())
    {
        return Err("output path requires supported non-null objects".to_owned());
    }
    Ok(object)
}

fn binding_type(root: &Value, property: &Value, depth: usize) -> Option<BindingType> {
    if depth >= 8 || schema_secrecy(root, property, 0).is_none() {
        return None;
    }
    let depth = depth.checked_add(reference_chain(root, property).len() - 1)?;
    if depth >= 8 {
        return None;
    }
    let property = binding_schema(root, property)?;
    if property.get("$ref").is_some() || has_combined_type_applicators(property) {
        return None;
    }
    let kinds = scalar_input_types(root, property, depth);
    if kinds.is_empty() {
        return None;
    }
    let mut items = BTreeSet::new();
    if kinds == BTreeSet::from(["array".to_owned()]) {
        let schema = property.get("items")?;
        if schema_secrecy(root, schema, 0) != Some(false) {
            return None;
        }
        items = binding_type(root, schema, depth + 1)?.kinds;
        if items != BTreeSet::from(["string".to_owned()]) {
            return None;
        }
    } else if !kinds
        .iter()
        .all(|kind| matches!(kind.as_str(), "string" | "integer" | "number" | "boolean" | "null"))
    {
        return None;
    }
    Some(BindingType { kinds, items })
}

/// Inspect annotations through the canonical reference trace. The worker's
/// runtime redacts constrained reference wrappers instead of merging schemas.
fn binding_schema<'a>(root: &'a Value, property: &'a Value) -> Option<&'a Value> {
    let chain = reference_chain(root, property);
    if chain.len() > 8 {
        return None;
    }
    let terminal = *chain.last()?;
    for schema in &chain {
        if SCHEMA_UNSUPPORTED.iter().any(|key| schema.get(*key).is_some())
            || schema.get("writeOnly").is_some_and(|marker| !marker.is_boolean())
            || schema.get("$ref").is_some()
                && [
                    "const",
                    "enum",
                    "required",
                    "discriminator",
                    "anyOf",
                    "oneOf",
                    "properties",
                    "items",
                    "additionalProperties",
                ]
                .iter()
                .any(|key| schema.get(*key).is_some())
            || schema.get("$ref").is_some()
                && schema.get("type").is_some()
                && (schema_kind(schema).is_none() || schema_kind(schema) != schema_kind(terminal))
        {
            return None;
        }
    }
    (terminal.get("$ref").is_none()).then_some(terminal)
}

fn scalar_input_types(root: &Value, property: &Value, depth: usize) -> BTreeSet<String> {
    let depth = depth.saturating_add(reference_chain(root, property).len() - 1);
    if depth >= 8 || schema_secrecy(root, property, 0).is_none() {
        return BTreeSet::new();
    }
    let Some(property) = binding_schema(root, property) else { return BTreeSet::new() };
    // Combined applicators need intersection semantics; an unknown effective
    // type must not authorize a late binding.
    if has_combined_type_applicators(property) {
        return BTreeSet::new();
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(branches) = property[key].as_array() {
            let kinds = union_input_types(root, branches, depth);
            if property.get("type").is_some()
                && !kinds.iter().all(|kind| Some(kind.as_str()) == schema_kind(property))
            {
                return BTreeSet::new();
            }
            return kinds;
        }
    }
    if let Some(kind) = property["type"].as_str() {
        return BTreeSet::from([kind.to_owned()]);
    }
    BTreeSet::new()
}

fn has_combined_type_applicators(property: &Value) -> bool {
    property.get("allOf").is_some()
        || property.get("anyOf").is_some() && property.get("oneOf").is_some()
}

fn union_input_types(root: &Value, branches: &[Value], depth: usize) -> BTreeSet<String> {
    let mut kinds = BTreeSet::new();
    for branch in branches {
        let branch_kinds = scalar_input_types(root, branch, depth + 1);
        if branch_kinds.is_empty()
            || !branch_kinds.iter().all(|kind| {
                matches!(kind.as_str(), "string" | "number" | "integer" | "boolean" | "null")
            })
        {
            return BTreeSet::new();
        }
        kinds.extend(branch_kinds);
    }
    kinds
}

fn contains_secret_transport_reference(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains("secret://"),
        Value::Array(items) => items.iter().any(contains_secret_transport_reference),
        Value::Object(fields) => fields.values().any(contains_secret_transport_reference),
        _ => false,
    }
}

/// Only expression regions are executable; ordinary text containing the words
/// `form` or `vars` is not a namespace read. Conditions and edge guards are bare.
fn collect_launch_references(value: &Value, bare: bool, references: &mut RunVariableReferences) {
    match value {
        Value::String(text) if bare => collect_run_variable_references(text, references),
        Value::String(text) => {
            let mut rest = text.as_str();
            while let Some((offset, close)) = [("{{", "}}"), ("{%", "%}")]
                .into_iter()
                .filter_map(|(open, close)| rest.find(open).map(|offset| (offset, close)))
                .min_by_key(|(offset, _)| *offset)
            {
                let Some((expression, suffix)) = rest[offset + 2..].split_once(close) else {
                    references.undecided = true;
                    break;
                };
                collect_run_variable_references(expression, references);
                rest = suffix;
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_launch_references(item, false, references);
            }
        }
        Value::Object(fields) => {
            for item in fields.values() {
                collect_launch_references(item, false, references);
            }
        }
        _ => {}
    }
}

/// Collects the run-variable references every secret-marked `action` input in
/// `nodes` carries. The caller must have checked [`missing_actions`] against
/// this exact `catalog`: an action absent from `catalog.actions` is skipped.
fn collect_action_secret_references(
    nodes: &[Value],
    catalog: &ActionCatalog,
    references: &mut RunVariableReferences,
) {
    for node in nodes {
        collect_node_secret_references(node, catalog, references);
    }
}

/// Collects the run-variable references one node contributes: only an `action`
/// node whose action is in `catalog` and whose `inputs` is an object is walked.
fn collect_node_secret_references(
    node: &Value,
    catalog: &ActionCatalog,
    references: &mut RunVariableReferences,
) {
    let Some(object) = node.as_object() else { return };
    if object.get("type").and_then(Value::as_str) != Some("action") {
        return;
    }
    let Some(action_name) = object.get("action").and_then(Value::as_str) else { return };
    let Some(schema) = catalog.actions.get(action_name).map(|schemas| &schemas.inputs) else {
        return;
    };
    let Some(inputs) = object.get("inputs").filter(|inputs| inputs.is_object()) else { return };
    if schema_secrecy(schema, schema, 0) == Some(true) {
        if let Value::Object(fields) = inputs {
            for value in fields.values() {
                collect_input_secret_references(value, references);
            }
        }
        return;
    }
    let mut leaves = Vec::new();
    input_leaves(inputs, &mut Vec::new(), &mut leaves);
    for (path, value) in leaves {
        // A prefix preceding the leaf necessarily holds an object. Checking it
        // first prevents a malformed secret container from losing its marker.
        for depth in 1..=path.len() {
            if binding_input_property(schema, &path[..depth], inputs)
                .ok()
                .and_then(|property| schema_secrecy(schema, property, 0))
                == Some(true)
            {
                if depth == path.len() {
                    collect_input_secret_references(value, references);
                } else {
                    references.undecided = true;
                }
                break;
            }
        }
    }
}

/// Records the run-variable references one secret input carries. A secret input
/// is a single string by the save gate (`check_secret_inputs`). A body stored
/// out of band may still hold an object or array whose nested strings the
/// worker renders; the walk cannot substitute inside it, so it refuses the body
/// by marking the walk `undecided`.
fn collect_input_secret_references(value: &Value, references: &mut RunVariableReferences) {
    match value.as_str() {
        Some(text) => collect_run_variable_references(text, references),
        None => references.undecided = true,
    }
}

/// Resolves every run-variable reference reachable from the secret inputs to
/// the flat names to substitute, following `set` assignments transitively.
/// Returns the names and whether any reference stayed undecidable.
fn resolve_run_variable_names(
    defined: &BTreeMap<String, Vec<Value>>,
    references: &RunVariableReferences,
) -> (BTreeSet<String>, bool) {
    let mut names: BTreeSet<String> = references.form.iter().cloned().collect();
    // Only an assigned `vars.<name>` can carry a form value; an unassigned name
    // is an install/runtime variable and must not be classified as a launch
    // field. The closure follows assigned values back to their form reads.
    let assigned = |name: &&String| defined.contains_key(*name);
    names.extend(references.vars.iter().filter(|name| assigned(name)).cloned());
    let mut pending: Vec<String> =
        references.vars.iter().filter(|name| assigned(name)).cloned().collect();
    let mut resolved: BTreeSet<String> = BTreeSet::new();
    let mut undecided =
        references.undecided || references.vars.iter().any(|name| !defined.contains_key(name));
    while let Some(variable) = pending.pop() {
        if !resolved.insert(variable.clone()) {
            continue;
        }
        let Some(values) = defined.get(&variable) else { continue };
        let mut nested = RunVariableReferences::default();
        for value in values {
            collect_run_variable_references_in_value(value, &mut nested);
        }
        names.extend(nested.form.iter().cloned());
        names.extend(nested.vars.iter().filter(|name| assigned(name)).cloned());
        undecided |= nested.undecided || nested.vars.iter().any(|name| !defined.contains_key(name));
        pending.extend(nested.vars.iter().filter(|name| assigned(name)).cloned());
    }
    (names, undecided)
}

/// The run-variable references one expression carries: the flat names it reads
/// from the `form` and `vars` namespaces, and whether it touches either
/// namespace in a form this bounded scan cannot reduce to a flat name (URM-128).
#[derive(Default)]
struct RunVariableReferences {
    form: BTreeSet<String>,
    vars: BTreeSet<String>,
    undecided: bool,
}

/// The `set` node `values` expressions by variable name: every assignment a
/// walk must follow to reach a run variable read through `vars` (URM-128).
/// Several nodes may assign the same name on different branches; the walk
/// unions them rather than guess which branch runs.
fn set_variables(body: &Value) -> BTreeMap<String, Vec<Value>> {
    let mut defined: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let Some(nodes) = body.get("nodes").and_then(Value::as_array) else { return defined };
    for node in nodes {
        let Some(object) = node.as_object() else { continue };
        if object.get("type").and_then(Value::as_str) != Some("set") {
            continue;
        }
        let Some(values) = object.get("values").and_then(Value::as_object) else { continue };
        for (name, value) in values {
            defined.entry(name.clone()).or_default().push(value.clone());
        }
    }
    defined
}

/// Runs [`collect_run_variable_references`] over a `set` value at any depth: a
/// `values` entry may be a string, a list or an object, and a reference anywhere
/// in it feeds the assigned variable (URM-128).
fn collect_run_variable_references_in_value(value: &Value, references: &mut RunVariableReferences) {
    match value {
        Value::String(text) => collect_run_variable_references(text, references),
        Value::Array(items) => {
            for item in items {
                collect_run_variable_references_in_value(item, references);
            }
        }
        Value::Object(fields) => {
            for item in fields.values() {
                collect_run_variable_references_in_value(item, references);
            }
        }
        _ => {}
    }
}

/// Collects `form.<name>` and `vars.<name>` references from `text` — the two
/// namespaces a run variable can be read through. `steps` and `run` are not run
/// variables. A namespace access the scan cannot reduce to a flat
/// `<namespace>.<name>` (a subscript, a call, a dotted path beyond the name, or
/// the bare namespace) sets `undecided`: the walk then cannot name the run
/// variable to substitute, so the body is refused rather than persisted.
fn collect_run_variable_references(text: &str, references: &mut RunVariableReferences) {
    for namespace in ["form", "vars"] {
        let mut search_from = 0usize;
        while let Some(offset) = text.get(search_from..).and_then(|rest| rest.find(namespace)) {
            let start = search_from + offset;
            search_from = start + namespace.len();
            if is_run_variable_namespace(text, start) {
                record_run_variable_reference(
                    namespace,
                    &text[start + namespace.len()..],
                    references,
                );
            }
        }
    }
}

/// A namespace is a root identifier, not a longer name or a path member.
/// This also excludes `steps.form` and the property in `form.form`. UTF-8
/// continuation bytes cannot be ASCII identifier characters.
fn is_run_variable_namespace(text: &str, start: usize) -> bool {
    start == 0
        || !matches!(text.as_bytes()[start - 1], b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.')
}

/// Classifies the text after a `form`/`vars` namespace match: a flat
/// `<namespace>.<name>` records the name (a longer tail marks the walk
/// `undecided`), a subscript or bare namespace marks it `undecided`, and a
/// different identifier contributes nothing.
fn record_run_variable_reference(
    namespace: &str,
    rest: &str,
    references: &mut RunVariableReferences,
) {
    match rest.chars().next() {
        // A subscript (`form['x']`) and the namespace at the very end of the
        // text (a bare `{{ form }}`) are both undecided the same way: neither
        // names a flat run variable to substitute.
        Some('[') | None => references.undecided = true,
        Some('.') => {
            let Some((name, tail)) = flat_name(&rest[1..]) else {
                references.undecided = true;
                return;
            };
            let target =
                if namespace == "form" { &mut references.form } else { &mut references.vars };
            target.insert(name.to_owned());
            // `form.x.y`, `form.x[0]` and `form.x(...)` read more than the flat
            // run variable `x`; the walk cannot name what they read, so neither
            // can it substitute it.
            if tail.starts_with(['.', '[', '(']) {
                references.undecided = true;
            }
        }
        Some(next) if !(next.is_ascii_alphanumeric() || next == '_') => {
            // A bare namespace (`{{ form }}`, `{{ form | tojson }}`) names
            // every run variable at once.
            references.undecided = true;
        }
        // A longer identifier (`someform.x`) is a different name, not this
        // namespace; there is nothing to collect.
        Some(_) => {}
    }
}

/// The leading flat identifier of `rest` and what follows it, or `None` when
/// `rest` does not begin with an identifier (a numeric or empty name).
fn flat_name(rest: &str) -> Option<(&str, &str)> {
    let mut chars = rest.char_indices();
    let (_, first) = chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    let end = chars
        .find(|&(_, ch)| !(ch.is_ascii_alphanumeric() || ch == '_'))
        .map_or(rest.len(), |(index, _)| index);
    Some((&rest[..end], &rest[end..]))
}

/// The `form.<name>` references a `subflow` node's `inputs` carry. The worker
/// renders a subflow node's inputs and records them in the run trace, but the
/// child template version is never resolved and no action schema classifies
/// them, so [`secret_form_variables`] cannot mark a secret among them and the
/// rendered value would be persisted plainly (URM-103). The run form and every
/// run boundary refuse a body this set is non-empty for, until subflow input
/// classification exists.
///
/// # Errors
///
/// Returns `Err(())` for a reference with a dotted
/// path beyond the flat name.
pub(crate) fn subflow_form_variables(body: &Value) -> Result<BTreeSet<String>, ()> {
    let mut names = BTreeSet::new();
    let Some(nodes) = body.get("nodes").and_then(Value::as_array) else {
        return Ok(names);
    };
    for node in nodes {
        let Some(object) = node.as_object() else { continue };
        if object.get("type").and_then(Value::as_str) != Some("subflow") {
            continue;
        }
        if let Some(inputs) = object.get("inputs") {
            collect_form_names(inputs, &mut names)?;
        }
    }
    Ok(names)
}

/// Collects every `form.<name>` reference under `value` recursively, returning
/// `Err(())` when any reference carries a dotted path beyond the flat name.
/// The recursive walk [`subflow_form_variables`] runs.
fn collect_form_names(value: &Value, names: &mut BTreeSet<String>) -> Result<(), ()> {
    match value {
        Value::String(text) => {
            if collect_form_references(text, names) {
                Err(())
            } else {
                Ok(())
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_form_names(item, names)?;
            }
            Ok(())
        }
        Value::Object(properties) => {
            for item in properties.values() {
                collect_form_names(item, names)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Action names at least one action node names that `catalog` does not carry
/// (URM-103). [`crate::template_runs::reference_secret_variables`] refuses a
/// start whose body has any: [`secret_form_variables`] skips an action it
/// cannot find in `catalog.actions`, so a secret-marked input on that action
/// would go unsubstituted and its plaintext would be persisted. An empty set
/// means every action node's action is known and substitution saw all of them.
pub(crate) fn missing_actions(body: &Value, catalog: &ActionCatalog) -> BTreeSet<String> {
    let mut missing = BTreeSet::new();
    let Some(nodes) = body.get("nodes").and_then(Value::as_array) else {
        return missing;
    };
    for node in nodes {
        let Some(object) = node.as_object() else { continue };
        if object.get("type").and_then(Value::as_str) != Some("action") {
            continue;
        }
        if let Some(action_name) = object.get("action").and_then(Value::as_str)
            && !catalog.actions.get(action_name).is_some_and(|schemas| {
                classifiable_action_schema(&schemas.inputs, object.get("inputs"))
            })
        {
            missing.insert(action_name.to_owned());
        }
    }
    for node in nodes.iter().filter(|node| node["type"] == "form") {
        for check in node["checks"].as_array().into_iter().flatten() {
            if let Some(name) = check["action"].as_str()
                && (!catalog.form_checks.contains(name)
                    || !catalog.actions.get(name).is_some_and(|schemas| {
                        classifiable_action_schema(&schemas.inputs, check.get("inputs"))
                    }))
            {
                missing.insert(name.to_owned());
            }
        }
    }
    missing
}

pub(crate) fn referenced_action_names(body: &Value) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for node in body["nodes"].as_array().into_iter().flatten() {
        if node["type"] == "action" {
            if let Some(name) = node["action"].as_str() {
                names.insert(name.to_owned());
            }
        } else if node["type"] == "form" {
            names.extend(
                node["checks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|check| check["action"].as_str().map(str::to_owned)),
            );
        }
    }
    names
}

/// Both save-time validation and run-time substitution only classify direct
/// `properties` entries. Refuse schema constructs that can hide a secret behind
/// that boundary instead of reporting an unsupported input as ordinary text.
fn classifiable_action_schema(schema: &Value, inputs: Option<&Value>) -> bool {
    const COMPOSITION: &[&str] = &[
        "$ref",
        "allOf",
        "anyOf",
        "oneOf",
        "patternProperties",
        "unevaluatedProperties",
        "dependentSchemas",
        "if",
        "then",
        "else",
        "not",
    ];
    if schema.is_boolean() {
        // A JSON-Schema boolean root declares no `properties`, so no input can
        // be secret-marked and none can hide a secret behind a composition
        // keyword. `internal::is_json_schema` accepts this root for the same
        // reason; refusing it here turned a valid action into `unknown_action`
        // and broke every template that used one (URM-128).
        return true;
    }
    let Some(root) = schema.as_object() else { return false };
    if COMPOSITION.iter().any(|key| root.contains_key(*key))
        || SCHEMA_UNSUPPORTED.iter().any(|key| root.contains_key(*key))
        || root.get("additionalProperties").is_some_and(Value::is_object)
        || root.get("properties").is_some_and(|properties| !properties.is_object())
    {
        return false;
    }
    inputs.and_then(Value::as_object).is_none_or(|inputs| {
        inputs.keys().all(|field| {
            schema.get("properties").and_then(|properties| properties.get(field)).is_none_or(
                |property| {
                    let resolved = resolve_ref(schema, property);
                    resolved.as_object().is_some_and(|_| {
                        // A plain structured input is allowed: substitution
                        // visits direct strings only, but `property_secrecy`
                        // already returns `None` when the property can hold a
                        // nested plaintext/writeOnly value, and
                        // `secret_form_variables` still refuses a non-string
                        // value under a secret-marked property.
                        property_secrecy(schema, property, 0).is_some()
                    })
                },
            )
        })
    })
}

/// Extracts every `form.<name>` reference from `text` into `names` using the
/// server's run-variable grammar:
/// a `\b` word boundary immediately before `form.`, the name itself
/// `[A-Za-z_]\w*`, and no match whose `form.` is immediately preceded by
/// `steps.` (a step's own output namespace — `steps.form.x` is never a run
/// variable). Operates on raw bytes/chars rather than a regex engine, in
/// keeping with this module's other bounded, dependency-free string scans
/// (`check_expression`, `has_forbidden_token`).
/// Returns whether any reference contains a dotted path beyond the flat name.
fn collect_form_references(text: &str, names: &mut BTreeSet<String>) -> bool {
    const MARKER: &str = "form.";
    let bytes = text.as_bytes();
    let mut search_from = 0usize;
    let mut nested = false;
    while let Some(offset) = text.get(search_from..).and_then(|rest| rest.find(MARKER)) {
        let start = search_from + offset;
        // `\b`: the byte immediately before `start`, if any, must not be an
        // ASCII word character. A UTF-8 continuation byte (0x80..=0xBF) is
        // never one, so this is safe on a multi-byte character too, without
        // needing a char-boundary-checked slice.
        let has_word_boundary = start == 0
            || !matches!(bytes[start - 1], b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_');
        // `(?<!steps\.)`: `str::get` returns `None` on a non-char-boundary
        // index rather than panicking, which is also the correct answer here
        // — 6 literal ASCII bytes can only align with `start` when the text
        // immediately before genuinely is `steps.`.
        let after_steps = text.get(start.saturating_sub(6)..start) == Some("steps.");
        let name_start = start + MARKER.len();
        if has_word_boundary
            && !after_steps
            && let Some(name) = text.get(name_start..)
        {
            let mut chars = name.char_indices();
            let starts_identifier =
                chars.next().is_some_and(|(_, ch)| ch.is_ascii_alphabetic() || ch == '_');
            if starts_identifier {
                let end = chars
                    .find(|&(_, ch)| !(ch.is_ascii_alphanumeric() || ch == '_'))
                    .map_or(name.len(), |(index, _)| index);
                names.insert(name[..end].to_owned());
                if let Some(rest) = name.get(end + 1..)
                    && name.as_bytes().get(end) == Some(&b'.')
                    && rest
                        .as_bytes()
                        .first()
                        .is_some_and(|ch| ch.is_ascii_alphabetic() || *ch == b'_')
                {
                    nested = true;
                }
            }
        }
        search_from = name_start;
    }
    nested
}

/// Checks an action node's `inputs` against the action's `inputs_schema`: every
/// `required` property must be present, and a supplied **literal** must match
/// the property's declared `type`. A value that carries a `{{ }}` template is
/// resolved at run time, so it is exempt from the type check — the boundary
/// URM-79 draws so a valid expression-valued graph is not rejected.
/// The reserved [`RESERVED_SOURCE_INPUT`] is the one exception on the *schema*
/// side: the worker replaces a string `source` with the configured source's
/// `config` at its boundary, so the authoring value must be a string name — or a
/// template — even when the manifest declares the property as that
/// configuration object or a `$ref` to it (`docs/en/workflows.md`).
fn check_action_inputs(
    id: &str,
    index: usize,
    action_name: &str,
    schema: &Value,
    inputs_field: Option<&Value>,
    violations: &mut Vec<Violation>,
) {
    let inputs = inputs_field.and_then(Value::as_object);

    // An absent `inputs` implies every required property is missing; a
    // non-object `inputs` is already addressed by `field_not_object`, so only
    // the absent and well-formed cases are inspected here.
    if (inputs_field.is_none() || inputs.is_some())
        && let Some(required) = schema.get("required").and_then(Value::as_array)
    {
        for name in required.iter().filter_map(Value::as_str) {
            if inputs.is_none_or(|inputs| !inputs.contains_key(name)) {
                violations.push(violation(
                    REQUIRED_INPUT,
                    format!("/nodes/{index}/inputs/{}", escape_pointer(name)),
                    format!("node '{id}': action '{action_name}' requires input '{name}'"),
                ));
            }
        }
    }

    let Some(inputs) = inputs else { return };
    for (field, value) in inputs {
        if is_expression_value(value) {
            continue;
        }
        let Some(property) = schema.get("properties").and_then(|properties| properties.get(field))
        else {
            continue;
        };
        if field != RESERVED_SOURCE_INPUT
            && (value.is_object()
                || value.is_array()
                || value.is_null()
                || closed_object_or_literal(schema, resolve_ref(schema, property)).is_some())
            && !structured_input_matches(schema, property, value, 0)
        {
            violations.push(violation_input(id, index, field));
            continue;
        }
        // The reserved `source` input is authoring-only: the worker replaces the
        // name with the configured source's `config`, so the value is always a
        // string — even when the manifest declares the property as that
        // configuration object or a `$ref` to it. Every other property keeps its
        // declared type.
        let expected = if field == RESERVED_SOURCE_INPUT {
            "string"
        } else {
            let Some(expected) = resolve_ref(schema, property).get("type").and_then(Value::as_str)
            else {
                continue;
            };
            expected
        };
        if !json_type_matches(expected, value) {
            violations.push(violation(
                INPUT_TYPE,
                format!("/nodes/{index}/inputs/{}", escape_pointer(field)),
                format!("node '{id}': input '{field}' must be {expected}"),
            ));
        }
    }
}

fn violation_input(id: &str, index: usize, field: &str) -> Violation {
    violation(
        INPUT_TYPE,
        format!("/nodes/{index}/inputs/{}", escape_pointer(field)),
        format!("node '{id}': input '{field}' does not match its schema"),
    )
}

fn structured_input_matches(root: &Value, schema: &Value, value: &Value, depth: usize) -> bool {
    if depth >= 32 || schema_secrecy(root, schema, 0).is_none() {
        return false;
    }
    if is_expression_value(value) {
        return !object_binding_schema(root, schema);
    }
    let Some(selected) = schema_for_value(root, schema, value) else { return false };
    if !schema_value_matches(root, schema, value) {
        return false;
    }
    if !input_constraints_match(root, schema, value)
        || !input_constraints_match(root, selected, value)
    {
        return false;
    }
    if let Some(object) = value.as_object() {
        if selected.get("required").and_then(Value::as_array).is_some_and(|required| {
            required
                .iter()
                .any(|field| field.as_str().is_none_or(|field| !object.contains_key(field)))
        }) {
            return false;
        }
        return object.iter().all(|(name, child)| {
            if name.contains("{{") || name.contains("{%") {
                return false;
            }
            if let Some(property) = schema_property(root, selected, name) {
                if let Some(allowed) = property.as_bool() {
                    return allowed;
                }
                return structured_input_matches(root, property, child, depth + 1);
            }
            selected.get("patternProperties").is_none()
                && selected.get("additionalProperties") != Some(&Value::Bool(false))
        });
    }
    if let Some(items) = value.as_array() {
        return selected.get("items").is_some_and(|schema| {
            items.iter().all(|item| structured_input_matches(root, schema, item, depth + 1))
        });
    }
    true
}

fn input_constraints_match(root: &Value, schema: &Value, value: &Value) -> bool {
    reference_chain(root, schema).into_iter().all(|node| {
        !node.get("const").is_some_and(|expected| expected != value)
            && node
                .get("enum")
                .and_then(Value::as_array)
                .is_none_or(|choices| choices.contains(value))
            && (value.is_object()
                || value.is_array()
                || (node.get("anyOf").is_none() && node.get("oneOf").is_none())
                || scalar_union_matches(root, node, value))
            && node.get("anyOf").and_then(Value::as_array).is_none_or(|branches| {
                if !value.is_object() {
                    return true;
                }
                branches
                    .iter()
                    .find(|branch| {
                        tagged_object_branches(root, resolve_ref(root, branch)).is_some()
                    })
                    .is_none_or(|branch| input_constraints_match(root, branch, value))
            })
    })
}

fn scalar_union_matches(root: &Value, schema: &Value, value: &Value) -> bool {
    let Some(mut context) = root.as_object().cloned() else { return false };
    // Keep the original root for local JSON pointers; object-only constraints do
    // not constrain scalar instances. The supplied union owns the scalar type.
    for key in [
        "type",
        "const",
        "enum",
        "$ref",
        "anyOf",
        "oneOf",
        "minLength",
        "maxLength",
        "pattern",
        "format",
        "minimum",
        "maximum",
        "exclusiveMinimum",
        "exclusiveMaximum",
        "multipleOf",
    ] {
        context.remove(key);
    }
    context.insert("allOf".to_owned(), json!([schema]));
    let context = Value::Object(context);

    jsonschema::options().build(&context).is_ok_and(|validator| validator.is_valid(value))
}

fn object_binding_schema(root: &Value, schema: &Value) -> bool {
    let schema = resolve_ref(root, schema);
    schema_kind(schema) == Some("object")
        || closed_object_or_literal(root, schema).is_some()
        || tagged_object_branches(root, schema).is_some()
        || schema.get("anyOf").and_then(Value::as_array).is_some_and(|branches| {
            branches
                .iter()
                .any(|branch| tagged_object_branches(root, resolve_ref(root, branch)).is_some())
        })
}

/// Whether a value carries a `{{ }}` or `{% %}` template: its JSON type is the
/// run-time result, not the literal, so the schema type check does not apply.
fn is_expression_value(value: &Value) -> bool {
    value.as_str().is_some_and(|text| text.contains("{{") || text.contains("{%"))
}

/// Whether `value`'s JSON type is the schema `expected` type. An unknown
/// schema type cannot be checked and passes.
fn json_type_matches(expected: &str, value: &Value) -> bool {
    match expected {
        "string" => value.is_string(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "null" => value.is_null(),
        _ => true,
    }
}

/// Whether the named top-level property of `schema` is secret-marked. Save and
/// run gates reject a property when this same classifier returns `None`.
fn is_secret_property(schema: &Value, field: &str) -> bool {
    if schema_secrecy(schema, schema, 0) == Some(true) {
        return true;
    }
    let Some(property) = schema.get("properties").and_then(|properties| properties.get(field))
    else {
        return false;
    };
    property_secrecy(schema, property, 0) == Some(true)
}

fn secret_marker(property: &Value) -> bool {
    property.get("writeOnly").and_then(Value::as_bool) == Some(true)
        || matches!(
            property.get("format").and_then(Value::as_str),
            Some("password" | "urm-secret-ref")
        )
}

/// A nested `urm-secret-ref` is a stored reference, not a raw value; the worker
/// resolves it only inside an action. The top-level substitution walk cannot
/// protect nested password/writeOnly values supplied by a run variable.
fn nested_plaintext_secret(root: &Value, property: &Value, depth: usize) -> bool {
    if depth >= 8 {
        return true;
    }
    let Some(property) = nested_schema_node(root, property) else { return true };
    nested_schema_plaintext_secret(root, property, depth)
        || ["anyOf", "oneOf"]
            .iter()
            .filter_map(|key| property.get(*key).and_then(Value::as_array))
            .flatten()
            .any(|child| nested_plaintext_secret(root, child, depth + 1))
}

/// Reference and container budgets are independent. Check every wrapper even
/// when a secret-ref marker would otherwise short-circuit `schema_secrecy`.
fn nested_schema_node<'a>(root: &'a Value, property: &'a Value) -> Option<&'a Value> {
    let plaintext_marker = |value: &Value| {
        value.get("writeOnly").and_then(Value::as_bool) == Some(true)
            || value.get("format").and_then(Value::as_str) == Some("password")
    };
    let mut current = property;
    for _ in 0..8 {
        if plaintext_marker(current) || schema_secrecy(root, current, 0).is_none() {
            return None;
        }
        if current.get("$ref").is_none() {
            return Some(current);
        }
        current = ref_target(root, current)?;
    }
    None
}

fn nested_schema_plaintext_secret(root: &Value, schema: &Value, depth: usize) -> bool {
    let properties = schema.get("properties").and_then(Value::as_object);
    if properties
        .into_iter()
        .flat_map(|properties| properties.values())
        .any(|property| nested_plaintext_secret(root, property, depth + 1))
    {
        return true;
    }
    if schema
        .get("patternProperties")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|patterns| patterns.values())
        .any(|property| nested_plaintext_secret(root, property, depth + 1))
    {
        return true;
    }
    if ["items", "additionalProperties"]
        .iter()
        .filter_map(|key| schema.get(*key))
        .filter(|child| !child.is_boolean())
        .any(|child| nested_plaintext_secret(root, child, depth + 1))
    {
        return true;
    }
    false
}

/// A local `$ref` can carry a secret marker on the reference *or* the target.
/// Scalar optional unions and tagged object unions are classifiable. Nested
/// plaintext secrets still refuse authoring, independently of the chosen tag.
pub(crate) fn property_secrecy(schema: &Value, property: &Value, depth: usize) -> Option<bool> {
    let resolved = resolve_ref(schema, property);
    resolved.as_object()?;
    if nested_union_plaintext_secret(schema, resolved, 0) {
        return None;
    }
    schema_secrecy(schema, property, depth)
}

fn nested_union_plaintext_secret(root: &Value, schema: &Value, depth: usize) -> bool {
    if depth >= 8 {
        return true;
    }
    let schema = resolve_ref(root, schema);
    nested_schema_plaintext_secret(root, schema, depth)
        || ["anyOf", "oneOf"]
            .iter()
            .filter_map(|key| schema.get(*key).and_then(Value::as_array))
            .flatten()
            .any(|branch| nested_union_plaintext_secret(root, branch, depth + 1))
}

const SCHEMA_UNSUPPORTED: &[&str] = &[
    "allOf",
    "unevaluatedProperties",
    "dependentSchemas",
    "dependencies",
    "$dynamicRef",
    "$recursiveRef",
    "additionalItems",
    "if",
    "then",
    "else",
    "not",
    "prefixItems",
    "contains",
    "unevaluatedItems",
];

/// Classify one value's schema, not the secrecy of its descendants. Container
/// children are classified independently by the same path during redaction.
/// Unknown/unsupported schemas never authorize a plaintext value.
pub(crate) fn schema_secrecy(root: &Value, property: &Value, depth: usize) -> Option<bool> {
    if depth >= 8 {
        return None;
    }
    let object = property.as_object()?;
    if SCHEMA_UNSUPPORTED.iter().any(|key| object.contains_key(*key))
        || property.get("$ref").is_some_and(|_| {
            ["anyOf", "oneOf", "properties", "patternProperties", "items", "additionalProperties"]
                .iter()
                .any(|key| property.get(*key).is_some())
        })
    {
        return None;
    }
    if secret_marker(property) {
        return Some(true);
    }
    if property.get("writeOnly").is_some_and(|flag| !flag.is_boolean()) {
        return None;
    }
    // Classify every reference annotation, not just the first and final nodes.
    if property.get("$ref").is_some() {
        return reference_secrecy(root, property, depth);
    }
    if property.get("type").is_some() && schema_kind(property).is_none() {
        return None;
    }
    if let Some(patterns) = property.get("patternProperties") {
        if schema_kind(property) != Some("object")
            || property
                .get("additionalProperties")
                .is_some_and(|value| value != &Value::Bool(false))
        {
            return None;
        }
        for (pattern, child) in patterns.as_object()? {
            let filter = json!({"type":"string", "pattern":pattern});
            jsonschema::options().build(&filter).ok()?;
            schema_secrecy(root, child, depth + 1)?;
        }
    }
    let union = match (object.get("anyOf"), object.get("oneOf")) {
        (Some(_), Some(_)) => return None,
        (Some(branches), None) | (None, Some(branches)) => branches,
        (None, None) => {
            schema_kind(property)?;
            return Some(false);
        }
    };
    union_secrecy(root, property, union, depth)
}

fn union_secrecy(root: &Value, property: &Value, union: &Value, depth: usize) -> Option<bool> {
    let branches = union.as_array()?;
    if branches.is_empty() {
        return None;
    }
    if let Some((object, null)) = closed_object_or_literal(root, property) {
        return Some(
            schema_secrecy(root, object, depth + 1)? || schema_secrecy(root, null, depth + 1)?,
        );
    }
    if property.get("anyOf").is_some() && branches.len() == 2 {
        let tagged = branches
            .iter()
            .find(|branch| tagged_object_branches(root, resolve_ref(root, branch)).is_some());
        let null =
            branches.iter().find(|branch| schema_kind(resolve_ref(root, branch)) == Some("null"));
        if let (Some(tagged), Some(null)) = (tagged, null) {
            return Some(
                schema_secrecy(root, tagged, depth + 1)? || schema_secrecy(root, null, depth + 1)?,
            );
        }
    }
    let objects =
        branches.iter().any(|branch| schema_kind(resolve_ref(root, branch)) == Some("object"));
    if objects {
        tagged_object_branches(root, property)?;
    }
    branches.iter().try_fold(false, |has_secret, branch| {
        let variant = resolve_ref(root, branch);
        let kind = schema_kind(variant)?;
        if (objects && kind != "object")
            || (!objects && !matches!(kind, "string" | "null" | "boolean" | "integer" | "number"))
        {
            return None;
        }
        schema_secrecy(root, branch, depth + 1).map(|marked| has_secret || marked)
    })
}

/// A closed object and a single scalar literal have disjoint JSON types.
fn closed_object_or_literal<'a>(
    root: &'a Value,
    schema: &'a Value,
) -> Option<(&'a Value, &'a Value)> {
    let wrapper = schema.as_object()?;
    if wrapper.keys().any(|key| {
        !matches!(
            key.as_str(),
            "anyOf" | "title" | "description" | "default" | "examples" | "deprecated" | "$comment"
        )
    }) {
        return None;
    }
    let branches = schema.get("anyOf")?.as_array()?;
    if branches.len() != 2 {
        return None;
    }
    for (object, null) in [(&branches[0], &branches[1]), (&branches[1], &branches[0])] {
        let resolved_object = resolve_ref(root, object);
        let resolved_null = resolve_ref(root, null);
        if schema_kind(resolved_object) == Some("object")
            && resolved_object.get("additionalProperties") == Some(&Value::Bool(false))
            && resolved_object.get("properties").is_some_and(Value::is_object)
            && ["anyOf", "oneOf", "patternProperties"]
                .iter()
                .all(|key| resolved_object.get(*key).is_none())
            && (schema_kind(resolved_null) == Some("null")
                || (schema_kind(resolved_null) == Some("string")
                    && resolved_null.get("const").is_some_and(Value::is_string)))
            && ["anyOf", "oneOf"].iter().all(|key| resolved_null.get(*key).is_none())
        {
            return Some((object, null));
        }
    }
    None
}

/// Object variants require unique literal tags. A discriminator mapping never
/// overrides the branch's own const/required declarations.
struct TaggedObjectVariants<'a> {
    tag_field: &'a str,
    branches: Vec<(&'a str, &'a Value)>,
}

fn tagged_object_branches<'a>(
    root: &'a Value,
    schema: &'a Value,
) -> Option<TaggedObjectVariants<'a>> {
    if ["anyOf", "properties", "items", "additionalProperties"]
        .iter()
        .any(|key| schema.get(*key).is_some())
        || schema.get("type").is_some_and(|kind| kind != "object")
    {
        return None;
    }
    let name =
        schema.get("discriminator")?.get("propertyName")?.as_str().filter(|name| {
            !name.is_empty() && !secret_field_name(name) && !name.ends_with("_ref")
        })?;
    let branches = schema.get("oneOf")?.as_array().filter(|branches| !branches.is_empty())?;
    let mut tags = BTreeSet::new();
    let mut tagged = Vec::with_capacity(branches.len());
    for branch in branches {
        let resolved = resolve_ref(root, branch);
        if schema_kind(resolved) != Some("object")
            || resolved.get("anyOf").is_some()
            || resolved.get("oneOf").is_some()
        {
            return None;
        }
        let tag = object_variant_tag(root, resolved, name)?;
        if !tags.insert(tag) {
            return None;
        }
        tagged.push((tag, branch));
    }
    Some(TaggedObjectVariants { tag_field: name, branches: tagged })
}

fn object_variant_tag<'a>(root: &'a Value, variant: &'a Value, name: &str) -> Option<&'a str> {
    let required = variant.get("required")?.as_array()?;
    if !required.iter().all(Value::is_string)
        || !required.iter().any(|field| field.as_str() == Some(name))
    {
        return None;
    }
    let tag = variant.get("properties")?.get(name)?;
    let literal = resolve_ref(root, tag);
    // A masked discriminator could not select the same branch on a retry.
    if schema_kind(literal) != Some("string")
        || schema_secrecy(root, tag, 0) != Some(false)
        || literal.get("anyOf").is_some()
        || literal.get("oneOf").is_some()
    {
        return None;
    }
    literal.get("const")?.as_str().filter(|tag| !tag.contains("secret://"))
}

pub(crate) fn secret_field_name(name: &str) -> bool {
    let lowered = name.to_lowercase();
    ["password", "passwd", "secret", "token", "credential", "private_key", "api_key", "apikey"]
        .iter()
        .any(|marker| lowered.contains(marker))
}

/// Choose a frozen tagged branch before inspecting its children. Unknown tags
/// and ambiguous schemas return no branch, never the first plausible object.
pub(crate) fn schema_for_value<'a>(
    root: &'a Value,
    schema: &'a Value,
    value: &Value,
) -> Option<&'a Value> {
    schema_secrecy(root, schema, 0)?;
    let schema = resolve_ref(root, schema);
    if let Some((object, null)) = closed_object_or_literal(root, schema) {
        let literal = resolve_ref(root, null);
        return if (value.is_null() && schema_kind(literal) == Some("null"))
            || literal.get("const") == Some(value)
        {
            Some(literal)
        } else if value.is_object() {
            Some(resolve_ref(root, object))
        } else {
            None
        };
    }
    let branches = schema.get("oneOf").or_else(|| schema.get("anyOf")).and_then(Value::as_array);
    if let Some(branches) = schema.get("anyOf").and_then(Value::as_array)
        && branches.len() == 2
        && let Some(tagged) = branches
            .iter()
            .find(|branch| tagged_object_branches(root, resolve_ref(root, branch)).is_some())
        && let Some(null) =
            branches.iter().find(|branch| schema_kind(resolve_ref(root, branch)) == Some("null"))
    {
        return if value.is_null() {
            Some(resolve_ref(root, null))
        } else {
            schema_for_value(root, tagged, value)
        };
    }
    if branches.is_some_and(|branches| {
        branches.iter().any(|branch| schema_kind(resolve_ref(root, branch)) == Some("object"))
    }) {
        let variants = tagged_object_branches(root, schema)?;
        let tag = value.as_object()?.get(variants.tag_field)?.as_str()?;
        variants
            .branches
            .into_iter()
            .find(|(candidate, _)| *candidate == tag)
            .map(|(_, branch)| resolve_ref(root, branch))
    } else {
        Some(schema)
    }
}

/// Resolve a literal object member only when its schema is unambiguous.
pub(crate) fn schema_property<'a>(
    root: &'a Value,
    schema: &'a Value,
    name: &str,
) -> Option<&'a Value> {
    let schema = resolve_ref(root, schema);
    let explicit = schema
        .get("properties")
        .and_then(Value::as_object)
        .and_then(|properties| properties.get(name));
    let mut matched = None;
    if let Some(patterns) = schema.get("patternProperties") {
        if name.len() > 2048 {
            return None;
        }
        for (pattern, candidate) in patterns.as_object()? {
            let filter = json!({"type":"string", "pattern":pattern});
            let validator = jsonschema::options().build(&filter).ok()?;
            if validator.is_valid(&Value::String(name.to_owned())) {
                if matched.is_some() || explicit.is_some() {
                    return None;
                }
                matched = Some(candidate);
            }
        }
    }
    if let Some(names) = schema.get("propertyNames") {
        let validator = jsonschema::options().build(names).ok()?;
        if !validator.is_valid(&Value::String(name.to_owned())) {
            return None;
        }
    }
    matched.or(explicit).or_else(|| schema.get("additionalProperties"))
}

/// A value with a shape outside its classified schema cannot be exposed as a
/// supposedly safe scalar (for example a string under a secret-bearing object).
pub(crate) fn schema_value_matches(root: &Value, schema: &Value, value: &Value) -> bool {
    if schema_secrecy(root, schema, 0).is_none() {
        return false;
    }
    let Some(schema) = schema_for_value(root, schema, value) else { return false };
    if schema.get("type").is_some()
        && !schema_kind(schema).is_some_and(|kind| json_type_matches(kind, value))
    {
        return false;
    }
    if let Some(branches) =
        schema.get("anyOf").or_else(|| schema.get("oneOf")).and_then(Value::as_array)
    {
        return branches.iter().any(|branch| {
            let branch = resolve_ref(root, branch);
            branch
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|kind| json_type_matches(kind, value))
        });
    }
    schema_kind(schema).is_some_and(|kind| json_type_matches(kind, value))
}

fn reference_secrecy(root: &Value, property: &Value, depth: usize) -> Option<bool> {
    let target = ref_target(root, property)?;
    // A reference does not override sibling constraints. Support equal
    // explicit kinds; intersections/narrowing need a richer classifier.
    if property.get("type").is_some()
        && schema_kind(property)? != schema_kind(resolve_ref(root, target))?
    {
        return None;
    }
    schema_secrecy(root, target, depth + 1)
}

fn schema_kind(schema: &Value) -> Option<&str> {
    match schema.get("type") {
        Some(kind) => kind.as_str().filter(|kind| {
            matches!(
                *kind,
                "object" | "array" | "string" | "integer" | "number" | "boolean" | "null"
            )
        }),
        None => {
            schema.get("properties").filter(|properties| properties.is_object()).map(|_| "object")
        }
    }
}

/// Follows a local `#/...` `$ref` within `schema`, bounded so a self-referential
/// schema cannot loop.
pub(crate) fn resolve_ref<'a>(schema: &'a Value, property: &'a Value) -> &'a Value {
    reference_chain(schema, property)
        .last()
        .expect("the reference trace contains its starting node")
}

/// One bounded local-reference traversal for schema consumers and static proof.
fn reference_chain<'a>(schema: &'a Value, property: &'a Value) -> Vec<&'a Value> {
    let mut current = property;
    let mut chain = vec![current];
    for _ in 0..8 {
        let Some(target) = ref_target(schema, current) else {
            break;
        };
        current = target;
        chain.push(current);
    }
    chain
}

fn ref_target<'a>(root: &'a Value, schema: &'a Value) -> Option<&'a Value> {
    let pointer = schema.get("$ref")?.as_str()?.strip_prefix("#/")?;
    pointer.split('/').try_fold(root, |node, token| node.get(unescape_pointer(token)))
}

fn unescape_pointer(token: &str) -> String {
    token.replace("~1", "/").replace("~0", "~")
}

/// Parses every edge, resolving both ends against the declared node ids. An
/// edge whose endpoint is unknown is reported but never traversed.
fn parse_edges(
    edges: &[Value],
    node_ids: &BTreeSet<&str>,
    violations: &mut Vec<Violation>,
) -> Vec<ParsedEdge> {
    let mut parsed = Vec::with_capacity(edges.len());
    for (index, edge) in edges.iter().enumerate() {
        if let Some(parsed_edge) = parse_edge(index, edge, node_ids, violations) {
            parsed.push(parsed_edge);
        }
    }
    parsed
}

/// Parses one edge: shape, unknown keys, `when` type and syntax, then both
/// endpoints against `node_ids`. Violations are pushed in the order the
/// caller expects; `None` means the edge could not be resolved to a
/// [`ParsedEdge`] (either malformed or naming an unknown node).
fn parse_edge(
    index: usize,
    edge: &Value,
    node_ids: &BTreeSet<&str>,
    violations: &mut Vec<Violation>,
) -> Option<ParsedEdge> {
    let number = index + 1;
    let Some(object) = edge.as_object() else {
        violations.push(violation(
            EDGE_NOT_OBJECT,
            format!("/edges/{index}"),
            format!("edge {number} must be a JSON object"),
        ));
        return None;
    };

    check_edge_keys(index, number, object, violations);

    let when_value = object.get("when");
    check_edge_when(index, number, when_value, violations);

    let from_valid =
        object.get("from").and_then(Value::as_str).filter(|candidate| node_ids.contains(candidate));
    if from_valid.is_none() {
        violations.push(violation(
            UNKNOWN_EDGE_SOURCE,
            format!("/edges/{index}/from"),
            format!("edge {number} names no node in \"from\""),
        ));
    }

    // `to` is mandatory and is either a node id or `null`; only `null` marks the
    // terminal edge. An absent or non-string/non-null value cannot resolve to a
    // traversable target and drops the edge after reporting why.
    let to = match object.get("to") {
        None => {
            violations.push(violation(
                EDGE_MISSING_TARGET,
                format!("/edges/{index}/to"),
                format!("edge {number} must have a \"to\" naming a node or null"),
            ));
            None
        }
        Some(Value::Null) => Some(None),
        Some(Value::String(candidate)) if node_ids.contains(candidate.as_str()) => {
            Some(Some(candidate.clone()))
        }
        Some(Value::String(_)) => {
            violations.push(violation(
                UNKNOWN_EDGE_TARGET,
                format!("/edges/{index}/to"),
                format!("edge {number} names no node in \"to\""),
            ));
            None
        }
        Some(_) => {
            violations.push(violation(
                INVALID_EDGE_TO,
                format!("/edges/{index}/to"),
                format!("edge {number}: \"to\" must be a node id or null"),
            ));
            None
        }
    };

    let unconditional = when_value.is_none();
    let (from, to) = (from_valid?, to?);
    Some(ParsedEdge { from: from.to_owned(), to, unconditional })
}

/// The `edge_unknown_key` check: only `from`/`to`/`when` are allowed.
fn check_edge_keys(
    index: usize,
    number: usize,
    object: &serde_json::Map<String, Value>,
    violations: &mut Vec<Violation>,
) {
    for key in object.keys() {
        if !matches!(key.as_str(), "from" | "to" | "when") {
            violations.push(violation(
                EDGE_UNKNOWN_KEY,
                format!("/edges/{index}/{}", escape_pointer(key)),
                format!("edge {number} has unknown key '{key}'"),
            ));
        }
    }
}

/// The `invalid_edge_when`/`expression_syntax` checks on an edge's `when`.
fn check_edge_when(
    index: usize,
    number: usize,
    when_value: Option<&Value>,
    violations: &mut Vec<Violation>,
) {
    if let Some(when) = when_value
        && !when.is_string()
    {
        violations.push(violation(
            INVALID_EDGE_WHEN,
            format!("/edges/{index}/when"),
            format!("edge {number}: \"when\" must be a string"),
        ));
    }
    if let Some(Value::String(text)) = when_value
        && let Some(detail) = check_expression(text, true)
    {
        violations.push(violation(
            EXPRESSION_SYNTAX,
            format!("/edges/{index}/when"),
            format!("edge {number} has a malformed expression: {detail}"),
        ));
    }
}

/// The graph-level rules that need the whole node/edge set: start, reachability,
/// every reachable node's structural exit, and the outgoing default-edge rule.
fn check_graph_rules(
    parsed_nodes: &[ParsedNode],
    parsed_edges: &[ParsedEdge],
    start: &str,
    violations: &mut Vec<Violation>,
) {
    let node_ids: BTreeSet<&str> = parsed_nodes.iter().map(|node| node.id.as_str()).collect();
    let start_is_known = check_start(start, &node_ids, violations);

    // Reachability from a nonexistent start says nothing useful, so it is
    // skipped rather than reporting every node as unreachable.
    if start_is_known {
        check_reachability(start, parsed_nodes, parsed_edges, violations);
        check_terminal_reachability(start, parsed_nodes, parsed_edges, violations);
    }

    for node in parsed_nodes {
        check_node_edges(node, parsed_edges, violations);
    }
    check_parallel_regions(parsed_nodes, parsed_edges, violations);
}

/// The `unknown_start` check. Returns whether `start` names a known node, so
/// the caller can skip reachability against an unresolvable start.
fn check_start(start: &str, node_ids: &BTreeSet<&str>, violations: &mut Vec<Violation>) -> bool {
    let start_is_known = node_ids.contains(start);
    if !start_is_known {
        violations.push(violation(
            UNKNOWN_START,
            "/start",
            format!("graph start '{start}' names no node"),
        ));
    }
    start_is_known
}

/// The `closed_cycle` check: every node reachable from `start` must have a
/// structural path to a terminal — a node with no outgoing edges, or an edge
/// whose `to` is null. A reachable node with no such path sits in a closed
/// cycle whose run could never terminate. Unreachable nodes are already
/// `unreachable_node` and are not reported again here.
fn check_terminal_reachability(
    start: &str,
    parsed_nodes: &[ParsedNode],
    parsed_edges: &[ParsedEdge],
    violations: &mut Vec<Violation>,
) {
    let exits = nodes_can_exit(parsed_nodes, parsed_edges);
    let reachable = reachable_from(start, parsed_edges);
    for node in parsed_nodes {
        if reachable.contains(node.id.as_str()) && !exits.contains(node.id.as_str()) {
            violations.push(violation(
                CLOSED_CYCLE,
                format!("/nodes/{}", node.index),
                format!(
                    "node '{}' has no path to a terminal; a cycle without an exit is refused",
                    node.id
                ),
            ));
        }
    }
}

/// The nodes with a structural path to a terminal, by reverse reachability from
/// the exits: a node with no outgoing edge or an edge to `null` is itself an
/// exit, and any node whose edge targets an exit can exit too.
fn nodes_can_exit<'a>(
    parsed_nodes: &'a [ParsedNode],
    parsed_edges: &'a [ParsedEdge],
) -> BTreeSet<&'a str> {
    let mut reverse: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut has_outgoing: BTreeSet<&str> = BTreeSet::new();
    let mut can_exit: BTreeSet<&str> = BTreeSet::new();
    for edge in parsed_edges {
        has_outgoing.insert(edge.from.as_str());
        match edge.to.as_deref() {
            None => {
                can_exit.insert(edge.from.as_str());
            }
            Some(target) => reverse.entry(target).or_default().push(edge.from.as_str()),
        }
    }
    for node in parsed_nodes {
        if !has_outgoing.contains(node.id.as_str()) {
            can_exit.insert(node.id.as_str());
        }
    }
    let mut pending: Vec<&str> = can_exit.iter().copied().collect();
    while let Some(current) = pending.pop() {
        for source in reverse.get(current).into_iter().flatten() {
            if can_exit.insert(source) {
                pending.push(source);
            }
        }
    }
    can_exit
}

/// The `unreachable_node` check, once `start` is known to name a node.
fn check_reachability(
    start: &str,
    parsed_nodes: &[ParsedNode],
    parsed_edges: &[ParsedEdge],
    violations: &mut Vec<Violation>,
) {
    let reachable = reachable_from(start, parsed_edges);
    for node in parsed_nodes {
        if !reachable.contains(node.id.as_str()) {
            violations.push(violation(
                UNREACHABLE_NODE,
                format!("/nodes/{}", node.index),
                format!("node '{}' is not reachable from start", node.id),
            ));
        }
    }
}

/// The outgoing default-edge rule for one node: a node with outgoing edges must
/// have exactly one unconditional default (`when` absent); guarded edges
/// are evaluated before it and the default is taken when none matched. A node
/// with no outgoing edges is a terminal and is accepted.
fn check_node_edges(
    node: &ParsedNode,
    parsed_edges: &[ParsedEdge],
    violations: &mut Vec<Violation>,
) {
    if node.node_type == "parallel" {
        check_parallel_node_edges(node, parsed_edges, violations);
        return;
    }
    let (defaults, total) = parsed_edges
        .iter()
        .filter(|edge| edge.from == node.id)
        .fold((0usize, 0usize), |(defaults, total), edge| {
            (defaults + usize::from(edge.unconditional), total + 1)
        });
    if total == 0 {
        return;
    }
    if defaults == 0 {
        violations.push(violation(
            MISSING_DEFAULT_EDGE,
            format!("/nodes/{}", node.index),
            format!("node '{}' has outgoing edges but no unconditional default edge", node.id),
        ));
    } else if defaults > 1 {
        violations.push(violation(
            MULTIPLE_DEFAULT_EDGES,
            format!("/nodes/{}", node.index),
            format!(
                "node '{}' has {defaults} unconditional default edges; exactly one is allowed",
                node.id
            ),
        ));
    }
}

fn check_parallel_node_edges(
    node: &ParsedNode,
    parsed_edges: &[ParsedEdge],
    violations: &mut Vec<Violation>,
) {
    let outgoing: Vec<&ParsedEdge> =
        parsed_edges.iter().filter(|edge| edge.from == node.id).collect();
    if outgoing.len() < 2 {
        violations.push(violation(
            MISSING_DEFAULT_EDGE,
            format!("/nodes/{}", node.index),
            format!("parallel node '{}' requires at least 2 outgoing branches", node.id),
        ));
    }
    let mut targets = BTreeSet::new();
    for edge in outgoing {
        if !edge.unconditional {
            violations.push(violation(
                INVALID_EDGE_WHEN,
                format!("/nodes/{}", node.index),
                format!("parallel node '{}' outgoing edges must be unconditional", node.id),
            ));
        }
        match edge.to.as_deref() {
            None => violations.push(violation(
                INVALID_EDGE_TO,
                format!("/nodes/{}", node.index),
                format!("parallel node '{}' outgoing edges must target a node", node.id),
            )),
            Some(target) if !targets.insert(target) => violations.push(violation(
                MULTIPLE_DEFAULT_EDGES,
                format!("/nodes/{}", node.index),
                format!("parallel node '{}' branches must target distinct nodes", node.id),
            )),
            Some(_) => {}
        }
    }
}

fn check_parallel_regions(
    parsed_nodes: &[ParsedNode],
    parsed_edges: &[ParsedEdge],
    violations: &mut Vec<Violation>,
) {
    let node_types: BTreeMap<&str, &str> =
        parsed_nodes.iter().map(|n| (n.id.as_str(), n.node_type.as_str())).collect();
    for node in parsed_nodes.iter().filter(|n| n.node_type == "parallel") {
        let mut joins = BTreeSet::new();
        let mut loops_to_self = false;
        for edge in parsed_edges.iter().filter(|e| e.from == node.id) {
            let Some(entry) = edge.to.as_deref() else { continue };
            let mut visited = BTreeSet::from([entry]);
            let mut stack = vec![entry];
            while let Some(cur) = stack.pop() {
                if cur == node.id {
                    loops_to_self = true;
                    continue;
                }
                if node_types.get(cur).copied() == Some("join") {
                    joins.insert(cur);
                    continue;
                }
                for next in
                    parsed_edges.iter().filter(|e| e.from == cur).filter_map(|e| e.to.as_deref())
                {
                    if next == node.id {
                        loops_to_self = true;
                    } else if visited.insert(next) {
                        stack.push(next);
                    }
                }
            }
        }
        if loops_to_self || joins.len() > 1 {
            violations.push(violation(
                CLOSED_CYCLE,
                format!("/nodes/{}", node.index),
                format!(
                    "parallel node '{}' branches must not loop back to fork or target multiple joins",
                    node.id
                ),
            ));
        }
    }
}

/// The set of nodes reachable from `start` by any edge, regardless of `when`.
/// An edge with a `null` target contributes no node.
fn reachable_from<'a>(start: &'a str, edges: &'a [ParsedEdge]) -> BTreeSet<&'a str> {
    let mut reachable: BTreeSet<&str> = BTreeSet::new();
    reachable.insert(start);
    let mut pending = vec![start];
    while let Some(current) = pending.pop() {
        for edge in edges {
            let Some(target) = edge.to.as_deref() else { continue };
            if edge.from == current && reachable.insert(target) {
                pending.push(target);
            }
        }
    }
    reachable
}
/// Availability is a start-based structural property, never declaration order.
fn check_steps_references(body: &Value, violations: &mut Vec<Violation>) {
    if let Err(found) = binding_sites(body) {
        for finding in found {
            // The bounded syntax policy already addressed this parser refusal.
            // Keep one diagnostic per failed syntax boundary, not two codes.
            if !violations
                .iter()
                .any(|previous| previous.code == EXPRESSION_SYNTAX && previous.path == finding.path)
            {
                violations.push(finding);
            }
        }
    }
}

struct BindingSite<'a> {
    pointer: String,
    pointer_suffix: String,
    node: Option<&'a Value>,
    references: expressions::StepReferences,
}

fn binding_sites(body: &Value) -> Result<Vec<BindingSite<'_>>, Vec<Violation>> {
    let nodes = body["nodes"].as_array().map_or(&[][..], Vec::as_slice);
    let edges = body["edges"].as_array().map_or(&[][..], Vec::as_slice);
    let dominators =
        structural_dominators(nodes, edges, body["start"].as_str().unwrap_or_default());
    let producers: BTreeSet<_> = nodes
        .iter()
        .filter(|node| {
            node["type"] == "form"
                || node["type"] == "subflow"
                || node["type"] == "action"
                    && !matches!(node["on_fail"].as_str(), Some("continue" | "pause"))
        })
        .filter_map(|node| node["id"].as_str())
        .collect();
    let mut sites = Vec::new();
    let mut violations = Vec::new();
    for (index, node) in nodes.iter().enumerate() {
        let mut strings = Vec::new();
        collect_strings(node, "", &mut strings);
        let mut available =
            dominators.get(node["id"].as_str().unwrap_or_default()).cloned().unwrap_or_default();
        available.remove(node["id"].as_str().unwrap_or_default());
        for (text, suffix) in strings {
            collect_binding_site(
                &text,
                node["type"] == "form"
                    && suffix.starts_with("/checks/")
                    && suffix.ends_with("/when"),
                (format!("/nodes/{index}{suffix}"), suffix),
                BindingPhase { node: Some(node), available: &available, producers: &producers },
                &mut sites,
                &mut violations,
            );
        }
    }
    for (index, edge) in edges.iter().enumerate() {
        if let Some(when) = edge["when"].as_str() {
            let available = dominators
                .get(edge["from"].as_str().unwrap_or_default())
                .cloned()
                .unwrap_or_default();
            collect_binding_site(
                when,
                true,
                (format!("/edges/{index}/when"), String::new()),
                BindingPhase { node: None, available: &available, producers: &producers },
                &mut sites,
                &mut violations,
            );
        }
    }
    let terminal_sets: Vec<_> = nodes
        .iter()
        .filter(|node| {
            let id = node["id"].as_str().unwrap_or_default();
            !edges.iter().any(|edge| edge["from"] == id)
                || edges.iter().any(|edge| edge["from"] == id && edge["to"].is_null())
        })
        .filter_map(|node| dominators.get(node["id"].as_str().unwrap_or_default()))
        .collect();
    let terminal_available = terminal_sets
        .into_iter()
        .cloned()
        .reduce(|left, right| left.intersection(&right).copied().collect())
        .unwrap_or_default();
    let unavailable = BTreeSet::new();
    for (key, value) in body
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| !matches!(key.as_str(), "nodes" | "edges"))
    {
        let mut strings = Vec::new();
        collect_strings(value, &format!("/{}", escape_pointer(key)), &mut strings);
        for (text, pointer) in strings {
            collect_binding_site(
                &text,
                false,
                (pointer, String::new()),
                BindingPhase {
                    node: None,
                    available: if key == "outputs" { &terminal_available } else { &unavailable },
                    producers: &producers,
                },
                &mut sites,
                &mut violations,
            );
        }
    }
    if violations.is_empty() { Ok(sites) } else { Err(violations) }
}

#[derive(Clone, Copy)]
struct BindingPhase<'node, 'phase, 'id> {
    node: Option<&'node Value>,
    available: &'phase BTreeSet<&'id str>,
    producers: &'phase BTreeSet<&'id str>,
}

fn collect_binding_site<'a>(
    text: &str,
    bare: bool,
    address: (String, String),
    phase: BindingPhase<'a, '_, '_>,
    sites: &mut Vec<BindingSite<'a>>,
    violations: &mut Vec<Violation>,
) {
    let (pointer, suffix) = address;
    let references = match expressions::step_references(text, bare) {
        Ok(references) => references,
        Err(message) => {
            violations.push(violation(STEPS_REFERENCE, pointer, message));
            return;
        }
    };
    for path in &references.paths {
        if !phase.available.contains(path[0].as_str())
            || !phase.producers.contains(path[0].as_str())
        {
            violations.push(violation(
                STEPS_REFERENCE,
                pointer.clone(),
                format!("producer '{}' is not guaranteed at this read", path[0]),
            ));
        }
    }
    if !references.paths.is_empty() {
        sites.push(BindingSite { pointer, pointer_suffix: suffix, node: phase.node, references });
    }
}

fn update_single_node_dominator<'a>(
    id: &'a str,
    edges: &[Value],
    dominators: &BTreeMap<&'a str, BTreeSet<&'a str>>,
) -> BTreeSet<&'a str> {
    let mut incoming = edges
        .iter()
        .filter(|edge| edge["to"].as_str() == Some(id))
        .filter_map(|edge| dominators.get(edge["from"].as_str().unwrap_or_default()));
    let mut common = incoming.next().cloned().unwrap_or_default();
    for parent in incoming {
        common.retain(|parent_id| parent.contains(parent_id));
    }
    common.insert(id);
    common
}

fn branch_dominates_target<'a>(
    entry: &'a str,
    join_id: &'a str,
    edges: &'a [Value],
) -> BTreeSet<&'a str> {
    let mut region = BTreeSet::from([entry]);
    let mut stack = vec![entry];
    while let Some(cur) = stack.pop() {
        if cur == join_id {
            continue;
        }
        for edge in edges {
            if edge["from"].as_str() == Some(cur)
                && let Some(target) = edge["to"].as_str()
                && region.insert(target)
            {
                stack.push(target);
            }
        }
    }
    if !region.contains(join_id) {
        return BTreeSet::new();
    }
    let mut doms: BTreeMap<&'a str, BTreeSet<&'a str>> = region
        .iter()
        .map(|id| (*id, if *id == entry { BTreeSet::from([*id]) } else { region.clone() }))
        .collect();
    loop {
        let mut changed = false;
        for id in &region {
            if *id == entry {
                continue;
            }
            let mut preds = edges
                .iter()
                .filter(|edge| edge["to"].as_str() == Some(*id))
                .filter_map(|edge| edge["from"].as_str())
                .filter(|from| region.contains(from) && *from != join_id)
                .filter_map(|from| doms.get(from));
            let mut common = preds.next().cloned().unwrap_or_default();
            for p in preds {
                common.retain(|x| p.contains(x));
            }
            common.insert(id);
            if doms.get(id) != Some(&common) {
                doms.insert(id, common);
                changed = true;
            }
        }
        if !changed {
            return doms.remove(join_id).unwrap_or_default();
        }
    }
}

fn join_guaranteed_nodes<'a>(
    nodes: &'a [Value],
    edges: &'a [Value],
    dominators: &BTreeMap<&'a str, BTreeSet<&'a str>>,
) -> BTreeMap<&'a str, BTreeSet<&'a str>> {
    let mut extra: BTreeMap<&'a str, BTreeSet<&'a str>> = BTreeMap::new();
    let joins: BTreeSet<&str> = nodes
        .iter()
        .filter(|n| n["type"].as_str() == Some("join"))
        .filter_map(|n| n["id"].as_str())
        .collect();
    for node in nodes.iter().filter(|n| n["type"].as_str() == Some("parallel")) {
        let Some(p_id) = node["id"].as_str() else { continue };
        for join_id in &joins {
            if !dominators.get(join_id).is_some_and(|dom| dom.contains(p_id)) {
                continue;
            }
            let entry = extra.entry(*join_id).or_default();
            for edge in edges {
                if edge["from"].as_str() == Some(p_id)
                    && let Some(branch_entry) = edge["to"].as_str()
                {
                    entry.extend(branch_dominates_target(branch_entry, join_id, edges));
                }
            }
        }
    }
    extra
}

fn structural_dominators<'a>(
    nodes: &'a [Value],
    edges: &'a [Value],
    start: &str,
) -> BTreeMap<&'a str, BTreeSet<&'a str>> {
    let ids: BTreeSet<_> = nodes.iter().filter_map(|node| node["id"].as_str()).collect();
    let mut dominators: BTreeMap<_, _> = ids
        .iter()
        .map(|id| (*id, if *id == start { BTreeSet::from([*id]) } else { ids.clone() }))
        .collect();
    loop {
        let mut changed = false;
        for id in &ids {
            if *id == start {
                continue;
            }
            let common = update_single_node_dominator(id, edges, &dominators);
            if dominators.get(id) != Some(&common) {
                dominators.insert(id, common);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let join_extras = join_guaranteed_nodes(nodes, edges, &dominators);
    if !join_extras.is_empty() {
        for dom_set in dominators.values_mut() {
            let snapshot: Vec<&str> = dom_set.iter().copied().collect();
            for ancestor in snapshot {
                if let Some(bonus) = join_extras.get(ancestor) {
                    dom_set.extend(bonus.iter().copied());
                }
            }
        }
    }
    dominators
}

fn collect_strings(value: &Value, pointer: &str, found: &mut Vec<(String, String)>) {
    match value {
        Value::String(text) => found.push((text.clone(), pointer.to_owned())),
        Value::Object(map) => {
            for (key, nested) in map {
                collect_strings(nested, &format!("{pointer}/{}", escape_pointer(key)), found);
            }
        }
        Value::Array(items) => {
            for (position, nested) in items.iter().enumerate() {
                collect_strings(nested, &format!("{pointer}/{position}"), found);
            }
        }
        _ => {}
    }
}

/// The id of the graph node a violation's JSON-Pointer addresses, when it
/// addresses one: `/nodes/{index}` with an optional suffix. A graph-level
/// pointer (`/nodes`, `/start`, `/edges/...`) or a node slot without a readable
/// id has no node id.
pub(crate) fn addressed_node_id<'a>(body: &'a Value, path: &str) -> Option<&'a str> {
    let rest = path.strip_prefix("/nodes/")?;
    let index: usize = rest.split('/').next()?.parse().ok()?;
    body.get("nodes")?.as_array()?.get(index)?.get("id")?.as_str()
}

/// `Some` for a string that is present and not blank.
fn non_empty_str(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty())
}

/// Validates the optional `notifications` array. Rules are independent of the
/// graph, so every finding is collected rather than short-circuiting.
fn check_notifications(value: &Value, violations: &mut Vec<Violation>) {
    let Some(rules) = value.as_array() else {
        violations.push(violation(
            NOTIFICATIONS_NOT_ARRAY,
            "/notifications",
            "graph \"notifications\" must be an array",
        ));
        return;
    };
    if rules.len() > MAX_NOTIFICATION_RULES {
        violations.push(violation(
            TOO_MANY_NOTIFICATIONS,
            "/notifications",
            format!("graph has more than {MAX_NOTIFICATION_RULES} notification rules"),
        ));
    }
    let mut seen_ids = BTreeSet::new();
    for (index, rule) in rules.iter().enumerate() {
        check_notification_rule(index, rule, &mut seen_ids, violations);
    }
}

fn check_notification_rule(
    index: usize,
    rule: &Value,
    seen_ids: &mut BTreeSet<String>,
    violations: &mut Vec<Violation>,
) {
    let number = index + 1;
    let Some(object) = rule.as_object() else {
        violations.push(violation(
            NOTIFICATION_NOT_OBJECT,
            format!("/notifications/{index}"),
            format!("notification rule {number} must be a JSON object"),
        ));
        return;
    };
    for key in object.keys() {
        if !NOTIFICATION_KEYS.contains(&key.as_str()) {
            violations.push(violation(
                NOTIFICATION_UNKNOWN_KEY,
                format!("/notifications/{index}/{}", escape_pointer(key)),
                format!("notification rule {number} has unknown key '{key}'"),
            ));
        }
    }
    for field in ["id", "event", "subject", "body"] {
        if !object.contains_key(field) {
            violations.push(violation(
                NOTIFICATION_MISSING_FIELD,
                format!("/notifications/{index}/{field}"),
                format!("notification rule {number} is missing required \"{field}\""),
            ));
        }
    }
    check_notification_id(index, number, object, seen_ids, violations);
    check_notification_event(index, number, object, violations);
    check_notification_subject(index, number, object, violations);
    check_notification_body(index, number, object, violations);
    // The selected channels decide both whether the portal audience must be
    // non-empty and whether the `smtp` config is required. An invalid channel
    // list leaves the other checks on the conservative default (`portal`).
    let channels = notification_channels(object.get("channels"));
    let portal_selected = channels.as_ref().is_none_or(|set| set.contains("portal"));
    let smtp_selected = channels.as_ref().is_some_and(|set| set.contains("smtp"));
    check_notification_recipients(index, number, object, portal_selected, violations);
    check_notification_channels(index, number, object, channels.as_ref(), violations);
    check_notification_smtp(index, number, object, smtp_selected, violations);
}

fn check_notification_id(
    index: usize,
    number: usize,
    object: &serde_json::Map<String, Value>,
    seen_ids: &mut BTreeSet<String>,
    violations: &mut Vec<Violation>,
) {
    let Some(id) = object.get("id").and_then(Value::as_str) else {
        if object.contains_key("id") {
            violations.push(invalid_notification_id(index, number));
        }
        return;
    };
    if id.trim().is_empty()
        || id.chars().count() > MAX_NOTIFICATION_ID_CHARS
        || contains_control(id, false)
    {
        violations.push(invalid_notification_id(index, number));
        return;
    }
    if !seen_ids.insert(id.to_owned()) {
        violations.push(violation(
            INVALID_NOTIFICATION_ID,
            format!("/notifications/{index}"),
            format!("duplicate notification rule id '{id}'"),
        ));
    }
}

fn invalid_notification_id(index: usize, number: usize) -> Violation {
    violation(
        INVALID_NOTIFICATION_ID,
        format!("/notifications/{index}/id"),
        format!(
            "notification rule {number} id must be a non-blank string of at most \
             {MAX_NOTIFICATION_ID_CHARS} characters without control characters"
        ),
    )
}

fn check_notification_event(
    index: usize,
    number: usize,
    object: &serde_json::Map<String, Value>,
    violations: &mut Vec<Violation>,
) {
    if !object.contains_key("event") {
        return;
    }
    let valid = object
        .get("event")
        .and_then(Value::as_str)
        .is_some_and(|event| NOTIFICATION_EVENTS.contains(&event));
    if !valid {
        violations.push(violation(
            INVALID_NOTIFICATION_EVENT,
            format!("/notifications/{index}/event"),
            format!(
                "notification rule {number} event must be one of {}",
                NOTIFICATION_EVENTS.join(", ")
            ),
        ));
    }
}

fn check_notification_subject(
    index: usize,
    number: usize,
    object: &serde_json::Map<String, Value>,
    violations: &mut Vec<Violation>,
) {
    if !object.contains_key("subject") {
        return;
    }
    let valid = object.get("subject").and_then(Value::as_str).is_some_and(|subject| {
        !subject.trim().is_empty()
            && subject.chars().count() <= MAX_NOTIFICATION_SUBJECT_CHARS
            && !contains_control(subject, false)
            && !contains_template(subject)
    });
    if !valid {
        violations.push(violation(
            INVALID_NOTIFICATION_TEXT,
            format!("/notifications/{index}/subject"),
            format!(
                "notification rule {number} subject must be a non-blank string of at most \
                 {MAX_NOTIFICATION_SUBJECT_CHARS} characters without control characters or \
                 template expressions"
            ),
        ));
    }
}

fn check_notification_body(
    index: usize,
    number: usize,
    object: &serde_json::Map<String, Value>,
    violations: &mut Vec<Violation>,
) {
    if !object.contains_key("body") {
        return;
    }
    let valid = object.get("body").and_then(Value::as_str).is_some_and(|text| {
        text.chars().count() <= MAX_NOTIFICATION_BODY_CHARS
            && !contains_control(text, true)
            && !contains_template(text)
    });
    if !valid {
        violations.push(violation(
            INVALID_NOTIFICATION_TEXT,
            format!("/notifications/{index}/body"),
            format!(
                "notification rule {number} body must be a string of at most \
                 {MAX_NOTIFICATION_BODY_CHARS} characters without template expressions and no \
                 control characters other than newline or tab"
            ),
        ));
    }
}

fn check_notification_recipients(
    index: usize,
    number: usize,
    object: &serde_json::Map<String, Value>,
    require_portal_audience: bool,
    violations: &mut Vec<Violation>,
) {
    let Some(value) = object.get("recipients") else {
        return;
    };
    if let Some(detail) = recipients_problem(value, require_portal_audience) {
        violations.push(violation(
            INVALID_NOTIFICATION_RECIPIENTS,
            format!("/notifications/{index}/recipients"),
            format!("notification rule {number} recipients {detail}"),
        ));
    }
}

/// The first shape problem of a `recipients` value, or `None` when it is the
/// exact `{initiator: bool, principal_ids: [uuid]}` shape.
///
/// `require_portal_audience` is `true` when the rule delivers to the portal (or
/// the channel list is invalid): an `initiator: false` with no explicit ids then
/// names nobody and is refused. An SMTP-only rule may leave the portal audience
/// empty — its delivery target is the explicit email list.
fn recipients_problem(value: &Value, require_portal_audience: bool) -> Option<&'static str> {
    let Some(object) = value.as_object() else {
        return Some("must be an object");
    };
    for key in object.keys() {
        if !matches!(key.as_str(), "initiator" | "principal_ids") {
            return Some("has an unknown key");
        }
    }
    if let Some(initiator) = object.get("initiator")
        && !initiator.is_boolean()
    {
        return Some("\"initiator\" must be a boolean");
    }
    let mut audience = 0usize;
    if let Some(ids) = object.get("principal_ids") {
        let Some(ids) = ids.as_array() else {
            return Some("\"principal_ids\" must be an array of UUID strings");
        };
        if ids.len() > MAX_NOTIFICATION_RECIPIENTS {
            return Some("lists more than 100 principals");
        }
        // Canonical UUIDs, not raw strings: the same UUID written in another
        // case is the same principal and a duplicate.
        let mut seen = BTreeSet::new();
        for id in ids {
            match id.as_str().and_then(|text| Uuid::parse_str(text).ok()) {
                Some(principal) if seen.insert(principal) => {}
                _ => return Some("must list unique principal UUID strings"),
            }
        }
        audience = seen.len();
    }
    // `initiator: false` with no explicit principals is no portal audience at
    // all; it is refused rather than silently delivered to nobody. A rule that
    // selects only `smtp` has its target elsewhere and may say so.
    if require_portal_audience
        && object.get("initiator").and_then(Value::as_bool) == Some(false)
        && audience == 0
    {
        return Some("must name at least one principal when \"initiator\" is false");
    }
    None
}

/// The canonical channel set of a `channels` value, or `None` when it is not a
/// non-empty array of unique known channels. A missing value defaults to the
/// portal-only rule the slice always had.
fn notification_channels(value: Option<&Value>) -> Option<BTreeSet<&'static str>> {
    let value = value?;
    let channels = value.as_array()?;
    if channels.is_empty() || channels.len() > NOTIFICATION_CHANNELS.len() {
        return None;
    }
    let mut selected: BTreeSet<&'static str> = BTreeSet::new();
    for channel in channels {
        let name = channel.as_str()?;
        let canonical = NOTIFICATION_CHANNELS.iter().find(|known| **known == name)?;
        if !selected.insert(canonical) {
            return None;
        }
    }
    Some(selected)
}

fn check_notification_channels(
    index: usize,
    number: usize,
    object: &serde_json::Map<String, Value>,
    channels: Option<&BTreeSet<&'static str>>,
    violations: &mut Vec<Violation>,
) {
    // Absent `channels` is the portal-only default and valid.
    if !object.contains_key("channels") {
        return;
    }
    if channels.is_none() {
        violations.push(violation(
            INVALID_NOTIFICATION_CHANNELS,
            format!("/notifications/{index}/channels"),
            format!(
                "notification rule {number} channels must be a non-empty array of unique values \
                 from {}",
                NOTIFICATION_CHANNELS.join(", ")
            ),
        ));
    }
}

/// The `smtp` object is mandatory exactly when `channels` selects `smtp`, and
/// refused otherwise: an ignored config would be an ambiguous author intent.
fn check_notification_smtp(
    index: usize,
    number: usize,
    object: &serde_json::Map<String, Value>,
    smtp_selected: bool,
    violations: &mut Vec<Violation>,
) {
    let value = object.get("smtp");
    let path = || format!("/notifications/{index}/smtp");
    match (smtp_selected, value) {
        (true, None) => violations.push(violation(
            NOTIFICATION_SMTP_MISSING,
            path(),
            format!(
                "notification rule {number} selects the smtp channel but has no \"smtp\" config"
            ),
        )),
        (false, Some(_)) => violations.push(violation(
            NOTIFICATION_SMTP_UNUSED,
            path(),
            format!(
                "notification rule {number} carries \"smtp\" config but does not select the smtp channel"
            ),
        )),
        (true, Some(value)) => {
            if let Some(detail) = smtp_problem(value) {
                violations.push(violation(
                    INVALID_NOTIFICATION_SMTP,
                    path(),
                    format!("notification rule {number} smtp {detail}"),
                ));
            }
        }
        (false, None) => {}
    }
}

/// The first problem of an `smtp` value, or `None` when it is the exact
/// `{source_id: uuid, recipients: [plain email]}` shape. Recipients are trimmed,
/// must be single plain addresses (no whitespace, CR/LF or header separators)
/// and are de-duplicated case-insensitively; no email-to-person mapping happens.
fn smtp_problem(value: &Value) -> Option<String> {
    let Some(object) = value.as_object() else {
        return Some("must be an object".to_owned());
    };
    for key in object.keys() {
        if !matches!(key.as_str(), "source_id" | "recipients") {
            return Some("has an unknown key".to_owned());
        }
    }
    match object.get("source_id").and_then(Value::as_str) {
        Some(source_id) if Uuid::parse_str(source_id).is_ok() => {}
        _ => return Some("\"source_id\" must be a UUID string".to_owned()),
    }
    let Some(recipients) = object.get("recipients") else {
        return Some("must carry a \"recipients\" array".to_owned());
    };
    let Some(recipients) = recipients.as_array() else {
        return Some("\"recipients\" must be an array of email strings".to_owned());
    };
    if recipients.is_empty() {
        return Some("must name at least one email recipient".to_owned());
    }
    if recipients.len() > MAX_NOTIFICATION_SMTP_RECIPIENTS {
        return Some("lists more than 100 email recipients".to_owned());
    }
    let mut seen = BTreeSet::new();
    for recipient in recipients {
        let Some(address) = recipient.as_str() else {
            return Some("must list email strings".to_owned());
        };
        if let Some(detail) = email_problem(address) {
            return Some(detail.to_owned());
        }
        if !seen.insert(address.trim().to_lowercase()) {
            return Some("must list unique email recipients".to_owned());
        }
    }
    None
}

/// The first problem of one explicit SMTP recipient, or `None` when the trimmed
/// value is a single plain address. Deliberately conservative: one `@`, bounded
/// length, no whitespace/control characters and no header-separator characters
/// (`,`, `;`, `<`, `>`, quotes, brackets, backslash). The domain must carry a
/// dot and ASCII LDH labels; the local part is an ASCII dot-atom. SMTPUTF8 is
/// not assumed. This is an authoring gate, not a deliverability check, and it never maps
/// an address to a portal person.
pub(crate) fn email_problem(address: &str) -> Option<&'static str> {
    const FORBIDDEN: [char; 9] = [';', ',', '<', '>', '(', ')', '[', ']', '\\'];
    let trimmed = address.trim();
    if trimmed.is_empty() {
        return Some("must not be blank");
    }
    if trimmed.chars().count() > MAX_NOTIFICATION_EMAIL_CHARS {
        return Some("is longer than 254 characters");
    }
    if trimmed.chars().any(|character| character.is_whitespace() || character.is_control()) {
        return Some("must not contain whitespace or control characters");
    }
    if trimmed.chars().any(|character| FORBIDDEN.contains(&character) || character == '"') {
        return Some("must be a single plain address");
    }
    let mut parts = trimmed.split('@');
    let local = parts.next().unwrap_or_default();
    let domain = parts.next().unwrap_or_default();
    if parts.next().is_some() {
        return Some("must contain exactly one @");
    }
    if !smtp_local_valid(local) {
        return Some("has an invalid local part");
    }
    if !smtp_domain_valid(domain) {
        return Some("has an invalid domain");
    }
    None
}

fn smtp_local_valid(local: &str) -> bool {
    const ATOM_PUNCTUATION: &str = "!#$%&'*+-/=?^_`{|}~.";
    !local.is_empty()
        && local.len() <= 64
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..")
        && local.chars().all(|character| {
            character.is_ascii_alphanumeric() || ATOM_PUNCTUATION.contains(character)
        })
}

fn smtp_domain_valid(domain: &str) -> bool {
    domain.contains('.')
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                && label.as_bytes().last().is_some_and(u8::is_ascii_alphanumeric)
                && label
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '-')
        })
}

/// Whether `value` carries a control character; newline and tab are allowed
/// only where the caller permits them.
fn contains_control(value: &str, allow_newline_tab: bool) -> bool {
    value.chars().any(|character| match character {
        '\n' | '\t' => !allow_newline_tab,
        other => other.is_control(),
    })
}

/// Whether literal notification text carries a template expression. This slice
/// preserves texts exactly and renders nothing, so an expression is refused
/// rather than silently kept.
fn contains_template(value: &str) -> bool {
    value.contains("{{") || value.contains("{%")
}

/// Escapes one JSON-Pointer token (`~` then `/`, in that order).
fn escape_pointer(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

fn violation(code: &'static str, path: impl Into<String>, message: impl Into<String>) -> Violation {
    Violation { code, path: path.into(), message: message.into() }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use serde_json::{Value, json};

    use super::{ActionCatalog, DIAGNOSTIC_CODES, Violation, validate, validate_with_catalog};

    #[test]
    fn nullable_closed_object_offboarding_catalog_validation() {
        // Generated by ResourceOperationIntent.model_json_schema(), the registry producer.
        let schema: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/resource_operation_intent_schema.json"
        ))
        .unwrap();
        let body: Value = serde_json::from_str(include_str!(
            "../../../../../templates/examples/offboarding/offboarding.json"
        ))
        .unwrap();
        let mut entries: Vec<(String, Value)> = super::referenced_action_names(&body)
            .into_iter()
            .map(|name| (name, json!(true)))
            .collect();
        entries.iter_mut().find(|(name, _)| name == "resource.plan").unwrap().1 = schema;
        let pairs: Vec<(&str, Value)> =
            entries.iter().map(|(name, schema)| (name.as_str(), schema.clone())).collect();
        let catalog = catalog(&pairs, &[]);
        assert!(
            validate_with_catalog(&body, &catalog).is_ok(),
            "{:?}",
            validate_with_catalog(&body, &catalog)
        );
        let mut malformed = body.clone();
        malformed["nodes"][4]["inputs"]["destination"]["parent"] = json!(42);
        assert!(
            validate_with_catalog(&malformed, &catalog)
                .unwrap_err()
                .iter()
                .any(|v| v.code == super::INPUT_TYPE)
        );
    }

    #[test]
    fn closed_object_or_literal_classifies_both_branches_without_accepting_other_strings() {
        let mut schema = json!({"type":"object","properties":{"policy":{"anyOf":[{"$ref":"#/$defs/Policy"},{"type":"string","const":"retain"}]}},"$defs":{"Policy":{"type":"object","additionalProperties":false,"required":["stages"],"properties":{"stages":{"type":"array","items":{"type":"string"}}}}}});
        let check = |root: &Value, value: Value| {
            let body = action_body("test.action", &json!({"policy":value}));
            validate_with_catalog(&body, &catalog(&[("test.action", root.clone())], &[])).is_ok()
        };
        assert!(check(&schema, json!("retain")));
        assert!(check(&schema, json!({"stages":[]})));
        assert!(!check(&schema, json!("other")));
        assert!(!check(&schema, json!(null)));
        schema["$defs"]["Policy"]["properties"]["stages"]["items"]["writeOnly"] = json!(true);
        assert!(!check(&schema, json!("retain")));
    }

    #[test]
    fn nullable_closed_object_rejects_nested_secrets_and_ambiguous_schemas() {
        let schema = json!({"type":"object","properties":{"destination":{"anyOf":[
            {"$ref":"#/$defs/Destination"},{"type":"null"}]}},"$defs":{"Destination":{
            "type":"object","additionalProperties":false,"required":["name"],
            "properties":{"name":{"type":"string"}}}}});
        let check = |schema: &Value, value: Value| {
            let body = action_body("test.action", &json!({"destination":value}));
            validate_with_catalog(&body, &catalog(&[("test.action", schema.clone())], &[])).is_ok()
        };
        assert!(check(&schema, json!({"name":"ok"})));
        assert!(check(&schema, json!(null)));
        assert!(!check(&schema, json!({"name":42})));
        assert!(!check(&schema, json!("invalid")));
        assert!(!check(&schema, json!({"name":"ok","extra":1})));
        for marker in [
            json!({"type":"string","writeOnly":true}),
            json!({"type":"string","format":"password"}),
        ] {
            let mut unsafe_schema = schema.clone();
            unsafe_schema["$defs"]["Destination"]["properties"]["name"] = marker;
            assert!(!check(&unsafe_schema, json!({"name":"plaintext"})));
            assert!(!check(&unsafe_schema, json!({"name":"{{ form.password }}"})));
            assert!(!check(&unsafe_schema, json!(null)));
        }
        let mut open = schema.clone();
        open["$defs"]["Destination"].as_object_mut().unwrap().remove("additionalProperties");
        assert!(!check(&open, json!({"name":"ok"})));
        let mut unknown = schema.clone();
        unknown["properties"]["destination"]["anyOf"][0] = json!({"$ref":"#/$defs/Missing"});
        assert!(!check(&unknown, json!({"name":"ok"})));
        let mut ambiguous = schema.clone();
        ambiguous["properties"]["destination"]["anyOf"].as_array_mut().unwrap().push(json!({"type":"object","additionalProperties":false,"properties":{"name":{"type":"string"}}}));
        assert!(!check(&ambiguous, json!({"name":"ok"})));
    }

    #[test]
    fn scalar_union_enforces_applicable_branch_constraints() {
        let schema = json!({"type":"object","properties":{"values":{
            "type":"object","patternProperties":{"^mode$":{"anyOf":[
                {"$ref":"#/$defs/Safe"},{"type":"null"}]}}
        }},"$defs":{"Safe":{"type":"string","enum":["safe"]}}});
        let check = |value: Value| {
            let input = json!({"values":{"mode":value}});
            assert!(super::classifiable_action_schema(&schema, Some(&input)));
            let mut violations = Vec::new();
            super::check_action_inputs("a", 0, "fixture", &schema, Some(&input), &mut violations);
            violations.is_empty()
        };
        assert!(check(json!("safe")));
        assert!(check(json!(null)));
        assert!(!check(json!("unsafe")));
        assert!(!check(json!(7)));

        let union = json!({"oneOf":[{"type":"string","const":"first"},
            {"type":"string","enum":["first","second"]},{"type":"null"}]});
        let root = json!({"type":"object"});
        assert!(super::structured_input_matches(&root, &union, &json!("second"), 0));
        assert!(super::structured_input_matches(&root, &union, &json!(null), 0));
        assert!(!super::structured_input_matches(&root, &union, &json!("first"), 0));
        assert!(!super::structured_input_matches(&root, &union, &json!("other"), 0));
        assert!(!super::structured_input_matches(&root, &union, &json!(false), 0));
        let any = json!({"anyOf":[{"type":"string","const":"first"},
            {"type":"string","enum":["first","second"]},{"type":"null"}]});
        assert!(super::structured_input_matches(&root, &any, &json!("first"), 0));
    }

    #[test]
    fn nullable_tagged_plaintext_secret_is_never_classifiable() {
        for marker in [
            json!({"type":"string","writeOnly":true}),
            json!({"type":"string","format":"password"}),
        ] {
            let schema = json!({"type":"object","properties":{"choice":{"anyOf":[
                {"oneOf":[{"type":"object","required":["kind","value"],"properties":{
                    "kind":{"type":"string","const":"secret"},"value":marker
                }},{"type":"object","required":["kind"],"properties":{"kind":{"type":"string","const":"public"}}}],
                 "discriminator":{"propertyName":"kind"}},{"type":"null"}]}}});
            for value in [
                json!(null),
                json!({"kind":"public"}),
                json!({"kind":"secret","value":"plaintext"}),
                json!({"kind":"secret","value":"{{ form.password }}"}),
            ] {
                assert!(!super::classifiable_action_schema(
                    &schema,
                    Some(&json!({"choice":value}))
                ));
            }
        }
        let schema = json!({"type":"object","properties":{"choice":{"anyOf":[
            {"oneOf":[{"type":"object","required":["kind","value"],"properties":{
                "kind":{"type":"string","const":"reference"},"value":{"type":"string","format":"urm-secret-ref"}
            }}],"discriminator":{"propertyName":"kind"}},{"type":"null"}]}}});
        assert!(super::classifiable_action_schema(
            &schema,
            Some(&json!({"choice":{"kind":"reference","value":"{{ form.password }}"}}))
        ));
    }

    #[test]
    fn nullable_tagged_intent_version_classifies_and_rejects_ambiguous_shapes() {
        // Exact shape Pydantic emits for
        // `Annotated[ObserveVersion | ExactVersion, Field(discriminator="kind")] | None`.
        let root = json!({
            "$defs": {
                "ObserveVersion": {"type":"object","additionalProperties":false,
                    "required":["kind"],
                    "properties":{"kind":{"type":"string","const":"observe"}}},
                "ExactVersion": {"type":"object","additionalProperties":false,
                    "required":["kind","version"],
                    "properties":{"kind":{"type":"string","const":"exact"},
                        "version":{"type":"string"}}}
            },
            "type":"object",
            "additionalProperties":false,
            "properties":{"version":{
                "title":"Version","default":null,
                "anyOf":[
                    {"oneOf":[{"$ref":"#/$defs/ObserveVersion"},
                              {"$ref":"#/$defs/ExactVersion"}],
                     "discriminator":{"propertyName":"kind",
                        "mapping":{"observe":"#/$defs/ObserveVersion",
                                   "exact":"#/$defs/ExactVersion"}}},
                    {"type":"null"}]}}
        });
        for value in
            [json!(null), json!({"kind":"observe"}), json!({"kind":"exact","version":"v1"})]
        {
            let input = json!({"version": value});
            assert!(
                super::classifiable_action_schema(&root, Some(&input)),
                "canonical nullable tagged version must classify: {value}"
            );
        }
        // Ambiguous flattened variants (no discriminator) are not accepted.
        let flat = json!({"type":"object","properties":{"version":{"anyOf":[
            {"type":"object","additionalProperties":false,"required":["kind"],
                "properties":{"kind":{"type":"string","const":"observe"}}},
            {"type":"object","additionalProperties":false,"required":["kind","version"],
                "properties":{"kind":{"type":"string","const":"exact"},
                    "version":{"type":"string"}}},
            {"type":"null"}]}}});
        assert!(!super::classifiable_action_schema(&flat, Some(&json!({"version":null}))));
        // A scalar branch mixed with the object variants stays unclassifiable.
        let mixed = json!({"type":"object","properties":{"version":{"anyOf":[
            {"oneOf":[{"type":"object","additionalProperties":false,"required":["kind"],
                "properties":{"kind":{"type":"string","const":"observe"}}}],
             "discriminator":{"propertyName":"kind"}},
            {"type":"string"},
            {"type":"null"}]}}});
        assert!(!super::classifiable_action_schema(&mixed, Some(&json!({"version":null}))));
    }

    #[test]
    fn ref_with_pattern_properties_is_unclassifiable_for_save_and_redaction() {
        let schema = json!({"type":"object","properties":{"payload":{
            "$ref":"#/$defs/Public","patternProperties":{"^value$":{"type":"string","writeOnly":true}}
        }},"$defs":{"Public":{"type":"object","properties":{"value":{"type":"string"}}}}});
        let property = &schema["properties"]["payload"];
        let input = json!({"payload":{"value":"sensitive"}});
        assert!(!super::classifiable_action_schema(&schema, Some(&input)));
        assert_eq!(super::schema_secrecy(&schema, property, 0), None);
        assert!(!super::schema_value_matches(&schema, property, &input["payload"]));
    }

    #[test]
    fn container_const_and_enum_include_selected_union_wrappers() {
        let schema = json!({"type":"object","properties":{
            "arrays":{"type":"object","patternProperties":{"^[a-z]+$":{"type":"array","items":{"type":"string"},"const":["allowed"]}}},
            "objects":{"type":"object","patternProperties":{"^[a-z]+$":{"type":"object","properties":{"name":{"type":"string"}},"enum":[{"name":"allowed"}]}}},
            "choice":{"anyOf":[{"const":{"kind":"a","value":"allowed"},"discriminator":{"propertyName":"kind"},"oneOf":[{"type":"object","required":["kind","value"],"properties":{"kind":{"type":"string","const":"a"},"value":{"type":"string"}}}]},{"type":"null"}]}
        }});
        let accepted = json!({"arrays":{"name":["allowed"]},"objects":{"name":{"name":"allowed"}},"choice":{"kind":"a","value":"allowed"}});
        let check = |input: &Value| {
            let mut violations = Vec::new();
            super::check_action_inputs("a", 0, "fixture", &schema, Some(input), &mut violations);
            violations.is_empty()
        };
        assert!(check(&accepted));
        for (pointer, value) in [
            ("/arrays/name", json!(["other"])),
            ("/objects/name", json!({"name":"other"})),
            ("/choice/value", json!("other")),
        ] {
            let mut input = accepted.clone();
            *input.pointer_mut(pointer).unwrap() = value;
            assert!(!check(&input), "{pointer}");
        }
    }

    #[test]
    fn source_expression_is_a_selector_not_an_object_binding() {
        let schema = json!({"type":"object","properties":{
            "source":{"$ref":"#/$defs/Config"},"other":{"$ref":"#/$defs/Config"}
        },"$defs":{"Config":{"type":"object","properties":{"host":{"type":"string"}}}}});
        let catalog = catalog(&[("provider.lookup", schema)], &[]);
        let valid = action_body("provider.lookup", &json!({"source":"{{ form.source_id }}"}));
        assert!(validate_with_catalog(&valid, &catalog).is_ok());
        let invalid = action_body(
            "provider.lookup",
            &json!({"source":"{{ form.source_id }}","other":"{{ form.object }}"}),
        );
        assert!(
            rejected_with_catalog(&invalid, &catalog)
                .iter()
                .any(|violation| violation.code == super::INPUT_TYPE)
        );
    }

    #[test]
    fn classifier_accepts_typed_maps_and_nullable_tagged_values() {
        let schema = json!({"type":"object","properties":{
            "values":{"type":"object","propertyNames":{"minLength":1,"maxLength":128},
                "patternProperties":{"^[a-z][a-z0-9_.-]*$":{"discriminator":{"propertyName":"kind"},"oneOf":[
                    {"$ref":"#/$defs/StringValue"},{"$ref":"#/$defs/ListValue"}]}}},
            "secret_refs":{"type":"object","patternProperties":{"^[a-z][a-z0-9_.-]*$":{"type":"string","format":"urm-secret-ref"}}},
            "version":{"anyOf":[{"discriminator":{"propertyName":"kind"},"oneOf":[
                {"$ref":"#/$defs/Observe"},{"$ref":"#/$defs/Exact"}]},{"type":"null"}]}
        },"$defs":{
            "StringValue":{"type":"object","additionalProperties":false,"required":["kind","value"],"properties":{"kind":{"type":"string","const":"string"},"value":{"type":"string"}}},
            "ListValue":{"type":"object","additionalProperties":false,"required":["kind","value"],"properties":{"kind":{"type":"string","const":"string_list"},"value":{"type":"array","items":{"type":"string"}}}},
            "Observe":{"type":"object","additionalProperties":false,"required":["kind"],"properties":{"kind":{"type":"string","const":"observe"}}},
            "Exact":{"type":"object","additionalProperties":false,"required":["kind","version"],"properties":{"kind":{"type":"string","const":"exact"},"version":{"type":"string"}}}
        }});
        let valid = json!({"values":{"name":{"kind":"string","value":"{{ form.name }}"},"logins":{"kind":"string_list","value":["{{ form.name }}"]}},"secret_refs":{},"version":null});
        assert!(super::classifiable_action_schema(&schema, Some(&valid)));
        let check = |input: &Value| {
            let mut violations = Vec::new();
            super::check_action_inputs(
                "plan",
                0,
                "resource.plan",
                &schema,
                Some(input),
                &mut violations,
            );
            violations
        };
        assert_eq!(check(&valid).len(), 0);
        for version in [json!({"kind":"observe"}), json!({"kind":"exact","version":"v1"})] {
            let mut input = valid.clone();
            input["version"] = version;
            assert_eq!(check(&input).len(), 0);
        }
        for (pointer, bad) in [
            ("/values/name/value", json!(7)),
            ("/values/name/kind", json!("unknown")),
            ("/values/logins/value", json!([1])),
            ("/version", json!({"kind":"exact"})),
            ("/version", json!({"kind":"observe","extra":1})),
        ] {
            let mut input = valid.clone();
            *input.pointer_mut(pointer).unwrap() = bad;
            assert!(!check(&input).is_empty(), "{pointer}");
        }
        let mut invalid_key = valid.clone();
        invalid_key["values"] = json!({"{{ form.key }}":{"kind":"string","value":"x"}});
        assert_ne!(check(&invalid_key).len(), 0);
        let mut invalid_key = valid.clone();
        invalid_key["values"] = json!({"Bad Key":{"kind":"string","value":"x"}});
        assert_ne!(check(&invalid_key).len(), 0);
        let mut secret = valid.clone();
        secret["secret_refs"] = json!({"password":"plaintext"});
        let mut violations = Vec::new();
        super::check_secret_inputs(
            "plan",
            0,
            &schema,
            Some(&secret),
            &catalog(&[], &[]),
            &mut violations,
        );
        assert!(violations.iter().any(|violation| violation.code == super::SECRET_LITERAL));
        secret["secret_refs"] = json!({"password":"{{ form.password }}"});
        violations.clear();
        super::check_secret_inputs(
            "plan",
            0,
            &schema,
            Some(&secret),
            &catalog(&[], &[]),
            &mut violations,
        );
        assert_eq!(violations.len(), 0);
        let mut unsafe_schema = schema.clone();
        unsafe_schema["properties"]["values"]["patternProperties"]["^[a-z][a-z0-9_.-]*$"] = json!({"type":"object","properties":{"password":{"type":"string","format":"password"}}});
        assert!(!super::classifiable_action_schema(&unsafe_schema, Some(&valid)));
    }

    #[test]
    fn literal_string_array_destination_is_typed_but_output_index_is_closed() {
        let schema = json!({"type":"object","properties":{"value":{
            "type":"array","items":{"type":"string"}
        }}});
        let input = json!({"value":["{{ form.login }}"]});
        let path = vec!["value".to_owned(), "0".to_owned()];
        assert_eq!(
            super::binding_input_property(&schema, &path, &input).unwrap()["type"],
            "string"
        );
        assert!(super::binding_property(&schema, &path, true, false).is_err());
        for index in ["01", "1", "{{ form.index }}"] {
            assert!(
                super::binding_input_property(&schema, &["value".into(), index.into()], &input)
                    .is_err()
            );
        }
        let tuple = json!({"type":"object","properties":{"value":{
            "type":"array","prefixItems":[{"type":"string"}],"items":{"type":"string"}
        }}});
        assert!(super::binding_input_property(&tuple, &path, &input).is_err());
    }

    #[test]
    fn literal_pattern_keys_select_typed_intent_leaves() {
        let schema = json!({"type":"object","properties":{
            "values":{"type":"object","patternProperties":{"^[a-z][a-z0-9_.-]*$":{
                "oneOf":[
                    {"type":"object","properties":{"kind":{"type":"string","const":"integer"},"value":{"type":"integer"}},"required":["kind","value"]},
                    {"type":"object","properties":{"kind":{"type":"string","const":"boolean"},"value":{"type":"boolean"}},"required":["kind","value"]}],
                "discriminator":{"propertyName":"kind"}}}},
            "secret_refs":{"type":"object","patternProperties":{"^[a-z][a-z0-9_.-]*$":{"type":"string","format":"urm-secret-ref"}}}
        }});
        let input = json!({"values":{"quota":{"kind":"integer","value":"{{ form.quota }}"}},"secret_refs":{"password":"{{ form.password }}"}});
        let field = |parts: &[&str]| parts.iter().map(ToString::to_string).collect::<Vec<_>>();
        let number =
            super::binding_input_property(&schema, &field(&["values", "quota", "value"]), &input)
                .unwrap();
        assert_eq!(number["type"], "integer");
        let secret =
            super::binding_input_property(&schema, &field(&["secret_refs", "password"]), &input)
                .unwrap();
        assert_eq!(super::schema_secrecy(&schema, secret, 0), Some(true));
        assert!(
            super::binding_input_property(
                &schema,
                &field(&["secret_refs", "{{ form.key }}"]),
                &input
            )
            .is_err()
        );
        let mut ambiguous = schema.clone();
        ambiguous["properties"]["secret_refs"]["patternProperties"]["password$"] =
            json!({"type":"string"});
        assert!(
            super::binding_input_property(&ambiguous, &field(&["secret_refs", "password"]), &input)
                .is_err()
        );
    }

    #[test]
    fn nested_secret_reference_requires_direct_form_binding() {
        let schema = json!({"type":"object","properties":{"secret_refs":{
            "type":"object","patternProperties":{"^[a-z][a-z0-9_.-]*$":{"type":"string","format":"urm-secret-ref"}}
        }}});
        let catalog = ActionCatalog::new(
            [(
                "resource.plan".to_owned(),
                super::ActionSchemas { inputs: schema.clone(), outputs: json!({}) },
            )]
            .into_iter()
            .collect(),
            BTreeSet::new(),
        );
        let node = json!({"id":"plan","type":"action","action":"resource.plan","inputs":{"secret_refs":{"password":"{{ form.password }}"}}});
        let mut violations = Vec::new();
        super::check_secret_inputs(
            "plan",
            0,
            &schema,
            node.get("inputs"),
            &catalog,
            &mut violations,
        );
        assert_eq!(violations.len(), 0);
        let secrets = ["password".to_owned()].into_iter().collect();
        assert!(super::check_launch_node_secret_uses(&node, 0, &secrets, &catalog).is_ok());
        let body = json!({"nodes":[node.clone()]});
        assert!(super::secret_form_variables(&body, &catalog).unwrap().contains("password"));
        for malformed in
            [json!({"nested":"{{ form.password }}"}), json!(["{{ form.password }}"]), json!({})]
        {
            let mut malformed_body = body.clone();
            malformed_body["nodes"][0]["inputs"]["secret_refs"]["password"] = malformed;
            assert_eq!(super::secret_form_variables(&malformed_body, &catalog), Err(()));
        }
        let mut bad = node;
        bad["inputs"]["secret_refs"]["password"] = json!("prefix {{ form.password }}");
        assert!(super::check_launch_node_secret_uses(&bad, 0, &secrets, &catalog).is_err());
        bad["inputs"]["secret_refs"]["password"] = json!("plaintext");
        violations.clear();
        super::check_secret_inputs(
            "plan",
            0,
            &schema,
            bad.get("inputs"),
            &catalog,
            &mut violations,
        );
        assert_ne!(violations.len(), 0);
    }

    #[test]
    fn rename_matrix_all_executable_sites_and_structure() {
        let body = json!({"start":"a-b","nodes":[
            {"id":"a-b","type":"action","action":"missing","name":"{{ steps['a-b'].output.value }}","inputs":{"x/~":["{{ steps['a-b'].output['get'] }}"]},"ui":{"label":"a-b"}},
            {"id":"approve","type":"approval","assignees":"{{ steps['a-b'].output.items }}"},
            {"id":"set","type":"set","values":{"list":["{{ steps['a-b'].output.value }}"]}},
            {"id":"wait","type":"wait","until":"{{ steps['a-b'].output.value }}"},
            {"id":"subflow","type":"subflow","template":"a-b","inputs":{"v":"{{ steps['a-b'].output.value }}"}},
            {"id":"form","type":"form","form":{"schema":{"title":"{{ steps['a-b'].output.value }}"}}}
        ],"edges":[{"from":"a-b","to":"approve","when":"steps['a-b'].output.value == 'steps.a-b.output.value'"},{"from":"approve","to":null},{"from":"subflow","to":"a-b"}],"metadata":"untouched"});
        let original = body.clone();
        let result = super::rename_node(&body, "a-b", "renamed").unwrap();
        assert_eq!(body, original);
        let mut expected = original;
        expected["start"] = json!("renamed");
        expected["nodes"][0]["id"] = json!("renamed");
        expected["nodes"][0]["inputs"]["x/~"][0] = json!("{{ steps[\"renamed\"].output['get'] }}");
        expected["nodes"][1]["assignees"] = json!("{{ steps[\"renamed\"].output.items }}");
        expected["nodes"][2]["values"]["list"][0] = json!("{{ steps[\"renamed\"].output.value }}");
        expected["nodes"][3]["until"] = json!("{{ steps[\"renamed\"].output.value }}");
        expected["nodes"][4]["inputs"]["v"] = json!("{{ steps[\"renamed\"].output.value }}");
        expected["edges"][0]["from"] = json!("renamed");
        expected["edges"][0]["when"] =
            json!("steps[\"renamed\"].output.value == 'steps.a-b.output.value'");
        expected["edges"][2]["to"] = json!("renamed");
        // Whole-body equality also proves every label/schema/key/UI field and
        // terminal endpoint remained exactly unchanged.
        assert_eq!(result, expected);
    }

    #[test]
    fn form_check_graph_contract_parity() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../../../../tests/fixtures/form_checks.json"))
                .unwrap();
        for case in fixture["cases"].as_array().unwrap() {
            let mut node = json!({"id":"confirm", "type":"form", "form":{"kind":"inline","schema":fixture["form"]}});
            node.as_object_mut().unwrap().extend(case["node"].as_object().unwrap().clone());
            let body = json!({"schema_version":1,"start":"producer","nodes":[
                {"id":"producer","type":"action","action":"test.producer"},node
            ],"edges":[{"from":"producer","to":"confirm"}]});
            let names = if case["capability"] == false {
                BTreeSet::new()
            } else {
                BTreeSet::from(["test.available".to_owned()])
            };
            let catalog = ActionCatalog::new(
                BTreeMap::from([
                    (
                        "test.producer".to_owned(),
                        super::ActionSchemas {
                            inputs: json!({"type":"object"}),
                            outputs: fixture["outputs"].clone(),
                        },
                    ),
                    (
                        "test.available".to_owned(),
                        super::ActionSchemas {
                            inputs: fixture["inputs"].clone(),
                            outputs: json!({"type":"object"}),
                        },
                    ),
                ]),
                BTreeSet::new(),
            )
            .with_form_checks(names);
            let valid = validate_with_catalog(&body, &catalog).is_ok()
                && super::validate_launch_form_flows(&body, &json!({"type":"object", "title":"Launch", "properties":{"password":{"type":"string","title":"Password","writeOnly":true}},"required":[],"additionalProperties":false}), &catalog).is_ok()
                && super::validate_output_bindings(
                    &body,
                    &BTreeMap::from([("confirm".to_owned(), fixture["form"].clone())]),
                    &catalog,
                )
                .is_ok();
            assert_eq!(valid, case["accept"].as_bool().unwrap(), "{}", case["name"]);
            if valid {
                let mut expected = BTreeSet::from(["test.producer".to_owned()]);
                if body["nodes"][1]["checks"].as_array().is_some_and(|checks| !checks.is_empty()) {
                    expected.insert("test.available".to_owned());
                }
                assert_eq!(super::referenced_action_names(&body), expected);
            }
        }
    }

    #[test]
    fn rename_form_executable_reads_not_form_schema_or_check_identity() {
        let body = json!({"start":"old", "nodes":[{"id":"old","type":"condition"},
            {"id":"confirm","type":"form","form":{"kind":"inline","schema":{"title":"{{ steps.old.output.email }}"}},
             "prefill":{"email":"{{ steps.old.output.email }}"},"checks":[{"id":"old","action":"old", "inputs":{"email":"{{ steps.old.output.email }}"},"when":"steps.old.output.age > 0 and answer.enabled"}]}],"edges":[]});
        let renamed = super::rename_node(&body, "old", "next").unwrap();
        assert_eq!(renamed["nodes"][1]["form"], body["nodes"][1]["form"]);
        assert_eq!(renamed["nodes"][1]["checks"][0]["id"], "old");
        assert_eq!(renamed["nodes"][1]["checks"][0]["action"], "old");
        assert_eq!(renamed["nodes"][1]["prefill"]["email"], "{{ steps[\"next\"].output.email }}");
        assert_eq!(
            renamed["nodes"][1]["checks"][0]["inputs"]["email"],
            "{{ steps[\"next\"].output.email }}"
        );
        assert_eq!(
            renamed["nodes"][1]["checks"][0]["when"],
            "steps[\"next\"].output.age > 0 and answer.enabled"
        );
    }

    #[test]
    fn rename_matrix_atomic_errors_and_incomplete_drafts() {
        let body = json!({"nodes":[{"id":"old","type":"action","inputs":{"x/~":["{{ steps[vars.id].output.value }}","{{ steps.old.output.value( }}"]}},{"id":"taken","type":"approval","assignees":"{{ steps.old.output.value() }}"}]});
        let original = body.clone();
        let super::RenameError::Expressions(violations) =
            super::rename_node(&body, "old", "renamed").unwrap_err()
        else {
            panic!("expected expression failures")
        };
        assert_eq!(
            violations.iter().map(|v| v.path.as_str()).collect::<Vec<_>>(),
            vec!["/nodes/0/inputs/x~1~0/0", "/nodes/0/inputs/x~1~0/1", "/nodes/1/assignees"]
        );
        assert!(
            violations.iter().all(|v| v.code == "rename_expression"
                && v.message == "expression cannot be safely renamed")
        );
        assert_eq!(body, original);
        for next in ["", "bad-id", "9first", "__bad", "taken"] {
            assert!(matches!(
                super::rename_node(&body, "old", next),
                Err(super::RenameError::Input(_))
            ));
        }
        assert!(matches!(
            super::rename_node(&body, "unknown", "renamed"),
            Err(super::RenameError::Input(_))
        ));
        let draft = json!({"nodes":[{"id":"old","type":"action","action":"unregistered","inputs":{"literal":"secret-like literal"}}]});
        assert!(super::rename_node(&draft, "old", "renamed").is_ok());
        let duplicate = json!({"nodes":[{"id":"old"},{"id":"old"}]});
        assert!(matches!(
            super::rename_node(&duplicate, "old", "renamed"),
            Err(super::RenameError::Input(_))
        ));
    }

    #[test]
    fn shared_structural_availability() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../../apps/worker/tests/fixtures/path_availability.json"
        ))
        .unwrap();
        for case in fixture["cases"].as_array().unwrap() {
            let result = validate(&case["body"]);
            assert_eq!(result.is_ok(), case["accept"].as_bool().unwrap(), "{case}: {result:?}");
            if let Err(violations) = result {
                assert!(violations.iter().any(|v| v.code == "steps_reference"));
            }
        }
    }

    #[test]
    fn shared_output_binding_proof() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../../apps/worker/tests/fixtures/output_bindings.json"
        ))
        .unwrap();
        for case in fixture["cases"].as_array().unwrap() {
            let mut outputs =
                json!({"type":"object","properties":{"value":case["source"]},"required":["value"]});
            if case["required"] == false {
                outputs["required"] = json!([]);
            }
            if let Some(defs) = case.get("defs") {
                outputs["$defs"] = defs.clone();
            }
            if let Some(depth) = case["reference_depth"].as_u64() {
                let mut definitions = serde_json::Map::new();
                for index in 0..depth - 1 {
                    definitions.insert(
                        format!("Level{index}"),
                        json!({"$ref":format!("#/$defs/Level{}",index+1)}),
                    );
                }
                definitions.insert(format!("Level{}", depth - 1), json!({"type":"string"}));
                outputs["$defs"] = Value::Object(definitions);
            }
            let catalog = ActionCatalog::new(
                BTreeMap::from([
                    (
                        "producer".to_owned(),
                        super::ActionSchemas { inputs: json!({"type":"object"}), outputs },
                    ),
                    (
                        "consumer".to_owned(),
                        super::ActionSchemas {
                            inputs: json!({"type":"object","properties":{"value":case["destination"]}}),
                            outputs: json!({"type":"object"}),
                        },
                    ),
                ]),
                BTreeSet::new(),
            );
            let text = case["text"].as_str().unwrap_or("{{ steps.producer.output.value }}");
            let body = json!({"start":"producer","nodes":[
                {"id":"producer","type":"action","action":"producer"},
                {"id":"consumer","type":"action","action":"consumer","inputs":{"value":text}}
            ],"edges":[{"from":"producer","to":"consumer"}]});
            let result = super::validate_output_bindings(&body, &BTreeMap::new(), &catalog);
            assert_eq!(result.is_ok(), case["accept"].as_bool().unwrap(), "{case}: {result:?}");
        }
    }

    #[test]
    fn nested_output_presence_secrecy_and_reference_budget() {
        for (required, secret) in [(false, false), (true, true), (true, false)] {
            let outputs = json!({"type":"object","required":if required {json!(["person"])} else {json!([])},
                "properties":{"person":{"$ref":"#/$defs/Person"}},"$defs":{"Person":{"type":"object","writeOnly":secret,
                    "properties":{"name":{"type":"string"}},"required":["name"]}}});
            let catalog = ActionCatalog::new(
                BTreeMap::from([
                    (
                        "producer".to_owned(),
                        super::ActionSchemas { inputs: json!({"type":"object"}), outputs },
                    ),
                    (
                        "consumer".to_owned(),
                        super::ActionSchemas {
                            inputs: json!({"type":"object","properties":{"nested/~":{"type":"object","properties":{"value":{"type":"string"}}}}}),
                            outputs: json!({}),
                        },
                    ),
                ]),
                BTreeSet::new(),
            );
            let body = json!({"start":"producer","nodes":[{"id":"consumer","type":"action","action":"consumer","inputs":{"nested/~":{"value":"{{ steps.producer.output.person.name }}"}}},
                {"id":"producer","type":"action","action":"producer"}],"edges":[{"from":"producer","to":"consumer"}]});
            let result = super::validate_output_bindings(&body, &BTreeMap::new(), &catalog);
            assert_eq!(result.is_ok(), required && !secret);
            if let Err(violations) = result {
                assert_eq!(violations[0].path, "/nodes/0/inputs/nested~1~0/value");
            }
        }
    }

    fn input_catalog(actions: BTreeMap<String, Value>, secrets: BTreeSet<String>) -> ActionCatalog {
        ActionCatalog::new(
            actions
                .into_iter()
                .map(|(name, inputs)| (name, super::ActionSchemas { inputs, outputs: json!({}) }))
                .collect(),
            secrets,
        )
    }

    /// Typed late-form fixtures declare their output schema explicitly. Supply a
    /// reachable form->consumer graph so these tests also exercise availability.
    fn check_late_fixture(
        body: &Value,
        forms: &BTreeMap<String, Value>,
        catalog: &ActionCatalog,
    ) -> Result<(), Vec<Violation>> {
        let mut nodes = Vec::new();
        let mut edges = Vec::new();
        for (id, schema) in forms {
            nodes.push(json!({"id":id,"type":"form","form":{"kind":"inline","schema":schema}}));
        }
        for (index, node) in body["nodes"].as_array().into_iter().flatten().enumerate() {
            let mut node = node.clone();
            if node.get("id").is_none() {
                node["id"] = json!(format!("consumer{index}"));
            }
            nodes.push(node);
        }
        for pair in nodes.windows(2) {
            edges.push(json!({"from":pair[0]["id"],"to":pair[1]["id"]}));
        }
        for edge in body["edges"].as_array().into_iter().flatten() {
            let mut edge = edge.clone();
            if edge.get("from").is_none() {
                edge["from"] = nodes[0]["id"].clone();
            }
            edges.push(edge);
        }
        super::validate_output_bindings(
            &json!({"start":nodes[0]["id"],"nodes":nodes,"edges":edges}),
            forms,
            catalog,
        )
    }

    #[test]
    fn smtp_recipient_transport_compatibility() {
        for address in [
            "почта@example.com",
            "a@-example.com",
            "a@exa_mple.com",
            ".a@example.com",
            "a..b@example.com",
        ] {
            assert!(
                super::email_problem(address).is_some(),
                "invalid transport address accepted: {address}"
            );
        }
        assert_eq!(super::email_problem("qa+tag@example.invalid"), None);
    }

    #[test]
    fn late_form_timeout_duration_subset_is_positive_and_representable() {
        for text in ["PT72H", "P1DT2H3M4.5S", "PT0.000001S", "10s", "5m", "1h", "1d"] {
            assert!(super::form_timeout_duration(text).is_some(), "{text}");
        }
        for text in [
            "",
            "P",
            "PT",
            "P1DT",
            "PT0S",
            "0s",
            "PT-1S",
            "-1s",
            "PT1S1H",
            "P1M",
            "PT.5S",
            "PT1.S",
            "PT1.2.3S",
            "PT1e2S",
            "PT1H1H",
            "PT0.0000001S",
            "P1000000000D",
            "PT١S",
            "{{ form.timeout }}",
            "2030-01-02T09:00:00Z",
        ] {
            assert!(super::form_timeout_duration(text).is_none(), "{text}");
        }
        assert!(super::form_timeout_duration(&format!("PT{}S", "9".repeat(400))).is_none());
    }

    #[test]
    fn late_secret_flow_matrix_is_fail_closed() {
        assert_eq!(
            super::scalar_input_types(
                &json!({}),
                &json!({"oneOf":[{"type":"integer"},{"type":"number"}]}),
                0
            ),
            BTreeSet::from(["integer".to_owned(), "number".to_owned()])
        );
        assert!(
            super::scalar_input_types(
                &json!({}),
                &json!({"type":"number","anyOf":[{"type":"integer"},{"type":"null"}]}),
                0
            )
            .is_empty()
        );
        let forms = std::collections::BTreeMap::from([(
            "ask".to_owned(),
            json!({
                "type":"object", "required":["password","count"],
                "properties":{"password":{"type":"string","writeOnly":true},"count":{"type":"integer"}}
            }),
        )]);
        let catalog = input_catalog(
            std::collections::BTreeMap::from([(
                "test.action".to_owned(),
                json!({"type":"object","properties":{"password":{"type":"string","writeOnly":true},"plain":{"type":"string"}}}),
            )]),
            std::collections::BTreeSet::new(),
        );
        let body = json!({"nodes":[{"id":"call","type":"action","action":"test.action","inputs":{"password":"{{ steps.ask.output.password }}"}}],"edges":[]});
        assert!(check_late_fixture(&body, &forms, &catalog).is_ok());
        let nullable = input_catalog(
            std::collections::BTreeMap::from([(
                "test.action".to_owned(),
                json!({"type":"object","properties":{
                    "plain":{"anyOf":[{"type":"string"},{"type":"null"}]},
                    "password":{"anyOf":[{"type":"string","writeOnly":true},{"type":"null"}]}
                }}),
            )]),
            std::collections::BTreeSet::new(),
        );
        assert!(check_late_fixture(&body, &forms, &nullable).is_ok());
        let mismatch = json!({"nodes":[{"type":"action","action":"test.action","inputs":{"plain":"{{ steps.ask.output.count }}"}}]});
        assert!(check_late_fixture(&mismatch, &forms, &nullable).is_err());
        for input in ["{{ steps.ask.output.count }}", "{{ steps.ask.output.count + 0 }}"] {
            let mismatch = json!({"nodes":[{"type":"action","action":"test.action","inputs":{"plain":input}}]});
            assert!(check_late_fixture(&mismatch, &forms, &catalog).is_err());
        }
        for value in [
            "prefix {{ steps.ask.output.password }}",
            "{{ [steps][0] }}",
            "{{ steps.get('ask') }}",
            "{{ steps if true else {} }}",
            "{{ (steps.get)('ask').output.password }}",
            "{{ steps.ask.output }}",
            "{{ steps.ask.output.missing }}",
            "{{ steps.ask.output.password[0] }}",
            "{{ steps [ vars.step ].output.password }}",
        ] {
            let mut rejected = body.clone();
            rejected["nodes"][0]["inputs"]["password"] = json!(value);
            assert!(check_late_fixture(&rejected, &forms, &catalog).is_err());
        }
        for node in [
            json!({"type":"set","values":{"alias":"{{ steps.ask.output.password }}"}}),
            json!({"type":"subflow","inputs":{"password":"{{ steps.ask.output.password }}"}}),
            json!({"type":"action","action":"test.action","inputs":{"plain":"{{ steps.ask.output.password }}"}}),
            json!({"type":"action","action":"unknown","inputs":{"password":"{{ steps.ask.output.password }}"}}),
            json!({"type":"set","name":"{{ steps.ask.output.password }}"}),
        ] {
            assert!(check_late_fixture(&json!({"nodes":[node]}), &forms, &catalog).is_err());
        }
        assert!(
            check_late_fixture(
                &json!({"edges":[{"when":"steps.ask.output.password"}]}),
                &forms,
                &catalog
            )
            .is_err()
        );
    }

    #[test]
    fn direct_late_form_lists_feed_array_action_inputs() {
        let forms = std::collections::BTreeMap::from([(
            "ask".to_owned(),
            json!({"type":"object","required":["groups"],"properties":{"groups":{"type":"array","items":{"type":"string"},"uniqueItems":true}}}),
        )]);
        let catalog = input_catalog(
            std::collections::BTreeMap::from([(
                "test.action".to_owned(),
                json!({"type":"object","properties":{"groups":{"type":"array","items":{"type":"string"}},"plain":{"type":"string"}}}),
            )]),
            std::collections::BTreeSet::new(),
        );
        let body = json!({"nodes":[{"type":"action","action":"test.action","inputs":{"groups":"{{ steps.ask.output.groups }}"}}]});
        assert!(check_late_fixture(&body, &forms, &catalog).is_ok());
        let mismatch = json!({"nodes":[{"type":"action","action":"test.action","inputs":{"plain":"{{ steps.ask.output.groups }}"}}]});
        assert!(check_late_fixture(&mismatch, &forms, &catalog).is_err());
        for input in [
            json!("{{ steps.ask.output.groups | join(',') }}"),
            json!(["{{ steps.ask.output.groups }}"]),
        ] {
            let mut composed = body.clone();
            composed["nodes"][0]["inputs"]["groups"] = input;
            assert!(check_late_fixture(&composed, &forms, &catalog).is_err());
        }
    }

    #[test]
    fn late_call_access_and_method_named_fields_are_classified_consistently() {
        let forms = std::collections::BTreeMap::from([(
            "ask".to_owned(),
            json!({
                "type":"object", "required":["password","get","items"],
                "properties": {
                    "password": {"type": "string", "writeOnly": true},
                    "get": {"type": "string"},
                    "items": {"type": "string"}
                }
            }),
        )]);
        let catalog = input_catalog(
            std::collections::BTreeMap::from([(
                "test.action".to_owned(),
                json!({"type": "object", "properties": {
                    "password": {"type": "string", "writeOnly": true},
                    "plain": {"type": "string"}
                }}),
            )]),
            std::collections::BTreeSet::new(),
        );
        // A declared field named `get` must not turn a method call into a
        // classified field read: the call is refused, so the sealed
        // reference can never be aliased into another variable.
        let call = json!({"nodes": [{"type": "set", "values": {
            "alias": "{{ steps.ask.output.get('password') }}"
        }}]});
        assert!(check_late_fixture(&call, &forms, &catalog).is_err());
        // A literal read of a field whose name matches a dict method stays a
        // declared-field read and is accepted.
        let value_read = json!({"nodes": [{"type": "set", "values": {
            "alias": "{{ steps.ask.output.items }}"
        }}]});
        assert!(check_late_fixture(&value_read, &forms, &catalog).is_ok());
    }

    /// The violations `validate` returns for a rejected body.
    fn rejected(body: &Value) -> Vec<Violation> {
        validate(body).expect_err("the body is rejected")
    }

    /// The violations `validate_with_catalog` returns for a rejected body.
    fn rejected_with_catalog(body: &Value, catalog: &ActionCatalog) -> Vec<Violation> {
        validate_with_catalog(body, catalog).expect_err("the body is rejected")
    }

    fn one(code: &'static str, path: &str, message: &str) -> Vec<Violation> {
        vec![Violation { code, path: path.to_owned(), message: message.to_owned() }]
    }

    #[test]
    fn intermediate_reference_markers_remain_secret_for_scalar_and_nested_gates() {
        let schema = json!({"type":"object","$defs":{"first":{"$ref":"#/$defs/last","writeOnly":true},"last":{"type":"string"}},
            "properties":{"opaque":{"$ref":"#/$defs/first"},"record":{"type":"object","additionalProperties":{"$ref":"#/$defs/first"}}}});
        assert_eq!(
            super::property_secrecy(&schema, &schema["properties"]["opaque"], 0),
            Some(true)
        );
        assert_eq!(super::property_secrecy(&schema, &schema["properties"]["record"], 0), None);
    }

    fn tagged_schema() -> Value {
        json!({"type":"object","properties":{"policy":{
            "oneOf":[{"$ref":"#/$defs/Before"},{"$ref":"#/$defs/Expired"}],
            "discriminator":{"propertyName":"kind"}
        }},"$defs":{
            "Before":{"type":"object","required":["kind","offset_seconds"],"additionalProperties":false,
                "properties":{"kind":{"type":"string","const":"before_expiry"},"offset_seconds":{"type":"integer"}}},
            "Expired":{"type":"object","required":["kind"],"additionalProperties":false,
                "properties":{"kind":{"type":"string","const":"expired"}}}
        }})
    }

    #[test]
    fn tagged_object_union_is_classifiable_without_authorizing_unknown_tags() {
        let schema = tagged_schema();
        let policy = &schema["properties"]["policy"];
        assert_eq!(super::property_secrecy(&schema, policy, 0), Some(false));
        assert!(super::classifiable_action_schema(
            &schema,
            Some(&json!({"policy":{"kind":"expired"}}))
        ));
        assert!(super::schema_value_matches(&schema, policy, &json!({"kind":"expired"})));
        for value in [json!({}), json!({"kind":"unknown"}), json!({"kind":1}), json!("expired")] {
            assert!(!super::schema_value_matches(&schema, policy, &value));
        }
    }

    #[test]
    fn tagged_object_union_does_not_authorize_nested_plaintext_secrets() {
        let mut schema = tagged_schema();
        schema["$defs"]["Expired"]["properties"]["opaque"] =
            json!({"type":"string","writeOnly":true});
        assert_eq!(super::property_secrecy(&schema, &schema["properties"]["policy"], 0), None);
        assert!(!super::classifiable_action_schema(
            &schema,
            Some(&json!({"policy":"{{ form.policy }}"}))
        ));
        schema["$defs"]["Expired"]["writeOnly"] = json!(true);
        assert_eq!(super::schema_secrecy(&schema, &schema["properties"]["policy"], 0), Some(true));
    }

    #[test]
    fn malformed_tagged_object_unions_remain_unclassifiable() {
        let source = tagged_schema();
        for key in ["properties", "items", "additionalProperties"] {
            let mut schema = source.clone();
            schema["properties"]["policy"][key] =
                json!({"opaque":{"type":"string","writeOnly":true}});
            assert_eq!(
                super::schema_secrecy(&schema, &schema["properties"]["policy"], 0),
                None,
                "{key}"
            );
            assert!(
                !super::schema_value_matches(
                    &schema,
                    &schema["properties"]["policy"],
                    &json!({"kind":"expired"})
                ),
                "{key}"
            );
        }
        for (pointer, value) in [
            ("/properties/policy/discriminator/propertyName", json!("")),
            ("/$defs/Expired/properties/kind/const", json!("before_expiry")),
            ("/$defs/Expired/properties/kind/const", json!(null)),
            ("/$defs/Expired/required", json!([])),
            ("/$defs/Expired/type", json!("array")),
            ("/properties/policy/oneOf/1/$ref", json!("https://invalid.example/schema")),
        ] {
            let mut schema = source.clone();
            *schema.pointer_mut(pointer).unwrap() = value;
            let policy = &schema["properties"]["policy"];
            assert_eq!(super::schema_secrecy(&schema, policy, 0), None, "{pointer}");
            assert!(
                !super::schema_value_matches(&schema, policy, &json!({"kind":"expired"})),
                "{pointer}"
            );
        }
    }

    #[test]
    fn nested_reference_composition_cannot_authorize_plaintext_launch_variables() {
        let schema = json!({"type":"object","$defs":{"plain":{"type":"string"}},
            "properties":{"config":{"type":"object","properties":{"opaque":{"$ref":"#/$defs/plain","allOf":[{"writeOnly":true}]}}}}});
        assert_eq!(super::property_secrecy(&schema, &schema["properties"]["config"], 0), None);
        assert!(!super::classifiable_action_schema(
            &schema,
            Some(&json!({"config":{"opaque":"{{ form.opaque }}"}}))
        ));
    }

    #[test]
    fn nested_secret_reference_cycles_are_rejected() {
        for definitions in [
            json!({"Loop":{"$ref":"#/$defs/Loop","format":"urm-secret-ref"}}),
            json!({"Loop":{"$ref":"#/$defs/Other"},
                "Other":{"$ref":"#/$defs/Loop","format":"urm-secret-ref"}}),
            json!({"Loop":{"$ref":"#/$defs/missing","format":"urm-secret-ref"}}),
        ] {
            let schema = json!({"type":"object","$defs":definitions,
            "properties":{"config":{"type":"object","properties":{
                "opaque":{"$ref":"#/$defs/Loop"}
            }}}});
            assert_eq!(super::property_secrecy(&schema, &schema["properties"]["config"], 0), None);
            assert!(!super::classifiable_action_schema(&schema, Some(&json!({"config":{}}))));
        }
    }

    #[test]
    fn root_dependency_and_root_markers_cannot_bypass_launch_classification() {
        let schema = json!({"type":"object","properties":{"opaque":{"type":"string"}},
            "dependencies":{"opaque":{"properties":{"opaque":{"writeOnly":true}}}}});
        assert!(!super::classifiable_action_schema(
            &schema,
            Some(&json!({"opaque":"{{ form.opaque }}"}))
        ));
        let root_secret =
            json!({"type":"object","writeOnly":true,"properties":{"opaque":{"type":"string"}}});
        assert!(super::is_secret_property(&root_secret, "opaque"));
    }

    fn catalog(actions: &[(&str, Value)], secrets: &[&str]) -> ActionCatalog {
        input_catalog(
            actions.iter().map(|(name, schema)| ((*name).to_owned(), schema.clone())).collect(),
            secrets.iter().map(|name| (*name).to_owned()).collect(),
        )
    }

    fn launch_schema() -> Value {
        json!({"type":"object","title":"Launch","additionalProperties":false,"required":[],
        "properties":{
            "login":{"type":"string","title":"Login"},
            "enabled":{"type":"boolean","title":"Enabled"},
            "password":{"type":"string","title":"Password","format":"password"}
        }})
    }

    fn empty_launch_schema() -> Value {
        json!({"type":"object","title":"Launch","additionalProperties":false,"required":[],
        "properties":{}})
    }

    #[test]
    fn launch_metadata_is_optional_for_drafts_and_does_not_change_graph_version() {
        let mut body = action_body("create", &json!({}));
        assert!(validate(&body).is_ok());
        body["launch_form"] = json!({"kind":"inline","schema":launch_schema()});
        assert!(validate(&body).is_ok());
        body["launch_form"] = json!({"kind":"catalog","name":"launch"});
        assert!(validate(&body).is_ok());
        body["launch_form"]["name"] = json!("../bad");
        assert_eq!(rejected(&body)[0].code, "launch_form");
    }

    #[test]
    fn launch_flow_error_phases_preserve_precedence() {
        let actions = catalog(&[], &[]);
        let mut body = json!({
            "nodes":[{"type":"set"}],
            "edges":[{"when":"form.password == 'x'"}]
        });
        let check = |body: &Value| {
            super::validate_launch_form_flows(body, &launch_schema(), &actions).unwrap_err()
        };
        assert_eq!(
            check(&body),
            "secret field 'password' may only be a direct form reference in a secret action input"
        );
        body["edges"] = json!([{"when":"form['login']"}]);
        assert_eq!(check(&body), super::UNCLASSIFIABLE_FORM_MESSAGE);
        body["edges"] = json!([{"when":"form.unknown"}]);
        assert_eq!(check(&body), "graph references undeclared launch form field 'unknown'");
        body["edges"] = json!([{"when":"form.password"}]);
        assert_eq!(
            check(&body),
            "secret field 'password' may only be a direct form reference in a secret action input"
        );
        body["nodes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type":"subflow","inputs":{"login":"{{ form.login }}"}}));
        assert_eq!(
            check(&body),
            "secret field 'password' may only be a direct form reference in a secret action input"
        );
        assert_eq!(
            super::validate_launch_form_flows(&body, &json!({}), &actions).unwrap_err(),
            "launch form schema is unavailable"
        );
        let actions = catalog(
            &[(
                "create",
                json!({"type":"object","properties":{"password":{"type":"string","writeOnly":true}}}),
            )],
            &[],
        );
        let mut body = action_body("create", &json!({"password":"{{ form.login }}"}));
        body["nodes"].as_array_mut().unwrap().push(json!({"type":"set"}));
        assert_eq!(
            super::validate_launch_form_flows(&body, &launch_schema(), &actions).unwrap_err(),
            "field 'login' flows to a secret action input but is not declared secret"
        );
    }

    #[test]
    fn declared_fields_and_direct_secret_action_flows_are_checked() {
        let actions = catalog(
            &[(
                "create",
                json!({"type":"object","properties":{
            "password":{"type":"string","writeOnly":true}, "login":{"type":"string"}}}),
            )],
            &[],
        );
        let body = action_body(
            "create",
            &json!({"password":"{{ form.password }}","login":"{{ form.login }}"}),
        );
        assert!(super::validate_launch_form_flows(&body, &launch_schema(), &actions).is_ok());
        for (case_index, inputs) in [
            json!({"password":"{{ form.login }}"}),
            json!({"login":"{{ form.password }}"}),
            json!({"password":"prefix {{ form.password }}"}),
            json!({"password":"{{ vars.password }}"}),
            json!({"login":"{{ form.unknown }}"}),
            json!({"login":"{{ form['login'] }}"}),
            json!({"login":"{{ form }}"}),
            json!({"login":{"nested":"{{ form.password }}"}}),
            json!({"login":"{% if form.password %}yes{% else %}no{% endif %}"}),
            json!({"login":"{% set x = form.unknown %}{{ x }}"}),
            json!({"login":"prefix secret://fixture"}),
            json!({"login":{"nested":"secret://fixture"}}),
        ]
        .into_iter()
        .enumerate()
        {
            let body = action_body("create", &inputs);
            assert!(
                super::validate_launch_form_flows(&body, &launch_schema(), &actions).is_err(),
                "case {case_index}"
            );
        }
    }

    #[test]
    fn install_variable_secret_input_boundary() {
        let actions = catalog(
            &[(
                "create",
                json!({"type":"object","properties":{
                    "domain":{"type":"string"}, "credential":{"type":"string","writeOnly":true}
                }}),
            )],
            &[],
        );
        let normal = action_body("create", &json!({"domain":"{{ vars.domain }}"}));
        assert!(
            super::validate_launch_form_flows(&normal, &empty_launch_schema(), &actions).is_ok()
        );
        let direct = action_body("create", &json!({"credential":"{{ vars.domain }}"}));
        assert!(
            super::validate_launch_form_flows(&direct, &empty_launch_schema(), &actions).is_err()
        );
        let mut chained = action_body("create", &json!({"credential":"{{ vars.copy }}"}));
        chained["nodes"].as_array_mut().unwrap().push(json!({
            "type":"set", "values":{"copy":"{{ vars.domain }}"}
        }));
        assert!(
            super::validate_launch_form_flows(&chained, &empty_launch_schema(), &actions).is_err()
        );
        let same_name = action_body("create", &json!({"credential":"{{ vars.password }}"}));
        assert!(super::validate_launch_form_flows(&same_name, &launch_schema(), &actions).is_err());
    }

    #[test]
    fn unassigned_vars_reads_are_install_variables_not_launch_fields() {
        let actions = catalog(
            &[("create", json!({"type":"object","properties":{"domain":{"type":"string"}}}))],
            &[],
        );
        let body = json!({
            "schema_version": 1,
            "start": "copy",
            "nodes": [
                {"id":"copy","type":"set","values":{"copy":"{{ vars.domain }}"}},
                {"id":"read","type":"action","action":"create",
                 "inputs":{"domain":"{{ vars.copy }}"}},
            ],
            "edges": [
                {"from":"copy","to":"read"},
                {"from":"read","to":null},
            ],
        });
        assert!(
            super::validate_launch_form_flows(&body, &empty_launch_schema(), &actions).is_ok(),
            "an unassigned vars.domain is an install variable and needs no launch field"
        );
        let undeclared = action_body("create", &json!({"domain":"{{ form.missing }}"}));
        assert_eq!(
            super::validate_launch_form_flows(&undeclared, &empty_launch_schema(), &actions)
                .unwrap_err(),
            "graph references undeclared launch form field 'missing'",
            "a real form read is still declared against the launch schema"
        );
    }

    #[test]
    fn unassigned_install_var_with_a_secret_form_name_is_not_a_secret_read() {
        let actions = catalog(
            &[("create", json!({"type":"object","properties":{"domain":{"type":"string"}}}))],
            &[],
        );
        // `password` is a secret launch field, but `vars.password` here is an
        // unassigned install variable, so a nonsecret destination may read it.
        let body = action_body("create", &json!({"domain":"{{ vars.password }}"}));
        assert!(super::validate_launch_form_flows(&body, &launch_schema(), &actions).is_ok());
        // The same name read from the form namespace stays a secret read.
        let body = action_body("create", &json!({"domain":"{{ form.password }}"}));
        assert!(super::validate_launch_form_flows(&body, &launch_schema(), &actions).is_err());
    }

    #[test]
    fn boundary_bindings_separate_form_and_install_namespaces() {
        let destination = json!({
            "type":"object","title":"Child","additionalProperties":false,
            "properties":{"domain":{"type":"string","title":"Domain"}},
            "required":["domain"]
        });
        assert!(
            super::validate_boundary_launch_binding(
                &json!("{{ vars.domain }}"),
                &destination,
                "domain",
                &empty_launch_schema(),
            )
            .is_ok(),
            "an unassigned vars.domain is not a launch form field"
        );
        assert!(
            super::validate_boundary_launch_binding(
                &json!("{{ form.password }}"),
                &destination,
                "domain",
                &launch_schema(),
            )
            .is_err(),
            "a secret launch field still cannot cross the boundary"
        );
    }

    #[test]
    fn secret_non_action_uses_and_aliases_are_refused() {
        let actions = catalog(&[], &[]);
        for node in [
            json!({"id":"n","type":"set","values":{"alias":"{{ form.password }}"}}),
            json!({"id":"n","type":"wait","until":"{{ form.password }}"}),
            json!({"id":"n","type":"approval","assignees":"{{ form.password }}"}),
            json!({"id":"n","type":"subflow","template":"child","inputs":{"p":"{{ form.password }}"}}),
        ] {
            let body = json!({"nodes":[node],"edges":[]});
            assert!(super::validate_launch_form_flows(&body, &launch_schema(), &actions).is_err());
        }
        // Names and layout are not executable input references.
        let body =
            json!({"nodes":[{"id":"form","type":"condition","name":"form.password"}],"edges":[]});
        assert!(super::validate_launch_form_flows(&body, &launch_schema(), &actions).is_ok());
    }

    #[test]
    fn launch_flows_scan_edge_expressions_but_not_literal_text() {
        let actions = catalog(
            &[("create", json!({"type":"object","properties":{"login":{"type":"string"}}}))],
            &[],
        );
        let body = action_body("create", &json!({"login":"Please complete this form"}));
        assert!(super::validate_launch_form_flows(&body, &launch_schema(), &actions).is_ok());
        for expression in ["form.password == 'x'", "form.missing", "form['login']"] {
            let body = json!({"nodes":[{"type":"set"}],"edges":[{"when":expression}]});
            assert!(super::validate_launch_form_flows(&body, &launch_schema(), &actions).is_err());
        }
    }

    #[test]
    fn namespace_named_fields_are_flat_properties_not_namespace_reads() {
        let mut schema = launch_schema();
        schema["properties"]["form"] = json!({"type":"boolean","title":"Form"});
        schema["properties"]["vars"] = json!({"type":"boolean","title":"Vars"});
        let actions = catalog(&[("create", json!({"type":"object"}))], &[]);
        for reference in [
            "{{ form.form }}",
            "{{ form.vars }}",
            "{{ vars.form }}",
            "{{ vars.vars }}",
            "{{ steps.create.output.form }}",
        ] {
            let body = action_body("create", &json!({"value":reference}));
            assert!(super::validate_launch_form_flows(&body, &schema, &actions).is_ok());
        }
    }

    /// A one-action graph naming `action` with the given `inputs`, then `end`.
    fn action_body(action: &str, inputs: &Value) -> Value {
        json!({
            "schema_version": 1,
            "start": "a",
            "nodes": [
                { "id": "a", "type": "action", "action": action, "inputs": inputs }
            ],
            "edges": [{ "from": "a", "to": null }],
        })
    }

    fn catalog_from_fixture(value: &Value) -> ActionCatalog {
        let actions = value.get("actions").and_then(Value::as_object).map_or_default(|map| {
            map.iter()
                .map(|(name, schema)| (name.clone(), schema.clone()))
                .collect::<BTreeMap<_, _>>()
        });
        let secrets = value.get("secrets").and_then(Value::as_array).map_or_default(|names| {
            names.iter().filter_map(Value::as_str).map(str::to_owned).collect::<BTreeSet<_>>()
        });
        input_catalog(actions, secrets)
    }

    #[test]
    fn body_not_object_is_rejected_at_root() {
        assert_eq!(
            rejected(&json!([])),
            one("body_not_object", "/", "template body must be a JSON object")
        );
    }

    #[test]
    fn node_names_count_unicode_characters_and_never_change_identity() {
        let mut body = action_body("directory.create_user", &json!({}));
        let bounded = "📬".repeat(160);
        body["nodes"][0]["name"] = json!(bounded);
        body["nodes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"labelled_leaf","type":"condition","name":bounded}));
        body["edges"][0]["to"] = json!("labelled_leaf");
        assert!(validate(&body).is_ok());
        assert_eq!(body["nodes"][0]["id"], "a");
        assert_eq!(body["start"], "a");
        assert_eq!(body["edges"][0]["from"], "a");
        body["nodes"][0]["name"] = json!("📬".repeat(161));
        assert_eq!(rejected(&body)[0].code, "invalid_node_name");
    }

    #[test]
    fn a_document_without_graph_nodes_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "variables": ["login"],
                "steps": [{ "id": "lookup", "action": "directory.find_user", "params": {} }],
            })),
            one("nodes_not_array", "/nodes", "graph nodes must be a non-empty array",)
        );
    }

    #[test]
    fn unknown_top_level_key_is_rejected_at_the_key() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user" }
                ],
                "edges": [{ "from": "a", "to": null }],
                "bogus": 1,
            })),
            one("unknown_top_level_key", "/bogus", "template body has unknown key 'bogus'")
        );
    }

    #[test]
    fn schema_version_other_than_one_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 2,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user" }
                ],
                "edges": [{ "from": "a", "to": null }],
            })),
            one("schema_version", "/schema_version", "template body schema_version must be 1")
        );
    }

    #[test]
    fn nodes_not_a_non_empty_array_is_rejected() {
        assert_eq!(
            rejected(&json!({ "schema_version": 1, "start": "a", "nodes": {}, "edges": [] })),
            one("nodes_not_array", "/nodes", "graph nodes must be a non-empty array")
        );
    }

    #[test]
    fn edges_not_an_array_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user" }
                ],
                "edges": 5,
            })),
            one("edges_not_array", "/edges", "graph edges must be an array")
        );
    }

    #[test]
    fn node_not_an_object_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "valid_start",
                "nodes": ["x", { "id": "valid_start", "type": "condition" }],
                "edges": [],
            })),
            one("node_not_object", "/nodes/0", "node 1 must be a JSON object")
        );
    }

    #[test]
    fn node_without_an_id_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "valid_start",
                "nodes": [{ "type": "set" }, { "id": "valid_start", "type": "condition" }],
                "edges": [],
            })),
            one("node_missing_id", "/nodes/0/id", "node 1 id must be a non-empty string")
        );
    }

    #[test]
    fn duplicate_node_id_is_reported_at_the_later_occurrence() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user" },
                    { "id": "a", "type": "action", "action": "directory.create_user" }
                ],
                "edges": [{ "from": "a", "to": null }],
            })),
            one("duplicate_node_id", "/nodes/1", "duplicate node id 'a'")
        );
    }

    #[test]
    fn node_unknown_key_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user", "bogus": 1 }
                ],
                "edges": [{ "from": "a", "to": null }],
            })),
            one("node_unknown_key", "/nodes/0/bogus", "node 'a' has unknown key 'bogus'")
        );
    }

    #[test]
    fn unknown_node_type_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [{ "id": "a", "type": "frobnicate" } ],
                "edges": [{ "from": "a", "to": null }],
            })),
            one(
                "unknown_node_type",
                "/nodes/0/type",
                "node 'a' has unknown type 'frobnicate'; known types: action, condition, wait, \
                 set, subflow, approval, form, parallel, join",
            )
        );
    }

    #[test]
    fn node_missing_its_required_field_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [{ "id": "a", "type": "action" } ],
                "edges": [{ "from": "a", "to": null }],
            })),
            one(
                "node_missing_field",
                "/nodes/0/action",
                "node 'a' of type action requires a non-empty \"action\""
            )
        );
    }

    #[test]
    fn field_that_must_be_an_object_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user", "inputs": [] }
                ],
                "edges": [{ "from": "a", "to": null }],
            })),
            one(
                "field_not_object",
                "/nodes/0/inputs",
                "node 'a': \"inputs\" must be a JSON object"
            )
        );
    }

    #[test]
    fn invalid_timeout_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user" },
                    { "id": "appr", "type": "approval", "assignees": "x", "timeout": 5 }
                ],
                "edges": [{ "from": "a", "to": "appr" }, { "from": "appr", "to": null }],
            })),
            one(
                "invalid_timeout",
                "/nodes/1/timeout",
                "node 'appr': timeout must be a string or null"
            )
        );
    }

    #[test]
    fn invalid_on_fail_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user", "on_fail": "explode" }
                ],
                "edges": [{ "from": "a", "to": null }],
            })),
            one(
                "invalid_on_fail",
                "/nodes/0/on_fail",
                "node 'a': on_fail must be one of rollback, pause, continue, fail"
            )
        );
    }

    #[test]
    fn invalid_retry_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user", "retry": { "attempts": 0 } }
                ],
                "edges": [{ "from": "a", "to": null }],
            })),
            one(
                "invalid_retry",
                "/nodes/0/retry",
                "node 'a': retry.attempts must be a positive integer"
            )
        );
    }

    /// The optional visual `ui` position is valid when it carries finite numeric
    /// coordinates; it is not an unknown key.
    #[test]
    fn a_valid_node_ui_is_accepted() {
        let body = json!({
            "schema_version": 1,
            "start": "a",
            "nodes": [
                {
                    "id": "a",
                    "type": "action",
                    "action": "directory.create_user",
                    "ui": { "x": 12.5, "y": -3 },
                },
                { "id": "done", "type": "condition", "ui": { "x": 0, "y": 0 } },
            ],
            "edges": [{ "from": "a", "to": "done" }],
        });
        let catalog = catalog(&[("directory.create_user", json!({}))], &[]);
        assert!(
            validate_with_catalog(&body, &catalog).is_ok(),
            "a finite numeric ui position is visual only and must be accepted"
        );
    }

    /// `ui` is visual only: it does not reorder the action plan, whose contract
    /// is `nodes` declaration order.
    #[test]
    fn node_ui_does_not_reorder_the_action_plan() {
        let body = json!({
            "schema_version": 1,
            "start": "a",
            "nodes": [
                {
                    "id": "a",
                    "type": "action",
                    "action": "directory.create_user",
                    "ui": { "x": 300, "y": 5 },
                },
                {
                    "id": "b",
                    "type": "action",
                    "action": "directory.create_user",
                    "ui": { "x": 1, "y": 2 },
                }
            ],
            "edges": [{ "from": "a", "to": "b" }, { "from": "b", "to": null }],
        });
        let catalog = catalog(&[("directory.create_user", json!({}))], &[]);
        let plan = validate_with_catalog(&body, &catalog).expect("the body is accepted");
        let ids: Vec<&str> = plan.action_nodes.iter().map(|node| node.id.as_str()).collect();
        assert_eq!(ids, ["a", "b"], "nodes declaration order stays the steps contract");
    }

    #[test]
    fn ui_that_is_not_an_object_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user", "ui": 5 }
                ],
                "edges": [{ "from": "a", "to": null }],
            })),
            one("invalid_ui", "/nodes/0/ui", "node 'a': \"ui\" must be a JSON object")
        );
    }

    #[test]
    fn ui_missing_a_coordinate_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user", "ui": { "x": 1 } }
                ],
                "edges": [{ "from": "a", "to": null }],
            })),
            one("invalid_ui", "/nodes/0/ui", "node 'a': \"ui\" requires a finite numeric \"y\"")
        );
    }

    #[test]
    fn ui_coordinate_that_is_not_a_number_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    {
                        "id": "a",
                        "type": "action",
                        "action": "directory.create_user",
                        "ui": { "x": "left", "y": 2 },
                    }
                ],
                "edges": [{ "from": "a", "to": null }],
            })),
            one("invalid_ui", "/nodes/0/ui", "node 'a': \"ui\" requires a finite numeric \"x\"")
        );
    }

    #[test]
    fn ui_with_an_unknown_key_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    {
                        "id": "a",
                        "type": "action",
                        "action": "directory.create_user",
                        "ui": { "x": 1, "y": 2, "z": 3 },
                    }
                ],
                "edges": [{ "from": "a", "to": null }],
            })),
            one("invalid_ui", "/nodes/0/ui", "node 'a': \"ui\" has unknown key 'z'")
        );
    }

    #[test]
    fn unknown_action_is_rejected_with_a_catalog() {
        let catalog = catalog(&[("directory.list_users", json!({}))], &[]);
        assert_eq!(
            rejected_with_catalog(
                &json!({
                    "schema_version": 1,
                    "start": "a",
                    "nodes": [
                        { "id": "a", "type": "action", "action": "directory.create_user" }
                    ],
                    "edges": [{ "from": "a", "to": null }],
                }),
                &catalog,
            ),
            one(
                "unknown_action",
                "/nodes/0/action",
                "node 'a' names unknown action 'directory.create_user'"
            )
        );
    }

    #[test]
    fn secret_marked_field_as_a_plain_literal_is_rejected() {
        let catalog = catalog(
            &[(
                "directory.create_user",
                json!({
                    "type": "object",
                    "properties": { "password": { "type": "string", "writeOnly": true } },
                }),
            )],
            &[],
        );
        assert_eq!(
            rejected_with_catalog(
                &json!({
                    "schema_version": 1,
                    "start": "a",
                    "nodes": [
                        {
                            "id": "a",
                            "type": "action",
                            "action": "directory.create_user",
                            "inputs": { "password": "hunter2" },
                        }
                    ],
                    "edges": [{ "from": "a", "to": null }],
                }),
                &catalog,
            ),
            one(
                "secret_literal",
                "/nodes/0/inputs/password",
                "node 'a': field 'password' is a secret reference; a plain literal is not allowed"
            )
        );
    }

    #[test]
    fn a_ref_resolved_secret_property_is_still_secret() {
        let catalog = catalog(
            &[(
                "directory.create_user",
                json!({
                    "type": "object",
                    "properties": { "password": { "$ref": "#/$defs/SecretRef" } },
                    "$defs": { "SecretRef": { "type": "string", "format": "urm-secret-ref" } },
                }),
            )],
            &[],
        );
        assert_eq!(
            rejected_with_catalog(
                &json!({
                    "schema_version": 1,
                    "start": "a",
                    "nodes": [
                        {
                            "id": "a",
                            "type": "action",
                            "action": "directory.create_user",
                            "inputs": { "password": "hunter2" },
                        }
                    ],
                    "edges": [{ "from": "a", "to": null }],
                }),
                &catalog,
            ),
            one(
                "secret_literal",
                "/nodes/0/inputs/password",
                "node 'a': field 'password' is a secret reference; a plain literal is not allowed"
            )
        );
    }

    #[test]
    fn a_template_reference_or_known_secret_name_is_accepted_for_a_secret_field() {
        let catalog = catalog(
            &[(
                "directory.create_user",
                json!({
                    "type": "object",
                    "properties": { "password": { "type": "string", "writeOnly": true } },
                }),
            )],
            &["svc.password"],
        );
        for value in [json!("{{ vars.password }}"), json!("svc.password")] {
            let body = json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    {
                        "id": "a",
                        "type": "action",
                        "action": "directory.create_user",
                        "inputs": { "password": value },
                    }
                ],
                "edges": [{ "from": "a", "to": null }],
            });
            assert!(
                validate_with_catalog(&body, &catalog).is_ok(),
                "an allowed secret form is accepted"
            );
        }
    }

    #[test]
    fn a_boolean_action_schema_is_classifiable_and_has_no_form_secret() {
        for schema in [json!(true), json!(false)] {
            let catalog = catalog(&[("directory.any", schema)], &[]);
            let body = json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    {
                        "id": "a",
                        "type": "action",
                        "action": "directory.any",
                        "inputs": { "note": "{{ form.note }}" },
                    }
                ],
                "edges": [{ "from": "a", "to": null }],
            });
            assert!(
                validate_with_catalog(&body, &catalog).is_ok(),
                "a JSON-Schema boolean root is classifiable, not `unknown_action`"
            );
            assert!(
                super::missing_actions(&body, &catalog).is_empty(),
                "a boolean schema is a known action for the fail-closed walk"
            );
            assert!(
                super::secret_form_variables(&body, &catalog)
                    .expect("the body is classifiable")
                    .is_empty(),
                "a boolean root declares no property and cannot mark one secret"
            );
        }
    }

    /// URM-128 — a structured (array/object) action input that carries a
    /// `form.*` reference is classifiable: the shipped
    /// `LdapMembershipChangeIn` shape has an `array`-of-string `group_dns`
    /// filled with `["{{ form.group_dns }}"]`. Concealment is covered by
    /// `property_secrecy`, not by refusing every structured value.
    #[test]
    fn structured_form_reference_input_is_classifiable() {
        let schema = json!({
            "type": "object",
            "$defs": {
                "LdapConfig": {
                    "type": "object",
                    "properties": {
                        "dialect": { "type": "string" },
                        "base_dn": { "type": "string" },
                        "bind_dn": { "type": "string" },
                        "hosts": { "type": "array", "items": { "type": "string" } },
                        "bind_password_ref": { "type": "string", "format": "urm-secret-ref" }
                    }
                }
            },
            "properties": {
                "source": { "$ref": "#/$defs/LdapConfig" },
                "user_dn": { "type": "string" },
                "group_dns": { "type": "array", "items": { "type": "string" } }
            }
        });
        let catalog = catalog(&[("directory.remove_from_groups", schema)], &[]);
        let body = json!({
            "schema_version": 1,
            "start": "apply",
            "nodes": [
                {
                    "id": "apply",
                    "type": "action",
                    "action": "directory.remove_from_groups",
                    "inputs": {
                        "source": "{{ form.directory_source }}",
                        "user_dn": "{{ form.user_dn }}",
                        "group_dns": ["{{ form.group_dns }}"]
                    },
                }
            ],
            "edges": [{ "from": "apply", "to": null }],
        });
        assert!(
            validate_with_catalog(&body, &catalog).is_ok(),
            "a structured form-reference input is not `unknown_action`"
        );
        assert!(
            super::missing_actions(&body, &catalog).is_empty(),
            "the array input must not make the known action look missing"
        );
        assert!(
            super::secret_form_variables(&body, &catalog)
                .expect("the body is classifiable")
                .is_empty(),
            "`source` holds only an `urm-secret-ref`, so no form field is secret"
        );
    }

    /// URM-128 — the concealment the deleted blanket rule was guarding against
    /// stays refused: an object property that can hold a nested plaintext
    /// password makes `property_secrecy` return `None`, so an object value with
    /// a form reference is still not classifiable.
    #[test]
    fn structured_input_that_conceals_a_nested_plaintext_secret_stays_refused() {
        let schema = json!({
            "type": "object",
            "properties": {
                "config": {
                    "type": "object",
                    "properties": { "password": { "type": "string", "writeOnly": true } }
                }
            }
        });
        let catalog = catalog(&[("directory.create_user", schema.clone())], &[]);
        let body = json!({
            "schema_version": 1,
            "start": "apply",
            "nodes": [
                {
                    "id": "apply",
                    "type": "action",
                    "action": "directory.create_user",
                    "inputs": { "config": { "password": "{{ form.credential }}" } },
                }
            ],
            "edges": [{ "from": "apply", "to": null }],
        });
        assert_eq!(
            super::missing_actions(&body, &catalog),
            BTreeSet::from(["directory.create_user".to_owned()]),
            "a nested plaintext secret makes the action's schema unclassifiable"
        );
        assert_eq!(
            super::property_secrecy(&schema, &schema["properties"]["config"], 0),
            None,
            "the nested writeOnly password is what the refusal must still catch"
        );
    }

    #[test]
    fn subflow_form_variables_collects_only_subflow_inputs() {
        let body = json!({
            "nodes": [
                {
                    "type": "subflow",
                    "inputs": { "who": "{{ form.target }}" },
                },
                {
                    "type": "action",
                    "action": "mail.set_password",
                    "inputs": { "address": "{{ form.address }}" },
                },
            ],
        });
        assert_eq!(
            super::subflow_form_variables(&body),
            Ok(BTreeSet::from(["target".to_owned()])),
            "only the subflow node's inputs are collected, not an action node's"
        );
    }

    #[test]
    fn subflow_form_variables_rejects_a_dotted_path() {
        let body = json!({
            "nodes": [
                { "type": "subflow", "inputs": { "who": "{{ form.account.login }}" } },
            ],
        });
        assert_eq!(
            super::subflow_form_variables(&body),
            Err(()),
            "a dotted path cannot be supplied by the flat run-variable map"
        );
    }

    fn secret_password_catalog(action: &str) -> ActionCatalog {
        catalog(
            &[(
                action,
                json!({
                    "type": "object",
                    "properties": {
                        "address": { "type": "string" },
                        "password": { "type": "string", "writeOnly": true },
                    },
                }),
            )],
            &[],
        )
    }

    #[test]
    fn secret_form_variables_collects_a_templated_secret_input() {
        let catalog = secret_password_catalog("mail.set_password");
        let body = json!({
            "schema_version": 1,
            "start": "a",
            "nodes": [
                {
                    "id": "a",
                    "type": "action",
                    "action": "mail.set_password",
                    "inputs": {
                        "address": "{{ form.address }}",
                        "password": "{{ form.new_password }}",
                    },
                }
            ],
            "edges": [{ "from": "a", "to": null }],
        });

        let names =
            super::secret_form_variables(&body, &catalog).expect("the body is classifiable");

        assert_eq!(
            names,
            BTreeSet::from(["new_password".to_owned()]),
            "only the secret-marked input's form variable is collected, not the plain one"
        );
    }

    #[test]
    fn secret_form_variables_collects_every_reference_in_one_string() {
        let catalog = secret_password_catalog("mail.set_password");
        let body = json!({
            "schema_version": 1,
            "start": "a",
            "nodes": [
                {
                    "id": "a",
                    "type": "action",
                    "action": "mail.set_password",
                    "inputs": {
                        "address": "{{ form.address }}",
                        "password": "{{ form.first }}{{ form.second }}",
                    },
                }
            ],
            "edges": [{ "from": "a", "to": null }],
        });

        let names =
            super::secret_form_variables(&body, &catalog).expect("the body is classifiable");

        assert_eq!(names, BTreeSet::from(["first".to_owned(), "second".to_owned()]));
    }

    #[test]
    fn secret_form_variables_ignores_a_literal_or_an_existing_secret_name() {
        let catalog = catalog(
            &[(
                "mail.set_password",
                json!({
                    "type": "object",
                    "properties": { "password": { "type": "string", "writeOnly": true } },
                }),
            )],
            &["svc.password"],
        );
        let body = json!({
            "schema_version": 1,
            "start": "a",
            "nodes": [
                {
                    "id": "a",
                    "type": "action",
                    "action": "mail.set_password",
                    "inputs": { "password": "svc.password" },
                }
            ],
            "edges": [{ "from": "a", "to": null }],
        });

        assert!(
            super::secret_form_variables(&body, &catalog)
                .expect("the body is classifiable")
                .is_empty(),
            "an existing secret name carries no `form.` reference to collect"
        );
    }

    #[test]
    fn secret_form_variables_excludes_a_steps_form_output_reference() {
        let catalog = secret_password_catalog("mail.set_password");
        let body = json!({
            "schema_version": 1,
            "start": "a",
            "nodes": [
                {
                    "id": "a",
                    "type": "action",
                    "action": "mail.set_password",
                    "inputs": { "password": "{{ steps.form.password }}" },
                }
            ],
            "edges": [{ "from": "a", "to": null }],
        });

        assert!(
            super::secret_form_variables(&body, &catalog)
                .expect("the body is classifiable")
                .is_empty(),
            "`steps.form.x` is a step's own output namespace, never a run-form variable"
        );
    }

    #[test]
    fn secret_form_variables_ignores_an_unknown_action() {
        let catalog = secret_password_catalog("mail.set_password");
        let body = json!({
            "schema_version": 1,
            "start": "a",
            "nodes": [
                {
                    "id": "a",
                    "type": "action",
                    "action": "mail.unregistered_action",
                    "inputs": { "password": "{{ form.new_password }}" },
                }
            ],
            "edges": [{ "from": "a", "to": null }],
        });

        assert!(
            super::secret_form_variables(&body, &catalog)
                .expect("the body is classifiable")
                .is_empty(),
            "an action absent from the catalog has no resolvable secret-marked property"
        );
    }

    #[test]
    fn secret_form_variables_follows_a_set_assignment_into_a_secret_input() {
        let catalog = secret_password_catalog("mail.set_password");
        let body = json!({
            "schema_version": 1,
            "start": "assign",
            "nodes": [
                {
                    "id": "assign",
                    "type": "set",
                    "values": { "stored": "{{ form.new_password }}" },
                },
                {
                    "id": "a",
                    "type": "action",
                    "action": "mail.set_password",
                    "inputs": { "password": "{{ vars.stored }}" },
                }
            ],
            "edges": [
                { "from": "assign", "to": "a" },
                { "from": "a", "to": null },
            ],
        });

        assert_eq!(
            super::secret_form_variables(&body, &catalog).expect("the body is classifiable"),
            BTreeSet::from(["new_password".to_owned(), "stored".to_owned()]),
            "the walk must follow `vars.stored` back to `form.new_password` (URM-128)"
        );
    }

    #[test]
    fn secret_form_variables_refuses_an_unassigned_vars_name() {
        let catalog = secret_password_catalog("mail.set_password");
        let body = json!({
            "schema_version": 1,
            "start": "a",
            "nodes": [
                {
                    "id": "a",
                    "type": "action",
                    "action": "mail.set_password",
                    "inputs": { "password": "{{ vars.stored }}" },
                }
            ],
            "edges": [{ "from": "a", "to": null }],
        });

        assert_eq!(
            super::secret_form_variables(&body, &catalog),
            Err(()),
            "an install/runtime variable cannot supply a secret input"
        );
    }

    #[test]
    fn secret_form_variables_refuses_an_access_it_cannot_reduce_to_a_flat_name() {
        let catalog = secret_password_catalog("mail.set_password");
        for access in ["{{ form['password'] }}", "{{ form.get('password') }}", "{{ form }}"] {
            let body = json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    {
                        "id": "a",
                        "type": "action",
                        "action": "mail.set_password",
                        "inputs": { "password": access },
                    }
                ],
                "edges": [{ "from": "a", "to": null }],
            });
            assert_eq!(
                super::secret_form_variables(&body, &catalog),
                Err(()),
                "`{access}` names a run variable the walk cannot enumerate, so it must be refused"
            );
        }
    }

    #[test]
    fn secret_form_variables_refuses_a_secret_input_that_is_not_a_string() {
        let catalog = secret_password_catalog("mail.set_password");
        for value in
            [json!({ "nested": "{{ form.password }}" }), json!(["{{ form.password }}"]), json!({})]
        {
            let body = json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    {
                        "id": "a",
                        "type": "action",
                        "action": "mail.set_password",
                        "inputs": { "password": value },
                    }
                ],
                "edges": [{ "from": "a", "to": null }],
            });
            assert_eq!(
                super::secret_form_variables(&body, &catalog),
                Err(()),
                "a non-string secret input cannot be substituted, so it must be refused"
            );
        }
    }

    #[test]
    fn secret_form_variables_preserves_root_secret_classification() {
        let catalog = ActionCatalog::new(
            [("mail.set_password".to_owned(), super::ActionSchemas {
                inputs: json!({"type":"object","writeOnly":true,"properties":{"password":{"type":"string"}}}),
                outputs: json!({}),
            })].into_iter().collect(),
            BTreeSet::new(),
        );
        let mut body = json!({"nodes":[{"id":"a","type":"action","action":"mail.set_password","inputs":{"password":"{{ form.password }}"}}]});
        assert_eq!(
            super::secret_form_variables(&body, &catalog),
            Ok(BTreeSet::from(["password".to_owned()]))
        );
        for malformed in
            [json!({"nested":"{{ form.password }}"}), json!(["{{ form.password }}"]), json!({})]
        {
            body["nodes"][0]["inputs"]["password"] = malformed;
            assert_eq!(super::secret_form_variables(&body, &catalog), Err(()));
        }
    }

    #[test]
    fn secret_form_variables_traces_a_nested_set_chain_and_refuses_a_broken_link() {
        let catalog = secret_password_catalog("mail.set_password");
        let chained = json!({
            "schema_version": 1,
            "start": "first",
            "nodes": [
                { "id": "first", "type": "set", "values": { "outer": "{{ form.new_password }}" } },
                { "id": "second", "type": "set", "values": { "stored": "{{ vars.outer }}" } },
                {
                    "id": "a",
                    "type": "action",
                    "action": "mail.set_password",
                    "inputs": { "password": "{{ vars.stored }}" },
                }
            ],
            "edges": [
                { "from": "first", "to": "second" },
                { "from": "second", "to": "a" },
                { "from": "a", "to": null },
            ],
        });
        assert_eq!(
            super::secret_form_variables(&chained, &catalog).expect("the chain is classifiable"),
            BTreeSet::from(["new_password".to_owned(), "outer".to_owned(), "stored".to_owned()]),
        );

        let broken = json!({
            "schema_version": 1,
            "start": "assign",
            "nodes": [
                { "id": "assign", "type": "set", "values": { "stored": "{{ form['new_password'] }}" } },
                {
                    "id": "a",
                    "type": "action",
                    "action": "mail.set_password",
                    "inputs": { "password": "{{ vars.stored }}" },
                }
            ],
            "edges": [
                { "from": "assign", "to": "a" },
                { "from": "a", "to": null },
            ],
        });
        assert_eq!(
            super::secret_form_variables(&broken, &catalog),
            Err(()),
            "a set value the walk cannot reduce taints the secret input it feeds"
        );
    }

    #[test]
    fn collect_form_references_matches_the_web_reference_grammar() {
        let mut names = BTreeSet::new();
        super::collect_form_references(
            "{{ form.a }} bare form.b_2 and someform.c and steps.form.d",
            &mut names,
        );
        assert_eq!(
            names,
            BTreeSet::from(["a".to_owned(), "b_2".to_owned()]),
            "`someform.c` fails the word boundary and `steps.form.d` is the excluded \
             step-output namespace"
        );
    }

    #[test]
    fn unbalanced_double_brace_delimiters_are_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "gate",
                "nodes": [
                    { "id": "gate", "type": "wait", "until": "{{ form.ok" }
                ],
                "edges": [
                    { "from": "gate", "to": null, "when": "true" },
                    { "from": "gate", "to": null },
                ],
            })),
            one(
                "expression_syntax",
                "/nodes/0/until",
                "node 'gate' has a malformed expression: unbalanced '{{' and '}}' delimiters"
            )
        );
    }

    #[test]
    fn unbalanced_statement_delimiters_are_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "gate",
                "nodes": [
                    { "id": "gate", "type": "wait", "until": "{% if form.ok" }
                ],
                "edges": [
                    { "from": "gate", "to": null, "when": "true" },
                    { "from": "gate", "to": null },
                ],
            })),
            one(
                "expression_syntax",
                "/nodes/0/until",
                "node 'gate' has a malformed expression: unbalanced '{%' and '%}' delimiters"
            )
        );
    }

    #[test]
    fn a_blank_edge_when_expression_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user" }
                ],
                "edges": [
                    { "from": "a", "to": null, "when": "  " },
                    { "from": "a", "to": null },
                ],
            })),
            one(
                "expression_syntax",
                "/edges/0/when",
                "edge 1 has a malformed expression: expression must not be blank"
            )
        );
    }

    #[test]
    fn a_forbidden_token_inside_a_template_expression_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    {
                        "id": "a",
                        "type": "action",
                        "action": "directory.create_user",
                        "inputs": { "login": "{{ form.__class__ }}" },
                    }
                ],
                "edges": [{ "from": "a", "to": null }],
            })),
            one(
                "expression_syntax",
                "/nodes/0/inputs/login",
                "node 'a' has a malformed expression: forbidden token '__' in expression"
            )
        );
    }

    #[test]
    fn a_forbidden_token_in_a_bare_when_expression_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user" }
                ],
                "edges": [
                    { "from": "a", "to": null, "when": "form.__dict__" },
                    { "from": "a", "to": null },
                ],
            })),
            one(
                "expression_syntax",
                "/edges/0/when",
                "edge 1 has a malformed expression: forbidden token '__' in expression"
            )
        );
    }

    #[test]
    fn edge_not_an_object_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user" }
                ],
                "edges": ["x", { "from": "a", "to": null }],
            })),
            one("edge_not_object", "/edges/0", "edge 1 must be a JSON object")
        );
    }

    #[test]
    fn edge_unknown_key_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user" }
                ],
                "edges": [
                    { "from": "a", "to": null, "bogus": 1 },
                    { "from": "a", "to": null, "when": "form.ok" },
                ],
            })),
            one("edge_unknown_key", "/edges/0/bogus", "edge 1 has unknown key 'bogus'")
        );
    }

    #[test]
    fn explicit_null_edge_when_is_rejected() {
        let body = json!({
            "schema_version": 1,
            "start": "a",
            "nodes": [{"id": "a", "type": "condition"}],
            "edges": [{"from": "a", "to": null, "when": null}]
        });
        let diagnostics = validate(&body).expect_err("null guards are not defaults");
        assert!(diagnostics.iter().any(|item| item.code == "invalid_edge_when"));
        assert!(diagnostics.iter().any(|item| item.code == "missing_default_edge"));
    }

    #[test]
    fn invalid_edge_when_type_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user" }
                ],
                "edges": [
                    { "from": "a", "to": null, "when": 5 },
                    { "from": "a", "to": null },
                ],
            })),
            one("invalid_edge_when", "/edges/0/when", "edge 1: \"when\" must be a string")
        );
    }

    #[test]
    fn unknown_edge_source_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user" }
                ],
                "edges": [
                    { "from": "ghost", "to": null },
                    { "from": "a", "to": null },
                ],
            })),
            one("unknown_edge_source", "/edges/0/from", "edge 1 names no node in \"from\"")
        );
    }

    #[test]
    fn unknown_edge_target_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user" }
                ],
                "edges": [
                    { "from": "a", "to": "ghost" },
                    { "from": "a", "to": null },
                ],
            })),
            one("unknown_edge_target", "/edges/0/to", "edge 1 names no node in \"to\"")
        );
    }

    #[test]
    fn unknown_start_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "ghost",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user" }
                ],
                "edges": [{ "from": "a", "to": null }],
            })),
            one("unknown_start", "/start", "graph start 'ghost' names no node")
        );
    }

    /// A graph whose only edge loops back on itself has no terminal: the
    /// reachable region cannot exit, so the run could never terminate.
    #[test]
    fn a_closed_cycle_without_an_exit_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [{ "id": "a", "type": "action", "action": "directory.create_user" }],
                "edges": [{ "from": "a", "to": "a" }],
            })),
            one(
                "closed_cycle",
                "/nodes/0",
                "node 'a' has no path to a terminal; a cycle without an exit is refused"
            )
        );
    }

    #[test]
    fn a_cycle_with_a_structural_exit_is_accepted() {
        for target in [Value::Null, json!("leaf")] {
            let mut body = json!({
                "schema_version": 1, "start": "a",
                "nodes": [{"id":"a","type":"set"},{"id":"b","type":"condition"}],
                "edges": [
                    {"from":"a","to":"b"},
                    {"from":"b","to":"a","when":"form.again"},
                    {"from":"b","to":target}
                ]
            });
            if !target.is_null() {
                body["nodes"].as_array_mut().unwrap().push(json!({"id":"leaf","type":"set"}));
            }
            assert!(validate(&body).is_ok(), "{body}");
        }
    }

    /// Two unconditional edges from one node are two defaults; only one is
    /// allowed because a second would silently shadow the first.
    #[test]
    fn a_node_with_multiple_default_edges_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user" },
                    { "id": "e1", "type": "set" },
                    { "id": "e2", "type": "set" },
                ],
                "edges": [{ "from": "a", "to": "e1" }, { "from": "a", "to": "e2" }],
            })),
            one(
                "multiple_default_edges",
                "/nodes/0",
                "node 'a' has 2 unconditional default edges; exactly one is allowed"
            )
        );
    }

    #[test]
    fn an_unreachable_node_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user" },
                    { "id": "orphan", "type": "action", "action": "directory.create_user" }
                ],
                "edges": [{ "from": "a", "to": null }, { "from": "orphan", "to": null }],
            })),
            one("unreachable_node", "/nodes/1", "node 'orphan' is not reachable from start")
        );
    }

    /// A node whose only outgoing edge is guarded has no unconditional default;
    /// the guard could decide `false` and leave the run with nowhere to go.
    #[test]
    fn a_node_with_only_guarded_edges_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user" },
                    { "id": "b", "type": "set" },
                ],
                "edges": [{ "from": "a", "to": "b", "when": "form.ok" }],
            })),
            one(
                "missing_default_edge",
                "/nodes/0",
                "node 'a' has outgoing edges but no unconditional default edge"
            )
        );
    }

    /// A node with no outgoing edges is a terminal; this applies to every kind,
    /// so an action that ends the run needs no synthetic sink node.
    #[test]
    fn a_node_with_no_outgoing_edges_is_a_terminal() {
        assert!(
            validate(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [{ "id": "a", "type": "action", "action": "directory.create_user" }],
                "edges": [],
            }))
            .is_ok(),
            "a node with no outgoing edges terminates after processing"
        );
    }

    #[test]
    fn every_node_kind_may_be_a_leaf_and_requires_one_default_when_routing() {
        for node in [
            json!({"id":"a","type":"action","action":"test.action"}),
            json!({"id":"a","type":"condition"}),
            json!({"id":"a","type":"wait","until":"2030-01-01T00:00:00Z"}),
            json!({"id":"a","type":"set","values":{}}),
            json!({"id":"a","type":"subflow","template":"child"}),
            json!({"id":"a","type":"approval","assignees":"urm-admin"}),
            json!({"id":"a","type":"form","form":{"kind":"inline","schema":{"type":"object","title":"Details","properties":{},"required":[],"additionalProperties":false}}}),
        ] {
            let mut body = json!({"schema_version":1,"start":"a","nodes":[node],"edges":[]});
            assert!(validate(&body).is_ok(), "leaf: {body}");
            body["edges"] = json!([{"from":"a","to":null}]);
            assert!(validate(&body).is_ok(), "default: {body}");
            body["edges"] = json!([{"from":"a","to":null,"when":"form.ok"}]);
            assert!(
                rejected(&body).iter().any(|violation| violation.code == "missing_default_edge")
            );
            body["edges"] = json!([{"from":"a","to":null},{"from":"a","to":null}]);
            assert!(
                rejected(&body).iter().any(|violation| violation.code == "multiple_default_edges")
            );
        }
    }

    #[test]
    fn balanced_template_wrappers_are_not_bare_edge_guards() {
        for when in ["{{ form.ok }}", "{% if form.ok %}true{% endif %}"] {
            let violations = validate(&json!({
                "schema_version": 1,
                "start": "gate",
                "nodes": [{"id": "gate", "type": "condition"}],
                "edges": [
                    {"from": "gate", "to": null, "when": when},
                    {"from": "gate", "to": null}
                ]
            }))
            .unwrap_err();
            assert!(
                violations.iter().any(|violation| violation.code == "expression_syntax"
                    && violation.path == "/edges/0/when"),
                "{violations:?}"
            );
        }
    }

    /// `condition.expr` is gone: the node routes only through its edges, so a
    /// stored `expr` is an unknown key rather than a hidden second branch.
    #[test]
    fn a_condition_with_an_expr_key_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "gate",
                "nodes": [{ "id": "gate", "type": "condition", "expr": "form.ok" }],
                "edges": [],
            })),
            one("node_unknown_key", "/nodes/0/expr", "node 'gate' has unknown key 'expr'")
        );
    }

    /// A condition with neither an expression nor outgoing edges is valid: it
    /// terminates after processing, like any other leaf.
    #[test]
    fn a_condition_without_an_expression_and_outgoing_edges_is_valid() {
        assert!(
            validate(&json!({
                "schema_version": 1,
                "start": "gate",
                "nodes": [{ "id": "gate", "type": "condition" }],
                "edges": [],
            }))
            .is_ok(),
            "a condition routes only through its edges and may terminate"
        );
    }

    #[test]
    fn graph_identity_and_terminal_edges_have_strict_shapes() {
        let body = json!({"schema_version":1,"start":"a","nodes":[{"id":"a","type":"condition"}],"edges":[]});
        for version in [json!(true), json!("1"), json!(1.0)] {
            let mut invalid = body.clone();
            invalid["schema_version"] = version;
            assert!(rejected(&invalid).iter().any(|violation| violation.code == "schema_version"));
        }
        for start in [Value::Null, json!(""), json!(3)] {
            let mut invalid = body.clone();
            invalid["start"] = start;
            assert!(validate(&invalid).is_err());
        }
        let mut legacy = body.clone();
        legacy["nodes"][0]["type"] = json!("end");
        assert!(rejected(&legacy).iter().any(|violation| violation.code == "unknown_node_type"));
        let mut terminal = body.clone();
        terminal["edges"] = json!([{"from":"a","to":null}]);
        assert!(validate(&terminal).is_ok());
        terminal["edges"] = json!([{"from":"a"}]);
        assert!(
            rejected(&terminal).iter().any(|violation| violation.code == "edge_missing_target")
        );
        for target in [json!(true), json!(5), json!([]), json!({})] {
            terminal["edges"] = json!([{"from":"a","to":target}]);
            assert!(
                rejected(&terminal).iter().any(|violation| violation.code == "invalid_edge_to")
            );
        }
    }

    #[test]
    fn a_missing_required_action_input_is_rejected() {
        let catalog = catalog(
            &[(
                "directory.create_user",
                json!({
                    "type": "object",
                    "required": ["login"],
                    "properties": { "login": { "type": "string" } },
                }),
            )],
            &[],
        );
        assert_eq!(
            rejected_with_catalog(
                &json!({
                    "schema_version": 1,
                    "start": "a",
                    "nodes": [
                        { "id": "a", "type": "action", "action": "directory.create_user", "inputs": {} }
                    ],
                    "edges": [{ "from": "a", "to": null }],
                }),
                &catalog,
            ),
            one(
                "required_input",
                "/nodes/0/inputs/login",
                "node 'a': action 'directory.create_user' requires input 'login'"
            )
        );
    }

    #[test]
    fn an_action_input_of_the_wrong_json_type_is_rejected() {
        let catalog = catalog(
            &[(
                "directory.create_user",
                json!({
                    "type": "object",
                    "properties": { "count": { "type": "integer" } },
                }),
            )],
            &[],
        );
        assert_eq!(
            rejected_with_catalog(
                &json!({
                    "schema_version": 1,
                    "start": "a",
                    "nodes": [
                        {
                            "id": "a",
                            "type": "action",
                            "action": "directory.create_user",
                            "inputs": { "count": "five" },
                        }
                    ],
                    "edges": [{ "from": "a", "to": null }],
                }),
                &catalog,
            ),
            one("input_type", "/nodes/0/inputs/count", "node 'a': input 'count' must be integer")
        );
    }

    #[test]
    fn an_expression_valued_input_is_exempt_from_the_type_check() {
        let catalog = catalog(
            &[(
                "directory.create_user",
                json!({
                    "type": "object",
                    "properties": { "count": { "type": "integer" } },
                }),
            )],
            &[],
        );
        let body = json!({
            "schema_version": 1,
            "start": "a",
            "nodes": [
                {
                    "id": "a",
                    "type": "action",
                    "action": "directory.create_user",
                    "inputs": { "count": "{{ vars.count }}" },
                }
            ],
            "edges": [{ "from": "a", "to": null }],
        });
        assert!(
            validate_with_catalog(&body, &catalog).is_ok(),
            "an expression is resolved at run time, so its literal type cannot be checked here"
        );
    }

    /// URM-148 — the reserved `source` input names a configured source, never the
    /// configuration itself: the worker substitutes the configured source's
    /// `config` at its own boundary (`resolve_action_inputs`), so the save gate
    /// validates the authoring value as a string whatever the manifest declares
    /// the property as — a plain string, the source `config` object, or a `$ref`
    /// to it. An inline configuration in the graph is refused.
    #[test]
    fn reserved_source_input_is_authorized_only_as_a_string() {
        // Each declared shape the LDAP manifest can carry for `source`.
        for declared in [
            json!({ "type": "string" }),
            json!({ "type": "object" }),
            json!({ "$ref": "#/$defs/LdapConfig" }),
        ] {
            let schema = json!({
                "type": "object",
                "required": ["source"],
                "$defs": {
                    "LdapConfig": {
                        "type": "object",
                        "properties": { "base_dn": { "type": "string" } }
                    }
                },
                "properties": { "source": declared.clone(), "login": { "type": "string" } }
            });
            let catalog = catalog(&[("directory.move_user", schema)], &[]);

            // A string name and a template are the documented authoring shapes.
            for accepted in [json!("e2e.people.primary"), json!("{{ form.directory_source }}")] {
                assert!(
                    validate_with_catalog(
                        &action_body("directory.move_user", &json!({ "source": accepted })),
                        &catalog,
                    )
                    .is_ok(),
                    "a string source is the authoring shape for {declared}: {accepted}"
                );
            }

            // The configuration object itself, or any other non-string, is
            // refused as a string: the worker would otherwise pass it to the
            // action schema unresolved (a string is resolved, an object is not).
            for refused in [
                json!({ "base_dn": "dc=example,dc=com" }),
                json!(7),
                json!(["corp-ldap"]),
                json!(null),
            ] {
                assert_eq!(
                    rejected_with_catalog(
                        &action_body("directory.move_user", &json!({ "source": refused })),
                        &catalog,
                    ),
                    one(
                        "input_type",
                        "/nodes/0/inputs/source",
                        "node 'a': input 'source' must be string"
                    ),
                    "a non-string source is refused for {declared}: {refused}"
                );
            }

            // `source` stays required: the string rule does not weaken the
            // missing-required check.
            assert_eq!(
                rejected_with_catalog(
                    &action_body("directory.move_user", &json!({ "login": "jdoe" })),
                    &catalog,
                ),
                one(
                    "required_input",
                    "/nodes/0/inputs/source",
                    "node 'a': action 'directory.move_user' requires input 'source'"
                )
            );
        }
    }

    /// URM-148 — the string rule is exactly the reserved `source` input: an
    /// ordinary object-typed property still accepts an object literal.
    #[test]
    fn a_non_source_object_input_still_accepts_an_object() {
        let catalog = catalog(
            &[(
                "directory.write_attributes",
                json!({
                    "type": "object",
                    "properties": { "attributes": { "type": "object" } },
                }),
            )],
            &[],
        );
        assert!(
            validate_with_catalog(
                &action_body("directory.write_attributes", &json!({ "attributes": { "cn": "x" } })),
                &catalog,
            )
            .is_ok(),
            "only the reserved source input has the string authoring rule"
        );
    }

    #[test]
    fn a_steps_reference_to_a_later_node_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user" },
                    {
                        "id": "b",
                        "type": "action",
                        "action": "directory.create_user",
                        "inputs": { "value": "{{ steps.c.output.value }}" },
                    },
                    { "id": "c", "type": "action", "action": "directory.create_user" }
                ],
                "edges": [
                    { "from": "a", "to": "b" },
                    { "from": "b", "to": "c" },
                    { "from": "c", "to": null },
                ],
            })),
            one(
                "steps_reference",
                "/nodes/1/inputs/value",
                "producer 'c' is not guaranteed at this read"
            )
        );
    }

    #[test]
    fn a_steps_reference_to_an_earlier_node_is_accepted() {
        let body = json!({
            "schema_version": 1,
            "start": "a",
            "nodes": [
                { "id": "a", "type": "action", "action": "directory.create_user" },
                {
                    "id": "b",
                    "type": "action",
                    "action": "directory.create_user",
                    "inputs": { "value": "{{ steps.a.output.value }}" },
                }
            ],
            "edges": [{ "from": "a", "to": "b" }, { "from": "b", "to": null }],
        });
        assert!(validate(&body).is_ok(), "a reference to an earlier node is valid");
    }

    #[test]
    fn a_steps_reference_in_an_edge_when_to_a_later_node_is_rejected() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "condition" },
                    { "id": "b", "type": "action", "action": "directory.create_user" }
                ],
                "edges": [
                    { "from": "a", "to": "b", "when": "steps.b.output.value" },
                    { "from": "a", "to": null },
                    { "from": "b", "to": null },
                ],
            })),
            one("steps_reference", "/edges/0/when", "producer 'b' is not guaranteed at this read")
        );
    }

    /// An edge that fails several independent checks at once must report them
    /// in the same order `parse_edge`'s helpers run: unknown key, then the
    /// `when` type, then the two endpoints — followed by the graph-level
    /// fallout of the edge resolving to nothing (the end node it never reaches
    /// is unreachable). This pins the call order across
    /// `check_edge_keys`/`check_edge_when`/the endpoint checks in `parse_edge`,
    /// and confirms `parse_edges` still runs to completion before
    /// `check_graph_rules` — both of which a structural split could silently
    /// reorder.
    #[test]
    fn an_edge_with_several_violations_reports_them_in_declared_order() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "a",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user" },
                    { "id": "orphan", "type": "condition" },
                ],
                "edges": [{ "from": "ghost1", "to": "ghost2", "when": 5, "bogus": 1 }],
            })),
            vec![
                Violation {
                    code: "edge_unknown_key",
                    path: "/edges/0/bogus".to_owned(),
                    message: "edge 1 has unknown key 'bogus'".to_owned(),
                },
                Violation {
                    code: "invalid_edge_when",
                    path: "/edges/0/when".to_owned(),
                    message: "edge 1: \"when\" must be a string".to_owned(),
                },
                Violation {
                    code: "unknown_edge_source",
                    path: "/edges/0/from".to_owned(),
                    message: "edge 1 names no node in \"from\"".to_owned(),
                },
                Violation {
                    code: "unknown_edge_target",
                    path: "/edges/0/to".to_owned(),
                    message: "edge 1 names no node in \"to\"".to_owned(),
                },
                Violation {
                    code: "unreachable_node",
                    path: "/nodes/1".to_owned(),
                    message: "node 'orphan' is not reachable from start".to_owned(),
                },
            ]
        );
    }

    /// A graph with an unknown start and a node whose only edge is guarded must
    /// report `unknown_start` before the per-node default-edge check, pinning
    /// the call order across `check_start` and `check_node_edges` in
    /// `check_graph_rules`.
    #[test]
    fn graph_rules_report_start_then_node_level_violations_in_order() {
        assert_eq!(
            rejected(&json!({
                "schema_version": 1,
                "start": "ghost",
                "nodes": [
                    { "id": "a", "type": "action", "action": "directory.create_user" },
                    { "id": "b", "type": "set" },
                ],
                "edges": [{ "from": "a", "to": "b", "when": "form.ok" }],
            })),
            vec![
                Violation {
                    code: "unknown_start",
                    path: "/start".to_owned(),
                    message: "graph start 'ghost' names no node".to_owned(),
                },
                Violation {
                    code: "missing_default_edge",
                    path: "/nodes/0".to_owned(),
                    message: "node 'a' has outgoing edges but no unconditional default edge"
                        .to_owned(),
                },
            ]
        );
    }

    fn fixture() -> Value {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../../apps/worker/tests/fixtures/graph_diagnostics.json");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("reading {} failed: {error}", path.display()));
        serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("parsing {} failed: {error}", path.display()))
    }

    #[test]
    fn fixture_codes_equal_diagnostic_codes() {
        let fixture = fixture();
        let fixture_codes: BTreeSet<&str> = fixture["cases"]
            .as_array()
            .expect("cases is an array")
            .iter()
            .filter_map(|case| case["code"].as_str())
            .collect();
        let diagnostic_codes: BTreeSet<&str> = DIAGNOSTIC_CODES.iter().copied().collect();
        assert_eq!(
            fixture_codes, diagnostic_codes,
            "the fixture and DIAGNOSTIC_CODES must list the same codes"
        );
    }

    #[test]
    fn every_fixture_case_is_reproduced_by_validate_with_catalog() {
        let fixture = fixture();
        let defaults = &fixture["catalog_defaults"];
        for case in fixture["cases"].as_array().expect("cases is an array") {
            let name = case["name"].as_str().expect("a case has a name");
            let catalog = catalog_from_fixture(case.get("catalog").unwrap_or(defaults));
            let body = &case["body"];
            if case["rust_verdict"].as_str() == Some("accept") {
                assert!(
                    validate_with_catalog(body, &catalog).is_ok(),
                    "case '{name}': the fixture says the API gate accepts this body"
                );
                continue;
            }
            let code = case["code"].as_str().expect("a rejected case has a code");
            let path = case["path"].as_str().expect("a case has a path");
            let message = case["message"].as_str().expect("a case has a message");
            let violations = rejected_with_catalog(body, &catalog);
            assert!(
                violations.iter().any(|violation| violation.code == code
                    && violation.path == path
                    && violation.message == message),
                "case '{name}': expected {code} {path} in {violations:?}"
            );
        }
    }

    /// A valid minimal body carrying `notifications`.
    fn notification_body(notifications: &Value) -> Value {
        json!({
            "schema_version": 1,
            "start": "done",
            "nodes": [{ "id": "done", "type": "condition" }],
            "edges": [],
            "notifications": notifications,
        })
    }

    /// A non-object `recipients` (null, string, array) is a violation, not an
    /// absent optional: `as_object()?` must not swallow it into "valid".
    #[test]
    fn notification_recipients_must_be_an_object() {
        for recipients in [json!(null), json!("portal"), json!(["a"])] {
            assert_eq!(
                rejected(&notification_body(&json!([{
                    "id": "r",
                    "event": "run.succeeded",
                    "subject": "s",
                    "body": "b",
                    "recipients": recipients,
                }]))),
                one(
                    "invalid_notification_recipients",
                    "/notifications/0/recipients",
                    "notification rule 1 recipients must be an object",
                )
            );
        }
    }

    /// `initiator: false` with no explicit principals is no audience at all:
    /// it is refused rather than silently delivering to nobody.
    #[test]
    fn notification_recipients_need_an_audience_when_initiator_is_false() {
        for principal_ids in [json!([]), Value::Null] {
            let mut rule = json!({
                "id": "r",
                "event": "run.succeeded",
                "subject": "s",
                "body": "b",
                "recipients": { "initiator": false },
            });
            if !principal_ids.is_null() {
                rule["recipients"]["principal_ids"] = principal_ids;
            }
            assert_eq!(
                rejected(&notification_body(&json!([rule]))),
                one(
                    "invalid_notification_recipients",
                    "/notifications/0/recipients",
                    "notification rule 1 recipients must name at least one principal when \"initiator\" is false",
                )
            );
        }
    }

    /// A rule that selects only `smtp` names its delivery target in the explicit
    /// email list, so an empty portal audience is not a violation.
    #[test]
    fn notification_smtp_only_rule_may_leave_the_portal_audience_empty() {
        let body = notification_body(&json!([{
            "id": "r",
            "event": "run.succeeded",
            "subject": "s",
            "body": "b",
            "recipients": { "initiator": false, "principal_ids": [] },
            "channels": ["smtp"],
            "smtp": { "source_id": "00000000-0000-0000-0000-0000000000ab", "recipients": ["ops@example.com"] },
        }]));
        assert!(validate(&body).is_ok(), "{:?}", validate(&body));
    }

    /// Selecting `smtp` without the mandatory config is refused: the rule would
    /// otherwise silently deliver to nobody.
    #[test]
    fn notification_smtp_channel_requires_its_config() {
        assert_eq!(
            rejected(&notification_body(&json!([{
                "id": "r",
                "event": "run.succeeded",
                "subject": "s",
                "body": "b",
                "channels": ["smtp"],
            }]))),
            one(
                "notification_smtp_missing",
                "/notifications/0/smtp",
                "notification rule 1 selects the smtp channel but has no \"smtp\" config",
            )
        );
    }

    /// An `smtp` config the channel list does not select is refused rather than
    /// ignored: an ambiguous author intent must be visible.
    #[test]
    fn notification_smtp_config_without_the_channel_is_refused() {
        assert_eq!(
            rejected(&notification_body(&json!([{
                "id": "r",
                "event": "run.succeeded",
                "subject": "s",
                "body": "b",
                "channels": ["portal"],
                "smtp": { "source_id": "00000000-0000-0000-0000-0000000000ab", "recipients": ["ops@example.com"] },
            }]))),
            one(
                "notification_smtp_unused",
                "/notifications/0/smtp",
                "notification rule 1 carries \"smtp\" config but does not select the smtp channel",
            )
        );
    }

    /// The `smtp` object is exact: a non-object, an unknown key, a non-UUID
    /// source and a malformed recipient each carry their own message.
    #[test]
    fn notification_smtp_shape_is_exact() {
        let cases: [(Value, &str); 6] = [
            (json!("smtp"), "notification rule 1 smtp must be an object"),
            (
                json!({ "source_id": "00000000-0000-0000-0000-0000000000ab", "recipients": ["a@b.c"], "extra": 1 }),
                "notification rule 1 smtp has an unknown key",
            ),
            (
                json!({ "source_id": "not-a-uuid", "recipients": ["a@b.c"] }),
                "notification rule 1 smtp \"source_id\" must be a UUID string",
            ),
            (
                json!({ "source_id": "00000000-0000-0000-0000-0000000000ab" }),
                "notification rule 1 smtp must carry a \"recipients\" array",
            ),
            (
                json!({ "source_id": "00000000-0000-0000-0000-0000000000ab", "recipients": [] }),
                "notification rule 1 smtp must name at least one email recipient",
            ),
            (
                json!({ "source_id": "00000000-0000-0000-0000-0000000000ab", "recipients": ["a@b.c", "A@B.C"] }),
                "notification rule 1 smtp must list unique email recipients",
            ),
        ];
        for (smtp, message) in cases {
            assert_eq!(
                rejected(&notification_body(&json!([{
                    "id": "r",
                    "event": "run.succeeded",
                    "subject": "s",
                    "body": "b",
                    "channels": ["smtp"],
                    "smtp": smtp,
                }]))),
                one("invalid_notification_smtp", "/notifications/0/smtp", message),
                "smtp {message}"
            );
        }
    }

    /// A recipient must be one plain address: CR/LF, a comma-separated pair, a
    /// missing domain or a multi-`@` value are refused. A trimmed canonical
    /// address is accepted.
    #[test]
    fn notification_smtp_recipients_must_be_plain_addresses() {
        let bad = ["a@b.c\r\nBcc: evil@example.com", "a@b.c, d@e.f", "no-domain", "a@@b.c", "a@b"];
        for address in bad {
            let violations = rejected(&notification_body(&json!([{
                "id": "r",
                "event": "run.succeeded",
                "subject": "s",
                "body": "b",
                "channels": ["smtp"],
                "smtp": { "source_id": "00000000-0000-0000-0000-0000000000ab", "recipients": [address] },
            }])));
            assert_eq!(violations.len(), 1, "{address}: {violations:?}");
            assert_eq!(violations[0].code, "invalid_notification_smtp", "{address}");
        }
        let good = notification_body(&json!([{
            "id": "r",
            "event": "run.succeeded",
            "subject": "s",
            "body": "b",
            "channels": ["portal", "smtp"],
            "smtp": { "source_id": "00000000-0000-0000-0000-0000000000ab", "recipients": ["  Ops@Example.com  "] },
        }]));
        assert!(validate(&good).is_ok(), "{:?}", validate(&good));
    }

    /// The channel list is a non-empty unique subset of the known channels; a
    /// duplicate, an empty list or an unknown name is refused.
    #[test]
    fn notification_channels_must_be_a_unique_known_subset() {
        for channels in [
            json!([]),
            json!(["portal", "portal"]),
            json!(["email"]),
            json!(["smtp", "portal", "smtp"]),
        ] {
            let violations = rejected(&notification_body(&json!([{
                "id": "r",
                "event": "run.succeeded",
                "subject": "s",
                "body": "b",
                "channels": channels,
                "smtp": { "source_id": "00000000-0000-0000-0000-0000000000ab", "recipients": ["a@b.c"] },
            }])));
            assert!(
                violations
                    .iter()
                    .any(|violation| violation.code == "invalid_notification_channels"
                        && violation.path == "/notifications/0/channels"),
                "{channels}: {violations:?}"
            );
        }
    }

    #[test]
    fn parallel_and_join_validate_branches_and_join_output_dominance() {
        let valid = json!({
            "schema_version": 1,
            "start": "fork",
            "nodes": [
                { "id": "fork", "type": "parallel" },
                { "id": "a", "type": "action", "action": "directory.create_user" },
                { "id": "b", "type": "action", "action": "directory.create_user" },
                { "id": "sync", "type": "join", "wait_for": "all" },
                {
                    "id": "finish",
                    "type": "set",
                    "values": { "combined": "{{ steps.a.output.ok }}-{{ steps.b.output.ok }}" }
                }
            ],
            "edges": [
                { "from": "fork", "to": "a" },
                { "from": "fork", "to": "b" },
                { "from": "a", "to": "sync" },
                { "from": "b", "to": "sync" },
                { "from": "sync", "to": "finish" },
                { "from": "finish", "to": null }
            ]
        });
        assert!(validate(&valid).is_ok());

        let too_few = json!({
            "schema_version": 1,
            "start": "fork",
            "nodes": [
                { "id": "fork", "type": "parallel" },
                { "id": "a", "type": "action", "action": "directory.create_user" }
            ],
            "edges": [
                { "from": "fork", "to": "a" },
                { "from": "a", "to": null }
            ]
        });
        assert!(rejected(&too_few).iter().any(|v| v.path == "/nodes/0"));

        let conditional_fork = json!({
            "schema_version": 1,
            "start": "fork",
            "nodes": [
                { "id": "fork", "type": "parallel" },
                { "id": "a", "type": "action", "action": "directory.create_user" },
                { "id": "b", "type": "action", "action": "directory.create_user" }
            ],
            "edges": [
                { "from": "fork", "to": "a", "when": "true" },
                { "from": "fork", "to": "b" },
                { "from": "a", "to": null },
                { "from": "b", "to": null }
            ]
        });
        assert!(rejected(&conditional_fork).iter().any(|v| v.code == "invalid_edge_when"));
    }
}

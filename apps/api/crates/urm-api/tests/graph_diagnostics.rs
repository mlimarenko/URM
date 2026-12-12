//! HTTP parity with the cross-language fixture
//! `apps/worker/tests/fixtures/graph_diagnostics.json`.
//!
//! One `#[tokio::test]` per fixture case POSTs that case's body to
//! `/api/templates` and asserts the API answers `422` with the case's exact
//! `{code, path, message}` entry present, the finding addressed to a node
//! (`node_id`, `null` for a graph-level one) and the top-level `message` equal
//! to the first violation's message. Three further tests cover the write
//! boundaries: a rejected create writes no template row, an opened version
//! rejects the same way, and a draft written straight to SQL is refused at
//! publish.
//!
//! A closing section carries the URM-79 exit criteria: one HTTP test per
//! save-gate rule (reachability, exactly one default, action existence, required
//! inputs, input types, `steps.<id>` ordering) plus the response shape.
//!
//! `plugin_manifest` is global, so a case makes its catalog authoritative by
//! clearing the action names the fixture can mention and then registering the
//! case's actions. `SUITE` serialises the cases in this binary, which is the
//! scope of that shared table: Cargo runs test binaries one at a time, and
//! sibling binaries only ever add their own uniquely named actions.

use std::path::PathBuf;

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::Mutex;

mod common;

/// Serialises the fixture cases and the extra boundary tests, so one case's
/// catalog reset cannot interleave with another's request.
static SUITE: Mutex<()> = Mutex::const_new(());

#[tokio::test]
async fn path_bindings_regressions() {
    let _guard = SUITE.lock().await;
    let (router, pool) = common::router_and_pool().await;
    common::register_action(
        &pool,
        "bindings",
        "bindings.value",
        json!({
            "type": "object", "properties": {"value": {"type": "string"}}
        }),
    )
    .await;
    sqlx::query("update plugin_manifest set outputs_schema = $1::jsonb where name = 'bindings.value'")
        .bind(json!({"type": "object", "properties": {"value": {"type": "string"}}, "required": ["value"]}).to_string())
        .execute(&pool).await.unwrap();
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let body = json!({
        "schema_version": 1, "start": "branch",
        "launch_form": common::empty_launch_form(),
        "nodes": [
            {"id": "branch", "type": "condition"},
            {"id": "producer", "type": "action", "action": "bindings.value"},
            {"id": "consumer", "type": "action", "action": "bindings.value", "inputs": {"value": "{{ steps.producer.output.value }}"}}
        ],
        "edges": [
            {"from": "branch", "to": "producer", "when": "true"},
            {"from": "branch", "to": "consumer"},
            {"from": "producer", "to": "consumer"}
        ]
    });
    let name = format!("bindings-red-{}", common::unique_suffix());
    let (status, response) = post_template(&router, &cookie, &name, body).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "unsafe diamond: {response}");
    assert!(
        response["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["code"] == "steps_reference" && v["path"] == "/nodes/2/inputs/value")
    );
    let count: i64 = sqlx::query_scalar("select count(*) from template where name = $1")
        .bind(&name)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../../apps/worker/tests/fixtures/graph_diagnostics.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("reading {} failed: {error}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("parsing {} failed: {error}", path.display()))
}

/// Clears the action rows the fixture can name, then registers the case's
/// catalog actions so the save gate resolves exactly that set.
async fn install_catalog(pool: &PgPool, catalog: &Value) {
    // The action names any fixture body or case catalog can name; clearing
    // them makes the case catalog authoritative for exactly those.
    sqlx::query(
        "delete from plugin_manifest where kind = 'action' \
         and name in ('directory.create_user', 'directory.list_users')",
    )
    .execute(pool)
    .await
    .expect("fixture action rows are cleared");
    if let Some(actions) = catalog.get("actions").and_then(Value::as_object) {
        for (name, schema) in actions {
            common::register_action(pool, "fixture", name, schema.clone()).await;
        }
    }
}

async fn post_template(
    router: &Router,
    cookie: &str,
    name: &str,
    body: Value,
) -> (StatusCode, Value) {
    common::request(
        router,
        "POST",
        "/api/templates",
        Some(cookie),
        Some(json!({ "name": name, "body": body })),
    )
    .await
}

async fn run_case(case_name: &str) {
    let fixture = fixture();
    let case = fixture["cases"]
        .as_array()
        .expect("cases is an array")
        .iter()
        .find(|case| case["name"].as_str() == Some(case_name))
        .unwrap_or_else(|| panic!("the fixture has no case '{case_name}'"));
    let code = case["code"].as_str().expect("a case has a code");
    let path = case["path"].as_str().expect("a case has a path");
    let message = case["message"].as_str().expect("a case has a message");
    let body = case["body"].clone();
    let catalog = case.get("catalog").unwrap_or(&fixture["catalog_defaults"]);

    let _guard = SUITE.lock().await;
    let (router, pool) = common::router_and_pool().await;
    install_catalog(&pool, catalog).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-graph-diagnostics-{}", common::unique_suffix());

    let (status, response) = post_template(&router, &cookie, &name, body).await;

    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "case '{case_name}': {response}");
    let violations = response["violations"].as_array().expect("violations is an array");
    assert!(
        violations.iter().any(|violation| violation["code"].as_str() == Some(code)
            && violation["path"].as_str() == Some(path)
            && violation["message"].as_str() == Some(message)
            && violation.get("node_id").is_some()),
        "case '{case_name}': expected {code} at {path} in {response}"
    );
    assert_eq!(response["message"], violations[0]["message"], "case '{case_name}': {response}");
}

macro_rules! fixture_case_tests {
    ($($fn_name:ident => $case_name:literal),+ $(,)?) => {
        $(
            #[tokio::test]
            async fn $fn_name() {
                run_case($case_name).await;
            }
        )+
    };
}

fixture_case_tests! {
    balanced_template_wrappers_are_not_bare_guards => "edge guard uses balanced template wrappers",
    late_form_missing_definition => "late form missing definition",
    late_form_zero_timeout => "late form zero timeout",
    late_form_negative_timeout => "late form negative timeout",
    late_form_dynamic_timeout => "late form dynamic timeout",
    late_form_null_timeout => "late form null timeout",
    late_form_malformed_timeout => "late form malformed timeout",
    late_form_has_no_assignees => "late form has no assignees",
    late_form_invalid_catalog_slug => "late form invalid catalog slug",
    body_not_an_object => "body not an object",
    unknown_top_level_key => "unknown top-level key",
    schema_version_not_one => "schema version not 1",
    nodes_not_a_non_empty_array => "nodes not a non-empty array",
    edges_not_an_array => "edges not an array",
    node_not_an_object => "node not an object",
    node_missing_id => "node missing id",
    duplicate_node_id => "duplicate node id",
    node_unknown_key => "node unknown key",
    unknown_node_type => "unknown node type",
    node_missing_required_field => "node missing required field",
    field_must_be_an_object => "field must be an object",
    timeout_must_be_a_string_or_null => "timeout must be a string or null",
    on_fail_outside_the_allowed_set => "on_fail outside the allowed set",
    retry_attempts_not_positive => "retry attempts not positive",
    unknown_action_name => "unknown action name",
    secret_marked_field_as_plain_literal => "secret-marked field as plain literal",
    malformed_expression => "malformed expression",
    edge_not_an_object => "edge not an object",
    edge_unknown_key => "edge unknown key",
    edge_when_must_be_a_string => "edge when must be a string",
    edge_source_names_no_node => "edge source names no node",
    edge_target_names_no_node => "edge target names no node",
    unknown_start => "unknown start",
    edge_missing_target => "edge missing target",
    invalid_edge_to => "edge target is not a node id or null",
    closed_cycle => "closed cycle without an exit",
    multiple_default_edges => "a node with multiple default edges",
    unreachable_node => "unreachable node",
    missing_default_edge => "a node with only guarded edges",
    condition_expr_is_not_supported => "a condition with an expr key",
    required_input_not_supplied => "required input not supplied",
    input_literal_type_mismatch => "input literal does not match the schema type",
    steps_reference_not_earlier => "steps reference does not name an earlier node",
}

#[tokio::test]
async fn an_invalid_body_writes_no_template_row() {
    let _guard = SUITE.lock().await;
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-graph-diagnostics-{}", common::unique_suffix());

    let (status, response) = post_template(&router, &cookie, &name, json!([])).await;

    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    assert!(response["violations"].is_array(), "{response}");
    let exists: bool = sqlx::query_scalar("select exists(select 1 from template where name = $1)")
        .bind(&name)
        .fetch_one(&pool)
        .await
        .expect("template is readable");
    assert!(!exists, "a rejected body must not create a template row");
}

#[tokio::test]
async fn current_edit_rejects_an_invalid_body_with_the_json_shape() {
    let _guard = SUITE.lock().await;
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-graph-diagnostics-{}", common::unique_suffix());

    // Editing a publication must validate before invalidating its pins.
    let (status, response) = post_template(&router, &cookie, &name, common::minimal_graph()).await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(&cookie),
        Some(json!({"expected_revision":1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");

    let (status, response) = common::request(
        &router,
        "PUT",
        &format!("/api/templates/{name}"),
        Some(&cookie),
        Some(json!({ "body": { "schema_version": 1 }, "expected_revision":2 })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    let violations = response["violations"].as_array().expect("violations is an array");
    assert!(
        violations.iter().any(|violation| violation["code"] == "nodes_not_array"),
        "{response}"
    );
    assert_eq!(response["message"], violations[0]["message"], "{response}");

    let revision: i64 = sqlx::query_scalar("select revision from template where name = $1")
        .bind(&name)
        .fetch_one(&pool)
        .await
        .expect("versions are readable");
    assert_eq!(revision, 2, "a rejected edit must not replace the publication");
}

#[tokio::test]
async fn a_draft_written_directly_with_an_invalid_body_is_rejected_at_publish() {
    let _guard = SUITE.lock().await;
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-graph-diagnostics-{}", common::unique_suffix());
    let body = json!({
        "schema_version": 1,
        "start": "a",
        "nodes": [{ "id": "a", "type": "set", "values": {} }],
        "edges": [{ "from": "a", "to": "a" }],
    });

    let template_id: sqlx::types::Uuid =
        sqlx::query_scalar("insert into template (name,body) values ($1,$2) returning id")
            .bind(&name)
            .bind(&body)
            .fetch_one(&pool)
            .await
            .expect("the template row is inserted");
    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(&cookie),
        Some(json!({"expected_revision":1})),
    )
    .await;

    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    let violations = response["violations"].as_array().expect("violations is an array");
    assert!(violations.iter().any(|violation| violation["code"] == "closed_cycle"), "{response}");
    assert_eq!(response["message"], violations[0]["message"], "{response}");
    let published: bool = sqlx::query_scalar("select published from template where id = $1")
        .bind(template_id)
        .fetch_one(&pool)
        .await
        .expect("the version is readable");
    assert!(!published, "a body the graph validator rejects must not be published");
}

// --- URM-79 exit criteria: one HTTP test per save-gate rule ---

/// Installs `catalog`, POSTs `body` and asserts the save gate answers `422`,
/// returning the response for the caller to inspect. The template name is
/// unique per call.
async fn rejected_create(name: &str, body: Value, catalog: &Value) -> Value {
    let _guard = SUITE.lock().await;
    let (router, pool) = common::router_and_pool().await;
    install_catalog(&pool, catalog).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let template = format!("test-urm79-{name}-{}", common::unique_suffix());

    let (status, response) = post_template(&router, &cookie, &template, body).await;

    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{name}: {response}");
    response
}

/// The one finding in `response` carrying `code`, or a panic naming it.
fn finding<'a>(response: &'a Value, code: &str) -> &'a Value {
    response["violations"]
        .as_array()
        .unwrap_or_else(|| panic!("violations is an array: {response}"))
        .iter()
        .find(|violation| violation["code"].as_str() == Some(code))
        .unwrap_or_else(|| panic!("no finding with code '{code}': {response}"))
}

fn action_catalog(schema: &Value) -> Value {
    json!({ "actions": { "directory.create_user": schema }, "secrets": [] })
}

#[tokio::test]
async fn urm_79_every_node_must_be_reachable_from_start() {
    let response = rejected_create(
        "reachability",
        json!({
            "schema_version": 1,
            "start": "a",
            "nodes": [
                { "id": "a", "type": "action", "action": "directory.create_user" },
                { "id": "orphan", "type": "action", "action": "directory.create_user" },

            ],
            "edges": [
                { "from": "a", "to": null },
                { "from": "orphan", "to": null }
            ]
        }),
        &action_catalog(&json!({})),
    )
    .await;

    let violation = finding(&response, "unreachable_node");
    assert_eq!(violation["node_id"], "orphan", "{response}");
}

#[tokio::test]
async fn urm_168_exactly_one_default_edge_is_allowed() {
    let response = rejected_create(
        "one-default",
        json!({
            "schema_version": 1,
            "start": "a",
            "nodes": [
                { "id": "a", "type": "action", "action": "directory.create_user" }
            ],
            "edges": [
                { "from": "a", "to": null },
                { "from": "a", "to": null }
            ]
        }),
        &action_catalog(&json!({})),
    )
    .await;

    let violation = finding(&response, "multiple_default_edges");
    assert_eq!(violation["node_id"], "a", "{response}");
}

#[tokio::test]
async fn urm_79_a_referenced_action_must_exist_in_the_manifest() {
    let response = rejected_create(
        "unknown-action",
        json!({
            "schema_version": 1,
            "start": "a",
            "nodes": [
                { "id": "a", "type": "action", "action": "directory.ghost" },

            ],
            "edges": [{ "from": "a", "to": null }]
        }),
        &action_catalog(&json!({})),
    )
    .await;

    let violation = finding(&response, "unknown_action");
    assert_eq!(violation["node_id"], "a", "{response}");
}

#[tokio::test]
async fn urm_79_a_required_action_input_must_be_supplied() {
    let response = rejected_create(
        "required-input",
        json!({
            "schema_version": 1,
            "start": "a",
            "nodes": [
                { "id": "a", "type": "action", "action": "directory.create_user", "inputs": {} },

            ],
            "edges": [{ "from": "a", "to": null }]
        }),
        &action_catalog(&json!({
            "type": "object",
            "required": ["login"],
            "properties": { "login": { "type": "string" } }
        })),
    )
    .await;

    let violation = finding(&response, "required_input");
    assert_eq!(violation["node_id"], "a", "{response}");
    assert_eq!(
        violation["message"], "node 'a': action 'directory.create_user' requires input 'login'",
        "{response}"
    );
}

#[tokio::test]
async fn urm_79_a_literal_input_must_match_the_schema_type() {
    let response = rejected_create(
        "input-type",
        json!({
            "schema_version": 1,
            "start": "a",
            "nodes": [
                {
                    "id": "a",
                    "type": "action",
                    "action": "directory.create_user",
                    "inputs": { "count": "five" }
                },

            ],
            "edges": [{ "from": "a", "to": null }]
        }),
        &action_catalog(&json!({
            "type": "object",
            "properties": { "count": { "type": "integer" } }
        })),
    )
    .await;

    let violation = finding(&response, "input_type");
    assert_eq!(violation["node_id"], "a", "{response}");
    assert_eq!(violation["message"], "node 'a': input 'count' must be integer", "{response}");
}

#[tokio::test]
async fn urm_79_a_steps_reference_must_name_an_earlier_node() {
    let response = rejected_create(
        "steps-order",
        json!({
            "schema_version": 1,
            "start": "a",
            "nodes": [
                { "id": "a", "type": "action", "action": "directory.create_user" },
                {
                    "id": "b",
                    "type": "action",
                    "action": "directory.create_user",
                    "inputs": { "value": "{{ steps.c.output.value }}" }
                },
                { "id": "c", "type": "action", "action": "directory.create_user" },

            ],
            "edges": [
                { "from": "a", "to": "b" },
                { "from": "b", "to": "c" },
                { "from": "c", "to": null }
            ]
        }),
        &action_catalog(&json!({})),
    )
    .await;

    let violation = finding(&response, "steps_reference");
    assert_eq!(violation["node_id"], "b", "{response}");
    assert_eq!(violation["message"], "producer 'c' is not guaranteed at this read", "{response}");
}

#[tokio::test]
async fn urm_79_every_finding_carries_a_node_id_code_and_message() {
    let response = rejected_create(
        "shape",
        json!({
            "schema_version": 1,
            "start": "a",
            "nodes": [
                { "id": "a", "type": "action", "action": "directory.create_user" },
                { "id": "orphan", "type": "action", "action": "directory.create_user" },

            ],
            "edges": [
                { "from": "a", "to": null },
                { "from": "orphan", "to": null }
            ]
        }),
        &action_catalog(&json!({})),
    )
    .await;

    let violations = response["violations"].as_array().expect("violations is an array");
    assert!(!violations.is_empty(), "{response}");
    for violation in violations {
        assert!(violation.get("node_id").is_some(), "{violation}");
        assert!(violation["code"].is_string(), "{violation}");
        assert!(violation["message"].is_string(), "{violation}");
    }
}

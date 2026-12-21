//! The catalog template documents (`templates/*.json`) as published
//! through the API's structural graph gate.
//!
//! Each document parses and publishes, so it is structurally valid and
//! loadable. This file checks document structure and publication against fixture
//! action schemas, not the installed worker's schemas or provider effects.
//! A green run here is not evidence that a template executes; the isolated
//! full-stack CI owns execution with the real plugins and directory/mail sinks.

use std::path::PathBuf;

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};

mod common;

/// The documents the catalog is expected to hold, with everything this
/// test pins: the exact filename, start node, ordered node ids, ordered edge
/// pairs and the sorted action names.
struct Canonical {
    file: &'static str,
    name: &'static str,
    start: &'static str,
    node_ids: &'static [&'static str],
    edges: &'static [(&'static str, Option<&'static str>)],
    actions: &'static [&'static str],
}

const ONBOARDING: Canonical = Canonical {
    file: "onboarding.json",
    name: "onboarding",
    start: "confirm_identity",
    node_ids: &[
        "confirm_identity",
        "plan_create_account",
        "create_account",
        "resolve_account",
        "grant_access",
        "create_mailbox",
        "send_credentials",
    ],
    edges: &[
        ("confirm_identity", Some("plan_create_account")),
        ("plan_create_account", Some("create_account")),
        ("create_account", Some("resolve_account")),
        ("resolve_account", Some("grant_access")),
        ("grant_access", Some("create_mailbox")),
        ("grant_access", Some("send_credentials")),
        ("grant_access", None),
        ("create_mailbox", Some("send_credentials")),
        ("create_mailbox", None),
        ("send_credentials", None),
    ],
    actions: &[
        "access.grant",
        "access.resolve_account",
        "directory.check_user_create",
        "mail.check_mailbox_create",
        "mail.create_mailbox",
        "notify.send_message",
        "resource.execute",
        "resource.plan",
    ],
};

const PASSWORD_RESET: Canonical = Canonical {
    file: "password-reset.json",
    name: "password-reset",
    start: "reset_password",
    node_ids: &["reset_password", "deliver_password"],
    edges: &[("reset_password", Some("deliver_password")), ("deliver_password", None)],
    actions: &["mail.set_password", "notify.send_message"],
};

const ACCESS_REVOKE: Canonical = Canonical {
    file: "access-revoke.json",
    name: "access-revoke",
    start: "revoke_groups",
    node_ids: &["revoke_groups"],
    edges: &[("revoke_groups", None)],
    actions: &["access.revoke"],
};

const AD_OFFBOARDING: Canonical = Canonical {
    file: "ad-offboarding.json",
    name: "ad-offboarding",
    start: "resolve",
    node_ids: &["resolve", "confirm", "plan_disable", "revoke_access", "execute_disable"],
    edges: &[
        ("resolve", Some("confirm")),
        ("confirm", Some("plan_disable")),
        ("confirm", None),
        ("plan_disable", Some("revoke_access")),
        ("revoke_access", Some("execute_disable")),
        ("execute_disable", None),
    ],
    actions: &["access.resolve_account", "access.revoke", "resource.execute", "resource.plan"],
};

const ACCESS_GRANT: Canonical = Canonical {
    file: "access-grant.json",
    name: "access-grant",
    start: "grant_access",
    node_ids: &["grant_access"],
    edges: &[("grant_access", None)],
    actions: &["access.grant"],
};

const ACCESS_ADOPT: Canonical = Canonical {
    file: "access-adopt.json",
    name: "access-adopt",
    start: "adopt_access",
    node_ids: &["adopt_access"],
    edges: &[("adopt_access", None)],
    actions: &["access.adopt"],
};

const ACCESS_RENEW: Canonical = Canonical {
    file: "access-renew.json",
    name: "access-renew",
    start: "renew_access",
    node_ids: &["renew_access"],
    edges: &[("renew_access", None)],
    actions: &["access.renew"],
};

const ACCESS_GITHUB: Canonical = Canonical {
    file: "access-github.json",
    name: "access-github",
    start: "choose_operation",
    node_ids: &["choose_operation", "grant_membership", "revoke_membership"],
    edges: &[
        ("choose_operation", Some("revoke_membership")),
        ("choose_operation", Some("grant_membership")),
        ("grant_membership", None),
        ("revoke_membership", None),
    ],
    actions: &["github.grant_membership", "github.revoke_membership"],
};

const ACCESS_MIRO: Canonical = Canonical {
    file: "access-miro.json",
    name: "access-miro",
    start: "choose_operation",
    node_ids: &["choose_operation", "grant_membership", "revoke_membership"],
    edges: &[
        ("choose_operation", Some("revoke_membership")),
        ("choose_operation", Some("grant_membership")),
        ("grant_membership", None),
        ("revoke_membership", None),
    ],
    actions: &["miro.grant_team_membership", "miro.revoke_team_membership"],
};

const ACCESS_GOOGLE_WORKSPACE: Canonical = Canonical {
    file: "access-google-workspace.json",
    name: "access-google-workspace",
    start: "choose_operation",
    node_ids: &["choose_operation", "grant_membership", "revoke_membership"],
    edges: &[
        ("choose_operation", Some("revoke_membership")),
        ("choose_operation", Some("grant_membership")),
        ("grant_membership", None),
        ("revoke_membership", None),
    ],
    actions: &[
        "google_workspace.grant_group_membership",
        "google_workspace.revoke_group_membership",
    ],
};

const ACCESS_YANDEX_CLOUD: Canonical = Canonical {
    file: "access-yandex-cloud.json",
    name: "access-yandex-cloud",
    start: "choose_operation",
    node_ids: &["choose_operation", "grant_role", "revoke_role"],
    edges: &[
        ("choose_operation", Some("revoke_role")),
        ("choose_operation", Some("grant_role")),
        ("grant_role", None),
        ("revoke_role", None),
    ],
    actions: &["yandex_cloud.grant_role", "yandex_cloud.revoke_role"],
};

/// `apps/api/crates/urm-api` plus `../../../..` is the repository root; the
/// catalog lives in its `templates` directory.
fn templates_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../..").join("templates")
}

/// Reads and parses one document at runtime, so a missing file is a test
/// failure naming the path rather than a compile error.
fn read_document(file: &str) -> Value {
    let path = templates_dir().join(file);
    let display = path.display();
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("reading {display} failed: {error}"));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("parsing {display} failed: {error}"))
}

async fn create(router: &Router, cookie: &str, name: &str, body: Value) -> (StatusCode, Value) {
    common::request(
        router,
        "POST",
        "/api/templates",
        Some(cookie),
        Some(json!({ "name": name, "body": body })),
    )
    .await
}

async fn publish(router: &Router, cookie: &str, name: &str) -> (StatusCode, String) {
    common::request_text(
        router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(cookie),
        Some(json!({"expected_revision":1})),
    )
    .await
}

/// Asserts the document shape this catalog promises, independent of whether
/// the API accepts it.
fn assert_canonical(spec: &Canonical, body: &Value) {
    let file = spec.file;
    assert_eq!(body["schema_version"].as_i64(), Some(1), "{file}: schema_version");
    assert_eq!(body["start"].as_str(), Some(spec.start), "{file}: start");

    let nodes = body["nodes"].as_array().expect("nodes is an array");
    let node_ids: Vec<&str> =
        nodes.iter().map(|node| node["id"].as_str().expect("node id is a string")).collect();
    assert_eq!(node_ids.as_slice(), spec.node_ids, "{file}: node ids and order");

    let end_count = nodes.iter().filter(|node| node["type"].as_str() == Some("end")).count();
    assert_eq!(end_count, 0, "{file}: no end nodes");

    let mut actions: Vec<&str> = nodes
        .iter()
        .filter(|node| node["type"].as_str() == Some("action"))
        .map(|node| node["action"].as_str().expect("action node names an action"))
        .collect();
    actions.sort_unstable();
    actions.extend(
        nodes
            .iter()
            .flat_map(|node| node["checks"].as_array().into_iter().flatten())
            .map(|check| check["action"].as_str().expect("form check names an action")),
    );
    actions.sort_unstable();
    assert_eq!(actions.as_slice(), spec.actions, "{file}: action names");

    let edges = body["edges"].as_array().expect("edges is an array");
    let pairs: Vec<(&str, Option<&str>)> = edges
        .iter()
        .map(|edge| (edge["from"].as_str().expect("edge from is a string"), edge["to"].as_str()))
        .collect();
    assert_eq!(pairs.as_slice(), spec.edges, "{file}: edges and order");
}

/// Reads one canonical document unchanged, asserts its shape, then proves the
/// API publication gate accepts the shipped graph and launch form.
async fn assert_catalog_document(spec: &Canonical) {
    let _registry = common::CATALOG_SUITE.lock().await;
    let body = read_document(spec.file);
    assert_canonical(spec, &body);

    let (router, pool) = common::router_and_pool().await;
    common::register_catalog_actions(&pool).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let stem = spec.name;
    let suffix = common::unique_suffix();
    let name = format!("test-catalog-{stem}-{suffix}");
    let (status, response) = create(&router, &cookie, &name, body).await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    let (status, message) = publish(&router, &cookie, &name).await;
    assert_eq!(status, StatusCode::OK, "{message}");
}

#[tokio::test]
async fn onboarding_catalog_template_is_structurally_valid_and_publishes() {
    assert_catalog_document(&ONBOARDING).await;
}

#[tokio::test]
async fn catalog_fixture_replaces_previous_binaries_action_schemas() {
    let _registry = common::CATALOG_SUITE.lock().await;
    let (router, pool) = common::router_and_pool().await;
    common::register_action(
        &pool,
        "fixture",
        "directory.create_user",
        json!({"type": "object", "properties": {"password": {"type": "string"}}}),
    )
    .await;
    common::register_catalog_actions(&pool).await;
    let count: i64 = sqlx::query_scalar(
        "select count(*) from plugin_manifest where kind='action' and name='directory.create_user'",
    )
    .fetch_one(&pool)
    .await
    .expect("the action registry is readable");
    assert_eq!(count, 1, "the fixture must have one action owner, independent of heap order");
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-catalog-residual-{}", common::unique_suffix());
    let (status, response) = create(&router, &cookie, &name, read_document(ONBOARDING.file)).await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    let (status, message) = publish(&router, &cookie, &name).await;
    assert_eq!(status, StatusCode::OK, "{message}");
}

#[tokio::test]
async fn password_reset_catalog_template_is_structurally_valid_and_publishes() {
    assert_catalog_document(&PASSWORD_RESET).await;
}

#[tokio::test]
async fn access_revoke_catalog_template_is_structurally_valid_and_publishes() {
    assert_catalog_document(&ACCESS_REVOKE).await;
}

#[tokio::test]
async fn ad_offboarding_catalog_template_is_structurally_valid_and_publishes() {
    assert_catalog_document(&AD_OFFBOARDING).await;
}

#[tokio::test]
async fn access_grant_catalog_template_is_structurally_valid_and_publishes() {
    assert_catalog_document(&ACCESS_GRANT).await;
}

#[tokio::test]
async fn access_adopt_catalog_template_is_structurally_valid_and_publishes() {
    assert_catalog_document(&ACCESS_ADOPT).await;
}

#[tokio::test]
async fn access_renew_catalog_template_is_structurally_valid_and_publishes() {
    assert_catalog_document(&ACCESS_RENEW).await;
}

#[tokio::test]
async fn access_github_catalog_template_is_structurally_valid_and_publishes() {
    assert_catalog_document(&ACCESS_GITHUB).await;
}

#[tokio::test]
async fn access_miro_catalog_template_is_structurally_valid_and_publishes() {
    assert_catalog_document(&ACCESS_MIRO).await;
}

#[tokio::test]
async fn access_google_workspace_catalog_template_is_structurally_valid_and_publishes() {
    assert_catalog_document(&ACCESS_GOOGLE_WORKSPACE).await;
}

/// Every shipped Keycloak process publishes through the structural gate; their
/// execution (branches, confirmation, direct secret binding) is covered by the
/// worker's `test_run_template.py`.
#[tokio::test]
async fn keycloak_catalog_templates_are_structurally_valid_and_publish() {
    let _registry = common::CATALOG_SUITE.lock().await;
    let mut files: Vec<String> = std::fs::read_dir(templates_dir())
        .expect("the catalog directory is readable")
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|file| {
            file.starts_with("keycloak-")
                && std::path::Path::new(file).extension() == Some(std::ffi::OsStr::new("json"))
        })
        .collect();
    files.sort_unstable();
    assert_eq!(files.len(), 12, "{files:?}");

    let (router, pool) = common::router_and_pool().await;
    common::register_catalog_actions(&pool).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    for file in files {
        let stem = file.trim_end_matches(".json");
        let name = format!("test-catalog-{stem}-{suffix}");
        let (status, response) = create(&router, &cookie, &name, read_document(&file)).await;
        assert_eq!(status, StatusCode::CREATED, "{file}: {response}");
        let (status, message) = publish(&router, &cookie, &name).await;
        assert_eq!(status, StatusCode::OK, "{file}: {message}");
    }
}

#[tokio::test]
async fn access_yandex_cloud_catalog_template_is_structurally_valid_and_publishes() {
    assert_catalog_document(&ACCESS_YANDEX_CLOUD).await;
}

/// Deliberately broken copy of onboarding: replace its terminal edge with a
/// back edge, leaving every node reachable but no structural exit. The draft is written
/// straight to `template` to bypass create's own gate, proving publish
/// rejects a body create would have refused.
#[tokio::test]
async fn onboarding_with_a_closed_cycle_is_rejected_at_publish() {
    let _registry = common::CATALOG_SUITE.lock().await;
    let mut body = read_document("onboarding.json");
    let object = body.as_object_mut().expect("a document is a JSON object");
    for edge in object["edges"].as_array_mut().expect("edges is an array") {
        if edge["to"].is_null() {
            edge["to"] = json!("create_account");
        }
    }

    let (router, pool) = common::router_and_pool().await;
    common::register_catalog_actions(&pool).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let name = format!("test-catalog-broken-{suffix}");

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
    assert!(
        violations.iter().any(|violation| violation["code"] == "closed_cycle"
            && violation["path"] == "/nodes/0"),
        "{response}"
    );
    assert_eq!(response["message"], violations[0]["message"], "{response}");

    let published: bool = sqlx::query_scalar("select published from template where id = $1")
        .bind(template_id)
        .fetch_one(&pool)
        .await
        .expect("the version is readable");
    assert!(!published, "a body the graph validator rejects must not be published");
}

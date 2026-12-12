//! Integration tests for `POST /internal/plugins/manifest` — the
//! bearer-token-guarded full-snapshot reconciliation of `plugin_manifest`
//! (`migrations/0001_init.sql`), entirely separate from
//! `rbac::Guard<P>` and from `tower-sessions`, same as `tests/internal_sync.rs`.
//!
//! URM-121: every `plugins[]` item must carry a canonical `content_digest`
//! (`sha256:` + 64 lowercase hex) and may carry a bounded printable
//! `distribution_version`; a malformed item rejects the whole snapshot before
//! any row is touched.

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::json;
use tower::ServiceExt as _;

mod common;

const TOKEN: &str = "test-internal-worker-token-not-a-real-secret";

/// A valid canonical digest for the happy paths in this binary.
const DIGEST: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
/// A valid `sha256:` digest using only uppercase hex, to prove rejection.
const DIGEST_UPPER: &str =
    "sha256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

async fn register(
    router: &axum::Router,
    bearer: Option<&str>,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    common::request_with_bearer_and_body(router, "POST", "/internal/plugins/manifest", bearer, body)
        .await
}

/// One `plugins[]` item with the required identity fields and no distribution
/// version, so a test body only names the package and its rows. The two row
/// arguments are borrowed by `json!`; passing them by value keeps every call
/// site a plain `json!(...)` literal.
#[allow(clippy::needless_pass_by_value)]
fn plugin(
    package: &str,
    providers: serde_json::Value,
    actions: serde_json::Value,
) -> serde_json::Value {
    json!({
        "package": package,
        "content_digest": DIGEST,
        "distribution_version": null,
        "providers": providers,
        "actions": actions,
    })
}

async fn post_without_a_token_is_unauthorized() {
    let (_router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool, TOKEN);

    let (status, _body) = register(&internal, None, json!({ "plugins": [] })).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// The happy path is one linear registration followed by field-by-field
/// assertions; there is no nested control flow to split.
#[allow(clippy::cognitive_complexity)]
async fn post_with_the_correct_token_upserts_a_provider_and_an_action() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let package = format!("test-package-{}", common::unique_suffix());
    let internal = common::internal_router(pool.clone(), TOKEN);

    let (status, body) = register(&internal, Some(TOKEN), directory_manifest(&package)).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["providers"], 1);
    assert_eq!(body["actions"], 1);

    let stored: (String, Option<String>) = sqlx::query_as(
        "select content_digest, distribution_version from plugin_manifest \
         where package = $1 and kind = 'action' and name = 'directory.create_user'",
    )
    .bind(&package)
    .fetch_one(&pool)
    .await
    .expect("the action row exists");
    assert_eq!(stored.0, DIGEST, "the row carries its owning package's digest");
    assert_eq!(stored.1.as_deref(), Some("2024.10.1"));

    let action = find_action(&router, &admin, "directory.create_user", &package).await;
    assert_eq!(action["description"], "Создать пользователя в настроенном каталоге.");
    assert_eq!(action["content_digest"], DIGEST, "the public action catalog exposes the digest");
    assert_eq!(action["distribution_version"], "2024.10.1");
    assert_eq!(action["form_check"], false, "absence never infers a read-only capability");

    let provider = find_provider(&router, &admin, &package, "directory.example").await;
    assert_eq!(
        provider["content_digest"], DIGEST,
        "the public provider catalog exposes the digest"
    );
    assert_eq!(provider["distribution_version"], "2024.10.1");
}

/// A one-provider, one-action registered manifest used by the happy-path test.
fn directory_manifest(package: &str) -> serde_json::Value {
    json!({
        "plugins": [{
            "package": package,
            "content_digest": DIGEST,
            "distribution_version": "2024.10.1",
            "providers": [{
                "kind": "directory.example",
                "config_schema": { "type": "object", "required": ["base_dn"] },
            }],
            "actions": [{
                "name": "directory.create_user",
                "description": "Создать пользователя в настроенном каталоге.",
                "inputs_schema": { "type": "object", "required": ["username"] },
                "outputs_schema": { "type": "object", "required": ["created"] },
                "form_check": false,
                "undo": "directory.delete_user",
                "example_output": { "created": true },
            }],
        }],
    })
}

/// The `/api/actions` row for `(name, package)`, proving the public catalog
/// surfaces the worker-registered identity fields.
async fn find_action(
    router: &axum::Router,
    cookie: &str,
    name: &str,
    package: &str,
) -> serde_json::Value {
    let (status, catalog) =
        common::request(router, "GET", "/api/actions", Some(cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{catalog}");
    catalog
        .as_array()
        .expect("catalog")
        .iter()
        .find(|action| action["name"] == name && action["package"] == package)
        .cloned()
        .expect("registered action")
}

/// The `/api/providers` row for `(package, kind)`.
async fn find_provider(
    router: &axum::Router,
    cookie: &str,
    package: &str,
    kind: &str,
) -> serde_json::Value {
    let (status, providers) =
        common::request(router, "GET", "/api/providers", Some(cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{providers}");
    providers
        .as_array()
        .expect("provider catalog")
        .iter()
        .find(|provider| provider["package"] == package && provider["kind"] == kind)
        .cloned()
        .expect("registered provider")
}

async fn a_null_distribution_version_round_trips() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let package = format!("test-mount-{}", common::unique_suffix());
    let internal = common::internal_router(pool.clone(), TOKEN);

    let (status, body) = register(
        &internal,
        Some(TOKEN),
        json!({"plugins": [plugin(
            &package,
            json!([{ "kind": "directory.mounted", "config_schema": { "type": "object" } }]),
            json!([action("mounted.action")]),
        )]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let action = find_action(&router, &admin, "mounted.action", &package).await;
    assert_eq!(action["content_digest"], DIGEST);
    assert!(action["distribution_version"].is_null(), "a mounted package has no version");
}

async fn resending_the_same_manifest_does_not_create_duplicates() {
    let (_router, pool) = common::router_and_pool().await;
    let package = format!("test-resend-{}", common::unique_suffix());
    let manifest = json!({"plugins": [plugin(
        &package,
        json!([{ "kind": "directory.example", "config_schema": { "type": "object" } }]),
        json!([action("directory.create_user")]),
    )]});

    let internal = common::internal_router(pool.clone(), TOKEN);
    let (first_status, first_body) = register(&internal, Some(TOKEN), manifest.clone()).await;
    assert_eq!(first_status, StatusCode::OK, "{first_body}");
    let (second_status, second_body) = register(&internal, Some(TOKEN), manifest).await;
    assert_eq!(second_status, StatusCode::OK, "{second_body}");

    let row_count: i64 =
        sqlx::query_scalar("select count(*) from plugin_manifest where package = $1")
            .bind(&package)
            .fetch_one(&pool)
            .await
            .expect("the count query succeeds");
    assert_eq!(row_count, 2, "resending the same manifest must not duplicate its rows");
}

async fn reregistering_with_a_changed_schema_updates_the_existing_row_in_place() {
    let (_router, pool) = common::router_and_pool().await;
    let package = format!("test-update-{}", common::unique_suffix());
    let first = json!({"plugins": [plugin(
        &package,
        json!([{ "kind": "directory.example", "config_schema": { "version": 1 } }]),
        json!([]),
    )]});
    let second = json!({"plugins": [plugin(
        &package,
        json!([{ "kind": "directory.example", "config_schema": { "version": 2 } }]),
        json!([]),
    )]});

    let internal = common::internal_router(pool.clone(), TOKEN);
    let (first_status, first_body) = register(&internal, Some(TOKEN), first).await;
    assert_eq!(first_status, StatusCode::OK, "{first_body}");
    let (second_status, second_body) = register(&internal, Some(TOKEN), second).await;
    assert_eq!(second_status, StatusCode::OK, "{second_body}");

    let stored_schema: serde_json::Value = sqlx::query_scalar(
        "select config_schema from plugin_manifest where package = $1 and kind = 'provider' and name = 'directory.example'",
    )
    .bind(&package)
    .fetch_one(&pool)
    .await
    .expect("the provider row exists");
    assert_eq!(stored_schema["version"], 2, "the second call must overwrite, not add a row");

    let row_count: i64 =
        sqlx::query_scalar("select count(*) from plugin_manifest where package = $1")
            .bind(&package)
            .fetch_one(&pool)
            .await
            .expect("the count query succeeds");
    assert_eq!(row_count, 1);
}

async fn an_empty_plugin_list_is_accepted_and_registers_nothing() {
    let (_router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let template_name = format!("manifest-survivor-{}", common::unique_suffix());
    let template_id: sqlx::types::Uuid =
        sqlx::query_scalar("insert into template (name,body,published,execution_manifest) values ($1,$2,true,$3) returning id")
            .bind(&template_name)
            .bind(common::minimal_graph())
            .bind(common::empty_execution_manifest())
            .fetch_one(&pool)
            .await
            .expect("template created");
    let (seed_status, _) = register(
        &internal,
        Some(TOKEN),
        json!({"plugins": [plugin("empty-snapshot-fixture", json!([]), json!([action("old")]))]}),
    )
    .await;
    assert_eq!(seed_status, StatusCode::OK);

    let (status, body) = register(&internal, Some(TOKEN), json!({ "plugins": [] })).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["providers"], 0);
    assert_eq!(body["actions"], 0);
    assert_eq!(catalog_count(&pool).await, 0, "an empty full snapshot clears the entire catalog");
    let definitions: i64 =
        sqlx::query_scalar("select count(*) from template where id = $1 and published = true")
            .bind(template_id)
            .fetch_one(&pool)
            .await
            .expect("published template still readable");
    assert_eq!(definitions, 1, "manifest reconciliation must not remove templates");
}

fn action(name: &str) -> serde_json::Value {
    json!({"name": name, "inputs_schema": {"type": "object"},
        "outputs_schema": {"type": "object"}, "form_check": false, "undo": null, "example_output": null})
}

#[tokio::test]
async fn registration_requires_explicit_action_capability() {
    let (_, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let mut obsolete = action("capability-required");
    obsolete.as_object_mut().unwrap().remove("form_check");
    let (status, _) = register(
        &internal,
        Some(TOKEN),
        json!({"plugins":[plugin("explicit-capability",json!([]),json!([obsolete]))]}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let rows: i64 = sqlx::query_scalar(
        "select count(*) from plugin_manifest where package='explicit-capability'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rows, 0);
}

async fn catalog_count(pool: &sqlx::PgPool) -> i64 {
    sqlx::query_scalar("select count(*) from plugin_manifest")
        .fetch_one(pool)
        .await
        .expect("catalog count")
}

async fn next_snapshot_removes_absent_rows_and_packages_but_retains_present_rows() {
    let (_router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (status, _) = register(
        &internal,
        Some(TOKEN),
        json!({"plugins": [
            plugin("remaining",
                json!([{ "kind": "directory.example", "config_schema": { "v": 1 } }]),
                json!([action("keep"), action("remove")])),
            plugin("vanishing",
                json!([{ "kind": "mail.example", "config_schema": {} }]),
                json!([action("mail.remove")])),
        ]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let kept_id: sqlx::types::Uuid = sqlx::query_scalar(
        "select id from plugin_manifest where package = 'remaining' and kind = 'action' and name = 'keep'"
    ).fetch_one(&pool).await.expect("kept action");

    let (status, body) = register(
        &internal,
        Some(TOKEN),
        json!({"plugins": [
            plugin("remaining",
                json!([{ "kind": "directory.example", "config_schema": { "v": 2 } }]),
                json!([action("keep")])),
        ]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["actions"], 1);
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "select package, kind, name from plugin_manifest order by package, kind, name",
    )
    .fetch_all(&pool)
    .await
    .expect("catalog rows");
    assert_eq!(
        rows,
        vec![
            ("remaining".into(), "action".into(), "keep".into()),
            ("remaining".into(), "provider".into(), "directory.example".into()),
        ]
    );
    let id: sqlx::types::Uuid = sqlx::query_scalar(
        "select id from plugin_manifest where package = 'remaining' and kind = 'action' and name = 'keep'"
    ).fetch_one(&pool).await.expect("retained action");
    assert_eq!(id, kept_id, "the retained action is updated in place");
    let schema: serde_json::Value = sqlx::query_scalar(
        "select config_schema from plugin_manifest where package = 'remaining' and kind = 'provider' and name = 'directory.example'"
    ).fetch_one(&pool).await.expect("retained provider");
    assert_eq!(schema, json!({"v": 2}));
}

async fn invalid_snapshots_cannot_change_the_catalog() {
    let (_router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (status, _) = register(
        &internal,
        Some(TOKEN),
        json!({"plugins": [plugin("original", json!([]), json!([action("keep")]))]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let bad_bodies = [
        // `plugins` missing or null.
        json!({}),
        json!({"plugins": null}),
        // Missing content_digest entirely (serde rejects before validation).
        json!({"plugins": [{"package": "p", "providers": [], "actions": []}]}),
        // Digest syntax: wrong length, uppercase hex, missing prefix, non-hex,
        // leading space, empty.
        json!({"plugins": [{"package": "p", "content_digest": "sha256:abc", "providers": [], "actions": []}]}),
        json!({"plugins": [{"package": "p", "content_digest": DIGEST_UPPER, "providers": [], "actions": []}]}),
        json!({"plugins": [{"package": "p", "content_digest":
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "providers": [], "actions": []}]}),
        json!({"plugins": [{"package": "p", "content_digest":
            "sha256:000000000000000000000000000000000000000000000000000000000000000g",
            "providers": [], "actions": []}]}),
        json!({"plugins": [{"package": "p", "content_digest": format!(" {DIGEST}"), "providers": [], "actions": []}]}),
        json!({"plugins": [{"package": "p", "content_digest": "", "providers": [], "actions": []}]}),
        // Distribution version metadata: empty, control character, over 128.
        json!({"plugins": [{"package": "p", "content_digest": DIGEST, "distribution_version": "",
            "providers": [], "actions": []}]}),
        json!({"plugins": [{"package": "p", "content_digest": DIGEST, "distribution_version": "1.0\u{7}",
            "providers": [], "actions": []}]}),
        json!({"plugins": [{"package": "p", "content_digest": DIGEST, "distribution_version": "9".repeat(129),
            "providers": [], "actions": []}]}),
        // Structural rules.
        json!({"plugins": [{"package": " ", "content_digest": DIGEST, "providers": [], "actions": []}]}),
        json!({"plugins": [plugin("p", json!([]), json!([action(" ")]))]}),
        json!({"plugins": [plugin("p",
            json!([{"kind": "", "config_schema": {}}]), json!([]))]}),
        json!({"plugins": [plugin("p",
            json!([{"kind": "x".repeat(129), "config_schema": {}}]), json!([]))]}),
        json!({"plugins": [plugin("p",
            json!([{"kind": "bad\nprovider", "config_schema": {}}]), json!([]))]}),
        // Repeated package in one request, even with distinct actions.
        json!({"plugins": [
            plugin("p", json!([]), json!([action("a")])),
            plugin("p", json!([]), json!([action("b")])),
        ]}),
        // Duplicate within one package.
        json!({"plugins": [plugin("p", json!([]), json!([action("same"), action("same")]))]}),
        json!({"plugins": [plugin("p",
            json!([{"kind": "same", "config_schema": {}}, {"kind": "same", "config_schema": {}}]),
            json!([]))]}),
        // Same action name across two packages must reject, not shadow.
        json!({"plugins": [
            plugin("p1", json!([]), json!([action("cross")])),
            plugin("p2", json!([]), json!([action("cross")])),
        ]}),
        // Same provider kind across two packages must reject, not shadow.
        json!({"plugins": [
            plugin("p1", json!([{"kind": "cross.kind", "config_schema": {}}]), json!([])),
            plugin("p2", json!([{"kind": "cross.kind", "config_schema": {}}]), json!([])),
        ]}),
        // Missing structural fields.
        json!({"plugins": [{"package": "p", "content_digest": DIGEST, "actions": [action("a")]}]}),
        json!({"plugins": [{"package": "p", "content_digest": DIGEST, "providers": []}]}),
    ];

    for body in bad_bodies {
        let (status, _) = register(&internal, Some(TOKEN), body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(catalog_count(&pool).await, 1, "invalid input must not wipe or add rows");
        let name: String = sqlx::query_scalar("select name from plugin_manifest")
            .fetch_one(&pool)
            .await
            .expect("original row survived");
        assert_eq!(name, "keep");
    }

    // A whole-batch rejection: one valid item plus one malformed item leaves
    // the previous snapshot exactly intact (no partial upsert, no stale delete).
    let (status, _) = register(
        &internal,
        Some(TOKEN),
        json!({"plugins": [
            plugin("would-have-been-valid", json!([]), json!([action("would.land")])),
            json!({"package": "malformed", "content_digest": DIGEST_UPPER, "providers": [], "actions": []}),
        ]}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(catalog_count(&pool).await, 1, "a malformed item must abort the whole batch");
}

async fn overlapping_full_snapshots_never_leave_a_union() {
    let (_router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let a = register(
        &internal,
        Some(TOKEN),
        json!({"plugins": [plugin("a", json!([]), json!([action("one")]))]}),
    );
    let b = register(
        &internal,
        Some(TOKEN),
        json!({"plugins": [plugin("b", json!([]), json!([action("two")]))]}),
    );
    let ((a_status, _), (b_status, _)) = tokio::join!(a, b);
    assert_eq!(a_status, StatusCode::OK);
    assert_eq!(b_status, StatusCode::OK);
    assert_eq!(catalog_count(&pool).await, 1);
}

async fn removing_action_or_provider_revokes_source_creation_without_deleting_source() {
    let (public, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&public, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let source_name = format!("manifest-source-{}", common::unique_suffix());
    common::insert_source_with_config(&pool, &source_name, json!({"allow_writes": true})).await;

    let provider = json!({"kind": "directory.ldap", "config_schema": {"type": "object"}});
    let other = plugin(
        "unrelated",
        json!([{ "kind": "mail.example", "config_schema": {"type": "object"} }]),
        json!([]),
    );
    for (providers, actions, can_create) in [
        (vec![provider.clone()], vec![action("directory.create_user")], true),
        (vec![provider.clone()], vec![], false),
        (vec![], vec![action("directory.create_user")], false),
    ] {
        let (status, body) = register(
            &internal,
            Some(TOKEN),
            json!({"plugins": [
                plugin("test-source-fixture",
                    serde_json::Value::Array(providers),
                    serde_json::Value::Array(actions)),
                other.clone(),
            ]}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, detail) = common::request(
            &public,
            "GET",
            &format!("/api/sources/{source_name}"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        assert_eq!(detail["can_create_person"], can_create, "{detail}");
        let other_count: i64 =
            sqlx::query_scalar("select count(*) from plugin_manifest where package = 'unrelated'")
                .fetch_one(&pool)
                .await
                .expect("other package remains");
        assert_eq!(other_count, 1);
    }
}

async fn rejected_json_does_not_change_the_catalog() {
    let (_router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (status, body) = register(
        &internal,
        Some(TOKEN),
        json!({"plugins": [plugin("rejection-fixture", json!([]), json!([action("keep")]))]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    for (content_type, body, expected) in [
        (None, Body::from(r#"{"plugins":[]}"#), StatusCode::UNSUPPORTED_MEDIA_TYPE),
        (
            Some("application/json"),
            Body::from(vec![b' '; 2 * 1024 * 1024 + 1]),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
    ] {
        let mut request = Request::builder()
            .method("POST")
            .uri("/internal/plugins/manifest")
            .header("authorization", format!("Bearer {TOKEN}"));
        if let Some(content_type) = content_type {
            request = request.header("content-type", content_type);
        }
        let response = internal
            .clone()
            .oneshot(request.body(body).expect("valid request"))
            .await
            .expect("router is infallible");
        assert_eq!(response.status(), expected);
        assert_eq!(catalog_count(&pool).await, 1, "rejection must not mutate the catalog");
    }
}

async fn assert_form_check_declaration(
    router: &axum::Router,
    cookie: &str,
    package: &str,
    expected: bool,
) {
    assert_eq!(
        find_action(router, cookie, "directory.create_user", package).await["form_check"],
        expected
    );
}

async fn form_check_declaration_is_explicit_replaced_and_validated() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let package = format!("test-check-{}", common::unique_suffix());
    let internal = common::internal_router(pool.clone(), TOKEN);
    let mut snapshot = directory_manifest(&package);
    let action = &mut snapshot["plugins"][0]["actions"][0];
    action["undo"] = serde_json::Value::Null;
    action["form_check"] = json!(true);
    let (status, body) = register(&internal, Some(TOKEN), snapshot.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_form_check_declaration(&router, &admin, &package, true).await;

    for declaration in [json!("true"), json!(1), serde_json::Value::Null] {
        snapshot["plugins"][0]["actions"][0]["form_check"] = declaration;
        let (status, body) = register(&internal, Some(TOKEN), snapshot.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_form_check_declaration(&router, &admin, &package, true).await;
    }
    snapshot["plugins"][0]["actions"][0]["form_check"] = json!(true);
    snapshot["plugins"][0]["actions"][0]["undo"] = json!("directory.delete_user");
    let (status, body) = register(&internal, Some(TOKEN), snapshot.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    snapshot["plugins"][0]["actions"][0]["undo"] = serde_json::Value::Null;
    snapshot["plugins"][0]["actions"][0]["form_check"] = json!(false);
    let (status, body) = register(&internal, Some(TOKEN), snapshot).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_form_check_declaration(&router, &admin, &package, false).await;
}

// Full-snapshot requests delete rows belonging to every package, including
// other tests' fixtures. Libtest runs cases in this binary concurrently, so
// exercise all catalog scenarios in one case, in order; the join! inside the
// overlapping-requests scenario still tests real concurrent API requests.
#[tokio::test]
async fn full_snapshot_scenarios_do_not_clobber_each_other() {
    post_without_a_token_is_unauthorized().await;
    post_with_the_correct_token_upserts_a_provider_and_an_action().await;
    a_null_distribution_version_round_trips().await;
    resending_the_same_manifest_does_not_create_duplicates().await;
    reregistering_with_a_changed_schema_updates_the_existing_row_in_place().await;
    an_empty_plugin_list_is_accepted_and_registers_nothing().await;
    next_snapshot_removes_absent_rows_and_packages_but_retains_present_rows().await;
    invalid_snapshots_cannot_change_the_catalog().await;
    overlapping_full_snapshots_never_leave_a_union().await;
    removing_action_or_provider_revokes_source_creation_without_deleting_source().await;
    rejected_json_does_not_change_the_catalog().await;
    form_check_declaration_is_explicit_replaced_and_validated().await;
}

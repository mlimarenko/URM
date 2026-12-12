//! URM-236: the nonsecret install configuration is typed at
//! `GET`/`PUT /api/settings/install-vars` and every accepted request freezes it
//! into `template_run_request.install_vars` — run start, dry run, preflight and
//! a fired schedule — so a later settings change never reaches an accepted run
//! and the worker never reads live configuration.
//!
//! The test database is shared and never cleaned, so every test that writes the
//! singleton configuration restores the empty seeded set before it finishes.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::PgPool;

mod common;

const INTERNAL_TOKEN: &str = "install-vars-internal-token-0123456789abcdef";

fn install_schema() -> Value {
    json!({
        "type": "object",
        "title": "Install configuration",
        "properties": {
            "domain": { "type": "string", "title": "Domain", "minLength": 3 },
            "base_dn": {
                "type": "string", "title": "Base DN", "default": "dc=example,dc=org"
            },
            "search_bases": {
                "type": "array", "title": "Search bases",
                "items": { "type": "string" }, "uniqueItems": true
            }
        },
        "required": ["domain"],
        "additionalProperties": false
    })
}

fn install_values(domain: &str) -> Value {
    json!({ "domain": domain, "search_bases": ["ou=people", "ou=groups"] })
}

fn empty_schema() -> Value {
    json!({
        "type": "object", "title": "Install configuration",
        "properties": {}, "required": [], "additionalProperties": false
    })
}

async fn put_install_vars(
    router: &Router,
    cookie: &str,
    schema: Value,
    values: Value,
) -> (StatusCode, Value) {
    common::request(
        router,
        "PUT",
        "/api/settings/install-vars",
        Some(cookie),
        Some(json!({ "schema": schema, "values": values })),
    )
    .await
}

/// Restores the empty seeded set, so a later binary never inherits this one's
/// configuration.
async fn restore_empty(router: &Router, cookie: &str) {
    let (status, body) = put_install_vars(router, cookie, empty_schema(), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// A one-action graph (the shape `tests/template_runs.rs` publishes), so the
/// save and publish gates see an action the registered catalog carries.
fn one_action_graph() -> Value {
    json!({
        "schema_version": 1,
        "start": "lookup",
        "nodes": [{ "id": "lookup", "type": "action", "action": "directory.find_user", "inputs": {} }],
        "edges": [{ "from": "lookup", "to": null }],
    })
}

async fn create_published_template(router: &Router, pool: &PgPool, cookie: &str, name: &str) {
    common::register_action(pool, "install-vars-test-fixture", "directory.find_user", json!({}))
        .await;
    let mut body = one_action_graph();
    body.as_object_mut()
        .expect("a graph body is an object")
        .insert("launch_form".to_owned(), common::empty_launch_form());
    let (status, created) = common::request(
        router,
        "POST",
        "/api/templates",
        Some(cookie),
        Some(json!({ "name": name, "body": body })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let (status, published) = common::request(
        router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(cookie),
        Some(json!({ "expected_revision": created["revision"] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published}");
}

fn request_id(value: &Value) -> sqlx::types::Uuid {
    value.as_str().expect("the request id is a string").parse().expect("the request id is a UUID")
}

async fn frozen_install_vars(pool: &PgPool, id: sqlx::types::Uuid) -> Value {
    let text: String =
        sqlx::query_scalar("select install_vars::text from template_run_request where id = $1")
            .bind(id)
            .fetch_one(pool)
            .await
            .expect("the accepted request exists");
    serde_json::from_str(&text).expect("install_vars is JSON")
}

#[tokio::test]
async fn install_configuration_is_guarded_typed_and_audited() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let valid_body = json!({ "schema": install_schema(), "values": install_values("example.org") });

    assert_eq!(
        common::request(&router, "GET", "/api/settings/install-vars", None, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        common::request(&router, "GET", "/api/settings/install-vars", Some(&auditor), None).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        common::request(
            &router,
            "PUT",
            "/api/settings/install-vars",
            None,
            Some(valid_body.clone())
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        common::request(
            &router,
            "PUT",
            "/api/settings/install-vars",
            Some(&auditor),
            Some(valid_body)
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );

    let (status, saved) =
        put_install_vars(&router, &admin, install_schema(), install_values("example.org")).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(
        saved["values"]["base_dn"], "dc=example,dc=org",
        "PUT returns the resolved set a run will freeze"
    );
    assert_eq!(
        common::request(&router, "GET", "/api/settings/install-vars", Some(&admin), None).await,
        (StatusCode::OK, saved.clone())
    );
    assert!(common::audit_event_exists(&pool, "settings.install_vars.set", "install_vars").await);

    let secret_property = json!({
        "type": "object", "title": "Install configuration",
        "properties": { "value": { "type": "string", "title": "Value", "writeOnly": true } },
        "required": [], "additionalProperties": false
    });
    let password_property = json!({
        "type": "object", "title": "Install configuration",
        "properties": { "value": { "type": "string", "title": "Value", "format": "password" } },
        "required": [], "additionalProperties": false
    });
    let source_property = json!({
        "type": "object", "title": "Install configuration",
        "properties": {
            "value": { "type": "string", "title": "Value", "x-urm-source-kind": "directory" }
        },
        "required": [], "additionalProperties": false
    });
    let invalid: Vec<(Value, Value)> = vec![
        (install_schema(), json!({ "domain": "example.org", "undeclared": "x" })),
        (install_schema(), json!({ "domain": "example.org", "search_bases": ["ou=people", 7] })),
        (install_schema(), json!({ "search_bases": ["ou=people"] })),
        (
            install_schema(),
            json!({ "domain": "example.org", "base_dn": "secret://kept-elsewhere" }),
        ),
        (secret_property, json!({ "value": "plaintext" })),
        (password_property, json!({ "value": "plaintext" })),
        (source_property, json!({ "value": "directory" })),
        (json!({ "type": "object", "title": "Wrong", "properties": {} }), json!({})),
    ];
    for (schema, values) in invalid {
        let (status, body) = put_install_vars(&router, &admin, schema, values).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    assert_eq!(
        common::request(&router, "GET", "/api/settings/install-vars", Some(&admin), None).await,
        (StatusCode::OK, saved),
        "a refused write never changes the stored configuration"
    );

    restore_empty(&router, &admin).await;
}

#[tokio::test]
async fn accepted_requests_freeze_the_install_configuration_and_never_follow_a_later_change() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("install-vars-{}", common::unique_suffix());
    create_published_template(&router, &pool, &admin, &name).await;
    let (status, saved) =
        put_install_vars(&router, &admin, install_schema(), install_values("first.example")).await;
    assert_eq!(status, StatusCode::OK, "{saved}");

    let (status, preflight) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/preflight"),
        Some(&admin),
        Some(json!({ "expected_revision": 2 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preflight}");
    assert_eq!(preflight["valid"], true, "{preflight}");

    let (status, accepted) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/run"),
        Some(&admin),
        Some(json!({ "expected_revision": 2 })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let first_request = request_id(&accepted["id"]);
    let first = frozen_install_vars(&pool, first_request).await;
    assert_eq!(first["domain"], "first.example");
    assert_eq!(first["base_dn"], "dc=example,dc=org", "declared defaults are frozen");
    assert_eq!(first["search_bases"], json!(["ou=people", "ou=groups"]));

    let (status, detail) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/dry-run"),
        Some(&admin),
        Some(json!({ "expected_revision": 2 })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{detail}");
    let dry_request: sqlx::types::Uuid =
        sqlx::query_scalar("select template_run_request_id from run where id = $1")
            .bind(request_id(&detail["run"]["id"]))
            .fetch_one(&pool)
            .await
            .expect("the dry run links its request");
    assert_eq!(
        frozen_install_vars(&pool, dry_request).await["domain"],
        "first.example",
        "a dry run freezes the same configuration"
    );

    let (status, saved) =
        put_install_vars(&router, &admin, install_schema(), install_values("second.example")).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(
        frozen_install_vars(&pool, first_request).await,
        first,
        "an accepted request keeps its frozen snapshot"
    );

    let (status, accepted) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/run"),
        Some(&admin),
        Some(json!({ "expected_revision": 2 })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    assert_eq!(
        frozen_install_vars(&pool, request_id(&accepted["id"])).await["domain"],
        "second.example",
        "a new request freezes the configuration current at acceptance"
    );

    restore_empty(&router, &admin).await;
}

#[tokio::test]
async fn a_fired_schedule_freezes_the_configuration_at_fire_time() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let name = format!("install-vars-schedule-{}", common::unique_suffix());
    create_published_template(&router, &pool, &admin, &name).await;
    let (status, saved) =
        put_install_vars(&router, &admin, install_schema(), install_values("at-creation.example"))
            .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (status, schedule) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/schedules"),
        Some(&admin),
        Some(json!({ "every_seconds": 3600, "expected_revision": 2 })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{schedule}");
    let schedule_id = schedule["id"].as_str().expect("schedule id").to_owned();

    // A fire is a new accepted run: it freezes the configuration current at the
    // fire, not the one the schedule had when it was created.
    let (status, saved) =
        put_install_vars(&router, &admin, install_schema(), install_values("at-fire.example"))
            .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (status, fired) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/template-schedules/{schedule_id}/request"),
        Some(INTERNAL_TOKEN),
        json!({ "fire_key": format!("fire-{}", common::unique_suffix()) }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{fired}");
    assert_eq!(
        frozen_install_vars(&pool, request_id(&fired["id"])).await["domain"],
        "at-fire.example"
    );

    restore_empty(&router, &admin).await;
}

#[tokio::test]
async fn a_frozen_install_snapshot_is_immutable_after_acceptance() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("install-vars-frozen-{}", common::unique_suffix());
    create_published_template(&router, &pool, &admin, &name).await;
    let (status, saved) =
        put_install_vars(&router, &admin, install_schema(), install_values("frozen.example")).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (status, accepted) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/run"),
        Some(&admin),
        Some(json!({ "expected_revision": 2 })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let request = request_id(&accepted["id"]);

    // The identity fence names the snapshot column, so a post-acceptance edit is
    // refused exactly like an edit of the form variables.
    let error = sqlx::query(
        "update template_run_request set install_vars = '{\"domain\":\"edited\"}'::jsonb \
         where id = $1",
    )
    .bind(request)
    .execute(&pool)
    .await
    .expect_err("the frozen install snapshot is immutable");
    assert_eq!(
        error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some("UR160")
    );

    // The rest of the fence keeps its previous guards: a column outside the
    // identity row stays writable.
    sqlx::query("update template_run_request set error = 'operator note' where id = $1")
        .bind(request)
        .execute(&pool)
        .await
        .expect("a non-identity column stays writable");
    assert_eq!(frozen_install_vars(&pool, request).await["domain"], "frozen.example");

    restore_empty(&router, &admin).await;
}

#[tokio::test]
async fn a_request_written_without_the_new_column_carries_the_empty_snapshot() {
    let (router, pool) = common::router_and_pool().await;
    let (_, principal) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let name = format!("install-vars-legacy-{}", common::unique_suffix());
    let body = common::minimal_graph();
    let manifest = common::empty_execution_manifest();
    let template: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into template(name,body,published,execution_manifest) values($1,$2,true,$3) \
         returning id",
    )
    .bind(&name)
    .bind(&body)
    .bind(&manifest)
    .fetch_one(&pool)
    .await
    .expect("a published template row");
    let request: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into template_run_request \
         (template_id,template_name,template_revision,body,execution_manifest,requested_by_principal_id) \
         values($1,$2,1,$3,$4,$5) returning id",
    )
    .bind(template)
    .bind(&name)
    .bind(&body)
    .bind(&manifest)
    .bind(principal)
    .fetch_one(&pool)
    .await
    .expect("a request written before install_vars existed");
    assert_eq!(
        frozen_install_vars(&pool, request).await,
        json!({}),
        "the column default keeps an old request's previous behaviour explicit"
    );
}

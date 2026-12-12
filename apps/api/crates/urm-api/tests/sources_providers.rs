//! Regression coverage for provider discovery and provider-backed source writes.

use std::time::Duration;

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header::CONTENT_TYPE},
};
use http_body_util::BodyExt as _;
use serde_json::json;
use sqlx::{PgPool, Row as _};
use tower::ServiceExt as _;

mod common;

async fn request_raw(
    router: &Router,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, String) {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(cookie) = cookie {
        builder = builder.header(axum::http::header::COOKIE, cookie);
    }
    let body = if let Some(body) = body {
        builder = builder.header(CONTENT_TYPE, "application/json");
        Body::from(serde_json::to_vec(&body).expect("test JSON serializes"))
    } else {
        Body::empty()
    };
    let response = router
        .clone()
        .oneshot(builder.body(body).expect("test request is well formed"))
        .await
        .expect("router is infallible");
    let status = response.status();
    let bytes = response.into_body().collect().await.expect("response is readable").to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn source_state(pool: &PgPool, name: &str) -> (serde_json::Value, time::OffsetDateTime) {
    let row = sqlx::query("select config, updated_at from source where name = $1")
        .bind(name)
        .fetch_one(pool)
        .await
        .expect("source exists");
    (row.get("config"), row.get("updated_at"))
}

async fn register_duplicate_provider(pool: &PgPool, kind: &str) {
    sqlx::query(
        "insert into plugin_manifest (package, kind, name, config_schema, content_digest) values ($1, 'provider', $2, '{}'::jsonb, $3)",
    )
    .bind(format!("duplicate-package-{}", common::unique_suffix()))
    .bind(kind)
    .bind(common::TEST_CONTENT_DIGEST)
    .execute(pool)
    .await
    .expect("duplicate provider manifest is registered");
}

#[tokio::test]
async fn providers_route_lists_only_provider_summaries_for_sources_managers() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-operator").await;
    let kind = format!("test.provider.{}", common::unique_suffix());
    common::register_provider(&pool, &kind, json!({ "type": "object" })).await;

    let (status, body) =
        common::request(&router, "GET", "/api/providers", Some(&cookie), None).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.as_array().is_some_and(|providers| providers.iter().any(|provider| {
        provider["kind"] == kind
            && provider["package"].is_string()
            && provider["config_schema"] == json!({ "type": "object" })
            && provider["content_digest"] == common::TEST_CONTENT_DIGEST
            && provider["distribution_version"].is_null()
            && provider["resources"].is_null()
            && provider.as_object().is_some_and(|fields| fields.len() == 6)
    })));
}

#[tokio::test]
async fn providers_route_requires_sources_manage_and_excludes_action_manifests() {
    let (router, pool) = common::router_and_pool().await;
    let kind = format!("test.provider.{}", common::unique_suffix());
    common::register_provider(&pool, &kind, json!({ "type": "object" })).await;
    let action_kind = format!("action-{}", common::unique_suffix());
    sqlx::query(
        "insert into plugin_manifest (package, kind, name, config_schema, content_digest) values ($1, 'action', $2, '{}'::jsonb, $3)",
    )
    .bind(format!("action-package-{}", common::unique_suffix()))
    .bind(&action_kind)
    .bind(common::TEST_CONTENT_DIGEST)
    .execute(&pool)
    .await
    .expect("action manifest is registered");

    let (status, _) = common::request(&router, "GET", "/api/providers", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let (status, _) = common::request(&router, "GET", "/api/providers", Some(&auditor), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let operator = common::authenticated_cookie(&router, &pool, "urm-operator").await;
    let (status, body) =
        common::request(&router, "GET", "/api/providers", Some(&operator), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.as_array().is_some_and(|providers| {
        providers.iter().all(|provider| provider["kind"] != action_kind)
    }));
}

#[tokio::test]
async fn post_rejects_unknown_and_ambiguous_provider_kinds_without_writes() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-operator").await;
    let unknown_name = format!("source-{}", common::unique_suffix());
    let (status, body) = common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({ "name": unknown_name, "kind": "not.registered", "config": {} })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(!common::source_row_exists(&pool, &unknown_name).await);
    assert!(!common::audit_event_exists(&pool, "source.create", &unknown_name).await);

    let kind = format!("test.provider.{}", common::unique_suffix());
    common::register_provider(&pool, &kind, json!({ "type": "object" })).await;
    register_duplicate_provider(&pool, &kind).await;
    let duplicate_name = format!("source-{}", common::unique_suffix());
    let (status, body) = common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({ "name": duplicate_name, "kind": kind, "config": {} })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(!common::source_row_exists(&pool, &duplicate_name).await);
    assert!(!common::audit_event_exists(&pool, "source.create", &duplicate_name).await);
}

#[tokio::test]
async fn null_provider_schema_rejects_create_and_update_without_writes() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-operator").await;
    let kind = format!("test.provider.null.{}", common::unique_suffix());
    sqlx::query(
        "insert into plugin_manifest (package, kind, name, config_schema, content_digest) \
         values ($1, 'provider', $2, null, $3)",
    )
    .bind(format!("null-package-{}", common::unique_suffix()))
    .bind(&kind)
    .bind(common::TEST_CONTENT_DIGEST)
    .execute(&pool)
    .await
    .expect("nullable provider schema is registered");

    let create_name = format!("source-{}", common::unique_suffix());
    let (create_status, create_body) = request_raw(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({ "name": create_name, "kind": kind, "config": {} })),
    )
    .await;

    let update_name = format!("source-{}", common::unique_suffix());
    let (status, body) = common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({ "name": update_name, "kind": "directory.ldap", "config": {} })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let before = source_state(&pool, &update_name).await;
    let (update_status, update_body) = request_raw(
        &router,
        "PUT",
        &format!("/api/sources/{update_name}"),
        Some(&cookie),
        Some(json!({ "name": update_name, "kind": kind, "config": {} })),
    )
    .await;

    let expected = "provider config schema is invalid at /";
    assert_eq!((create_status, create_body.as_str()), (StatusCode::BAD_REQUEST, expected));
    assert_eq!((update_status, update_body.as_str()), (StatusCode::BAD_REQUEST, expected));
    assert!(!common::source_row_exists(&pool, &create_name).await);
    assert!(!common::audit_event_exists(&pool, "source.create", &create_name).await);
    assert_eq!(source_state(&pool, &update_name).await, before);
    assert!(!common::audit_event_exists(&pool, "source.update", &update_name).await);

    register_duplicate_provider(&pool, &kind).await;
    let ambiguous_name = format!("source-{}", common::unique_suffix());
    let (status, body) = request_raw(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({ "name": ambiguous_name, "kind": kind, "config": {} })),
    )
    .await;
    assert_eq!((status, body.as_str()), (StatusCode::BAD_REQUEST, "provider kind is ambiguous"));
    assert!(!common::source_row_exists(&pool, &ambiguous_name).await);
}

#[tokio::test]
async fn invalid_or_unknown_provider_config_is_rejected_without_source_or_audit_mutation() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-operator").await;
    let kind = format!("test.provider.{}", common::unique_suffix());
    common::register_provider(
        &pool,
        &kind,
        json!({
            "type": "object",
            "required": ["host"],
            "properties": { "host": { "type": "string" } },
        }),
    )
    .await;
    let name = format!("source-{}", common::unique_suffix());

    let (status, body) = common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({ "name": name, "kind": kind, "config": {} })),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(!common::source_row_exists(&pool, &name).await);
    assert!(!common::audit_event_exists(&pool, "source.create", &name).await);
}

#[tokio::test]
async fn schema_metadata_finds_nested_local_reference_secret_refs_but_ignores_suffixes() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let kind = format!("test.provider.{}", common::unique_suffix());
    common::register_provider(
        &pool,
        &kind,
        json!({
            "type": "object",
            "$defs": {
                "secret": { "type": "string", "format": "urm-secret-ref" },
                "entry": {
                    "type": "object",
                    "properties": {
                        "credential": { "anyOf": [{ "$ref": "#/$defs/secret" }, { "type": "null" }] },
                        "looks_like_a_ref": { "type": "string" }
                    }
                }
            },
            "properties": { "entries": { "type": "array", "items": { "$ref": "#/$defs/entry" } } }
        }),
    )
    .await;
    let rejected_name = format!("source-{}", common::unique_suffix());
    let config = json!({ "entries": [{ "credential": "missing-secret", "looks_like_a_ref": "also-not-a-secret" }] });

    let (status, body) = common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({ "name": rejected_name, "kind": kind, "config": config })),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(!body.to_string().contains("missing-secret"));

    let accepted_name = format!("source-{}", common::unique_suffix());
    let (status, body) = common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({
            "name": accepted_name,
            "kind": kind,
            "config": { "entries": [{ "credential": null, "looks_like_a_ref": "unknown-but-not-a-secret" }] }
        })),
    )
    .await;

    assert_eq!(status, StatusCode::CREATED, "{body}");
}

#[tokio::test]
async fn schema_formats_apply_through_additional_properties_prefix_items_and_ref_siblings() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let kind = format!("test.provider.{}", common::unique_suffix());
    common::register_provider(
        &pool,
        &kind,
        json!({
            "type": "object",
            "$defs": {
                "secret": { "type": "string", "format": "urm-secret-ref" },
                "two_hop": { "$ref": "#/$defs/secret", "format": "urm-secret-ref" }
            },
            "properties": {
                "tuple": { "type": "array", "prefixItems": [{ "$ref": "#/$defs/secret" }] },
                "two_hop": { "$ref": "#/$defs/two_hop" }
            },
            "additionalProperties": { "$ref": "#/$defs/secret" }
        }),
    )
    .await;
    let name = format!("source-{}", common::unique_suffix());
    let canary = common::leak_canary("schema-format");
    let captured = common::CapturedLogs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let (status, error) = request_raw(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({
            "name": name,
            "kind": kind,
            "config": { "arbitrary": canary, "tuple": [canary], "two_hop": canary }
        })),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert!(!error.contains(&name), "source name leaked into raw error: {error}");
    assert!(!error.contains(&canary), "secret reference leaked into raw error: {error}");
    let logs = captured.as_string();
    assert!(!logs.contains(&name), "source name leaked into logs: {logs}");
    assert!(!logs.contains(&canary), "secret reference leaked into logs: {logs}");
    assert!(!common::source_row_exists(&pool, &name).await);
    assert!(!common::audit_event_exists(&pool, "source.create", &name).await);
}

#[tokio::test]
async fn schema_conditionals_and_local_anchors_validate_only_the_matching_branch() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let kind = format!("test.provider.{}", common::unique_suffix());
    common::register_provider(
        &pool,
        &kind,
        json!({
            "type": "object",
            "$defs": { "anchored_secret": { "$anchor": "secret", "type": "string", "format": "urm-secret-ref" } },
            "oneOf": [
                {
                    "properties": { "mode": { "const": "secret" }, "credential": { "$ref": "#secret" } },
                    "required": ["mode", "credential"]
                },
                {
                    "properties": { "mode": { "const": "plain" }, "credential": { "type": "string" } },
                    "required": ["mode", "credential"]
                }
            ]
        }),
    )
    .await;
    let plain_name = format!("source-{}", common::unique_suffix());
    let (status, body) = common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({ "name": plain_name, "kind": kind, "config": { "mode": "plain", "credential": "not-a-secret" } })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let secret_name = format!("source-{}", common::unique_suffix());
    let (status, body) = common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({ "name": secret_name, "kind": kind, "config": { "mode": "secret", "credential": "missing-secret" } })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(!common::source_row_exists(&pool, &secret_name).await);
}

#[tokio::test]
async fn schema_literals_that_resemble_references_are_not_secret_references() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-operator").await;
    let kind = format!("test.provider.{}", common::unique_suffix());
    common::register_provider(
        &pool,
        &kind,
        json!({
            "type": "object",
            "properties": {
                "defaulted": { "type": "string", "default": { "$ref": "https://invalid.example/schema" } },
                "enumerated": { "enum": [{ "$ref": "https://invalid.example/schema" }] },
                "constant": { "const": { "$ref": "https://invalid.example/schema" } }
            }
        }),
    )
    .await;
    let name = format!("source-{}", common::unique_suffix());
    let literal = json!({ "$ref": "https://invalid.example/schema" });

    let (status, body) = common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({ "name": name, "kind": kind, "config": { "enumerated": literal, "constant": literal } })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

#[tokio::test]
async fn external_schema_references_are_rejected_without_attempting_to_fetch_them() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-operator").await;
    let kind = format!("test.provider.{}", common::unique_suffix());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("test listener binds");
    let external_uri =
        format!("http://{}/schema.json", listener.local_addr().expect("listener address"));
    common::register_provider(
        &pool,
        &kind,
        json!({ "type": "object", "properties": { "credential": { "$ref": external_uri } } }),
    )
    .await;
    let name = format!("source-{}", common::unique_suffix());
    let (status, error) = request_raw(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({ "name": name, "kind": kind, "config": { "credential": "anything" } })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept()).await.is_err(),
        "the schema validator attempted to connect to an external reference"
    );
    assert!(!common::source_row_exists(&pool, &name).await);
    assert!(!common::audit_event_exists(&pool, "source.create", &name).await);
}

#[tokio::test]
async fn deleting_a_primary_person_source_returns_conflict() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let kind = format!("test.provider.{}", common::unique_suffix());
    common::register_provider(&pool, &kind, json!({ "type": "object" })).await;
    let name = format!("source-{}", common::unique_suffix());
    let (status, body) = common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({ "name": name, "kind": kind })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let source_id: sqlx::types::Uuid = sqlx::query_scalar("select id from source where name = $1")
        .bind(&name)
        .fetch_one(&pool)
        .await
        .expect("source exists");
    sqlx::query("insert into person (primary_source_id, display_name) values ($1, $2)")
        .bind(source_id)
        .bind("Regression person")
        .execute(&pool)
        .await
        .expect("person is linked to source");

    let (status, body) =
        common::request(&router, "DELETE", &format!("/api/sources/{name}"), Some(&cookie), None)
            .await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        common::source_row_exists(&pool, &name).await,
        "conflicted DELETE must retain the source"
    );
    assert!(!common::audit_event_exists(&pool, "source.delete", &name).await);
}

#[tokio::test]
async fn invalid_put_leaves_config_timestamp_and_audit_unchanged() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-operator").await;
    let kind = format!("test.provider.{}", common::unique_suffix());
    common::register_provider(
        &pool,
        &kind,
        json!({
            "type": "object",
            "required": ["host"],
            "properties": { "host": { "type": "string" } }
        }),
    )
    .await;
    let name = format!("source-{}", common::unique_suffix());
    let initial_config = json!({ "host": "before.example" });
    let (status, body) = common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({ "name": name, "kind": kind, "config": initial_config })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let before = source_state(&pool, &name).await;

    let (status, body) = common::request(
        &router,
        "PUT",
        &format!("/api/sources/{name}"),
        Some(&cookie),
        Some(json!({ "name": name, "kind": kind, "config": {} })),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(source_state(&pool, &name).await, before);
    assert!(!common::audit_event_exists(&pool, "source.update", &name).await);
}

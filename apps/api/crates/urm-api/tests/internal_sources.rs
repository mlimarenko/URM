//! Integration tests for `GET /internal/sources` — the
//! bearer-token-guarded list the worker reconciles its sync schedules
//! against. Same guard as `tests/internal_secrets.rs`; the interesting part
//! is the shape: `id` must be the same uuid `POST /internal/sync/people`
//! accepts as `source_id`, and `config` must come back exactly as stored.

use axum::http::StatusCode;
use serde_json::json;

mod common;

const TOKEN: &str = "test-internal-worker-token-not-a-real-secret";

#[tokio::test]
async fn get_without_a_token_is_unauthorized() {
    let (_router, pool) = common::router_and_pool().await;

    let internal = common::internal_router(pool, TOKEN);
    let (status, _body) = common::request_with_bearer(&internal, "/internal/sources", None).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn get_lists_every_source_with_its_id_kind_and_stored_config() {
    let (_router, pool) = common::router_and_pool().await;
    let name = format!("test.internal_sources.{}", common::unique_suffix());
    let config = json!({
        "dialect": "openldap",
        "hosts": ["ldap.example.org"],
        "bind_password_ref": "ldap.bind-password",
        "person_match_key": "mail",
    });
    let source_id = common::insert_source_with_config(&pool, &name, config.clone()).await;

    let internal = common::internal_router(pool, TOKEN);
    let (status, body) =
        common::request_with_bearer(&internal, "/internal/sources", Some(TOKEN)).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    let listed = body
        .as_array()
        .expect("the body is a JSON array")
        .iter()
        .find(|item| item["name"] == name)
        .unwrap_or_else(|| panic!("the inserted source {name} is listed: {body}"));
    assert_eq!(listed["id"], source_id.to_string());
    assert_eq!(listed["kind"], "directory.ldap");
    assert_eq!(listed["config"], config);
    assert_eq!(listed["sync_schedule"], serde_json::Value::Null);
}

#[tokio::test]
async fn pending_sync_lists_only_sources_with_a_pending_request() {
    let (_router, pool) = common::router_and_pool().await;
    let pending_name = format!("test.pending.{}", common::unique_suffix());
    let idle_name = format!("test.idle.{}", common::unique_suffix());
    let pending_id = common::insert_source(&pool, &pending_name).await;
    let idle_id = common::insert_source(&pool, &idle_name).await;
    sqlx::query("update source set sync_requested_at = now() where id = $1")
        .bind(pending_id)
        .execute(&pool)
        .await
        .expect("stamping the pending source succeeds");

    let internal = common::internal_router(pool, TOKEN);
    let (status, body) =
        common::request_with_bearer(&internal, "/internal/sources/pending-sync", Some(TOKEN)).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body.as_array().expect("the body is a JSON array");
    let pending = items
        .iter()
        .find(|item| item["id"] == pending_id.to_string())
        .unwrap_or_else(|| panic!("the pending source {pending_name} is listed: {body}"));
    assert_eq!(pending["name"], pending_name);
    assert_eq!(pending["kind"], "directory.ldap");
    assert!(
        pending["sync_requested_at"].as_str().is_some_and(|time| time.ends_with('Z')),
        "sync_requested_at must be RFC3339 UTC text: {pending}"
    );
    assert!(
        !items.iter().any(|item| item["id"] == idle_id.to_string()),
        "a source without a pending request must not be listed: {body}"
    );
}

#[tokio::test]
async fn sync_started_clears_the_flag_and_an_unknown_source_is_not_found() {
    let (_router, pool) = common::router_and_pool().await;
    let name = format!("test.sync-started.{}", common::unique_suffix());
    let source_id = common::insert_source(&pool, &name).await;
    sqlx::query("update source set sync_requested_at = now() where id = $1")
        .bind(source_id)
        .execute(&pool)
        .await
        .expect("stamping the source succeeds");

    let internal = common::internal_router(pool.clone(), TOKEN);
    let (status, _body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/sources/{source_id}/sync-started"),
        Some(TOKEN),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let remaining: Option<time::OffsetDateTime> =
        sqlx::query_scalar("select sync_requested_at from source where id = $1")
            .bind(source_id)
            .fetch_one(&pool)
            .await
            .expect("source is readable");
    assert!(remaining.is_none(), "sync-started must clear the pending flag");

    let unknown = sqlx::types::Uuid::nil();
    let (status, _body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/sources/{unknown}/sync-started"),
        Some(TOKEN),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

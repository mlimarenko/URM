//! Integration tests for `POST /api/sources/{name}/sync` — the
//! `rbac::Guard<SourcesManage>`-guarded on-demand sync request. The first
//! request stamps `sync_requested_at` and returns `202`; a second one while a
//! request is already pending is a `409` and must not move the stamp. An
//! unknown source is a `404`. Session fabrication and `audit_event` scoping
//! follow `tests/sources_crud.rs`'s technique.

use axum::{Router, http::StatusCode};
use serde_json::json;
use sqlx::PgPool;

mod common;

/// Creates an admin-authenticated router/pool and a fresh source of
/// `directory.ldap` under a unique name.
async fn create_admin_source() -> (Router, PgPool, String, String) {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-sync-request-{}", common::unique_suffix());
    let (status, body) = common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({ "name": name, "kind": "directory.ldap" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    (router, pool, cookie, name)
}

/// The stored request stamp, or `None` when the source has none pending.
async fn stored_sync_request(pool: &PgPool, name: &str) -> Option<time::OffsetDateTime> {
    sqlx::query_scalar("select sync_requested_at from source where name = $1")
        .bind(name)
        .fetch_one(pool)
        .await
        .expect("source is readable")
}

#[tokio::test]
async fn post_without_a_session_is_unauthorized() {
    let (router, _pool, _cookie, name) = create_admin_source().await;

    let (status, _body) =
        common::request(&router, "POST", &format!("/api/sources/{name}/sync"), None, None).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn post_without_sources_manage_is_forbidden_and_stamps_nothing() {
    let (router, pool, _cookie, name) = create_admin_source().await;
    // `urm-readonly` carries neither `sources.manage` nor `secrets.manage`.
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;

    let (status, _body) =
        common::request(&router, "POST", &format!("/api/sources/{name}/sync"), Some(&cookie), None)
            .await;

    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        stored_sync_request(&pool, &name).await.is_none(),
        "a forbidden request must not stamp the source"
    );
}

#[tokio::test]
async fn post_for_an_unknown_source_is_not_found() {
    let (router, _pool, cookie, _name) = create_admin_source().await;
    let unknown = format!("test-missing-{}", common::unique_suffix());

    let (status, _body) = common::request(
        &router,
        "POST",
        &format!("/api/sources/{unknown}/sync"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn post_stamps_the_request_then_a_second_attempt_conflicts() {
    let (router, pool, cookie, name) = create_admin_source().await;

    let (status, body) =
        common::request(&router, "POST", &format!("/api/sources/{name}/sync"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let first = body["sync_requested_at"]
        .as_str()
        .unwrap_or_else(|| panic!("the response carries the request time: {body}"))
        .to_owned();

    let stamped = stored_sync_request(&pool, &name).await;
    assert!(stamped.is_some(), "the first request must stamp sync_requested_at");

    // The same request again, while one is pending, is refused and must not
    // move the stamp the worker will drain.
    let (status, _body) =
        common::request(&router, "POST", &format!("/api/sources/{name}/sync"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, body) =
        common::request(&router, "GET", &format!("/api/sources/{name}"), Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["sync_requested_at"], first,
        "a conflicting request must not replace the pending stamp: {body}"
    );
}

#[tokio::test]
async fn post_records_an_audit_event_naming_the_source() {
    let (router, pool, cookie, name) = create_admin_source().await;

    let (status, body) =
        common::request(&router, "POST", &format!("/api/sources/{name}/sync"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    assert!(
        common::audit_event_exists(&pool, "source.sync_requested", &name).await,
        "the request must record a source.sync_requested audit event"
    );
}

#[tokio::test]
async fn list_sources_reports_the_pending_request() {
    let (router, _pool, cookie, name) = create_admin_source().await;

    let (status, _body) =
        common::request(&router, "POST", &format!("/api/sources/{name}/sync"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let (status, body) = common::request(&router, "GET", "/api/sources", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let listed = body
        .as_array()
        .expect("the body is a JSON array")
        .iter()
        .find(|item| item["name"] == name)
        .unwrap_or_else(|| panic!("the source {name} is listed: {body}"));
    assert!(
        listed["sync_requested_at"].as_str().is_some(),
        "the list must expose the pending request: {listed}"
    );
}

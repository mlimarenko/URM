//! Integration tests for `GET /internal/secrets/{name}` — the
//! bearer-token-guarded worker API, entirely separate from `rbac::Guard<P>`
//! and from `tower-sessions`.
//!
//! Every secret here is created through the *public* router's `/api/secrets`,
//! so these tests exercise the real encrypt-then-decrypt round trip
//! — `test_keyring`'s key bytes are shared between the two routers built
//! below (see `common::internal_router`'s doc), not a hand-inserted row.
//!
//! The "never logs the value" case lives in its own binary,
//! `tests/internal_secrets_logging.rs` — same reasoning as
//! `auth_secret_logging.rs`'s header comment: `tracing::subscriber::
//! set_default` is thread-local, but `cargo test` runs a binary's `#[tokio::
//! test]` functions concurrently on separate threads sharing one process's
//! `tracing` max-level hint, so a log-capturing test racing other tests in
//! the same binary is flaky. A dedicated one-test binary sidesteps that.

use axum::http::StatusCode;
use serde_json::json;

mod common;

const TOKEN: &str = "test-internal-worker-token-not-a-real-secret";

async fn create_secret(router: &axum::Router, cookie: &str, name: &str, value: &str) {
    let (status, body) = common::request(
        router,
        "POST",
        "/api/secrets",
        Some(cookie),
        Some(json!({ "name": name, "value": value })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

#[tokio::test]
async fn get_without_a_token_is_unauthorized() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-secret-{}", common::unique_suffix());
    create_secret(&router, &cookie, &name, "value-should-never-be-returned").await;

    let internal = common::internal_router(pool, TOKEN);
    let (status, _body) =
        common::request_with_bearer(&internal, &format!("/internal/secrets/{name}"), None).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn get_with_the_wrong_token_and_an_existing_name_is_unauthorized() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-secret-{}", common::unique_suffix());
    create_secret(&router, &cookie, &name, "value-should-never-be-returned").await;

    let internal = common::internal_router(pool, TOKEN);
    let (status, _body) = common::request_with_bearer(
        &internal,
        &format!("/internal/secrets/{name}"),
        Some("not-the-configured-token"),
    )
    .await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// `InternalGuard` runs before the handler even looks up `name`, so a wrong
/// token must read as `401` regardless of whether the name exists — never
/// `404`, which would let a caller enumerate secret names without the token
/// (the same existence-oracle class a security review
/// flagged on `UnknownSecretRefs`).
#[tokio::test]
async fn get_with_the_wrong_token_and_an_unknown_name_is_still_unauthorized_not_not_found() {
    let (_router, pool) = common::router_and_pool().await;
    let name = format!("test-secret-{}-never-created", common::unique_suffix());

    let internal = common::internal_router(pool, TOKEN);
    let (status, _body) = common::request_with_bearer(
        &internal,
        &format!("/internal/secrets/{name}"),
        Some("not-the-configured-token"),
    )
    .await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn get_with_the_correct_token_and_an_unknown_name_is_not_found() {
    let (_router, pool) = common::router_and_pool().await;
    let name = format!("test-secret-{}-never-created", common::unique_suffix());

    let internal = common::internal_router(pool, TOKEN);
    let (status, _body) =
        common::request_with_bearer(&internal, &format!("/internal/secrets/{name}"), Some(TOKEN))
            .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn get_with_the_correct_token_returns_the_value_that_was_written() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-secret-{}", common::unique_suffix());
    let value = common::leak_canary("internal-secrets");
    create_secret(&router, &cookie, &name, &value).await;

    let internal = common::internal_router(pool, TOKEN);
    let (status, body) =
        common::request_with_bearer(&internal, &format!("/internal/secrets/{name}"), Some(TOKEN))
            .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], name);
    assert_eq!(body["value"], value);
}

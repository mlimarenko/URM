//! In-memory checks of the operational endpoints and SPA fallback exposed by
//! [`urm_api::router`].
//!
//! None of these tests need a reachable Postgres: the pool is built with
//! `connect_lazy` against an address nothing listens on, which is enough to
//! exercise both the success path of `/healthz`/`/version`/static serving
//! (they never touch the pool) and the error path of `/readyz` (the pool
//! fails fast with connection-refused, well inside the readiness timeout).

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use axum::{
    Router,
    body::Body,
    http::{
        HeaderMap, HeaderName, Request, StatusCode,
        header::{CACHE_CONTROL, CONTENT_TYPE, STRICT_TRANSPORT_SECURITY},
    },
};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt as _;

mod common;

/// An address nothing listens on, so the pool fails fast instead of hanging.
const UNREACHABLE_DATABASE_URL: &str = "postgres://urm:urm@127.0.0.1:1/urm";

fn unreachable_pool() -> sqlx::PgPool {
    PgPoolOptions::new()
        .connect_lazy(UNREACHABLE_DATABASE_URL)
        .expect("a syntactically valid postgres url parses without connecting")
}

/// Writes a minimal SPA build (`index.html`, one top-level asset, and one
/// Vite-content-hashed file under `assets/`) to a fresh temp directory and
/// returns it. The `TempDir` guard must outlive the request.
fn spa_fixture() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("a temp dir can be created");
    std::fs::write(dir.path().join("index.html"), "<html>spa-shell</html>")
        .expect("index.html is written");
    std::fs::write(dir.path().join("app.js"), "console.log('urm');").expect("app.js is written");
    std::fs::create_dir(dir.path().join("assets")).expect("assets/ is created");
    std::fs::write(dir.path().join("assets").join("index-abc123.js"), "console.log('hashed');")
        .expect("the hashed asset is written");
    let path = dir.path().to_path_buf();
    (dir, path)
}

fn router_with_spa(static_dir: &Path) -> Router {
    let session_key = tower_sessions::cookie::Key::generate();
    urm_api::router(
        unreachable_pool(),
        static_dir,
        urm_api::auth::AuthState::stub(),
        session_key,
        true,
        Arc::new(common::test_keyring()),
    )
}

async fn request(router: Router, path: &str) -> (StatusCode, String, Vec<u8>) {
    let response = router
        .oneshot(
            Request::builder().uri(path).body(Body::empty()).expect("the request is well formed"),
        )
        .await
        .expect("the router is infallible");

    let status = response.status();
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let body = response.into_body().collect().await.expect("the body is fully buffered").to_bytes();

    (status, content_type, body.to_vec())
}

/// The value of `header` on a `GET path` response, or `None` if absent —
/// the cache-control assertions need the raw header, not the body.
async fn header_value(router: Router, path: &str, header: HeaderName) -> Option<String> {
    let response = router
        .oneshot(
            Request::builder().uri(path).body(Body::empty()).expect("the request is well formed"),
        )
        .await
        .expect("the router is infallible");
    response
        .headers()
        .get(header)
        .map(|value| value.to_str().expect("the header value is valid UTF-8").to_owned())
}

/// A `GET path` carrying the caller's `traceparent`, returning the response
/// status and the `traceparent` the API answered with.
async fn traced_get(router: Router, path: &str, traceparent: &str) -> (StatusCode, Option<String>) {
    let response = router
        .oneshot(
            Request::builder()
                .uri(path)
                .header("traceparent", traceparent)
                .body(Body::empty())
                .expect("the request is well formed"),
        )
        .await
        .expect("the router is infallible");
    let status = response.status();
    let header = response
        .headers()
        .get("traceparent")
        .map(|value| value.to_str().expect("the header value is valid UTF-8").to_owned());
    (status, header)
}

async fn json_get(router: Router, path: &str) -> (StatusCode, String, Value) {
    let (status, content_type, body) = request(router, path).await;
    (status, content_type, serde_json::from_slice(&body).expect("the body is JSON"))
}

#[tokio::test]
async fn healthz_reports_liveness() {
    let (_dir, static_dir) = spa_fixture();
    let (status, content_type, body) = json_get(router_with_spa(&static_dir), "/healthz").await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type, "application/json");
    assert_eq!(body, json!({ "status": "ok" }));
}

#[tokio::test]
async fn readyz_reports_error_when_the_database_is_unreachable() {
    let (_dir, static_dir) = spa_fixture();
    let (status, content_type, body) = json_get(router_with_spa(&static_dir), "/readyz").await;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(content_type, "application/json");
    assert_eq!(body, json!({ "status": "error", "checks": { "database": "error" } }));
}

#[tokio::test]
async fn version_reports_the_build_identity() {
    let (_dir, static_dir) = spa_fixture();
    let (status, content_type, body) = json_get(router_with_spa(&static_dir), "/version").await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type, "application/json");
    assert_eq!(body["name"], json!(env!("CARGO_PKG_NAME")));
    assert_eq!(body["version"], json!(env!("CARGO_PKG_VERSION")));
    // `revision`/`built_at` are baked at image-build time, not at test time, so
    // the test asserts their shape rather than a value: each key must be present
    // and must be `null` (the local/test build passes no build-arg) or a string
    // (a CI build passes `URM_GIT_REVISION`/`URM_BUILT_AT`). A missing key or a
    // number would be the defect.
    for key in ["revision", "built_at"] {
        let value = body.get(key).unwrap_or_else(|| panic!("`{key}` is missing from /version"));
        assert!(value.is_null() || value.is_string(), "`{key}` must be null or a string: {value}");
    }
}

#[tokio::test]
async fn serves_a_static_asset_directly() {
    let (_dir, static_dir) = spa_fixture();
    let (status, _content_type, body) = request(router_with_spa(&static_dir), "/app.js").await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"console.log('urm');");
}

#[tokio::test]
async fn unknown_non_api_paths_fall_back_to_the_spa_shell() {
    let (_dir, static_dir) = spa_fixture();
    let (status, content_type, body) =
        request(router_with_spa(&static_dir), "/accounts/42/history").await;

    assert_eq!(status, StatusCode::OK);
    assert!(content_type.starts_with("text/html"), "{content_type}");
    assert_eq!(body, b"<html>spa-shell</html>");
}

#[tokio::test]
async fn falls_back_to_a_404_when_the_spa_shell_is_missing() {
    let dir = tempfile::tempdir().expect("a temp dir can be created");
    let (status, _content_type, _body) =
        request(router_with_spa(dir.path()), "/accounts/42/history").await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn api_prefixed_paths_never_receive_the_spa_shell() {
    let (_dir, static_dir) = spa_fixture();

    let (status, _content_type, _body) = request(router_with_spa(&static_dir), "/api").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _content_type, _body) =
        request(router_with_spa(&static_dir), "/api/accounts/42").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// Lifting the reserved-404 catch-all for a concrete path must never widen
/// past that exact path. A
/// neighbouring, still-unimplemented `/api/settings/*` path keeps 404ing,
/// while `/api/settings/group-role-mappings` itself now reaches the guard
/// (401 without a session — the guard short-circuits before any database
/// query for a session with neither `principal_id` nor `role` set, so this
/// needs no reachable Postgres any more than the 404 case does).
#[tokio::test]
async fn settings_route_is_reachable_but_its_unimplemented_neighbour_still_404s() {
    let (_dir, static_dir) = spa_fixture();

    let (status, _content_type, _body) =
        request(router_with_spa(&static_dir), "/api/settings/other-thing").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _content_type, _body) =
        request(router_with_spa(&static_dir), "/api/settings/group-role-mappings").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// `index.html` names no content hash, so it is the one document a
/// fresh deploy must actually replace in every already-open tab — it must
/// never be served from a cache without revalidation.
#[tokio::test]
async fn index_html_is_served_with_no_store() {
    let (_dir, static_dir) = spa_fixture();

    let cache_control = header_value(router_with_spa(&static_dir), "/", CACHE_CONTROL).await;

    assert_eq!(cache_control.as_deref(), Some("no-store"));
}

/// The same `no-store` applies to every other SPA-fallback path, not only
/// the literal `/` — the client-side router owns everything the file system
/// does not, and none of it is content-hashed either.
#[tokio::test]
async fn spa_fallback_paths_are_served_with_no_store() {
    let (_dir, static_dir) = spa_fixture();

    let cache_control =
        header_value(router_with_spa(&static_dir), "/accounts/42/history", CACHE_CONTROL).await;

    assert_eq!(cache_control.as_deref(), Some("no-store"));
}

/// Vite content-hashes every file under `/assets/` — a given URL
/// either always serves the same bytes or never exists, so a browser may
/// cache it for as long as it wants.
#[tokio::test]
async fn hashed_assets_are_cached_immutably() {
    let (_dir, static_dir) = spa_fixture();

    let cache_control =
        header_value(router_with_spa(&static_dir), "/assets/index-abc123.js", CACHE_CONTROL).await;

    assert_eq!(cache_control.as_deref(), Some("public, max-age=31536000, immutable"));
}

/// A cached pre-login `401` from `/api/auth/me` surviving a
/// successful sign-in is exactly the production defect this closes ("I
/// click Войти and nothing happens") — Firefox served that stale `401` from
/// its HTTP cache after the OIDC callback had already set the session
/// cookie. Every `/api/*` response must carry `no-store`, via its own layer
/// in `router()` — separate from `spa_cache_control`, which still governs
/// only the SPA fallback.
#[tokio::test]
async fn api_routes_are_served_with_no_store() {
    let (_dir, static_dir) = spa_fixture();

    let cache_control =
        header_value(router_with_spa(&static_dir), "/api/auth/me", CACHE_CONTROL).await;

    assert_eq!(cache_control.as_deref(), Some("no-store"));
}

/// `/assets/*` may be cached immutably only when the response
/// actually is a real, content-hashed file. A missing asset falls back to
/// the SPA shell (`index.html`, status 200) — exactly the body that must
/// never be cached for a year — so it must carry `no-store`. The audit
/// calls out the cross-origin vector explicitly: an `<img>` pointing at a
/// nonexistent `/assets/nope.js` would otherwise populate the victim's
/// cache with the app shell.
#[tokio::test]
async fn missing_assets_are_not_cached_immutably() {
    let (_dir, static_dir) = spa_fixture();

    let (status, _content_type, body) =
        request(router_with_spa(&static_dir), "/assets/nope.js").await;
    assert_eq!(status, StatusCode::OK, "the missing asset falls back to the SPA shell");
    assert_eq!(body, b"<html>spa-shell</html>");

    let cache_control =
        header_value(router_with_spa(&static_dir), "/assets/nope.js", CACHE_CONTROL).await;

    assert_eq!(cache_control.as_deref(), Some("no-store"));
}

/// Every response must carry `strict-transport-security` with the
/// same value the sibling deployments send — a browser that has seen any
/// of them upgrades all of them to HTTPS for the same window. `/readyz` is
/// the documented probe; the SPA fallback is asserted too, since
/// `Router::layer` in axum 0.8 wraps the fallback router as well, and "every
/// response" includes it.
#[tokio::test]
async fn every_response_carries_hsts() {
    let (_dir, static_dir) = spa_fixture();

    let readyz_hsts =
        header_value(router_with_spa(&static_dir), "/readyz", STRICT_TRANSPORT_SECURITY).await;
    assert_eq!(readyz_hsts.as_deref(), Some("max-age=63072000; includeSubDomains"));

    let shell_hsts = header_value(
        router_with_spa(&static_dir),
        "/accounts/42/history",
        STRICT_TRANSPORT_SECURITY,
    )
    .await;
    assert_eq!(shell_hsts.as_deref(), Some("max-age=63072000; includeSubDomains"));
}

/// The same `no-store` applies to `/readyz` — an operational probe, not a
/// user-facing API route, but still a response that must never be answered
/// from a browser or intermediary cache instead of the server.
#[tokio::test]
async fn readyz_is_served_with_no_store() {
    let (_dir, static_dir) = spa_fixture();

    let cache_control = header_value(router_with_spa(&static_dir), "/readyz", CACHE_CONTROL).await;

    assert_eq!(cache_control.as_deref(), Some("no-store"));
}

/// An API response joins the caller's trace and hands the resulting
/// `traceparent` back: same trace id, a server span id of its own, the
/// caller's `sampled` flag. Probes stay out of it — one span per liveness or
/// readiness check every few seconds is noise, not telemetry.
#[tokio::test]
async fn api_responses_adopt_and_echo_the_callers_traceparent() {
    // The `http.request` span and the response header both come from the
    // subscriber, installed here exactly as the process installs it.
    urm_api::init_tracing();
    let (_dir, static_dir) = spa_fixture();
    let remote = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

    let (status, traceparent) = traced_get(router_with_spa(&static_dir), "/version", remote).await;

    assert_eq!(status, StatusCode::OK);
    let traceparent = traceparent.expect("an API response repeats the trace it joined");
    let parts: Vec<_> = traceparent.split('-').collect();
    assert_eq!(parts.len(), 4, "a traceparent is version-trace-span-flags: {traceparent}");
    assert_eq!(parts[1], "4bf92f3577b34da6a3ce929d0e0e4736");
    assert_ne!(parts[2], "00f067aa0ba902b7", "the server span is a child of the caller's span");
    assert_eq!(parts[3], "01");

    let (status, traceparent) = traced_get(router_with_spa(&static_dir), "/healthz", remote).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(traceparent, None);
}

/// A `GET path` carrying `headers`, returning the status, every response
/// header and the body.
async fn get_with_headers(
    router: Router,
    path: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().uri(path);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let response = router
        .oneshot(builder.body(Body::empty()).expect("the request is well formed"))
        .await
        .expect("the router is infallible");

    let status = response.status();
    let response_headers = response.headers().clone();
    let body = response.into_body().collect().await.expect("the body is fully buffered").to_bytes();

    (status, response_headers, body.to_vec())
}

/// `name` of a response, or `None` when it is absent.
fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// Every response carries the request id this request ran under: the caller's
/// when it is a valid id, a fresh UUID v4 otherwise. Error responses and
/// probes are responses too.
#[tokio::test]
async fn every_response_carries_a_request_id() {
    let (_dir, static_dir) = spa_fixture();

    let (status, headers, _body) =
        get_with_headers(router_with_spa(&static_dir), "/api", &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let generated = header(&headers, "x-request-id").expect("a generated request id is echoed");
    assert!(uuid::Uuid::parse_str(generated).is_ok(), "{generated}");

    let (status, headers, _body) =
        get_with_headers(router_with_spa(&static_dir), "/api", &[("x-request-id", "harness-42")])
            .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(header(&headers, "x-request-id"), Some("harness-42"));

    let too_long = "a".repeat(129);
    let (status, headers, _body) = get_with_headers(
        router_with_spa(&static_dir),
        "/readyz",
        &[("x-request-id", too_long.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "a probe answers an error response too");
    let replaced = header(&headers, "x-request-id").expect("an invalid request id is replaced");
    assert!(uuid::Uuid::parse_str(replaced).is_ok(), "{replaced}");
}

/// The middleware logs the method, the path and the status of a request — the
/// request id it echoes is the only caller-supplied value that travels back.
/// A canary in the query string and in the `Authorization` header must not
/// reach the response, and the log line assertions live in the `telemetry`
/// unit tests, where the scrubbing of a message is checked directly.
#[tokio::test]
async fn caller_supplied_secrets_never_reach_the_response() {
    let canary = "urm-leak-canary-query";
    let path = format!("/api?note={canary}");
    let authorization = format!("Bearer {canary}");
    let (_dir, static_dir) = spa_fixture();

    let (status, headers, body) = get_with_headers(
        router_with_spa(&static_dir),
        &path,
        &[("x-request-id", "echoed-request-id"), ("authorization", authorization.as_str())],
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(header(&headers, "x-request-id"), Some("echoed-request-id"));
    for (name, value) in &headers {
        let value = value.to_str().unwrap_or_default();
        assert!(!value.contains(canary), "{name} leaked the canary: {value}");
    }
    assert!(!String::from_utf8_lossy(&body).contains(canary));
}

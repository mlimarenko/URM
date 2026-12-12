//! `callback`'s `error`/`error_description` query parameters are
//! attacker-controlled and logged — the callback has not yet checked
//! `code`/`state` at that point, so any caller can supply them, and
//! `tracing` does not escape newlines. `?error=a%0ANEW%20FAKE%20LINE`
//! therefore forges a second, fake log line unless the values are
//! sanitized before they reach the writer. This test runs the *real*
//! provider-error path through the router, captures every `tracing` event
//! it emits, and asserts the sanitized, static-shaped line — no raw
//! newline, no forged line, no unbounded value.
//!
//! The provider-error branch never touches the database (it returns before
//! the CSRF check), but the shared `router_and_pool` harness needs a real
//! Postgres anyway; the pool is simply never queried by this path.

use axum::{
    body::Body,
    http::{Request, StatusCode, header::LOCATION},
};
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;

mod common;

use common::CapturedLogs;

/// The forged suffix the raw (unsanitized) value would start a fake second
/// log line with, at column zero.
const FORGED_LINE: &str = "NEW FAKE LINE";

#[tokio::test]
async fn provider_error_query_params_are_sanitized_before_logging() {
    let captured = CapturedLogs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let (router, _pool) = common::router_and_pool().await;

    // `%0A` is a newline, `%0D` a carriage return, `%20` a space — the raw
    // values the handler receives are `access_denied\nNEW FAKE LINE` and
    // `user canceled\r\ntampered`.
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(
                    "/api/auth/callback?error=access_denied%0ANEW%20FAKE%20LINE\
                     &error_description=user%20canceled%0D%0Atampered",
                )
                .body(Body::empty())
                .expect("the request is well formed"),
        )
        .await
        .expect("the router is infallible");

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(
        response.headers().get(LOCATION).is_none(),
        "a provider decline is a 400, not the ?auth=denied redirect"
    );
    let _ = response.into_body().collect().await.expect("the body is fully buffered");

    let logs = captured.as_string();
    assert!(!logs.is_empty(), "the capturing subscriber must have recorded the warn");

    // The log line keeps its static shape and the sanitized values.
    assert!(
        logs.contains("OIDC provider declined authorization"),
        "the static message must be present:\n{logs}"
    );
    assert!(
        logs.contains("access_deniedNEW FAKE LINE"),
        "the newline inside `error` must be stripped:\n{logs}"
    );
    assert!(
        logs.contains("user canceledtampered"),
        "the CRLF inside `error_description` must be stripped (control characters \
         are removed, not replaced):\n{logs}"
    );
    assert!(logs.contains("error=access_deniedNEW FAKE LINE"), "missing error field: {logs}");
    assert!(
        logs.contains("description=Some(\"user canceledtampered\")"),
        "missing description field: {logs}"
    );

    // No raw control characters may reach the log: the forged suffix must
    // not start a second line, and no stray CR/LF may survive inside a line.
    assert!(
        !logs.contains(&format!("\n{FORGED_LINE}")),
        "the raw newline would forge a second log line:\n{logs}"
    );
    assert!(
        !logs.contains(&format!("\r{FORGED_LINE}")),
        "a raw carriage return must not survive either:\n{logs}"
    );

    // Truncation: a 250-char value is cut to 200 chars, so the tail beyond
    // the limit must never reach the log.
    let long = format!("/api/auth/callback?error={}", "z".repeat(250));
    let _ = router
        .clone()
        .oneshot(
            Request::builder().uri(&long).body(Body::empty()).expect("the request is well formed"),
        )
        .await
        .expect("the router is infallible");
    let logs = captured.as_string();
    assert!(
        logs.contains(&"z".repeat(200)),
        "the sanitized value must keep its first 200 characters:\n{logs}"
    );
    assert!(
        !logs.contains(&"z".repeat(201)),
        "the sanitized value must be truncated to 200 characters:\n{logs}"
    );
}

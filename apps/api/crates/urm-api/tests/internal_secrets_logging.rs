//! A successful `GET /internal/secrets/{name}` must
//! never let the decrypted value reach a log line. One test, one binary —
//! same isolation reasoning as `auth_secret_logging.rs`'s header comment.

use serde_json::json;

mod common;

use common::CapturedLogs;

use axum::http::StatusCode;

const TOKEN: &str = "test-internal-worker-token-not-a-real-secret";

#[tokio::test]
async fn a_successful_read_never_logs_the_decrypted_value() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-secret-{}", common::unique_suffix());
    let value = common::leak_canary("internal-secrets-logging");

    let (status, body) = common::request(
        &router,
        "POST",
        "/api/secrets",
        Some(&cookie),
        Some(json!({ "name": name, "value": value })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let internal = common::internal_router(pool, TOKEN);

    // Install the capturing subscriber only around the read under test — the
    // POST above ran under the default (non-capturing) subscriber, so this
    // proves the *read* path specifically, not just that nothing else
    // happened to log the value.
    let captured = CapturedLogs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let (status, body) =
        common::request_with_bearer(&internal, &format!("/internal/secrets/{name}"), Some(TOKEN))
            .await;
    // The read must have actually returned the value in this run — otherwise
    // a passing assertion below would prove only that a value never fetched
    // was never logged, which is vacuous.
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["value"], value);

    let logs = captured.as_string();
    assert!(
        !logs.is_empty(),
        "the capturing subscriber must have recorded something — a vacuous pass here would prove nothing"
    );
    for field in ["pool_wait_ms=", "query_ms=", "decrypt_ms="] {
        assert!(logs.contains(field), "secret-read latency must attribute {field}");
    }
    assert!(
        !logs.contains(value.as_str()),
        "the decrypted secret value leaked into a log line:\n{logs}"
    );
}

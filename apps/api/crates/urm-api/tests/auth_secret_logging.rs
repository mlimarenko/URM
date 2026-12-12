//! Exit criterion: `URM_SESSION_SECRET` must never reach a log
//! line. `AuthConfig::from_env` (auth/config.rs) converts the raw env value
//! into an opaque `tower_sessions::cookie::Key` immediately and never stores
//! it as a `String`, and `Key`'s own `Debug` impl is already redacted — this
//! test proves that property empirically rather than trusting the design: it
//! runs the *real* `AuthConfig::from_env` (not a stub) with a known secret,
//! captures every `tracing` event emitted while a request cycle exercises
//! the signed-cookie session path (`login` sets the cookie, `logout` clears
//! it), and asserts the raw secret string never appears in the captured
//! text.
//!
//! Out of scope, deliberately: OIDC access/ID tokens. Reaching the code
//! paths that handle a live token (`callback`'s token exchange and claims
//! verification) needs a real or mocked issuer — that is the
//! end-to-end test's job (apps/web/e2e/oidc-login.spec.ts), not this
//! in-process test. Here, the OIDC-side fields of `AuthConfig` only need to
//! be non-empty to satisfy `from_env`'s validation; their value is never
//! exercised because the router is built with `AuthState::stub()`.

use std::sync::Arc;

use axum::{
    body::Body,
    http::{Request, header::LOCATION},
};
use tower::ServiceExt as _;

mod common;

use common::CapturedLogs;

const SESSION_SECRET: &str = "urm-test-session-secret-that-must-never-be-logged-anywhere";
const LOCAL_PASSWORD: &str = "synthetic-local-secret-never-logged";

#[tokio::test]
async fn session_secret_never_appears_in_logs_across_a_login_logout_cycle() {
    // SAFETY (not unsafe, just process-global state): this is the only test
    // in this binary (one binary per `tests/*.rs` file), so no other test
    // races on these env vars.
    unsafe {
        std::env::set_var("URM_OIDC_ISSUER", "http://oidc.invalid");
        std::env::set_var("URM_OIDC_CLIENT_ID", "urm-test");
        std::env::set_var("URM_OIDC_CLIENT_SECRET", "unused-in-this-test");
        std::env::set_var("URM_OIDC_REDIRECT_URI", "http://oidc.invalid/callback");
        std::env::set_var("URM_SESSION_SECRET", SESSION_SECRET);
        std::env::set_var("URM_LOCAL_ADMIN_USERNAME", "synthetic-logging-admin");
        std::env::set_var("URM_LOCAL_ADMIN_PASSWORD", LOCAL_PASSWORD);
    }
    // The capturing subscriber must be installed BEFORE `AuthConfig::from_env`
    // runs: that call is exactly where the raw secret is read out of the
    // environment and converted to a `Key` (auth/config.rs), so it is the
    // single highest-risk moment for a leak — capturing only the later
    // request cycle would miss it entirely.
    let captured = CapturedLogs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let auth_config =
        urm_api::auth::AuthConfig::from_env().expect("all required env vars are set above");
    tracing::debug!(?auth_config, "configuration diagnostics");
    let debug = format!("{auth_config:?}");
    assert!(!debug.contains(LOCAL_PASSWORD));
    assert!(!debug.contains(SESSION_SECRET));

    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let static_dir = tempfile::tempdir().expect("a temp dir can be created");
    let router = urm_api::router(
        pool,
        static_dir.path(),
        urm_api::auth::AuthState::stub(),
        auth_config.session_key,
        true,
        Arc::new(common::test_keyring()),
    );

    let login_response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/auth/login")
                .body(Body::empty())
                .expect("the request is well formed"),
        )
        .await
        .expect("the router is infallible");
    assert!(login_response.status().is_redirection(), "{}", login_response.status());
    assert!(login_response.headers().contains_key(LOCATION));
    let cookie = login_response
        .headers()
        .get(axum::http::header::SET_COOKIE)
        .expect("login starts a session cookie")
        .to_str()
        .expect("Set-Cookie is valid UTF-8")
        .split(';')
        .next()
        .expect("Set-Cookie carries at least a name=value pair")
        .to_owned();

    let (status, challenge) =
        common::request(&router, "GET", "/api/auth/csrf", Some(&cookie), None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let (status, _) =
        common::request(&router, "POST", "/api/auth/logout", Some(&cookie), Some(challenge)).await;
    assert_eq!(status, axum::http::StatusCode::NO_CONTENT);

    let logs = captured.as_string();
    assert!(
        !logs.is_empty(),
        "the capturing subscriber must have recorded something — a vacuous pass here would prove nothing"
    );
    assert!(!logs.contains(SESSION_SECRET), "session secret leaked");
    assert!(!logs.contains(LOCAL_PASSWORD), "local password leaked");
}

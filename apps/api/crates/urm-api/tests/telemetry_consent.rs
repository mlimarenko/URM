//! Per-principal telemetry consent: any authenticated principal records the
//! choice for their own account, and another account never sees it.

mod common;

use axum::http::StatusCode;
use serde_json::{Value, json};

const PATH: &str = "/api/me/preferences/telemetry-consent";

async fn consent(router: &axum::Router, cookie: &str) -> Value {
    let (status, body) = common::request(router, "GET", PATH, Some(cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["consent"].clone()
}

async fn write_consent(router: &axum::Router, cookie: &str, value: &str) -> (StatusCode, Value) {
    common::request(router, "PUT", PATH, Some(cookie), Some(json!({ "consent": value }))).await
}

#[tokio::test]
async fn grant_and_denial_persist_and_stay_isolated_between_accounts() {
    let (router, pool) = common::router_and_pool().await;
    // `urm-readonly` deliberately lacks `settings.manage`: the personal
    // preference needs authentication only.
    let (alice, alice_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let (bob, bob_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;

    assert_eq!(consent(&router, &alice).await, json!(null));

    let (status, body) = write_consent(&router, &alice, "granted").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["consent"], json!("granted"));
    assert_eq!(consent(&router, &alice).await, json!("granted"));

    let (status, body) = write_consent(&router, &alice, "denied").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["consent"], json!("denied"));
    assert_eq!(consent(&router, &alice).await, json!("denied"));

    // Bob has never chosen and must not inherit Alice's denial.
    assert_eq!(consent(&router, &bob).await, json!(null));
    let (status, body) = write_consent(&router, &bob, "granted").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(consent(&router, &bob).await, json!("granted"));
    assert_eq!(consent(&router, &alice).await, json!("denied"));

    for principal_id in [alice_id, bob_id] {
        let stored: Option<String> = sqlx::query_scalar(
            "select telemetry_consent from principal_preference where principal_id = $1",
        )
        .bind(principal_id)
        .fetch_optional(&pool)
        .await
        .expect("the preference row is readable")
        .flatten();
        assert!(stored.is_some(), "both accounts persisted a decision");
    }
}

#[tokio::test]
async fn unauthenticated_and_invalid_requests_are_refused() {
    let (router, pool) = common::router_and_pool().await;

    let (status, _) = common::request(&router, "GET", PATH, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) =
        common::request(&router, "PUT", PATH, None, Some(json!({ "consent": "granted" }))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let (status, _) = write_consent(&router, &cookie, "maybe").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = common::request(
        &router,
        "PUT",
        PATH,
        Some(&cookie),
        Some(json!({ "consent": "granted", "extra": true })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

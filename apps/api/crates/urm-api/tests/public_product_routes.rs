//! Product navigation does not imply public endpoints for removed sections.
use axum::http::StatusCode;

mod common;

#[tokio::test]
async fn removed_mail_and_reconciliation_routes_are_not_public_api() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    for path in ["/api/mailboxes", "/api/mailboxes/not-an-id", "/api/reconciliation/runs/not-an-id"]
    {
        let (status, _) = common::request(&router, "GET", path, Some(&cookie), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "removed public route {path}");
    }
    let spec = urm_api::openapi();
    for path in [
        "/api/mailboxes",
        "/api/mailboxes/{id}",
        "/api/reconciliation/runs",
        "/api/reconciliation/runs/{id}",
    ] {
        assert!(
            !spec.paths.paths.contains_key(path),
            "removed public route {path} remains in OpenAPI"
        );
    }
}

#[tokio::test]
async fn reconciliation_bridge_routes_are_not_internal_api() {
    let pool = urm_api::connect(&common::database_url()).await.expect("canonical baseline");
    let token = "canonical-reset-route-test-token-0123456789";
    let internal = common::internal_router(pool, token);
    for path in ["/internal/reconciliation/requests", "/internal/reconciliation/snapshot"] {
        let (status, _) = common::request_with_bearer(&internal, path, Some(token)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "removed internal route {path}");
    }
    for path in [
        "/internal/reconciliation/requests/00000000-0000-4000-8000-000000000001/started",
        "/internal/reconciliation/requests/00000000-0000-4000-8000-000000000001/finished",
        "/internal/reconciliation/runs/test/report",
    ] {
        let (status, _) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            path,
            Some(token),
            serde_json::json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "removed internal route {path}");
    }
}

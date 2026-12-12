//! Removed grant mutations cannot be reached with any authenticated role.
use axum::http::StatusCode;
use serde_json::json;
use sqlx::types::Uuid;

mod common;

#[tokio::test]
async fn public_mutation_paths_are_absent_even_for_admin() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let person = Uuid::new_v4();
    let grant = Uuid::new_v4();
    for (path, expected) in [
        (format!("/api/people/{person}/grants"), StatusCode::METHOD_NOT_ALLOWED),
        (format!("/api/people/{person}/grants/{grant}/renew"), StatusCode::NOT_FOUND),
        (format!("/api/people/{person}/grants/{grant}/revoke"), StatusCode::NOT_FOUND),
    ] {
        let (status, _) =
            common::request(&router, "POST", &path, Some(&cookie), Some(json!({}))).await;
        assert_eq!(status, expected, "{path}");
    }
}

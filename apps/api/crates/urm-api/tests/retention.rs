//! Retention policy authorization and read-only preview against migrated Postgres.
mod common;

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::PgPool;

async fn role_cookie(router: &Router, pool: &PgPool, permissions: &[&str]) -> String {
    let role = format!("retention-test-{}", common::unique_suffix());
    sqlx::query("insert into role(name) values($1)").bind(&role).execute(pool).await.unwrap();
    sqlx::query("insert into role_permission(role_id,permission_id) select r.id,p.id from role r join permission p on p.name=any($2) where r.name=$1")
        .bind(&role).bind(permissions).execute(pool).await.unwrap();
    common::authenticated_cookie(router, pool, &role).await
}

#[tokio::test]
async fn policy_requires_both_permissions_and_preview_is_read_only() {
    let (router, pool) = common::router_and_pool().await;
    let settings = role_cookie(&router, &pool, &["settings.manage"]).await;
    let cleanup = role_cookie(&router, &pool, &["runs.data.cleanup"]).await;
    let both = role_cookie(&router, &pool, &["settings.manage", "runs.data.cleanup"]).await;
    for cookie in [&settings, &cleanup] {
        for (method, path, body) in [
            ("GET", "/api/settings/retention", None),
            ("GET", "/api/settings/retention/history", None),
            ("PUT", "/api/settings/retention", Some(json!({}))),
            ("POST", "/api/settings/retention/preview", Some(json!({}))),
        ] {
            assert_eq!(
                common::request(&router, method, path, Some(cookie), body).await.0,
                StatusCode::FORBIDDEN
            );
        }
    }
    let (status, policy) =
        common::request(&router, "GET", "/api/settings/retention", Some(&both), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(policy["enabled"], false);
    assert_eq!(policy["payload_days"], Value::Null);
    assert_eq!(policy["log_days"], Value::Null);
    assert_eq!(policy["output_days"], Value::Null);
    let revision = policy["revision"].as_i64().unwrap();
    let before: i64 = sqlx::query_scalar("select count(*) from run_payload_cleanup")
        .fetch_one(&pool)
        .await
        .unwrap();
    let draft = json!({"expected_revision":revision,"enabled":false,"payload_days":1,"log_days":1,"output_days":1});
    let (status, preview) = common::request(
        &router,
        "POST",
        "/api/settings/retention/preview",
        Some(&both),
        Some(draft.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(preview["policy_revision"], revision);
    assert!(
        preview["candidate_runs"].as_u64().unwrap() <= preview["batch_limit"].as_u64().unwrap()
    );
    let after: i64 = sqlx::query_scalar("select count(*) from run_payload_cleanup")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(before, after);
    assert_eq!(
        common::request(&router, "GET", "/api/settings/retention", Some(&both), None).await.1,
        policy
    );
    let mut stale = draft;
    stale["expected_revision"] = json!(revision + 1);
    assert_eq!(
        common::request(
            &router,
            "POST",
            "/api/settings/retention/preview",
            Some(&both),
            Some(stale.clone())
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        common::request(&router, "PUT", "/api/settings/retention", Some(&both), Some(stale))
            .await
            .0,
        StatusCode::CONFLICT
    );
    let no_op = json!({"expected_revision":revision,"enabled":false,"payload_days":null,"log_days":null,"output_days":null});
    assert_eq!(
        common::request(&router, "PUT", "/api/settings/retention", Some(&both), Some(no_op))
            .await
            .1,
        policy
    );
}

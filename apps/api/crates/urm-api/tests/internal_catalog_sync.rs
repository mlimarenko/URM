//! Catalog replacement uses one current resource and one publication decision.
mod common;
use axum::http::StatusCode;
use serde_json::{Value, json};
const TOKEN: &str = "test-catalog-token-not-a-real-secret";
async fn sync(router: &axum::Router, token: Option<&str>) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(router, "POST", "/internal/catalog/sync", token, json!({}))
        .await
}
fn write_document(dir: &std::path::Path, name: &str, body: &Value) {
    std::fs::write(dir.join(format!("{name}.json")), serde_json::to_vec(body).unwrap()).unwrap();
}

#[tokio::test]
async fn repeated_sync_replaces_drafts_and_changed_pins_in_place() {
    let (public, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&public, &pool, "urm-admin").await;
    let dir = tempfile::tempdir().unwrap();
    let name = format!("catalog-{}", common::unique_suffix());
    let action = format!("catalog.action.{}", common::unique_suffix());
    common::register_action(
        &pool,
        "catalog-replacement-fixture",
        &action,
        json!({"type":"object","properties":{},"additionalProperties":false}),
    )
    .await;
    let mut body = common::minimal_graph();
    body["nodes"] = json!([{"id":"done","type":"action","action":action,"inputs":{}}]);
    write_document(dir.path(), &name, &body);
    let internal = common::internal_router_with_catalog(pool.clone(), TOKEN, dir.path());
    let (status, created) = sync(&internal, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["items"][0]["status"], "created");
    assert_eq!(created["items"][0]["revision"], 1);
    let before: (sqlx::types::Uuid, i64, Value) =
        sqlx::query_as("select id,revision,execution_manifest from template where name=$1")
            .bind(&name)
            .fetch_one(&pool)
            .await
            .unwrap();
    let (status, unchanged) = sync(&internal, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{unchanged}");
    assert_eq!(unchanged["items"][0]["status"], "unchanged");
    assert_eq!(unchanged["items"][0]["revision"], 1);
    let new_digest = format!("sha256:{}", "b".repeat(64));
    sqlx::query("update plugin_manifest set content_digest=$2 where kind='action' and name=$1")
        .bind(&action)
        .bind(&new_digest)
        .execute(&pool)
        .await
        .unwrap();
    let (status, replaced) = sync(&internal, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{replaced}");
    assert_eq!(replaced["items"][0]["status"], "updated");
    assert_eq!(replaced["items"][0]["revision"], 2);
    let after: (sqlx::types::Uuid, i64, Value) =
        sqlx::query_as("select id,revision,execution_manifest from template where name=$1")
            .bind(&name)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(after.0, before.0);
    assert_ne!(after.2, before.2);
    assert_eq!(after.2["actions"][0]["content_digest"], new_digest);
    let mut draft = body.clone();
    draft["launch_form"]["schema"]["title"] = json!("Human draft");
    let (status, response) = common::request(
        &public,
        "PUT",
        &format!("/api/templates/{name}"),
        Some(&cookie),
        Some(json!({"body":draft,"expected_revision":2})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["published"], false);
    let (status, replaced) = sync(&internal, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{replaced}");
    assert_eq!(replaced["items"][0]["status"], "updated");
    assert_eq!(replaced["items"][0]["revision"], 4);
    body["launch_form"]["schema"]["title"] = json!("Catalog changed");
    write_document(dir.path(), &name, &body);
    let (status, replaced) = sync(&internal, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{replaced}");
    assert_eq!(replaced["items"][0]["revision"], 5);
    let stored: (sqlx::types::Uuid, i64, Value, bool) =
        sqlx::query_as("select id,revision,body,published from template where name=$1")
            .bind(&name)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored, (before.0, 5, body, true));
    let count: i64 = sqlx::query_scalar("select count(*) from template where name=$1")
        .bind(&name)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    let (status, response) = sync(&internal, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{response}");
}

#[tokio::test]
async fn invalid_documents_are_rejected_without_clobbering_current_or_custom_definitions() {
    let (public, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&public, &pool, "urm-admin").await;
    let dir = tempfile::tempdir().unwrap();
    let name = format!("invalid-catalog-{}", common::unique_suffix());
    let custom = format!("custom-{}", common::unique_suffix());
    let body = common::minimal_graph();
    write_document(dir.path(), &name, &body);
    let internal = common::internal_router_with_catalog(pool.clone(), TOKEN, dir.path());
    let (status, response) = sync(&internal, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    common::request(
        &public,
        "POST",
        "/api/templates",
        Some(&cookie),
        Some(json!({"name":custom,"body":body})),
    )
    .await;
    let mut invalid = body.clone();
    invalid["nodes"] = json!([{"id":"done","type":"action","action":"not.registered","inputs":{}}]);
    write_document(dir.path(), &name, &invalid);
    let (status, response) = sync(&internal, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["items"][0]["status"], "rejected");
    let unchanged: (i64, Value) =
        sqlx::query_as("select revision,body from template where name=$1")
            .bind(&name)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(unchanged, (1, body.clone()));
    let custom_state: (i64, Value, bool) =
        sqlx::query_as("select revision,body,published from template where name=$1")
            .bind(&custom)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(custom_state, (1, body, false));
}

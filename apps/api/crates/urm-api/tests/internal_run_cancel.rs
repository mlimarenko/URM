//! Integration tests for the worker-only cancellation endpoints: `GET
//! /internal/runs/cancel-requested` (what the portal asked to stop and which
//! is still running) and `POST /internal/runs/{id}/canceled` (the outcome
//! Temporal confirmed). Both are behind the shared `InternalGuard` bearer
//! token, like every other `/internal/*` route.

use axum::http::StatusCode;
use serde_json::json;
use sqlx::{PgPool, Row as _};

mod common;

const TOKEN: &str = "test-internal-token-that-is-long-enough";

/// Inserts a run and returns its id and temporal run id. `cancel_requested`
/// decides whether the cancellation stamp is written.
async fn insert_run(
    pool: &PgPool,
    status: &str,
    cancel_requested: bool,
) -> (String, String, sqlx::types::Uuid) {
    let principal_id: sqlx::types::Uuid = if cancel_requested {
        sqlx::query_scalar(
            "insert into principal (subject, display_name) values ($1, 'Requester') returning id",
        )
        .bind(format!("cancel-internal-{}", common::unique_suffix()))
        .fetch_one(pool)
        .await
        .expect("inserting a principal succeeds")
    } else {
        sqlx::types::Uuid::nil()
    };
    let row = sqlx::query(
        "insert into run \
         (temporal_workflow_id, temporal_run_id, workflow_type, status, started_at, \
          cancel_requested_at, cancel_requested_by_principal_id) \
         values ('workflow', $1, 'urm.sync-source', $2, now(), \
                 case when $3 then now() else null end, \
                 case when $3 then $4::uuid else null end) \
         returning id::text, temporal_run_id",
    )
    .bind(format!("internal-cancel-{}", common::unique_suffix()))
    .bind(status)
    .bind(cancel_requested)
    .bind(principal_id)
    .fetch_one(pool)
    .await
    .expect("inserting a run succeeds");
    let id: String = row.get("id");
    let temporal_run_id: String = row.get("temporal_run_id");
    (id, temporal_run_id, principal_id)
}

#[tokio::test]
async fn cancel_requested_without_a_token_is_unauthorized() {
    let pool = common::router_and_pool().await.1;
    let internal = common::internal_router(pool, TOKEN);

    let (status, _body) =
        common::request_with_bearer(&internal, "/internal/runs/cancel-requested", None).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn cancel_requested_lists_only_running_runs_with_a_request() {
    let pool = common::router_and_pool().await.1;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (wanted_id, wanted_temporal, _) = insert_run(&pool, "running", true).await;
    let (_, unrequested_temporal, _) = insert_run(&pool, "running", false).await;
    let (_, canceled_temporal, _) = insert_run(&pool, "canceled", true).await;

    let (status, body) =
        common::request_with_bearer(&internal, "/internal/runs/cancel-requested", Some(TOKEN))
            .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body.as_array().expect("the response is an array");
    let contains =
        |temporal_run_id: &str| items.iter().any(|item| item["temporal_run_id"] == temporal_run_id);
    let ours: Vec<&serde_json::Value> =
        items.iter().filter(|item| item["temporal_run_id"] == wanted_temporal.as_str()).collect();
    assert_eq!(ours.len(), 1, "our running requested run must be listed once: {body}");
    assert_eq!(ours[0]["id"], wanted_id, "{body}");
    assert_eq!(ours[0]["temporal_workflow_id"], "workflow", "{body}");
    assert!(!contains(&unrequested_temporal), "a run nobody asked to cancel: {body}");
    assert!(!contains(&canceled_temporal), "a terminal run must not be re-listed: {body}");
}

#[tokio::test]
async fn a_canceled_run_drops_out_of_the_cancel_requested_scan() {
    let pool = common::router_and_pool().await.1;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (run_id, temporal_run_id, _) = insert_run(&pool, "running", true).await;

    let (canceled_status, _) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/runs/{run_id}/canceled"),
        Some(TOKEN),
        json!({}),
    )
    .await;
    assert_eq!(canceled_status, StatusCode::OK);

    let (status, body) =
        common::request_with_bearer(&internal, "/internal/runs/cancel-requested", Some(TOKEN))
            .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let listed = body
        .as_array()
        .expect("the response is an array")
        .iter()
        .any(|item| item["temporal_run_id"] == temporal_run_id.as_str());
    assert!(!listed, "a canceled run must not be handed to the worker again: {body}");
}

#[tokio::test]
async fn reporting_canceled_records_the_terminal_state() {
    let pool = common::router_and_pool().await.1;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (run_id, _, _) = insert_run(&pool, "running", true).await;

    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/runs/{run_id}/canceled"),
        Some(TOKEN),
        json!({}),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "canceled", "{body}");

    let row = sqlx::query("select status, finished_at from run where id = $1::uuid")
        .bind(&run_id)
        .fetch_one(&pool)
        .await
        .expect("the run is readable");
    let status: String = row.get("status");
    let finished_at: Option<time::OffsetDateTime> = row.get("finished_at");
    assert_eq!(status, "canceled");
    assert!(finished_at.is_some(), "recording the outcome must set finished_at");
}

#[tokio::test]
async fn reporting_canceled_twice_is_idempotent() {
    let pool = common::router_and_pool().await.1;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (run_id, _, _) = insert_run(&pool, "running", true).await;

    let path = format!("/internal/runs/{run_id}/canceled");
    let (first, first_body) =
        common::request_with_bearer_and_body(&internal, "POST", &path, Some(TOKEN), json!({}))
            .await;
    let (second, second_body) =
        common::request_with_bearer_and_body(&internal, "POST", &path, Some(TOKEN), json!({}))
            .await;

    assert_eq!(first, StatusCode::OK, "{first_body}");
    assert_eq!(second, StatusCode::OK, "a retry must be safe: {second_body}");
    assert_eq!(second_body["status"], "canceled", "{second_body}");
}

#[tokio::test]
async fn reporting_canceled_for_an_unknown_run_is_not_found() {
    let pool = common::router_and_pool().await.1;
    let internal = common::internal_router(pool, TOKEN);

    let (status, _body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/runs/22222222-2222-4222-8222-222222222222/canceled",
        Some(TOKEN),
        json!({}),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

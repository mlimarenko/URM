//! Integration tests for `POST /internal/runs` — the worker-only endpoint
//! (`internal::report_run`) that upserts a workflow run's state by
//! `temporal_run_id`.
//!
//! The endpoint sits behind the same shared bearer guard as every
//! `/internal/*` route, so the first cases prove a caller without it is
//! refused before any database work.

use axum::http::StatusCode;
use serde_json::{Value, json};
use sqlx::Row as _;

mod common;

/// Well over the 32-byte minimum `InternalToken` enforces.
const TOKEN: &str = "internal-runs-test-token-0123456789abcdef";

fn report(run_id: &str, status: &str) -> Value {
    json!({
        "temporal_workflow_id": "workflow-id",
        "temporal_run_id": run_id,
        "workflow_type": "urm.sync-source",
        "source_id": null,
        "status": status,
        "started_at": "2026-01-01T00:00:00Z",
        "finished_at": null,
        "error": null,
    })
}

#[tokio::test]
async fn failed_run_rejects_a_delayed_running_report() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let router = common::internal_router(pool.clone(), TOKEN);
    let run_id = format!("terminal-fence-{}", common::unique_suffix());
    let mut failed = report(&run_id, "failed");
    failed["finished_at"] = json!("2026-01-01T00:05:00Z");
    failed["error"] = json!("original failure");
    let (status, _) = common::request_with_bearer_and_body(
        &router,
        "POST",
        "/internal/runs",
        Some(TOKEN),
        failed,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = common::request_with_bearer_and_body(
        &router,
        "POST",
        "/internal/runs",
        Some(TOKEN),
        report(&run_id, "running"),
    )
    .await;
    let row = sqlx::query("select status, error from run where temporal_run_id=$1")
        .bind(&run_id)
        .fetch_one(&pool)
        .await
        .expect("run is readable");
    assert_eq!(
        row.get::<String, _>("status"),
        "failed",
        "a delayed report must not resurrect a failed run"
    );
    assert_eq!(row.get::<String, _>("error"), "original failure");
    assert_eq!(status, StatusCode::CONFLICT);
}

async fn run_row_count(pool: &sqlx::PgPool, run_id: &str) -> i64 {
    sqlx::query_scalar("select count(*) from run where temporal_run_id = $1")
        .bind(run_id)
        .fetch_one(pool)
        .await
        .expect("run is readable")
}

#[tokio::test]
async fn report_without_a_bearer_token_is_unauthorized() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let router = common::internal_router(pool, TOKEN);

    let (status, _body) = common::request_with_bearer_and_body(
        &router,
        "POST",
        "/internal/runs",
        None,
        report("x", "running"),
    )
    .await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn report_with_a_wrong_bearer_token_is_unauthorized() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let router = common::internal_router(pool, TOKEN);

    let (status, _body) = common::request_with_bearer_and_body(
        &router,
        "POST",
        "/internal/runs",
        Some("wrong-token-wrong-token-wrong-token"),
        report("x", "running"),
    )
    .await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn finishing_the_same_run_updates_one_row() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let router = common::internal_router(pool.clone(), TOKEN);
    let run_id = format!("finish-{}", common::unique_suffix());

    let (status, _body) = common::request_with_bearer_and_body(
        &router,
        "POST",
        "/internal/runs",
        Some(TOKEN),
        report(&run_id, "running"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the first report creates the run");

    let mut finished = report(&run_id, "succeeded");
    finished["finished_at"] = json!("2026-01-01T00:05:00Z");
    let (status, _body) = common::request_with_bearer_and_body(
        &router,
        "POST",
        "/internal/runs",
        Some(TOKEN),
        finished,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the finish report updates the same run");

    assert_eq!(run_row_count(&pool, &run_id).await, 1, "one run is one row");
    let row = sqlx::query("select status, finished_at from run where temporal_run_id = $1")
        .bind(&run_id)
        .fetch_one(&pool)
        .await
        .expect("run is readable");
    assert_eq!(row.get::<String, _>("status"), "succeeded");
    let finished_at: Option<time::OffsetDateTime> = row.get("finished_at");
    assert!(finished_at.is_some(), "the finish report records finished_at");
    let provenance: (Option<sqlx::types::Uuid>, Option<i64>) = sqlx::query_as(
        "select template_run_request_id,template_revision from run where temporal_run_id=$1",
    )
    .bind(&run_id)
    .fetch_one(&pool)
    .await
    .expect("source-sync provenance is readable");
    assert_eq!(provenance, (None, None), "source sync legitimately has no template request");
}

#[tokio::test]
async fn a_replayed_report_does_not_duplicate_the_run() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let router = common::internal_router(pool.clone(), TOKEN);
    let run_id = format!("replay-{}", common::unique_suffix());
    let body = report(&run_id, "running");

    for _ in 0..3 {
        let (status, _body) = common::request_with_bearer_and_body(
            &router,
            "POST",
            "/internal/runs",
            Some(TOKEN),
            body.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    assert_eq!(run_row_count(&pool, &run_id).await, 1, "a replayed report is an upsert");
}

#[tokio::test]
async fn an_unknown_status_is_rejected_at_the_boundary() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let router = common::internal_router(pool, TOKEN);

    let (status, _body) = common::request_with_bearer_and_body(
        &router,
        "POST",
        "/internal/runs",
        Some(TOKEN),
        report(&format!("bad-{}", common::unique_suffix()), "sideways"),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_report_without_audit_does_not_write_an_audit_row() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let router = common::internal_router(pool.clone(), TOKEN);
    let run_id = format!("no-audit-{}", common::unique_suffix());

    let (status, _body) = common::request_with_bearer_and_body(
        &router,
        "POST",
        "/internal/runs",
        Some(TOKEN),
        report(&run_id, "running"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    assert!(
        !common::audit_event_exists(&pool, "run.report", &run_id).await,
        "machine run reporting is telemetry and writes no audit_event row"
    );
}

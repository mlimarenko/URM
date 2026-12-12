//! Integration tests for `POST /api/runs/{id}/cancel` — the one mutation in
//! the run history, behind `rbac::Guard<RunsCancel>` (`runs.cancel`,
//! `migrations/0001_init.sql`): it stamps the request, writes the audit
//! row, refuses anything but a `running` run, and surfaces the request through
//! `GET /api/runs/{id}`.
//!
//! Session fabrication follows `tests/audit_crud.rs`'s technique
//! (`common::authenticated_cookie*`). Every seeded run carries a
//! `temporal_run_id` unique to the test, so the `audit_event` target — the run's
//! own temporal run id — is scoped without a `count(*)`.

use axum::http::StatusCode;
use sqlx::{PgPool, Row as _};

mod common;

/// No seeded role (`urm-admin`/`urm-operator`/`urm-readonly`) lacks `runs.read`, so an
/// unseeded role name genuinely lacking every permission is the fixture for
/// "a session without this permission".
const NO_PERMISSIONS_ROLE: &str = "test-role-with-no-permissions";

/// Inserts a run in `status` and returns its id and temporal run id.
async fn insert_run(pool: &PgPool, status: &str) -> (String, String) {
    let row = sqlx::query(
        "insert into run \
         (temporal_workflow_id, temporal_run_id, workflow_type, status, started_at) \
         values ('workflow', $1, 'urm.sync-source', $2, now()) \
         returning id::text, temporal_run_id",
    )
    .bind(format!("cancel-{}", common::unique_suffix()))
    .bind(status)
    .fetch_one(pool)
    .await
    .expect("inserting a run succeeds");
    (row.get("id"), row.get("temporal_run_id"))
}

#[tokio::test]
async fn cancel_without_a_session_is_unauthorized() {
    let (router, _pool) = common::router_and_pool().await;

    let (status, _body) = common::request(
        &router,
        "POST",
        "/api/runs/00000000-0000-4000-8000-000000000000/cancel",
        None,
        None,
    )
    .await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn cancel_without_runs_cancel_is_forbidden() {
    let (router, pool) = common::router_and_pool().await;
    let (run_id, _) = insert_run(&pool, "running").await;
    let cookie = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;

    let (status, _body) = common::request(
        &router,
        "POST",
        &format!("/api/runs/{run_id}/cancel"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// `runs.read` is not enough to stop a run: the auditor participates in the
/// reads the run API offers but must not carry the mutation.
#[tokio::test]
async fn an_auditor_may_read_but_must_not_cancel() {
    let (router, pool) = common::router_and_pool().await;
    let (run_id, _) = insert_run(&pool, "running").await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;

    let (read_status, _) =
        common::request(&router, "GET", &format!("/api/runs/{run_id}"), Some(&cookie), None).await;
    assert_eq!(read_status, StatusCode::OK, "auditor reads run history");

    let (cancel_status, _) = common::request(
        &router,
        "POST",
        &format!("/api/runs/{run_id}/cancel"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(cancel_status, StatusCode::FORBIDDEN, "auditor must not cancel");
}

#[tokio::test]
async fn an_unknown_run_id_is_not_found() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-operator").await;

    let (status, _body) = common::request(
        &router,
        "POST",
        "/api/runs/11111111-1111-4111-8111-111111111111/cancel",
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_run_id_that_is_not_a_uuid_is_rejected() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-operator").await;

    let (status, _body) =
        common::request(&router, "POST", "/api/runs/not-a-uuid/cancel", Some(&cookie), None).await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_finished_run_cannot_be_cancelled() {
    let (router, pool) = common::router_and_pool().await;
    let (run_id, temporal_run_id) = insert_run(&pool, "succeeded").await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-operator").await;

    let (status, body) = common::request(
        &router,
        "POST",
        &format!("/api/runs/{run_id}/cancel"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    let requested_at: Option<time::OffsetDateTime> =
        sqlx::query_scalar("select cancel_requested_at from run where id = $1::uuid")
            .bind(&run_id)
            .fetch_one(&pool)
            .await
            .expect("the run is readable");
    assert!(requested_at.is_none(), "a refused cancel must not stamp the run");
    assert!(
        !common::audit_event_exists(&pool, "run.cancel_requested", &temporal_run_id).await,
        "a refused cancel must write no audit row"
    );
}

#[tokio::test]
async fn cancelling_a_running_run_stamps_it_and_writes_an_audit_event() {
    let (router, pool) = common::router_and_pool().await;
    let (run_id, temporal_run_id) = insert_run(&pool, "running").await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-operator").await;

    let (status, body) = common::request(
        &router,
        "POST",
        &format!("/api/runs/{run_id}/cancel"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["cancel_requested_at"].is_string(), "{body}");
    assert!(body["cancel_requested_by"]["subject"].is_string(), "{body}");
    assert_eq!(body["status"], "running", "the stamp does not change the state: {body}");

    let requested_by: Option<sqlx::types::Uuid> =
        sqlx::query_scalar("select cancel_requested_by_principal_id from run where id = $1::uuid")
            .bind(&run_id)
            .fetch_one(&pool)
            .await
            .expect("the run is readable");
    assert!(requested_by.is_some(), "the requester must be recorded");
    assert!(
        common::audit_event_exists(&pool, "run.cancel_requested", &temporal_run_id).await,
        "the request must write an audit row targeting the run's temporal run id"
    );
}

#[tokio::test]
async fn the_detail_exposes_the_cancellation_request() {
    let (router, pool) = common::router_and_pool().await;
    let (run_id, _) = insert_run(&pool, "running").await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-operator").await;

    let (cancel_status, _) = common::request(
        &router,
        "POST",
        &format!("/api/runs/{run_id}/cancel"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(cancel_status, StatusCode::OK);

    let (status, body) =
        common::request(&router, "GET", &format!("/api/runs/{run_id}"), Some(&cookie), None).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["run"]["cancel_requested_at"].is_string(), "{body}");
    assert!(
        body["run"]["cancel_requested_by"]["display_name"].is_string(),
        "the detail must name who asked: {body}"
    );
}

#[tokio::test]
async fn an_admin_may_cancel_a_running_run() {
    let (router, pool) = common::router_and_pool().await;
    let (run_id, _) = insert_run(&pool, "running").await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;

    let (status, body) = common::request(
        &router,
        "POST",
        &format!("/api/runs/{run_id}/cancel"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
}

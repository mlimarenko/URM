//! Integration tests for `migrations/0001_init.sql`: the two nullable
//! cancellation columns on `run`, their `on delete set null` reference to
//! `principal`, and the `runs.cancel` permission seeded for operators and
//! admins only.
//!
//! These need a reachable Postgres: `URM_API_DATABASE_URL` must point at one
//! that the calling role may migrate (CI's `quality:rust:test`/`:coverage`
//! carry the `postgres` service for this).

use sqlx::{PgPool, Row as _};

mod common;

/// Inserts a minimal `running` run and returns its id.
async fn insert_running_run(pool: &PgPool, marker: &str) -> sqlx::types::Uuid {
    sqlx::query_scalar(
        "insert into run \
         (temporal_workflow_id, temporal_run_id, workflow_type, status, started_at) \
         values ('workflow', $1, $2, 'running', now()) \
         returning id",
    )
    .bind(format!("cancel-migration-{}", common::unique_suffix()))
    .bind(marker)
    .fetch_one(pool)
    .await
    .expect("inserting a run succeeds")
}

async fn insert_principal(pool: &PgPool) -> sqlx::types::Uuid {
    sqlx::query_scalar(
        "insert into principal (subject, display_name) values ($1, 'Canceller') returning id",
    )
    .bind(format!("cancel-principal-{}", common::unique_suffix()))
    .fetch_one(pool)
    .await
    .expect("inserting a principal succeeds")
}

#[tokio::test]
async fn migration_seeds_runs_cancel_for_admin_and_operator_only() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let permission_exists: bool =
        sqlx::query_scalar("select exists(select 1 from permission where name = 'runs.cancel')")
            .fetch_one(&pool)
            .await
            .expect("permission is readable");
    assert!(permission_exists, "the runs.cancel permission must be seeded");

    let granted: i64 = sqlx::query_scalar(
        "select count(*) from role_permission rp \
         join role r on r.id = rp.role_id \
         join permission p on p.id = rp.permission_id \
         where p.name = 'runs.cancel' and r.name in ('urm-admin', 'urm-operator')",
    )
    .fetch_one(&pool)
    .await
    .expect("role_permission is readable");
    assert_eq!(granted, 2, "admin and operator must each be granted runs.cancel");

    let auditor_has_it: bool = sqlx::query_scalar(
        "select exists( \
           select 1 from role_permission rp \
           join role r on r.id = rp.role_id \
           join permission p on p.id = rp.permission_id \
           where r.name = 'urm-readonly' and p.name = 'runs.cancel' \
         )",
    )
    .fetch_one(&pool)
    .await
    .expect("role_permission is readable");
    assert!(!auditor_has_it, "auditor reads history but must not be able to stop a run");
}

#[tokio::test]
async fn cancellation_columns_default_to_null() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let run_id = insert_running_run(&pool, "test.run.cancel.defaults").await;

    let row = sqlx::query(
        "select cancel_requested_at, cancel_requested_by_principal_id from run where id = $1",
    )
    .bind(run_id)
    .fetch_one(&pool)
    .await
    .expect("the run is readable");

    let requested_at: Option<time::OffsetDateTime> = row.get("cancel_requested_at");
    let requested_by: Option<sqlx::types::Uuid> = row.get("cancel_requested_by_principal_id");
    assert!(requested_at.is_none(), "a fresh run has no cancellation request");
    assert!(requested_by.is_none(), "a fresh run names no requester");
}

#[tokio::test]
async fn a_cancellation_stamps_the_run_with_its_requester() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let run_id = insert_running_run(&pool, "test.run.cancel.stamp").await;
    let principal_id = insert_principal(&pool).await;

    sqlx::query(
        "update run set cancel_requested_at = now(), cancel_requested_by_principal_id = $2 \
         where id = $1",
    )
    .bind(run_id)
    .bind(principal_id)
    .execute(&pool)
    .await
    .expect("stamping the cancellation succeeds");

    let row = sqlx::query(
        "select cancel_requested_at, cancel_requested_by_principal_id from run where id = $1",
    )
    .bind(run_id)
    .fetch_one(&pool)
    .await
    .expect("the run is readable");

    let requested_at: Option<time::OffsetDateTime> = row.get("cancel_requested_at");
    let requested_by: Option<sqlx::types::Uuid> = row.get("cancel_requested_by_principal_id");
    assert!(requested_at.is_some(), "the request time must be recorded");
    assert_eq!(requested_by, Some(principal_id), "the requester must be recorded");
}

#[tokio::test]
async fn deleting_the_requester_keeps_the_stamp_and_clears_the_reference() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let run_id = insert_running_run(&pool, "test.run.cancel.on-delete").await;
    let principal_id = insert_principal(&pool).await;

    sqlx::query(
        "update run set cancel_requested_at = now(), cancel_requested_by_principal_id = $2 \
         where id = $1",
    )
    .bind(run_id)
    .bind(principal_id)
    .execute(&pool)
    .await
    .expect("stamping the cancellation succeeds");

    sqlx::query("delete from principal where id = $1")
        .bind(principal_id)
        .execute(&pool)
        .await
        .expect("deleting the principal succeeds");

    let row = sqlx::query(
        "select cancel_requested_at, cancel_requested_by_principal_id from run where id = $1",
    )
    .bind(run_id)
    .fetch_one(&pool)
    .await
    .expect("the run still exists after its requester is deleted");

    let requested_at: Option<time::OffsetDateTime> = row.get("cancel_requested_at");
    let requested_by: Option<sqlx::types::Uuid> = row.get("cancel_requested_by_principal_id");
    assert!(requested_at.is_some(), "the request time is history and must survive the requester");
    assert!(requested_by.is_none(), "the reference must be cleared when the principal is deleted");
}

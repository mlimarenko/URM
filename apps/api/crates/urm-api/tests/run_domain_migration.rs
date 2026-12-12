//! Integration tests for the run-history domain migration: the `run` table,
//! its `status` check constraint, its uniqueness of `temporal_run_id`, the
//! `on delete set null` reference to `source`, and the `runs.read` permission
//! seeded for every role.
//!
//! These need a reachable Postgres: `URM_API_DATABASE_URL` must point at one
//! that the calling role may migrate (CI's `quality:rust:test`/`:coverage`
//! carry the `postgres` service for this).

use sqlx::Row as _;

mod common;

/// Inserts a minimal run row and returns its id. `temporal_run_id` is made
/// unique per call so tests running concurrently against one shared Postgres
/// never collide on the unique constraint.
async fn insert_run(
    pool: &sqlx::PgPool,
    temporal_run_id: &str,
    source_id: Option<sqlx::types::Uuid>,
) -> sqlx::types::Uuid {
    sqlx::query(
        "insert into run \
         (temporal_workflow_id, temporal_run_id, workflow_type, source_id, status, started_at) \
         values ($1, $2, 'urm.sync-source', $3, 'running', now()) \
         returning id",
    )
    .bind("workflow-id")
    .bind(temporal_run_id)
    .bind(source_id)
    .fetch_one(pool)
    .await
    .expect("inserting a run succeeds")
    .get("id")
}

#[tokio::test]
async fn migration_seeds_runs_read_for_every_seeded_role() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let permission_exists: bool =
        sqlx::query_scalar("select exists(select 1 from permission where name = 'runs.read')")
            .fetch_one(&pool)
            .await
            .expect("permission is readable");
    assert!(permission_exists, "the runs.read permission must be seeded");

    let granted: i64 = sqlx::query_scalar(
        "select count(*) from role_permission rp \
         join role r on r.id = rp.role_id \
         join permission p on p.id = rp.permission_id \
         where p.name = 'runs.read' and r.name in ('urm-admin', 'urm-operator', 'urm-readonly')",
    )
    .fetch_one(&pool)
    .await
    .expect("role_permission is readable");
    assert_eq!(
        granted, 3,
        "urm-admin, urm-operator and urm-readonly must each be granted runs.read"
    );
}

#[tokio::test]
async fn run_status_is_constrained_to_the_known_states() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    // A valid insert first: without it this test would pass vacuously on a
    // database where `run` does not exist yet, because the rejected insert
    // also returns an error.
    insert_run(&pool, &format!("valid-{}", common::unique_suffix()), None).await;

    let result = sqlx::query(
        "insert into run \
         (temporal_workflow_id, temporal_run_id, workflow_type, status, started_at) \
         values ('workflow', $1, 'urm.sync-source', 'sideways', now())",
    )
    .bind(format!("bad-status-{}", common::unique_suffix()))
    .execute(&pool)
    .await;

    assert!(result.is_err(), "a status outside the check constraint must be rejected");
}

#[tokio::test]
async fn temporal_run_id_is_unique() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let temporal_run_id = format!("unique-{}", common::unique_suffix());
    insert_run(&pool, &temporal_run_id, None).await;

    let result = sqlx::query(
        "insert into run \
         (temporal_workflow_id, temporal_run_id, workflow_type, status, started_at) \
         values ('workflow', $1, 'urm.sync-source', 'running', now())",
    )
    .bind(&temporal_run_id)
    .execute(&pool)
    .await;

    assert!(result.is_err(), "temporal_run_id must be unique");
}

#[tokio::test]
async fn deleting_a_source_keeps_the_run_and_clears_its_source() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let source_name = format!("runs-migration-{}", common::unique_suffix());
    let source_id = common::insert_source(&pool, &source_name).await;
    let run_id =
        insert_run(&pool, &format!("source-{}", common::unique_suffix()), Some(source_id)).await;

    sqlx::query("delete from source where id = $1")
        .bind(source_id)
        .execute(&pool)
        .await
        .expect("deleting a source succeeds");

    let source_id: Option<sqlx::types::Uuid> =
        sqlx::query_scalar("select source_id from run where id = $1")
            .bind(run_id)
            .fetch_one(&pool)
            .await
            .expect("the run still exists after its source is deleted");
    assert!(source_id.is_none(), "deleting the source must set the run's source_id to null");
}

#[tokio::test]
async fn migration_is_idempotent_when_reapplied() {
    let url = common::database_url();

    urm_api::connect(&url).await.expect("the first migration run applies cleanly");
    urm_api::connect(&url)
        .await
        .expect("a second run against an already-migrated database does not fail");
}

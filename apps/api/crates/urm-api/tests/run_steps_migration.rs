//! Integration tests for the canonical run-steps domain
//! (`migrations/0001_init.sql` for the table, `0037_run_step_journal_identity.sql`
//! and `0038_journal_attempt_metadata_owner.sql` for its URM-121 shape): the
//! `run_step` table carries identity `(run_id, node_id, phase)` plus a display
//! `name`; node and phase are mandatory,
//! uniqueness is `(run_id, node_id, phase)`, and the reference to `run` cascades.
//! The pre-journal columns (`status`, `started_at`, `finished_at`, `detail`,
//! `inputs`, `outputs`, `attempt`, `max_attempts`) and their `run_step_run_idx`
//! are deliberately gone — attempt metadata lives in `run_step_attempt`.
//!
//! These need a reachable Postgres: `URM_API_DATABASE_URL` must point at one
//! that the calling role may migrate.

use sqlx::Row as _;

mod common;

/// Inserts a minimal run row and returns its id. `temporal_run_id` is unique
/// per call so tests running concurrently against one shared Postgres never
/// collide on the unique constraint.
async fn insert_run(pool: &sqlx::PgPool, temporal_run_id: &str) -> sqlx::types::Uuid {
    sqlx::query_scalar(
        "insert into run \
         (temporal_workflow_id, temporal_run_id, workflow_type, status, started_at) \
         values ('workflow-id', $1, 'urm.sync-source', 'running', now()) \
         returning id",
    )
    .bind(temporal_run_id)
    .fetch_one(pool)
    .await
    .expect("inserting a run succeeds")
}

/// Nullable fixture inputs prove the mandatory identity boundary rejects null.
struct StepSeed<'a> {
    node_id: Option<&'a str>,
    phase: Option<&'a str>,
    name: &'a str,
}

/// A recorded step: identity present, no snapshot.
fn recorded<'a>(node_id: &'a str, phase: &'a str, name: &'a str) -> StepSeed<'a> {
    StepSeed { node_id: Some(node_id), phase: Some(phase), name }
}

async fn insert_step(
    pool: &sqlx::PgPool,
    run_id: sqlx::types::Uuid,
    seed: StepSeed<'_>,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("select id from run where id=$1 for update").bind(run_id).execute(&mut *tx).await?;
    sqlx::query(
        "insert into run_step (run_id, node_id, phase, name) \
          values ($1, $2, $3, $4)",
    )
    .bind(run_id)
    .bind(seed.node_id)
    .bind(seed.phase)
    .bind(seed.name)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

#[tokio::test]
async fn migration_creates_the_run_step_table_and_its_identity_index() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let table_exists: bool =
        sqlx::query_scalar("select to_regclass('public.run_step') is not null")
            .fetch_one(&pool)
            .await
            .expect("catalog is readable");
    assert!(table_exists, "the run_step table must exist");

    let indexdef: String = sqlx::query_scalar(
        "select indexdef from pg_indexes \
         where tablename = 'run_step' and indexname = 'run_step_identity_key'",
    )
    .fetch_one(&pool)
    .await
    .expect("run_step_identity_key must exist");
    assert!(
        indexdef.contains("run_id") && indexdef.contains("node_id") && indexdef.contains("phase"),
        "run_step_identity_key must index the canonical identity: {indexdef}"
    );

    // 0038 drops the pre-journal `run_step_run_idx` together with its
    // `started_at` column; the identity uniqueness is the step table's index.
    let stale: bool = sqlx::query_scalar(
        "select exists(select 1 from pg_indexes \
         where tablename = 'run_step' and indexname = 'run_step_run_idx')",
    )
    .fetch_one(&pool)
    .await
    .expect("pg_indexes is readable");
    assert!(!stale, "0038 dropped run_step_run_idx with the started_at column");
}

#[tokio::test]
async fn run_step_requires_complete_identity() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let run_id = insert_run(&pool, &format!("step-shape-{}", common::unique_suffix())).await;

    // A recorded identity (node_id + phase, no snapshot) is the new write path.
    insert_step(&pool, run_id, recorded("urn:node:a", "execution", "urm.load-source"))
        .await
        .expect("a recorded step is accepted");

    let missing = StepSeed { node_id: None, phase: None, name: "urm.missing" };
    assert!(
        insert_step(&pool, run_id, missing).await.is_err(),
        "missing identity must be rejected"
    );

    // A half identity (node_id without phase) is neither form.
    let half = StepSeed { node_id: Some("urn:node:c"), phase: None, name: "urm.half" };
    assert!(
        insert_step(&pool, run_id, half).await.is_err(),
        "node_id without phase must be rejected"
    );
}

#[tokio::test]
async fn a_step_identity_is_unique_per_run() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let run_id = insert_run(&pool, &format!("step-unique-{}", common::unique_suffix())).await;
    insert_step(&pool, run_id, recorded("urn:node:a", "execution", "urm.load-source"))
        .await
        .expect("the first step is accepted");

    // The same (run_id, node_id, phase) is one step, whatever its label.
    let duplicate = insert_step(&pool, run_id, recorded("urn:node:a", "execution", "urm.renamed"));
    assert!(duplicate.await.is_err(), "(run_id, node_id, phase) must be unique");

    // Two phases of one node coexist: execution and its compensation.
    insert_step(&pool, run_id, recorded("urn:node:a", "compensation", "urm.load-source"))
        .await
        .expect("a second phase of the same node is a different step");
}

#[tokio::test]
async fn step_fixture_acquires_parent_before_writing_child() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let run_id = insert_run(&pool, &format!("step-parent-{}", common::unique_suffix())).await;
    let mut holder = pool.begin().await.expect("parent barrier transaction");
    let holder_pid: i32 = sqlx::query_scalar("select pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await
        .expect("parent holder backend");
    sqlx::query("select id from run where id=$1 for update")
        .bind(run_id)
        .execute(&mut *holder)
        .await
        .expect("parent lock acquired");
    let writer = {
        let pool = pool.clone();
        tokio::spawn(async move {
            insert_step(&pool, run_id, recorded("urn:node:a", "execution", "urm.load-source")).await
        })
    };
    // Observe the actual lock queue; a child-first INSERT instead ends with
    // 55P03 immediately because the payload guard cannot acquire a late parent.
    let waited_for_parent = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if writer.is_finished() {
                break false;
            }
            let waiting: bool = sqlx::query_scalar(
                "select exists(select 1 from pg_stat_activity where $1=any(pg_blocking_pids(pid)))",
            )
            .bind(holder_pid)
            .fetch_one(&pool)
            .await
            .expect("parent lock queue observation");
            if waiting {
                break true;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("fixture reaches the parent barrier");
    holder.rollback().await.expect("release parent barrier");
    let result = writer.await.expect("fixture task completed");
    assert!(waited_for_parent, "fixture must acquire its parent before writing the child");
    result.expect("parent-first fixture write succeeds without retry");
}

#[tokio::test]
async fn the_same_node_belongs_to_different_runs() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let first = insert_run(&pool, &format!("step-runs-a-{}", common::unique_suffix())).await;
    let second = insert_run(&pool, &format!("step-runs-b-{}", common::unique_suffix())).await;

    insert_step(&pool, first, recorded("urn:node:a", "execution", "urm.load-source"))
        .await
        .expect("the step of the first run is accepted");
    insert_step(&pool, second, recorded("urn:node:a", "execution", "urm.load-source"))
        .await
        .expect("the same node under another run is a different step");
}

#[tokio::test]
async fn deleting_a_run_cascades_to_its_steps() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let run_id = insert_run(&pool, &format!("step-cascade-{}", common::unique_suffix())).await;
    insert_step(&pool, run_id, recorded("urn:node:a", "execution", "urm.load-source"))
        .await
        .expect("the step is accepted");

    sqlx::query("delete from run where id = $1")
        .bind(run_id)
        .execute(&pool)
        .await
        .expect("deleting the run succeeds");

    let remaining: i64 = sqlx::query_scalar("select count(*) from run_step where run_id = $1")
        .bind(run_id)
        .fetch_one(&pool)
        .await
        .expect("run_step is readable");
    assert_eq!(remaining, 0, "a step must not outlive its run");
}

#[tokio::test]
async fn a_step_requires_a_known_run() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let unknown_run: sqlx::types::Uuid =
        "99999999-9999-4999-8999-999999999999".parse().expect("a well-formed uuid");

    let result =
        insert_step(&pool, unknown_run, recorded("urn:node:a", "execution", "urm.load-source"))
            .await;

    assert!(result.is_err(), "run_id must reference an existing run");
}

#[tokio::test]
async fn run_step_keeps_only_identity_columns() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let run_id = insert_run(&pool, &format!("step-columns-{}", common::unique_suffix())).await;
    insert_step(&pool, run_id, recorded("urn:node:a", "execution", "urm.push-snapshot"))
        .await
        .expect("step inserted");

    let columns: Vec<String> = sqlx::query(
        "select attname from pg_attribute \
         where attrelid = 'run_step'::regclass and attnum > 0 and not attisdropped",
    )
    .fetch_all(&pool)
    .await
    .expect("pg_attribute is readable")
    .into_iter()
    .map(|row| row.get::<String, _>("attname"))
    .collect();

    for canonical in ["id", "run_id", "node_id", "phase", "name"] {
        assert!(columns.iter().any(|column| column == canonical), "run_step must keep {canonical}");
    }
    for dropped in [
        "status",
        "started_at",
        "finished_at",
        "detail",
        "inputs",
        "outputs",
        "attempt",
        "max_attempts",
    ] {
        assert!(
            !columns.iter().any(|column| column == dropped),
            "run_step must not keep the dropped column {dropped}: {columns:?}"
        );
    }
}

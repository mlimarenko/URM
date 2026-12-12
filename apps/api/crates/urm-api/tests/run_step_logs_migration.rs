//! Integration tests for the canonical post-URM-121 journal schema, produced
//! by `migrations/0001_init.sql`,
//! `0038_journal_attempt_metadata_owner.sql` and
//! `0039_journal_open_fingerprint.sql`:
//!
//! - `run_step` keeps identity `(run_id, node_id, phase, occurrence)`, the display
//!   `name` and accepted resource inputs; every attempt metadata column
//!   (`status`, `started_at`, `finished_at`, `detail`, `inputs`, `outputs`,
//!   `attempt`, `max_attempts`) is dropped.
//! - `run_step_attempt` is the single metadata owner: `unique (step_id,
//!   attempt)`, the `max_attempts >= attempt >= 1` bounds, and a `bytea NOT
//!   NULL` `open_fingerprint`.
//! - `run_step_log` keys on `(step_id, attempt, seq)` — no `run_id`/
//!   `step_name` — with its level and positivity checks.
//! - deleting a run cascades to its steps, attempts and log lines.
//!
//! These need a reachable Postgres: `URM_API_DATABASE_URL` must point at one
//! that the calling role may migrate.

use sqlx::Row as _;

mod common;

#[sqlx::test]
async fn step_fixture_waits_for_the_parent_lock_before_inserting(pool: sqlx::PgPool) {
    let run_id = insert_run(&pool, "fixture-parent-lock-regression").await;
    let mut parent = pool.begin().await.expect("parent transaction");
    sqlx::query("select id from run where id=$1 for update")
        .bind(run_id)
        .fetch_one(&mut *parent)
        .await
        .expect("parent lock held");
    let child_pool = pool.clone();
    let (started, ready) = tokio::sync::oneshot::channel();
    let mut child = tokio::spawn(async move {
        started.send(()).expect("test is waiting for child");
        insert_step(&child_pool, run_id, "node", "execution", "label").await
    });
    ready.await.expect("child started");
    match tokio::time::timeout(std::time::Duration::from_millis(500), &mut child).await {
        Err(_) => {}
        Ok(Ok(Err(error))) => panic!(
            "fixture must wait before child INSERT; early SQLSTATE={}",
            error
                .as_database_error()
                .and_then(sqlx::error::DatabaseError::code)
                .unwrap_or_default()
        ),
        Ok(Ok(Ok(_))) => {
            panic!("child INSERT cannot succeed while another transaction owns its parent")
        }
        Ok(Err(_)) => panic!("child fixture task failed"),
    }
    parent.commit().await.expect("release parent lock");
    tokio::time::timeout(std::time::Duration::from_secs(5), child)
        .await
        .expect("child completes after parent release")
        .expect("child task joined")
        .expect("recorded step is accepted after parent release");
}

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

/// Inserts a canonical recorded step and returns its id.
async fn insert_step(
    pool: &sqlx::PgPool,
    run_id: sqlx::types::Uuid,
    node_id: &str,
    phase: &str,
    name: &str,
) -> Result<sqlx::types::Uuid, sqlx::Error> {
    let mut tx = lock_run_parent(pool, run_id).await?;
    let result = sqlx::query_scalar(
        "insert into run_step (run_id, node_id, phase, name) values ($1, $2, $3, $4) returning id",
    )
    .bind(run_id)
    .bind(node_id)
    .bind(phase)
    .bind(name)
    .fetch_one(&mut *tx)
    .await;
    finish_journal_insert(tx, result).await
}

/// A failed INSERT owns its parent lock until rollback has completed.
async fn finish_journal_insert<T>(
    tx: sqlx::Transaction<'_, sqlx::Postgres>,
    result: Result<T, sqlx::Error>,
) -> Result<T, sqlx::Error> {
    match result {
        Ok(value) => {
            tx.commit().await?;
            Ok(value)
        }
        Err(error) => {
            tx.rollback().await?;
            Err(error)
        }
    }
}

async fn lock_run_parent(
    pool: &sqlx::PgPool,
    run_id: sqlx::types::Uuid,
) -> Result<sqlx::Transaction<'_, sqlx::Postgres>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let locked = sqlx::query("select id from run where id=$1 for update")
        .bind(run_id)
        .fetch_one(&mut *tx)
        .await;
    if let Err(error) = locked {
        tx.rollback().await?;
        return Err(error);
    }
    Ok(tx)
}

async fn lock_attempt_parent(
    pool: &sqlx::PgPool,
    step_id: sqlx::types::Uuid,
) -> Result<sqlx::Transaction<'_, sqlx::Postgres>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    // An unknown step remains unknown: the child INSERT still proves its FK rejection.
    let locked = sqlx::query(
        "select r.id from run r join run_step s on s.run_id=r.id where s.id=$1 for update of r",
    )
    .bind(step_id)
    .fetch_optional(&mut *tx)
    .await;
    if let Err(error) = locked {
        tx.rollback().await?;
        return Err(error);
    }
    Ok(tx)
}

async fn insert_attempt(
    pool: &sqlx::PgPool,
    step_id: sqlx::types::Uuid,
    attempt: i32,
    max_attempts: i32,
) -> Result<(), sqlx::Error> {
    let mut tx = lock_attempt_parent(pool, step_id).await?;
    let result = sqlx::query(
        "insert into run_step_attempt \
         (step_id, attempt, max_attempts, status, started_at, open_fingerprint) \
         values ($1, $2, $3, 'running', now(), sha256(convert_to('fixture opening', 'UTF8')))",
    )
    .bind(step_id)
    .bind(attempt)
    .bind(max_attempts)
    .execute(&mut *tx)
    .await
    .map(|_| ());
    finish_journal_insert(tx, result).await
}

/// Inserts an attempt without `open_fingerprint` — used only to prove the
/// column is `NOT NULL`.
async fn insert_attempt_without_fingerprint(
    pool: &sqlx::PgPool,
    step_id: sqlx::types::Uuid,
) -> Result<(), sqlx::Error> {
    let mut tx = lock_attempt_parent(pool, step_id).await?;
    let result = sqlx::query(
        "insert into run_step_attempt (step_id, attempt, max_attempts, status, started_at) \
         values ($1, 1, 1, 'running', now())",
    )
    .bind(step_id)
    .execute(&mut *tx)
    .await
    .map(|_| ());
    finish_journal_insert(tx, result).await
}

async fn insert_log(
    pool: &sqlx::PgPool,
    step_id: sqlx::types::Uuid,
    attempt: i32,
    seq: i32,
    level: &str,
) -> Result<(), sqlx::Error> {
    let mut tx = lock_attempt_parent(pool, step_id).await?;
    let result = sqlx::query(
        "insert into run_step_log (step_id, attempt, seq, at, level, message) \
         values ($1, $2, $3, now(), $4, 'line')",
    )
    .bind(step_id)
    .bind(attempt)
    .bind(seq)
    .bind(level)
    .execute(&mut *tx)
    .await
    .map(|_| ());
    finish_journal_insert(tx, result).await
}

/// Column names of `table`, in physical order (dropped columns excluded).
async fn columns(pool: &sqlx::PgPool, table: &str) -> Vec<String> {
    sqlx::query_scalar(
        "select attname from pg_attribute \
         where attrelid = to_regclass($1) and attnum > 0 and not attisdropped order by attnum",
    )
    .bind(table)
    .fetch_all(pool)
    .await
    .expect("the catalog is readable")
}

/// Primary-key column names of `table`, in key order.
async fn primary_key_columns(pool: &sqlx::PgPool, table: &str) -> Vec<String> {
    sqlx::query_scalar(
        "select a.attname from pg_index i \
         join pg_attribute a on a.attrelid = i.indrelid and a.attnum = any(i.indkey) \
         where i.indrelid = to_regclass($1) and i.indisprimary \
         order by array_position(i.indkey, a.attnum)",
    )
    .bind(table)
    .fetch_all(pool)
    .await
    .expect("the catalog is readable")
}

async fn constraint_exists(pool: &sqlx::PgPool, table: &str, name: &str) -> bool {
    sqlx::query_scalar(
        "select exists(select 1 from pg_constraint \
         where conrelid = to_regclass($1) and conname = $2)",
    )
    .bind(table)
    .bind(name)
    .fetch_one(pool)
    .await
    .expect("the catalog is readable")
}

#[tokio::test]
async fn run_step_keeps_identity_and_accepted_inputs() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let cols = columns(&pool, "public.run_step").await;

    assert_eq!(
        cols,
        vec!["id", "run_id", "name", "node_id", "phase", "occurrence", "accepted_inputs"],
        "0015 adds occurrence and accepted inputs to the canonical run_step schema"
    );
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
            !cols.iter().any(|column| column == dropped),
            "run_step.{dropped} was moved to run_step_attempt and must be gone"
        );
    }
}

#[tokio::test]
async fn run_step_identity_shape_is_enforced() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let run_id = insert_run(&pool, &format!("mig-shape-{}", common::unique_suffix())).await;

    // Recorded: node_id and phase set, no snapshot.
    insert_step(&pool, run_id, "recorded", "execution", "label")
        .await
        .expect("a recorded identity is a valid shape");
    // node_id without phase is neither shape.
    let mut tx = lock_run_parent(&pool, run_id).await.expect("lock parent first");
    let no_phase =
        sqlx::query("insert into run_step (run_id, node_id, name) values ($1, 'n', 'l')")
            .bind(run_id)
            .execute(&mut *tx)
            .await;
    let no_phase = finish_journal_insert(tx, no_phase).await;
    assert!(no_phase.is_err(), "node_id without phase is neither recorded nor historical");

    // Neither shape: all three identity fields null.
    let mut tx = lock_run_parent(&pool, run_id).await.expect("lock parent first");
    let neither = sqlx::query("insert into run_step (run_id, name) values ($1, 'l')")
        .bind(run_id)
        .execute(&mut *tx)
        .await;
    let neither = finish_journal_insert(tx, neither).await;
    assert!(neither.is_err(), "a row with no identity and no snapshot is rejected");
}

#[tokio::test]
async fn run_step_identity_is_unique_per_node_and_phase() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let run_id = insert_run(&pool, &format!("mig-unique-{}", common::unique_suffix())).await;

    assert!(
        constraint_exists(&pool, "public.run_step", "run_step_identity_key").await,
        "the identity uniqueness constraint must exist"
    );

    insert_step(&pool, run_id, "node", "execution", "same label")
        .await
        .expect("the first identity is accepted");
    assert!(
        insert_step(&pool, run_id, "node", "execution", "same label").await.is_err(),
        "the same (run_id, node_id, phase) must not insert twice"
    );
    insert_step(&pool, run_id, "node", "compensation", "same label")
        .await
        .expect("the same node's other phase is a distinct step");
    insert_step(&pool, run_id, "other", "execution", "same label")
        .await
        .expect("the same label on a distinct identity is allowed");
}

#[tokio::test]
async fn run_step_log_keys_on_step_attempt_seq_without_legacy_columns() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    assert_eq!(
        primary_key_columns(&pool, "public.run_step_log").await,
        vec!["step_id", "attempt", "seq"],
        "0037 re-keys the log on (step_id, attempt, seq)"
    );
    let cols = columns(&pool, "public.run_step_log").await;
    for legacy in ["run_id", "step_name"] {
        assert!(
            !cols.iter().any(|column| column == legacy),
            "run_step_log.{legacy} was dropped by 0037"
        );
    }
    for canonical in
        ["step_id", "attempt", "seq", "at", "level", "message", "stream", "tool", "provider"]
    {
        assert!(
            cols.iter().any(|column| column == canonical),
            "run_step_log.{canonical} is missing"
        );
    }
}

#[tokio::test]
async fn run_step_log_level_and_positivity_are_constrained() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let run_id = insert_run(&pool, &format!("mig-log-{}", common::unique_suffix())).await;
    let step_id = insert_step(&pool, run_id, "node", "execution", "label")
        .await
        .expect("the step is inserted");
    insert_attempt(&pool, step_id, 1, 1).await.expect("the attempt is recorded");

    insert_log(&pool, step_id, 1, 1, "debug").await.expect("a valid line is accepted");
    assert!(insert_log(&pool, step_id, 1, 2, "fatal").await.is_err(), "an unknown level must fail");
    assert!(insert_log(&pool, step_id, 0, 1, "debug").await.is_err(), "attempt 0 must be rejected");
    assert!(insert_log(&pool, step_id, 1, 0, "debug").await.is_err(), "seq 0 must be rejected");
    // The primary key is the ingest's idempotency key: one line per ordinal.
    assert!(
        insert_log(&pool, step_id, 1, 1, "debug").await.is_err(),
        "a repeated (step_id, attempt, seq) must conflict"
    );
}

#[tokio::test]
async fn run_step_attempt_is_unique_bounded_and_fingerprinted() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let run_id = insert_run(&pool, &format!("mig-attempt-{}", common::unique_suffix())).await;
    let step_id = insert_step(&pool, run_id, "node", "execution", "label")
        .await
        .expect("the step is inserted");

    let fingerprint_type: String = sqlx::query_scalar(
        "select format_type(a.atttypid, a.atttypmod) from pg_attribute a \
         where a.attrelid = 'public.run_step_attempt'::regclass and a.attname = 'open_fingerprint'",
    )
    .fetch_one(&pool)
    .await
    .expect("the catalog is readable");
    assert_eq!(fingerprint_type, "bytea", "the opening fingerprint is raw bytes");
    let not_null: bool = sqlx::query(
        "select attnotnull from pg_attribute \
         where attrelid = 'public.run_step_attempt'::regclass and attname = 'open_fingerprint'",
    )
    .fetch_one(&pool)
    .await
    .expect("the catalog is readable")
    .get("attnotnull");
    assert!(!not_null, "0054 permits erasing the fingerprint only behind the parent cleanup fence");

    assert!(
        constraint_exists(&pool, "public.run_step_attempt", "run_step_attempt_step_id_attempt_key")
            .await,
        "unique (step_id, attempt) must exist"
    );
    assert!(
        constraint_exists(&pool, "public.run_step_attempt", "run_step_attempt_bounds").await,
        "the max_attempts >= attempt bound must exist"
    );
    assert!(
        constraint_exists(&pool, "public.run_step_attempt", "run_step_attempt_positive").await,
        "the attempt >= 1 bound must exist"
    );

    insert_attempt(&pool, step_id, 1, 3).await.expect("attempt 1 of 3 is valid");
    let mut tx = lock_attempt_parent(&pool, step_id).await.expect("lock parent first");
    let erased = sqlx::query("update run_step_attempt set open_fingerprint=null where step_id=$1")
        .bind(step_id)
        .execute(&mut *tx)
        .await;
    assert!(
        finish_journal_insert(tx, erased).await.is_err(),
        "a retained attempt cannot erase its opening fingerprint without cleanup"
    );
    assert!(
        insert_attempt(&pool, step_id, 1, 3).await.is_err(),
        "the same (step_id, attempt) must not insert twice"
    );
    assert!(insert_attempt(&pool, step_id, 0, 1).await.is_err(), "attempt 0 must be rejected");
    assert!(
        insert_attempt(&pool, step_id, 3, 2).await.is_err(),
        "attempt above max_attempts must be rejected"
    );
    assert!(
        insert_attempt_without_fingerprint(&pool, step_id).await.is_err(),
        "an attempt without an opening fingerprint is rejected"
    );
}

#[tokio::test]
async fn run_step_log_requires_a_known_step() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let unknown_step: sqlx::types::Uuid =
        "99999999-9999-4999-8999-999999999999".parse().expect("a well-formed uuid");

    let result = insert_log(&pool, unknown_step, 1, 1, "info").await;

    assert!(result.is_err(), "step_id must reference an existing run_step");
}

#[tokio::test]
async fn deleting_a_run_cascades_to_steps_attempts_and_logs() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let run_id = insert_run(&pool, &format!("mig-cascade-{}", common::unique_suffix())).await;
    let step_id = insert_step(&pool, run_id, "node", "execution", "label")
        .await
        .expect("the step is inserted");
    insert_attempt(&pool, step_id, 1, 1).await.expect("the attempt is recorded");
    insert_log(&pool, step_id, 1, 1, "info").await.expect("the line is accepted");

    sqlx::query("delete from run where id = $1")
        .bind(run_id)
        .execute(&pool)
        .await
        .expect("deleting the run succeeds");

    let steps: i64 = sqlx::query_scalar("select count(*) from run_step where run_id = $1")
        .bind(run_id)
        .fetch_one(&pool)
        .await
        .expect("run_step is readable");
    let attempts: i64 =
        sqlx::query_scalar("select count(*) from run_step_attempt where step_id = $1")
            .bind(step_id)
            .fetch_one(&pool)
            .await
            .expect("run_step_attempt is readable");
    let logs: i64 = sqlx::query_scalar("select count(*) from run_step_log where step_id = $1")
        .bind(step_id)
        .fetch_one(&pool)
        .await
        .expect("run_step_log is readable");
    assert_eq!(steps, 0, "a step must not outlive its run");
    assert_eq!(attempts, 0, "an attempt must not outlive its run");
    assert_eq!(logs, 0, "a log line must not outlive its run");
}

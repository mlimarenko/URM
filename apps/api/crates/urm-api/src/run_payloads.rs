//! One transactional owner for retained run payload erasure and its fence.
use crate::{
    AppState,
    internal::InternalError,
    rbac::{Guard, RunsDataCleanup},
};
use axum::{
    Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::IntoResponse,
    routing::delete,
};
use serde::Deserialize;
use sqlx::{Row, types::Uuid};
use utoipa::ToSchema;

type Transaction<'a> = sqlx::Transaction<'a, sqlx::Postgres>;

pub(crate) fn router() -> Router<AppState> {
    Router::new().route("/api/runs/{id}/data", delete(delete_run_data))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeleteRunDataInput {
    confirm_run_id: String,
}

pub(crate) async fn ensure_retained(
    tx: &mut Transaction<'_>,
    run: Uuid,
) -> Result<(), InternalError> {
    let removed: bool =
        sqlx::query_scalar("select exists(select 1 from run_payload_cleanup where run_id=$1)")
            .bind(run)
            .fetch_one(&mut **tx)
            .await?;
    if removed {
        return Err(InternalError::PayloadRemoved);
    }
    Ok(())
}

pub(crate) async fn ensure_request_retained(
    tx: &mut Transaction<'_>,
    request: Uuid,
) -> Result<(), InternalError> {
    let removed: bool = sqlx::query_scalar("select exists(select 1 from run r join run_payload_cleanup c on c.run_id=r.id where r.template_run_request_id=$1)")
        .bind(request).fetch_one(&mut **tx).await?;
    if removed {
        return Err(InternalError::PayloadRemoved);
    }
    Ok(())
}

/// Reserve the temporal identity even before its first run report. The same
/// persisted primitive also fences raw binding writes and run insertion.
pub(crate) async fn lock_resource_binding(
    tx: &mut Transaction<'_>,
    temporal: &str,
) -> Result<(), InternalError> {
    sqlx::query("select resource_operation_lock_temporal_binding($1)")
        .bind(temporal)
        .execute(&mut **tx)
        .await
        .map_err(|error| {
            if error.as_database_error().is_some_and(|error| {
                matches!(error.code().as_deref(), Some("55P03" | "25000" | "55000"))
            }) {
                InternalError::Conflict("resource run binding is unavailable".to_owned())
            } else {
                InternalError::from(error)
            }
        })?;
    Ok(())
}

/// A run report may create a missing source-sync row. Existing rows must be
/// parent-locked and fenced; template callers already hold Request first.
pub(crate) async fn ensure_temporal_retained(
    tx: &mut Transaction<'_>,
    temporal: &str,
) -> Result<(), InternalError> {
    if let Some(run) =
        sqlx::query_scalar::<_, Uuid>("select id from run where temporal_run_id=$1 for update")
            .bind(temporal)
            .fetch_optional(&mut **tx)
            .await?
    {
        ensure_retained(tx, run).await?;
    }
    Ok(())
}

pub(crate) async fn lock_run(
    tx: &mut Transaction<'_>,
    run: Uuid,
) -> Result<Option<Uuid>, InternalError> {
    let request: Option<Uuid> =
        sqlx::query_scalar("select template_run_request_id from run where id=$1")
            .bind(run)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(InternalError::RunNotFound)?;
    if let Some(request) = request {
        sqlx::query("select id from template_run_request where id=$1 for update")
            .bind(request)
            .fetch_one(&mut **tx)
            .await?;
    }
    let recorded: Option<Uuid> =
        sqlx::query_scalar("select template_run_request_id from run where id=$1 for update")
            .bind(run)
            .fetch_one(&mut **tx)
            .await?;
    if recorded != request {
        return Err(InternalError::Conflict("run provenance changed".to_owned()));
    }
    Ok(request)
}

async fn lock_children(
    tx: &mut Transaction<'_>,
    run: Uuid,
    request: Option<Uuid>,
) -> Result<(), InternalError> {
    sqlx::query("select id from run_step where run_id=$1 order by id for update")
        .bind(run)
        .fetch_all(&mut **tx)
        .await?;
    sqlx::query("select a.id from run_step_attempt a join run_step s on s.id=a.step_id where s.run_id=$1 order by s.id,a.attempt for update of a")
        .bind(run).fetch_all(&mut **tx).await?;
    sqlx::query("select id from run_form_wait where run_id=$1 order by id for update")
        .bind(run)
        .fetch_all(&mut **tx)
        .await?;
    if let Some(request) = request {
        sqlx::query(
            "select id from secret where payload_owner_request_id=$1 order by id for update",
        )
        .bind(request)
        .fetch_all(&mut **tx)
        .await?;
    }
    Ok(())
}

pub(crate) async fn remove_tools(
    tx: &mut Transaction<'_>,
    step: Uuid,
    attempt: Option<i32>,
) -> Result<u64, InternalError> {
    Ok(sqlx::query(
        "delete from run_tool_result where step_id=$1 and ($2::integer is null or attempt=$2)",
    )
    .bind(step)
    .bind(attempt)
    .execute(&mut **tx)
    .await?
    .rows_affected())
}

/// The narrower permission remains attempt-scoped; full erasure wins on retries.
pub(crate) async fn cleanup_tools(
    pool: &sqlx::PgPool,
    run: Uuid,
    step: Uuid,
    attempt: i32,
    actor: Uuid,
) -> Result<(), InternalError> {
    let mut tx = pool.begin().await?;
    sqlx::query("set local lock_timeout='500ms'").execute(&mut *tx).await?;
    sqlx::query("set local statement_timeout='3s'").execute(&mut *tx).await?;
    lock_run(&mut tx, run).await?;
    crate::run_journal::lock_step_in_run(&mut tx, run, step).await?;
    sqlx::query("select id from run_step_attempt where step_id=$1 and attempt=$2 for update")
        .bind(step)
        .bind(attempt)
        .fetch_optional(&mut *tx)
        .await?;
    let row = sqlx::query("select status,temporal_run_id from run where id=$1")
        .bind(run)
        .fetch_one(&mut *tx)
        .await?;
    if row.get::<String, _>("status") == "running" {
        return Err(InternalError::Conflict(
            "tool results can only be cleaned once the run finished".to_owned(),
        ));
    }
    let reason: Option<String> =
        sqlx::query_scalar("select run_payload_cleanup_unavailable_reason($1)")
            .bind(run)
            .fetch_one(&mut *tx)
            .await?;
    if reason.as_deref() == Some("resource_operation_retained") {
        return Err(InternalError::Conflict("resource operation data is retained".to_owned()));
    }
    let cleaned: bool = sqlx::query_scalar("select exists(select 1 from run_payload_cleanup where run_id=$1 and output_at is not null) or exists(select 1 from run_step_tool_cleanup where step_id=$2 and attempt=$3)")
        .bind(run).bind(step).bind(attempt).fetch_one(&mut *tx).await?;
    if !cleaned {
        let deleted = remove_tools(&mut tx, step, Some(attempt)).await?;
        sqlx::query("insert into run_step_tool_cleanup(step_id,attempt,cleaned_by_principal_id) values ($1,$2,$3)")
            .bind(step).bind(attempt).bind(actor).execute(&mut *tx).await?;
        let temporal: String = row.get("temporal_run_id");
        let target = format!("run {temporal} step {step} attempt {attempt} deleted {deleted}");
        sqlx::query("insert into audit_event(actor_principal_id,action,target,run_id) values ($1,'run.tools.cleaned',$2,$3)")
            .bind(actor).bind(target).bind(run).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

#[derive(Clone, Copy, Default)]
pub(crate) struct CleanupClasses {
    pub(crate) payload: bool,
    pub(crate) logs: bool,
    pub(crate) outputs: bool,
}

type CleanupCutoffs = (Option<i32>, Option<i32>, Option<i32>);

async fn erase_request_payload(
    tx: &mut Transaction<'_>,
    request: Uuid,
) -> Result<(), InternalError> {
    sqlx::query("delete from template_run_resource_context where request_id=$1")
        .bind(request)
        .execute(&mut **tx)
        .await?;
    sqlx::query("update secret set ciphertext=null,nonce=null,key_version=null where payload_owner_request_id=$1").bind(request).execute(&mut **tx).await?;
    sqlx::query("update template_run_child set input_fingerprint=null where (parent_request_id=$1 or child_request_id=$1) and input_fingerprint is not null")
        .bind(request).execute(&mut **tx).await?;
    Ok(())
}

async fn erase_request(
    tx: &mut Transaction<'_>,
    request: Uuid,
    classes: CleanupClasses,
) -> Result<(), InternalError> {
    sqlx::query("update template_run_request set variables=case when $2 then '{}'::jsonb else variables end, install_vars=case when $2 then '{}'::jsonb else install_vars end, error=case when $3 then null else error end, dry_result=retention_scrub_dry(dry_result,$2,$3,$4) where id=$1")
        .bind(request)
        .bind(classes.payload).bind(classes.logs).bind(classes.outputs)
        .execute(&mut **tx)
        .await?;
    if classes.payload {
        erase_request_payload(tx, request).await?;
    }
    Ok(())
}

async fn erase(
    tx: &mut Transaction<'_>,
    run: Uuid,
    request: Option<Uuid>,
    classes: CleanupClasses,
) -> Result<(), InternalError> {
    if classes.outputs {
        let steps: Vec<Uuid> =
            sqlx::query_scalar("select id from run_step where run_id=$1 order by id")
                .bind(run)
                .fetch_all(&mut **tx)
                .await?;
        for step in steps {
            remove_tools(tx, step, None).await?;
        }
    }
    sqlx::query(
        "delete from run_step_log where step_id in (select id from run_step where run_id=$1) and ((stream='log' and $2) or (stream in ('stdout','stderr') and $3))",
    )
    .bind(run)
    .bind(classes.logs)
    .bind(classes.outputs)
    .execute(&mut **tx)
    .await?;
    sqlx::query("update run_step_attempt set detail=case when $3 then null else detail end,inputs=case when $2 then null else inputs end,outputs=case when $4 then null else outputs end,open_fingerprint=case when $2 or $3 then null else open_fingerprint end where step_id in (select id from run_step where run_id=$1)")
        .bind(run).bind(classes.payload).bind(classes.logs).bind(classes.outputs).execute(&mut **tx).await?;
    if classes.payload {
        sqlx::query("update run_step set accepted_inputs=null where run_id=$1")
            .bind(run)
            .execute(&mut **tx)
            .await?;
        sqlx::query("update run_form_wait set payload_removed=true,values=null,initial_values=null,diagnostics=null,decision=null,input_fingerprint_ciphertext=null,input_fingerprint_nonce=null,input_fingerprint_key_version=null where run_id=$1")
            .bind(run).execute(&mut **tx).await?;
    }
    if let Some(request) = request {
        erase_request(tx, request, classes).await?;
    }
    if classes.logs {
        sqlx::query("update run set error=null where id=$1").bind(run).execute(&mut **tx).await?;
    }
    Ok(())
}

#[utoipa::path(delete, path="/api/runs/{id}/data", tag="runs", security(("session"=[])),
    params(("id"=String,Path)), request_body=DeleteRunDataInput,
    responses((status=204),(status=400,body=String),(status=401,body=String),(status=403,body=String),
              (status=404,body=String),(status=409,body=String),(status=500,body=String)))]
pub(crate) async fn delete_run_data(
    State(state): State<AppState>,
    guard: Guard<RunsDataCleanup>,
    Path(raw): Path<String>,
    payload: Result<Json<DeleteRunDataInput>, JsonRejection>,
) -> Result<StatusCode, PayloadError> {
    let run = parse_full_uuid(&raw)?;
    let Json(input) = payload.map_err(|_| PayloadError::InvalidInput)?;
    if parse_full_uuid(&input.confirm_run_id)? != run {
        return Err(PayloadError::InvalidInput);
    }
    cleanup_run_data(&state.pool, run, guard.principal_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Delete retained data through the same transaction and audit fence regardless
/// of the caller. The request and run locks are acquired in canonical order.
async fn cleanup_run_data(
    pool: &sqlx::PgPool,
    run: Uuid,
    actor: Uuid,
) -> Result<(), InternalError> {
    let mut tx = pool.begin().await?;
    sqlx::query("set local lock_timeout='500ms'").execute(&mut *tx).await?;
    sqlx::query("set local statement_timeout='3s'").execute(&mut *tx).await?;
    cleanup_classes(
        &mut tx,
        run,
        actor,
        CleanupClasses { payload: true, logs: true, outputs: true },
        None,
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Locks and rechecks a run within the caller's transaction. `cutoffs` rechecks
/// scheduled eligibility under the lock; manual cleanup passes no cutoffs.
pub(crate) async fn cleanup_classes(
    tx: &mut Transaction<'_>,
    run: Uuid,
    actor: Uuid,
    mut classes: CleanupClasses,
    cutoffs: Option<CleanupCutoffs>,
) -> Result<bool, InternalError> {
    let request = lock_run(tx, run).await?;
    let row = sqlx::query(
        "select status, workflow_type, finished_at, clock_timestamp() as now from run where id=$1",
    )
    .bind(run)
    .fetch_one(&mut **tx)
    .await?;
    let finished: Option<time::OffsetDateTime> = row.get("finished_at");
    if !matches!(row.get::<String, _>("status").as_str(), "succeeded" | "failed" | "canceled")
        || (finished.is_none()
            && (cutoffs.is_some() || row.get::<String, _>("workflow_type") != "urm.sync-source"))
    {
        return Err(InternalError::Conflict("run has not completed".to_owned()));
    }
    if let Some((payload, logs, outputs)) = cutoffs {
        let now: time::OffsetDateTime = row.get("now");
        let due = |days: Option<i32>| {
            finished
                .zip(days)
                .is_some_and(|(at, days)| at <= now - time::Duration::days(i64::from(days)))
        };
        classes.payload &= due(payload);
        classes.logs &= due(logs);
        classes.outputs &= due(outputs);
    }
    let marker = sqlx::query("select payload_at is not null as payload, log_at is not null as logs, output_at is not null as outputs from run_payload_cleanup where run_id=$1")
        .bind(run).fetch_optional(&mut **tx).await?;
    if let Some(row) = &marker {
        classes.payload &= !row.get::<bool, _>("payload");
        classes.logs &= !row.get::<bool, _>("logs");
        classes.outputs &= !row.get::<bool, _>("outputs");
    }
    if !classes.payload && !classes.logs && !classes.outputs {
        return Ok(false);
    }
    lock_children(tx, run, request).await?;
    let reason: Option<String> =
        sqlx::query_scalar("select run_payload_cleanup_unavailable_reason($1)")
            .bind(run)
            .fetch_one(&mut **tx)
            .await?;
    if let Some(reason) = reason {
        return Err(InternalError::Conflict(reason));
    }
    let row = sqlx::query("insert into run_payload_cleanup(run_id,payload_at,payload_by,log_at,log_by,output_at,output_by) values ($1,case when $3 then clock_timestamp() end,case when $3 then $2 end,case when $4 then clock_timestamp() end,case when $4 then $2 end,case when $5 then clock_timestamp() end,case when $5 then $2 end) on conflict (run_id) do update set payload_at=coalesce(run_payload_cleanup.payload_at,excluded.payload_at),payload_by=coalesce(run_payload_cleanup.payload_by,excluded.payload_by),log_at=coalesce(run_payload_cleanup.log_at,excluded.log_at),log_by=coalesce(run_payload_cleanup.log_by,excluded.log_by),output_at=coalesce(run_payload_cleanup.output_at,excluded.output_at),output_by=coalesce(run_payload_cleanup.output_by,excluded.output_by) returning payload_at is not null as payload,log_at is not null as logs,output_at is not null as outputs")
        .bind(run).bind(actor).bind(classes.payload).bind(classes.logs).bind(classes.outputs).fetch_one(&mut **tx).await?;
    let all = CleanupClasses {
        payload: row.get("payload"),
        logs: row.get("logs"),
        outputs: row.get("outputs"),
    };
    if all.payload && all.logs && all.outputs {
        sqlx::query("update run_payload_cleanup set cleaned_at=clock_timestamp(),cleaned_by_principal_id=$2 where run_id=$1 and cleaned_at is null")
            .bind(run).bind(actor).execute(&mut **tx).await?;
    }
    erase(tx, run, request, all).await?;
    sqlx::query("insert into audit_event(actor_principal_id,action,target,run_id) values ($1,'run.data.cleaned',$2,$3)")
        .bind(actor).bind(format!("{run} payload={} logs={} outputs={}", classes.payload, classes.logs, classes.outputs)).bind(run).execute(&mut **tx).await?;
    Ok(true)
}

fn parse_full_uuid(raw: &str) -> Result<Uuid, PayloadError> {
    if raw.len() != 36 {
        return Err(PayloadError::InvalidInput);
    }
    Uuid::parse_str(raw).map_err(|_| PayloadError::InvalidInput)
}

pub(crate) enum PayloadError {
    InvalidInput,
    Internal(InternalError),
}
impl From<InternalError> for PayloadError {
    fn from(error: InternalError) -> Self {
        Self::Internal(error)
    }
}
impl IntoResponse for PayloadError {
    fn into_response(self) -> axum::response::Response {
        match self {
            Self::InvalidInput => {
                (StatusCode::BAD_REQUEST, "confirm_run_id must match the full run UUID")
                    .into_response()
            }
            Self::Internal(error) => error.into_response(),
        }
    }
}

#[cfg(test)]
mod retention_tests {
    use super::*;
    use serde_json::{Value, json};

    #[tokio::test]
    async fn batch_holds_never_weaken_resource_run_retention() {
        let pool =
            crate::connect(&std::env::var("URM_API_DATABASE_URL").expect("isolated database"))
                .await
                .expect("migrations");
        let mut tx = pool.begin().await.expect("transaction");
        let actor: Uuid = sqlx::query_scalar(
            "insert into principal(subject,display_name) values($1,$1) returning id",
        )
        .bind(format!("batch-retention-{}", Uuid::new_v4()))
        .fetch_one(&mut *tx)
        .await
        .expect("actor");
        let source: Uuid = sqlx::query_scalar(
            "insert into source(name,kind,config) values($1,'fixture','{}') returning id",
        )
        .bind(format!("batch-retention-{}", Uuid::new_v4()))
        .fetch_one(&mut *tx)
        .await
        .expect("source");

        let stopped = stopped_selection_holds(&mut tx, actor, source).await;
        let retry = retry_round_replaces_holds(&mut tx, actor, source, &stopped).await;
        retained_bytes_are_unchanged(&mut tx, actor, &retry).await;
        tx.rollback().await.expect("discard fixtures");
    }

    /// A stopped selection protects even a finished operation, and an unknown
    /// effect remains protected independently of its round state.
    async fn stopped_selection_holds(
        tx: &mut Transaction<'_>,
        actor: Uuid,
        source: Uuid,
    ) -> StoppedSelection {
        let stopped = batch(tx, actor, source).await;
        let first_item = item(tx, stopped, 0).await;
        let second_item = item(tx, stopped, 1).await;
        let (unknown, unknown_run) = operation(tx, actor, source, false).await;
        let (stopped_done, stopped_run) = operation(tx, actor, source, true).await;
        attempt(tx, stopped, first_item, 0, Some(unknown)).await;
        attempt(tx, stopped, second_item, 0, Some(stopped_done)).await;
        mark_round_stopped(tx, stopped).await;
        mark_operation_unknown(tx, unknown).await;
        succeed(tx, stopped_done).await;
        assert_hold_reason(tx, stopped_done, stopped, "selection_stopped").await;
        assert_hold_reason(tx, unknown, stopped, "operation_unfinished").await;
        StoppedSelection { unknown, unknown_run, stopped_run }
    }

    async fn mark_round_stopped(tx: &mut Transaction<'_>, batch_id: Uuid) {
        let round: Uuid = sqlx::query_scalar(
            "insert into resource_batch_round(batch_id,ordinal) values($1,0) returning id",
        )
        .bind(batch_id)
        .fetch_one(&mut **tx)
        .await
        .expect("round");
        sqlx::query("update resource_batch_round set state='stopped',stopped_at=now() where id=$1")
            .bind(round)
            .execute(&mut **tx)
            .await
            .expect("stop");
    }

    async fn mark_operation_unknown(tx: &mut Transaction<'_>, op: Uuid) {
        sqlx::query("update resource_operation set status='running',lease_id=gen_random_uuid(),lease_expires_at=now()+interval '1 minute' where id=$1").bind(op).execute(&mut **tx).await.expect("lease");
        sqlx::query("update resource_operation set status='unknown',error='{\"code\":\"effect_unknown\"}',completed_at=now() where id=$1").bind(op).execute(&mut **tx).await.expect("unknown");
    }

    async fn assert_hold_reason(
        tx: &mut Transaction<'_>,
        op: Uuid,
        batch_id: Uuid,
        expected: &str,
    ) {
        let reason: String = sqlx::query_scalar(
            "select reason from resource_batch_operation_payload_hold where operation_id=$1 and batch_id=$2",
        )
        .bind(op)
        .bind(batch_id)
        .fetch_one(&mut **tx)
        .await
        .expect("hold reason");
        assert_eq!(reason, expected);
    }

    /// What a stopped selection and an unknown effect leave persisted for the
    /// later link-shape and retention checks.
    struct StoppedSelection {
        unknown: Uuid,
        unknown_run: Uuid,
        stopped_run: Uuid,
    }

    /// A failed latest operation and a separate failure without an operation
    /// retain the batch until both have successful replacements.
    async fn retry_round_replaces_holds(
        tx: &mut Transaction<'_>,
        actor: Uuid,
        source: Uuid,
        stopped: &StoppedSelection,
    ) -> RetryRetention {
        let StoppedSelection { unknown, unknown_run, stopped_run } = *stopped;
        let retries = batch(tx, actor, source).await;
        let failed_item = item(tx, retries, 0).await;
        let planning_item = item(tx, retries, 1).await;
        let (failed, failed_run) = operation(tx, actor, source, true).await;
        let failed_attempt = attempt(tx, retries, failed_item, 0, Some(failed)).await;
        let planning_attempt = attempt(tx, retries, planning_item, 0, None).await;
        complete_retry_round(tx, retries, failed, failed_item, failed_attempt).await;
        let planning_before = load_null_operation_attempt(tx, planning_attempt).await;
        let (replacement, replacement_run) =
            replace_failed_item(tx, actor, source, retries, failed_item).await;
        let (planning_replacement, planning_run) =
            complete_planning_replacement(tx, actor, source, retries, planning_item).await;
        assert_eq!(count_retry_holds(tx, retries).await, 0);
        let link_shapes = verify_retry_link_shapes(
            tx,
            (unknown, unknown_run),
            (failed, failed_run),
            (planning_replacement, planning_run),
        )
        .await;
        assert!(link_shapes);
        RetryRetention {
            batch: retries,
            replacement,
            planning_attempt,
            planning_before,
            unknown_run,
            stopped_run,
            failed_run,
            replacement_run,
            planning_run,
        }
    }

    async fn load_null_operation_attempt(
        tx: &mut Transaction<'_>,
        planning_attempt: Uuid,
    ) -> Value {
        let planning_before: Value =
            sqlx::query_scalar("select to_jsonb(a) from resource_batch_attempt a where id=$1")
                .bind(planning_attempt)
                .fetch_one(&mut **tx)
                .await
                .expect("planning failure");
        assert!(planning_before["operation_id"].is_null());
        planning_before
    }

    async fn replace_failed_item(
        tx: &mut Transaction<'_>,
        actor: Uuid,
        source: Uuid,
        retries: Uuid,
        failed_item: Uuid,
    ) -> (Uuid, Uuid) {
        let (replacement, replacement_run) = operation(tx, actor, source, false).await;
        attempt(tx, retries, failed_item, 1, Some(replacement)).await;
        succeed(tx, replacement).await;
        assert_hold_reason(tx, replacement, retries, "retry_unfinished").await;
        (replacement, replacement_run)
    }

    async fn count_retry_holds(tx: &mut Transaction<'_>, retries: Uuid) -> i64 {
        sqlx::query_scalar(
            "select count(*) from resource_batch_operation_payload_hold where batch_id=$1",
        )
        .bind(retries)
        .fetch_one(&mut **tx)
        .await
        .expect("completed replacements")
    }

    async fn complete_planning_replacement(
        tx: &mut Transaction<'_>,
        actor: Uuid,
        source: Uuid,
        retries: Uuid,
        planning_item: Uuid,
    ) -> (Uuid, Uuid) {
        let (planning_replacement, planning_run) = operation(tx, actor, source, false).await;
        attempt(tx, retries, planning_item, 1, Some(planning_replacement)).await;
        finish_planning_replacement(tx, planning_replacement, planning_run).await;
        (planning_replacement, planning_run)
    }

    async fn verify_retry_link_shapes(
        tx: &mut Transaction<'_>,
        unknown: (Uuid, Uuid),
        failed: (Uuid, Uuid),
        planning: (Uuid, Uuid),
    ) -> bool {
        sqlx::query_scalar(
            "select exists(select 1 from resource_operation o join run r on r.temporal_run_id=o.temporal_run_id where o.id=$1 and r.id=$2) and exists(select 1 from resource_operation o join resource_operation_intent i on i.operation_id=o.id join run_step s on s.id=i.step_id where o.id=$3 and o.temporal_run_id is null and i.run_id=$4 and s.run_id=$4) and exists(select 1 from resource_operation o join run_step s on s.id=o.execution_step_id where o.id=$5 and s.run_id=$6)",
        )
        .bind(unknown.0)
        .bind(unknown.1)
        .bind(failed.0)
        .bind(failed.1)
        .bind(planning.0)
        .bind(planning.1)
        .fetch_one(&mut **tx)
        .await
        .expect("resource linkage paths")
    }

    async fn complete_retry_round(
        tx: &mut Transaction<'_>,
        retries: Uuid,
        failed: Uuid,
        failed_item: Uuid,
        failed_attempt: Uuid,
    ) {
        let round: Uuid = sqlx::query_scalar(
            "insert into resource_batch_round(batch_id,ordinal) values($1,0) returning id",
        )
        .bind(retries)
        .fetch_one(&mut **tx)
        .await
        .expect("round");
        sqlx::query("update resource_operation set status='failed',error='{\"code\":\"permission_denied\"}',completed_at=now() where id=$1").bind(failed).execute(&mut **tx).await.expect("failed plan");
        assert_hold_reason(tx, failed, retries, "round_unfinished").await;
        sqlx::query("insert into resource_batch_round_member(batch_id,round_id,item_id,attempt_id) values($1,$2,$3,$4)")
            .bind(retries).bind(round).bind(failed_item).bind(failed_attempt).execute(&mut **tx).await.expect("member");
        sqlx::query(
            "update resource_batch_round set state='confirmed',confirmed_at=now() where id=$1",
        )
        .bind(round)
        .execute(&mut **tx)
        .await
        .expect("confirm");
        assert_hold_reason(tx, failed, retries, "round_unfinished").await;
        sqlx::query(
            "update resource_batch_round set state='completed',completed_at=now() where id=$1",
        )
        .bind(round)
        .execute(&mut **tx)
        .await
        .expect("complete");
        assert_hold_reason(tx, failed, retries, "retry_unfinished").await;
    }

    async fn finish_planning_replacement(
        tx: &mut Transaction<'_>,
        planning_replacement: Uuid,
        planning_run: Uuid,
    ) {
        let execution_step: Uuid = sqlx::query_scalar("insert into run_step(run_id,node_id,phase,name,occurrence) values($1,'execute','execution','execute',1) returning id")
            .bind(planning_run).fetch_one(&mut **tx).await.expect("execution step");
        sqlx::query("update resource_operation o set status='running',lease_id=gen_random_uuid(),lease_expires_at=now()+interval '1 minute',temporal_workflow_id=r.temporal_workflow_id,execution_step_id=$2 from run r where o.id=$1 and r.id=$3")
            .bind(planning_replacement).bind(execution_step).bind(planning_run).execute(&mut **tx).await.expect("bind execution step");
        sqlx::query("update resource_operation set status='succeeded',result='{\"result\":\"keep\"}',completed_at=now() where id=$1")
            .bind(planning_replacement).execute(&mut **tx).await.expect("execution success");
    }

    /// What the retry round leaves persisted: the batch, its replacement
    /// operation and the attempts that must keep their bytes.
    struct RetryRetention {
        batch: Uuid,
        replacement: Uuid,
        planning_attempt: Uuid,
        planning_before: Value,
        unknown_run: Uuid,
        stopped_run: Uuid,
        failed_run: Uuid,
        replacement_run: Uuid,
        planning_run: Uuid,
    }

    /// Refused cleanup leaves the retained copies and the linked identity
    /// exactly as they were persisted.
    async fn retained_bytes_are_unchanged(
        tx: &mut Transaction<'_>,
        actor: Uuid,
        retry: &RetryRetention,
    ) {
        let retries = retry.batch;
        let replacement = retry.replacement;
        let planning_attempt = retry.planning_attempt;
        let planning_before = retry.planning_before.clone();
        let (unknown_run, stopped_run, failed_run) =
            (retry.unknown_run, retry.stopped_run, retry.failed_run);
        let (replacement_run, planning_run) = (retry.replacement_run, retry.planning_run);
        let (operation_before, history_before) =
            snapshot_retained_history(tx, replacement, retries).await;
        assert_retained_cleanup_blocked(
            tx,
            actor,
            &[unknown_run, stopped_run, failed_run, replacement_run, planning_run],
        )
        .await;
        let (operation_after, history_after) =
            snapshot_retained_history(tx, replacement, retries).await;
        let planning_after: Value =
            sqlx::query_scalar("select to_jsonb(a) from resource_batch_attempt a where id=$1")
                .bind(planning_attempt)
                .fetch_one(&mut **tx)
                .await
                .expect("planning history");
        assert_eq!(operation_before, operation_after);
        assert_eq!(planning_before, planning_after);
        assert_eq!(history_before, history_after);
        let retained_input: bool = sqlx::query_scalar(
            "select exists(select 1 from run_step where run_id=$1 and accepted_inputs is not null)",
        )
        .bind(failed_run)
        .fetch_one(&mut **tx)
        .await
        .expect("accepted input");
        assert!(retained_input);
    }

    async fn snapshot_retained_history(
        tx: &mut Transaction<'_>,
        replacement: Uuid,
        retries: Uuid,
    ) -> (Value, Value) {
        let op: Value =
            sqlx::query_scalar("select to_jsonb(o) from resource_operation o where id=$1")
                .bind(replacement)
                .fetch_one(&mut **tx)
                .await
                .expect("operation payload");
        let hist: Value = sqlx::query_scalar("select jsonb_build_object('batch',(select to_jsonb(b) from resource_batch b where id=$1),'items',(select jsonb_agg(to_jsonb(i) order by i.ordinal) from resource_batch_item i where batch_id=$1),'attempts',(select jsonb_agg(to_jsonb(a) order by a.item_id,a.ordinal) from resource_batch_attempt a where batch_id=$1),'rounds',(select jsonb_agg(to_jsonb(r) order by r.ordinal) from resource_batch_round r where batch_id=$1))")
            .bind(retries).fetch_one(&mut **tx).await.expect("batch history");
        (op, hist)
    }

    async fn assert_retained_cleanup_blocked(tx: &mut Transaction<'_>, actor: Uuid, runs: &[Uuid]) {
        for &run in runs {
            let reason: Option<String> =
                sqlx::query_scalar("select run_payload_cleanup_unavailable_reason($1)")
                    .bind(run)
                    .fetch_one(&mut **tx)
                    .await
                    .expect("eligibility");
            assert_eq!(reason.as_deref(), Some("resource_operation_retained"));
            assert!(
                cleanup_classes(
                    tx,
                    run,
                    actor,
                    CleanupClasses { payload: true, logs: true, outputs: true },
                    None
                )
                .await
                .is_err()
            );
        }
    }

    async fn template_fixture(tx: &mut Transaction<'_>, actor: Uuid, dry: bool) -> (Uuid, Uuid) {
        template_fixture_with_status(tx, actor, dry, "succeeded").await
    }

    async fn template_fixture_with_status(
        tx: &mut Transaction<'_>,
        actor: Uuid,
        dry: bool,
        status: &str,
    ) -> (Uuid, Uuid) {
        let id = Uuid::new_v4();
        let name = format!("retention-template-{id}");
        let manifest = json!({"state":"pinned","actions":[],"launch_form":{},"launch_form_origin":{},"late_forms":{},"late_form_origins":{},"subflows":{}});
        let template: Uuid = sqlx::query_scalar("insert into template(name,body,revision,published,execution_manifest) values($1,'{}',1,true,$2) returning id")
            .bind(&name).bind(&manifest).fetch_one(&mut **tx).await.expect("template");
        let dry_result = dry.then(|| json!({"run":{"status":"succeeded","is_dry_run":true,"template_run_request_id":id,"temporal_run_id":name,"error":"detail"},"steps":{"steps":[{"inputs":{"i":1},"detail":"log","outputs":{"o":2}}]}}));
        sqlx::query("insert into template_run_request(id,template_id,template_name,template_revision,dry_run,requested_by_principal_id,body,variables,install_vars,execution_manifest,status,temporal_run_id,dry_result,error) values($1,$2,$3,1,$4,$5,'{}','{\"input\":1}','{\"install\":1}',$6,$8,$3,$7,'detail')")
            .bind(id).bind(template).bind(&name).bind(dry).bind(actor).bind(manifest).bind(dry_result).bind(status).execute(&mut **tx).await.expect("request");
        let run: Uuid = sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,finished_at,template_run_request_id,template_name,template_revision,is_dry_run,error) values($1,$1,'urm.run-template',$4,now()-interval '90 days',now()-interval '80 days',$2,$1,1,$3,'detail') returning id")
            .bind(name).bind(id).bind(dry).bind(status).fetch_one(&mut **tx).await.expect("run");
        (id, run)
    }

    async fn operation(
        tx: &mut Transaction<'_>,
        actor: Uuid,
        source: Uuid,
        intent_link: bool,
    ) -> (Uuid, Uuid) {
        let (_, run) = template_fixture(tx, actor, false).await;
        // The binding fence (`0017_resource_temporal_binding_fence.sql`) accepts
        // a run-bound operation only with both temporal identities.
        let temporal: (String, String) =
            sqlx::query_as("select temporal_run_id, temporal_workflow_id from run where id=$1")
                .bind(run)
                .fetch_one(&mut **tx)
                .await
                .expect("temporal identity");
        let id = Uuid::new_v4();
        let request = json!({"target":{"kind":"collection","ref":{"source_id":source,"resource_type":"fixture"}},"operation":"change","values":{"payload":"keep"}});
        let bound = (!intent_link).then(|| temporal.clone());
        sqlx::query("insert into resource_operation(id,requested_by_principal_id,source_id,request,idempotency_key,safe_plan,source_updated_at,provider_package,provider_kind,content_digest,resource_spec,action_pin,wrapper_pin,temporal_run_id,temporal_workflow_id) values($1,$2,$3,$4,$5,'{\"plan\":\"keep\"}',now(),'fixture','fixture','fixture','{}','{}','{}',$6,$7)")
            .bind(id).bind(actor).bind(source).bind(request).bind(id.to_string()).bind(bound.as_ref().map(|value| value.0.as_str())).bind(bound.as_ref().map(|value| value.1.as_str())).execute(&mut **tx).await.expect("planned operation");
        if intent_link {
            let step: Uuid = sqlx::query_scalar("insert into run_step(run_id,node_id,phase,name,accepted_inputs) values($1,'plan','execution','plan','{\"input\":\"keep\"}') returning id")
                .bind(run).fetch_one(&mut **tx).await.expect("step");
            sqlx::query("insert into resource_operation_intent(id,run_id,step_id,requested_by_principal_id,source_id,intent,provider_pin,plan_action_pin,status,operation_id,completed_at) values($1,$2,$3,$4,$5,'{\"input\":\"keep\"}','{}','{}','ready',$1,now())")
                .bind(id).bind(run).bind(step).bind(actor).bind(source).execute(&mut **tx).await.expect("ready intent");
        }
        (id, run)
    }

    async fn batch(tx: &mut Transaction<'_>, actor: Uuid, source: Uuid) -> Uuid {
        sqlx::query_scalar("insert into resource_batch(principal_id,source_id,idempotency_key,input_fingerprint,concurrency) values($1,$2,$3,decode(repeat('01',32),'hex'),1) returning id")
            .bind(actor).bind(source).bind(Uuid::new_v4().to_string()).fetch_one(&mut **tx).await.expect("batch")
    }

    async fn item(tx: &mut Transaction<'_>, batch: Uuid, ordinal: i32) -> Uuid {
        sqlx::query_scalar("insert into resource_batch_item(batch_id,ordinal,selection_fingerprint,target_kind,resource_type,operation) values($1,$2,decode(repeat('02',32),'hex'),'collection','fixture','change') returning id")
            .bind(batch).bind(ordinal).fetch_one(&mut **tx).await.expect("item")
    }

    async fn attempt(
        tx: &mut Transaction<'_>,
        batch: Uuid,
        item: Uuid,
        ordinal: i32,
        operation: Option<Uuid>,
    ) -> Uuid {
        sqlx::query_scalar("insert into resource_batch_attempt(batch_id,item_id,ordinal,operation_id,planning_failure) values($1,$2,$3,$4,case when $4::uuid is null then 'unavailable' end) returning id")
            .bind(batch).bind(item).bind(ordinal).bind(operation).fetch_one(&mut **tx).await.expect("attempt")
    }

    async fn succeed(tx: &mut Transaction<'_>, id: Uuid) {
        sqlx::query("update resource_operation set status='running',lease_id=gen_random_uuid(),lease_expires_at=now()+interval '1 minute' where id=$1")
            .bind(id).execute(&mut **tx).await.expect("lease");
        sqlx::query("update resource_operation set status='succeeded',result='{\"result\":\"keep\"}',completed_at=now() where id=$1")
            .bind(id).execute(&mut **tx).await.expect("success");
    }

    #[tokio::test]
    async fn partial_cleanup_preserves_accepted_resource_context() {
        let pool =
            crate::connect(&std::env::var("URM_API_DATABASE_URL").expect("isolated database"))
                .await
                .expect("migrations");
        let mut tx = pool.begin().await.expect("transaction");
        let name = format!("context-retention-{}", Uuid::new_v4());
        let actor: Uuid = sqlx::query_scalar(
            "insert into principal(subject,display_name) values($1,$1) returning id",
        )
        .bind(&name)
        .fetch_one(&mut *tx)
        .await
        .expect("actor");
        let manifest = json!({"state":"pinned","actions":[],"launch_form":{},"launch_form_origin":{},"late_forms":{},"late_form_origins":{},"subflows":{}});
        let template: Uuid = sqlx::query_scalar("insert into template(name,body,revision,published,execution_manifest) values($1,'{}',1,true,$2) returning id")
            .bind(&name).bind(&manifest).fetch_one(&mut *tx).await.expect("template");
        let request: Uuid = sqlx::query_scalar("insert into template_run_request(template_id,template_name,template_revision,requested_by_principal_id,body,variables,execution_manifest,status) values($1,$2,1,$3,'{}','{}',$4,'pending') returning id")
            .bind(template).bind(&name).bind(actor).bind(&manifest).fetch_one(&mut *tx).await.expect("request");
        let source = Uuid::new_v4();
        let reference = json!({"source_id":source,"resource_type":"user","external_id":"object-1"});
        let observation = json!({"ref":reference,"attributes":{"id":"object-1"},"version":"v1","freshness":{"origin":"live","observed_at":"2026-11-04T12:00:00Z"}});
        let read: Uuid = sqlx::query_scalar("insert into resource_read_request(source_id,source_updated_at,requested_by_principal_id,request,provider_kind,content_digest,status,result) values($1,now(),$2,$3,'fixture','fixture','succeeded',$4) returning id")
            .bind(source).bind(actor).bind(json!({"kind":"get","ref":reference})).bind(&observation)
            .fetch_one(&mut *tx).await.expect("observation");
        sqlx::query("insert into template_run_resource_context(request_id,observation_id,provider_pin,observation) values($1,$2,'{}',$3)")
            .bind(request).bind(read).bind(&observation).execute(&mut *tx).await.expect("context");
        sqlx::query(
            "update template_run_request set status='started',temporal_run_id=$2 where id=$1",
        )
        .bind(request)
        .bind(&name)
        .execute(&mut *tx)
        .await
        .expect("bind request");
        sqlx::query("update template_run_request set status='succeeded' where id=$1")
            .bind(request)
            .execute(&mut *tx)
            .await
            .expect("complete request");
        let run: Uuid = sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,finished_at,template_run_request_id,template_name,template_revision) values($1,$1,'urm.run-template','succeeded',now(),now(),$2,$1,1) returning id")
            .bind(&name).bind(request).fetch_one(&mut *tx).await.expect("run");
        for classes in [
            CleanupClasses { payload: false, logs: true, outputs: false },
            CleanupClasses { payload: false, logs: false, outputs: true },
        ] {
            assert!(
                cleanup_classes(&mut tx, run, actor, classes, None).await.expect("partial cleanup")
            );
            let retained: (Uuid, Value) = sqlx::query_as("select observation_id,observation from template_run_resource_context where request_id=$1")
                .bind(request).fetch_one(&mut *tx).await.expect("retained context");
            assert_eq!(retained, (read, observation.clone()));
        }
        tx.rollback().await.expect("rollback fixture");
    }

    #[tokio::test]
    async fn accepted_step_inputs_are_erased_only_with_payload_and_cannot_resurrect() {
        let pool =
            crate::connect(&std::env::var("URM_API_DATABASE_URL").expect("isolated database"))
                .await
                .expect("migrations");
        let mut tx = pool.begin().await.expect("transaction");
        let actor: Uuid = sqlx::query_scalar(
            "insert into principal(subject,display_name) values($1,$1) returning id",
        )
        .bind(format!("retention-inputs-{}", Uuid::new_v4()))
        .fetch_one(&mut *tx)
        .await
        .expect("actor");
        let run: Uuid = sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,finished_at) values($1,$1,'fixture','succeeded',now(),now()) returning id")
            .bind(format!("retention-inputs-{}", Uuid::new_v4())).fetch_one(&mut *tx).await.expect("run");
        let step: Uuid = sqlx::query_scalar("insert into run_step(run_id,node_id,phase,name,occurrence,accepted_inputs) values($1,'node','execution','node',7,'{\"accepted\":1}') returning id")
            .bind(run).fetch_one(&mut *tx).await.expect("first accepted input");
        sqlx::query("savepoint input_mutation").execute(&mut *tx).await.expect("savepoint");
        assert!(
            sqlx::query("update run_step set accepted_inputs='{\"accepted\":2}' where id=$1")
                .bind(step)
                .execute(&mut *tx)
                .await
                .is_err()
        );
        sqlx::query("rollback to savepoint input_mutation")
            .execute(&mut *tx)
            .await
            .expect("rollback");
        assert!(
            cleanup_classes(
                &mut tx,
                run,
                actor,
                CleanupClasses { payload: false, logs: true, outputs: false },
                None
            )
            .await
            .expect("log cleanup")
        );
        let before: Option<Value> =
            sqlx::query_scalar("select accepted_inputs from run_step where id=$1")
                .bind(step)
                .fetch_one(&mut *tx)
                .await
                .expect("input");
        assert_eq!(before, Some(json!({"accepted":1})));
        assert!(
            cleanup_classes(
                &mut tx,
                run,
                actor,
                CleanupClasses { payload: true, logs: false, outputs: false },
                None
            )
            .await
            .expect("payload cleanup")
        );
        let row = sqlx::query("select occurrence,accepted_inputs from run_step where id=$1")
            .bind(step)
            .fetch_one(&mut *tx)
            .await
            .expect("step");
        assert_eq!(row.get::<i32, _>("occurrence"), 7);
        assert!(row.get::<Option<Value>, _>("accepted_inputs").is_none());
        sqlx::query("savepoint input_resurrection").execute(&mut *tx).await.expect("savepoint");
        assert!(
            sqlx::query("update run_step set accepted_inputs='{\"accepted\":1}' where id=$1")
                .bind(step)
                .execute(&mut *tx)
                .await
                .is_err()
        );
        sqlx::query("rollback to savepoint input_resurrection")
            .execute(&mut *tx)
            .await
            .expect("rollback");
        sqlx::query("savepoint occurrence_change").execute(&mut *tx).await.expect("savepoint");
        assert!(
            sqlx::query("update run_step set occurrence=8 where id=$1")
                .bind(step)
                .execute(&mut *tx)
                .await
                .is_err()
        );
        sqlx::query("rollback to savepoint occurrence_change")
            .execute(&mut *tx)
            .await
            .expect("rollback");
        tx.rollback().await.expect("discard fixture");
    }

    #[tokio::test]
    async fn resource_intents_preserve_inputs_ticket_tools_and_family_before_binding() {
        let pool =
            crate::connect(&std::env::var("URM_API_DATABASE_URL").expect("isolated database"))
                .await
                .expect("migrations");
        let mut tx = pool.begin().await.expect("transaction");
        let actor: Uuid = sqlx::query_scalar(
            "insert into principal(subject,display_name) values($1,$1) returning id",
        )
        .bind(format!("retention-intent-{}", Uuid::new_v4()))
        .fetch_one(&mut *tx)
        .await
        .expect("actor");
        let source: Uuid = sqlx::query_scalar(
            "insert into source(name,kind,config) values($1,'fixture','{}') returning id",
        )
        .bind(format!("retention-intent-{}", Uuid::new_v4()))
        .fetch_one(&mut *tx)
        .await
        .expect("source");
        for status in ["pending", "ready", "failed"] {
            let (parent, parent_run) = template_fixture(&mut tx, actor, false).await;
            let (child, run) = template_fixture_with_status(&mut tx, actor, false, "failed").await;
            sqlx::query("insert into template_run_child(parent_request_id,node_id,occurrence,child_request_id,input_fingerprint) values($1,'child',1,$2,decode(repeat('42',32),'hex'))")
                .bind(parent).bind(child).execute(&mut *tx).await.expect("family");
            let step: Uuid = sqlx::query_scalar("insert into run_step(run_id,node_id,phase,name,occurrence,accepted_inputs) values($1,'plan','execution','plan',2,'{\"accepted\":1}') returning id")
                .bind(run).fetch_one(&mut *tx).await.expect("step");
            sqlx::query("insert into run_tool_result(step_id,attempt,invocation,tool,started_at,finished_at,outcome,exit_code,stdout,stderr) values($1,1,1,'fixture',now(),now(),'completed',0,'keep','keep')")
                .bind(step).execute(&mut *tx).await.expect("tool");
            let ticket: Uuid = sqlx::query_scalar("insert into resource_read_request(source_id,source_updated_at,requested_by_principal_id,request,provider_kind,content_digest,result,status) values($1,now(),$2,'{\"ticket\":1}','fixture','fixture','{\"observed\":1}','succeeded') returning id")
                .bind(source).bind(actor).fetch_one(&mut *tx).await.expect("ticket");
            let intent = Uuid::new_v4();
            if status == "ready" {
                sqlx::query("insert into resource_operation(id,requested_by_principal_id,source_id,request,idempotency_key,safe_plan,source_updated_at,provider_package,provider_kind,content_digest,resource_spec,action_pin,wrapper_pin) values($1,$2,$3,'{}',$4,'{}',now(),'fixture','fixture','fixture','{}','{}','{}')")
                    .bind(intent).bind(actor).bind(source).bind(intent.to_string()).execute(&mut *tx).await.expect("unbound operation");
            }
            sqlx::query("insert into resource_operation_intent(id,run_id,step_id,requested_by_principal_id,source_id,intent,provider_pin,plan_action_pin,observation_id,status,operation_id,error,completed_at) values($1,$2,$3,$4,$5,'{\"intent\":1}','{}','{}',$6,$7,case when $7='ready' then $1 end,case when $7='failed' then '{\"code\":\"fixture\"}'::jsonb end,case when $7 in ('ready','failed') then now() end)")
                .bind(intent).bind(run).bind(step).bind(actor).bind(source).bind(ticket).bind(status).execute(&mut *tx).await.expect("intent");
            for target in [run, parent_run] {
                let reason: Option<String> =
                    sqlx::query_scalar("select run_payload_cleanup_unavailable_reason($1)")
                        .bind(target)
                        .fetch_one(&mut *tx)
                        .await
                        .expect("eligibility");
                assert_eq!(reason.as_deref(), Some("resource_operation_retained"), "{status}");
                assert!(
                    cleanup_classes(
                        &mut tx,
                        target,
                        actor,
                        CleanupClasses { payload: true, logs: true, outputs: true },
                        None
                    )
                    .await
                    .is_err()
                );
            }
            let preserved: bool = sqlx::query_scalar("select (select accepted_inputs is not null from run_step where id=$1) and exists(select 1 from run_tool_result where step_id=$1) and exists(select 1 from resource_read_request where id=$2 and result is not null) and exists(select 1 from template_run_child where child_request_id=$3 and input_fingerprint is not null)")
                .bind(step).bind(ticket).bind(child).fetch_one(&mut *tx).await.expect("retained data");
            assert!(preserved, "{status}");
        }
        tx.rollback().await.expect("discard fixtures");
    }

    #[tokio::test]
    async fn resource_operations_protect_each_state_and_related_family() {
        let pool =
            crate::connect(&std::env::var("URM_API_DATABASE_URL").expect("isolated database"))
                .await
                .expect("migrations");
        let mut tx = pool.begin().await.expect("transaction");
        let actor: Uuid = sqlx::query_scalar(
            "insert into principal(subject,display_name) values($1,$1) returning id",
        )
        .bind(format!("retention-resource-{}", Uuid::new_v4()))
        .fetch_one(&mut *tx)
        .await
        .expect("actor");
        let source: Uuid = sqlx::query_scalar(
            "insert into source(name,kind,config) values($1,'fixture','{}') returning id",
        )
        .bind(format!("retention-resource-{}", Uuid::new_v4()))
        .fetch_one(&mut *tx)
        .await
        .expect("source");
        each_operation_state_is_retained(&mut tx, actor, source).await;
        related_child_operation_is_retained(&mut tx, actor, source).await;
        tx.rollback().await.expect("discard fixtures");
    }

    /// Every resource operation state retains the run's payload, keeps the
    /// operation's own bytes and writes no cleanup marker.
    async fn each_operation_state_is_retained(tx: &mut Transaction<'_>, actor: Uuid, source: Uuid) {
        for status in ["planned", "queued", "running", "unknown", "succeeded", "failed"] {
            let temporal = format!("retention-resource-{}", Uuid::new_v4());
            let run: Uuid = sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,finished_at,error) values($1,$1,'fixture','failed',now()-interval '30 days',now()-interval '20 days','keep') returning id")
                .bind(&temporal).fetch_one(&mut **tx).await.expect("run");
            let operation: Uuid = sqlx::query_scalar("insert into resource_operation(requested_by_principal_id,source_id,request,idempotency_key,safe_plan,source_updated_at,provider_package,provider_kind,content_digest,resource_spec,action_pin,wrapper_pin,status,temporal_run_id,temporal_workflow_id) values($1,$2,'{\"input\":1}',$3,'{\"plan\":1}',now(),'fixture','fixture','fixture','{}','{}','{}',$4,$3,$3) returning id")
                .bind(actor).bind(source).bind(&temporal).bind(status).fetch_one(&mut **tx).await.expect("resource operation");
            let before: Value =
                sqlx::query_scalar("select to_jsonb(o) from resource_operation o where id=$1")
                    .bind(operation)
                    .fetch_one(&mut **tx)
                    .await
                    .expect("operation");
            let reason: Option<String> =
                sqlx::query_scalar("select run_payload_cleanup_unavailable_reason($1)")
                    .bind(run)
                    .fetch_one(&mut **tx)
                    .await
                    .expect("eligibility");
            assert_eq!(reason.as_deref(), Some("resource_operation_retained"));
            assert!(
                cleanup_classes(
                    tx,
                    run,
                    actor,
                    CleanupClasses { payload: true, logs: true, outputs: true },
                    None
                )
                .await
                .is_err(),
                "{status}"
            );
            let after: Value =
                sqlx::query_scalar("select to_jsonb(o) from resource_operation o where id=$1")
                    .bind(operation)
                    .fetch_one(&mut **tx)
                    .await
                    .expect("operation");
            assert_eq!(before, after);
            let marker: bool = sqlx::query_scalar(
                "select exists(select 1 from run_payload_cleanup where run_id=$1)",
            )
            .bind(run)
            .fetch_one(&mut **tx)
            .await
            .expect("marker");
            assert!(!marker);
        }
    }

    /// A finished operation of a related child request retains the parent's
    /// payload, and the child fingerprint is the only link that changes.
    async fn related_child_operation_is_retained(
        tx: &mut Transaction<'_>,
        actor: Uuid,
        source: Uuid,
    ) {
        let (parent, parent_run) = template_fixture(tx, actor, false).await;
        let (child, child_run) = template_fixture(tx, actor, false).await;
        sqlx::query("insert into template_run_child(parent_request_id,node_id,occurrence,child_request_id,input_fingerprint) values($1,'child',1,$2,decode(repeat('42',32),'hex'))")
            .bind(parent).bind(child).execute(&mut **tx).await.expect("child relation");
        let temporal: (String, String) =
            sqlx::query_as("select temporal_run_id, temporal_workflow_id from run where id=$1")
                .bind(child_run)
                .fetch_one(&mut **tx)
                .await
                .expect("child temporal identity");
        sqlx::query("insert into resource_operation(requested_by_principal_id,source_id,request,idempotency_key,safe_plan,source_updated_at,provider_package,provider_kind,content_digest,resource_spec,action_pin,wrapper_pin,status,temporal_run_id,temporal_workflow_id) values($1,$2,'{}',$3,'{}',now(),'fixture','fixture','fixture','{}','{}','{}','succeeded',$4,$5)")
            .bind(actor).bind(source).bind(&temporal.0).bind(&temporal.0).bind(&temporal.1).execute(&mut **tx).await.expect("child operation");
        let reason: Option<String> =
            sqlx::query_scalar("select run_payload_cleanup_unavailable_reason($1)")
                .bind(parent_run)
                .fetch_one(&mut **tx)
                .await
                .expect("family eligibility");
        assert_eq!(reason.as_deref(), Some("resource_operation_retained"));
        assert!(
            cleanup_classes(
                tx,
                parent_run,
                actor,
                CleanupClasses { payload: true, logs: false, outputs: false },
                None
            )
            .await
            .is_err()
        );
        let fingerprint: Option<Vec<u8>> = sqlx::query_scalar(
            "select input_fingerprint from template_run_child where child_request_id=$1",
        )
        .bind(child)
        .fetch_one(&mut **tx)
        .await
        .expect("link");
        assert!(fingerprint.is_some());
    }

    #[tokio::test]
    async fn dry_partial_classes_scrub_only_owned_copies_and_preserve_identity() {
        let pool =
            crate::connect(&std::env::var("URM_API_DATABASE_URL").expect("isolated database"))
                .await
                .expect("migrations");
        let mut tx = pool.begin().await.expect("transaction");
        let actor: Uuid = sqlx::query_scalar(
            "insert into principal(subject,display_name) values($1,$1) returning id",
        )
        .bind(format!("retention-{}", Uuid::new_v4()))
        .fetch_one(&mut *tx)
        .await
        .expect("actor");
        let (request, run) = template_fixture(&mut tx, actor, true).await;
        let identity: Value = sqlx::query_scalar("select jsonb_build_object('body',body,'manifest',execution_manifest,'status',status,'temporal',temporal_run_id) from template_run_request where id=$1")
            .bind(request).fetch_one(&mut *tx).await.expect("identity");
        let global: Value =
            sqlx::query_scalar("select \"values\" from install_vars where singleton")
                .fetch_one(&mut *tx)
                .await
                .expect("global settings");
        for (class, index) in [
            (CleanupClasses { payload: true, logs: false, outputs: false }, 0),
            (CleanupClasses { payload: false, logs: true, outputs: false }, 1),
            (CleanupClasses { payload: false, logs: false, outputs: true }, 2),
        ] {
            assert!(
                cleanup_classes(&mut tx, run, actor, class, None).await.expect("class cleanup")
            );
            let row = sqlx::query("select variables,install_vars,dry_result,error from template_run_request where id=$1").bind(request).fetch_one(&mut *tx).await.expect("request");
            let dry: Value = row.get("dry_result");
            assert_eq!(row.get::<Value, _>("variables"), json!({}));
            assert_eq!(row.get::<Value, _>("install_vars"), json!({}));
            assert!(dry["steps"]["steps"][0]["inputs"].is_null());
            assert_eq!(dry["steps"]["steps"][0]["detail"].is_null(), index >= 1);
            assert_eq!(dry["steps"]["steps"][0]["outputs"].is_null(), index >= 2);
            assert_eq!(row.get::<Option<String>, _>("error").is_none(), index >= 1);
        }
        let after: Value = sqlx::query_scalar("select jsonb_build_object('body',body,'manifest',execution_manifest,'status',status,'temporal',temporal_run_id) from template_run_request where id=$1")
            .bind(request).fetch_one(&mut *tx).await.expect("identity");
        assert_eq!(identity, after);
        sqlx::query("savepoint reject_snapshot_restore")
            .execute(&mut *tx)
            .await
            .expect("savepoint");
        assert!(
            sqlx::query(
                "update template_run_request set install_vars='{\"restored\":1}' where id=$1"
            )
            .bind(request)
            .execute(&mut *tx)
            .await
            .is_err()
        );
        sqlx::query("rollback to savepoint reject_snapshot_restore")
            .execute(&mut *tx)
            .await
            .expect("restore transaction");
        assert_eq!(
            global,
            sqlx::query_scalar::<_, Value>("select \"values\" from install_vars where singleton")
                .fetch_one(&mut *tx)
                .await
                .expect("global settings")
        );
        tx.rollback().await.expect("discard fixture");
    }

    #[tokio::test]
    async fn pending_child_blocks_cleanup_then_fingerprint_is_erased_without_unlinking() {
        let pool =
            crate::connect(&std::env::var("URM_API_DATABASE_URL").expect("isolated database"))
                .await
                .expect("migrations");
        let mut tx = pool.begin().await.expect("transaction");
        let actor: Uuid = sqlx::query_scalar(
            "insert into principal(subject,display_name) values($1,$1) returning id",
        )
        .bind(format!("retention-{}", Uuid::new_v4()))
        .fetch_one(&mut *tx)
        .await
        .expect("actor");
        let (parent, run) = template_fixture(&mut tx, actor, false).await;
        let child = Uuid::new_v4();
        let temporal = format!("retention-child-{child}");
        sqlx::query("insert into template_run_request(id,template_id,template_name,template_revision,dry_run,requested_by_principal_id,body,variables,install_vars,execution_manifest) select $2,template_id,template_name,template_revision,false,requested_by_principal_id,body,variables,install_vars,execution_manifest from template_run_request where id=$1")
            .bind(parent).bind(child).execute(&mut *tx).await.expect("pending child");
        sqlx::query("insert into template_run_child(parent_request_id,node_id,occurrence,child_request_id,input_fingerprint) values($1,'child',1,$2,decode(repeat('42',32),'hex'))")
            .bind(parent).bind(child).execute(&mut *tx).await.expect("child relation");
        let payload = CleanupClasses { payload: true, logs: false, outputs: false };
        assert!(cleanup_classes(&mut tx, run, actor, payload, None).await.is_err());
        sqlx::query(
            "update template_run_request set status='succeeded',temporal_run_id=$2 where id=$1",
        )
        .bind(child)
        .bind(&temporal)
        .execute(&mut *tx)
        .await
        .expect("finish child request");
        sqlx::query("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,finished_at,template_run_request_id,template_name,template_revision) select $2,$2,'urm.run-template','succeeded',now(),now(),id,template_name,template_revision from template_run_request where id=$1")
            .bind(child).bind(&temporal).execute(&mut *tx).await.expect("finish child run");
        assert!(
            cleanup_classes(&mut tx, run, actor, payload, None).await.expect("payload cleanup")
        );
        let row = sqlx::query("select child_request_id,input_fingerprint from template_run_child where parent_request_id=$1 and node_id='child'")
            .bind(parent).fetch_one(&mut *tx).await.expect("retained linkage");
        assert_eq!(row.get::<Uuid, _>("child_request_id"), child);
        assert!(row.get::<Option<Vec<u8>>, _>("input_fingerprint").is_none());
        sqlx::query("savepoint reject_child_restore").execute(&mut *tx).await.expect("savepoint");
        assert!(sqlx::query("update template_run_child set input_fingerprint=decode(repeat('42',32),'hex') where child_request_id=$1")
            .bind(child).execute(&mut *tx).await.is_err());
        sqlx::query("rollback to savepoint reject_child_restore")
            .execute(&mut *tx)
            .await
            .expect("restore transaction");
        sqlx::query("savepoint reject_child_delete").execute(&mut *tx).await.expect("savepoint");
        assert!(
            sqlx::query("delete from template_run_child where child_request_id=$1")
                .bind(child)
                .execute(&mut *tx)
                .await
                .is_err()
        );
        sqlx::query("rollback to savepoint reject_child_delete")
            .execute(&mut *tx)
            .await
            .expect("restore transaction");
        tx.rollback().await.expect("discard fixture");
    }

    #[tokio::test]
    async fn pending_decision_blocks_and_completed_decision_survives_cleanup() {
        let pool =
            crate::connect(&std::env::var("URM_API_DATABASE_URL").expect("isolated database"))
                .await
                .expect("migrations");
        let mut tx = pool.begin().await.expect("transaction");
        let actor: Uuid = sqlx::query_scalar(
            "insert into principal(subject,display_name) values($1,$1) returning id",
        )
        .bind(format!("retention-{}", Uuid::new_v4()))
        .fetch_one(&mut *tx)
        .await
        .expect("actor");
        let (seed, _) = template_fixture(&mut tx, actor, false).await;
        for consumed in [false, true] {
            decision_state_retention(&mut tx, actor, seed, consumed).await;
        }
        tx.rollback().await.expect("discard fixture");
    }

    /// A pending decision blocks the cleanup, and once it is reconciled the
    /// consumed decision itself survives it.
    async fn decision_state_retention(
        tx: &mut Transaction<'_>,
        actor: Uuid,
        seed: Uuid,
        consumed: bool,
    ) {
        let (run, wait) = seed_decision_retention_run(tx, actor, seed, consumed).await;
        let before: Value =
            sqlx::query_scalar("select to_jsonb(d) from run_decision_wait d where id=$1")
                .bind(wait)
                .fetch_one(&mut **tx)
                .await
                .expect("decision");
        let result = cleanup_classes(
            tx,
            run,
            actor,
            CleanupClasses { payload: true, logs: false, outputs: false },
            None,
        )
        .await;
        assert_eq!(result.is_ok(), consumed);
        let after: Value =
            sqlx::query_scalar("select to_jsonb(d) from run_decision_wait d where id=$1")
                .bind(wait)
                .fetch_one(&mut **tx)
                .await
                .expect("decision");
        assert_eq!(before, after);
        if !consumed {
            sqlx::query("update run_decision_wait set status='canceled',revision=revision+1,updated_at=clock_timestamp() where id=$1")
                .bind(wait).execute(&mut **tx).await.expect("reconcile terminal decision");
            assert!(
                cleanup_classes(
                    tx,
                    run,
                    actor,
                    CleanupClasses { payload: true, logs: false, outputs: false },
                    None
                )
                .await
                .expect("cleanup after reconciliation")
            );
        }
    }

    async fn seed_decision_retention_run(
        tx: &mut Transaction<'_>,
        actor: Uuid,
        seed: Uuid,
        consumed: bool,
    ) -> (Uuid, Uuid) {
        let request = Uuid::new_v4();
        let temporal = format!("retention-decision-{request}");
        sqlx::query("insert into template_run_request(id,template_id,template_name,template_revision,dry_run,requested_by_principal_id,body,variables,install_vars,execution_manifest,status,temporal_run_id) select $2,template_id,template_name,template_revision,false,requested_by_principal_id,body,variables,install_vars,execution_manifest,'started',$3 from template_run_request where id=$1")
            .bind(seed).bind(request).bind(&temporal).execute(&mut **tx).await.expect("request");
        let run: Uuid = sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,template_run_request_id,template_name,template_revision) select $2,$2,'urm.run-template','running',now(),id,template_name,template_revision from template_run_request where id=$1 returning id")
            .bind(request).bind(&temporal).fetch_one(&mut **tx).await.expect("run");
        let wait: Uuid = sqlx::query_scalar("insert into run_decision_wait(run_id,template_run_request_id,node_id,occurrence,kind,status,revision,action,decision_id,decision_revision,decided_by_principal_id,decided_at) values($1,$2,'pause',1,'pause','decided',2,'resume',gen_random_uuid(),1,$3,now()) returning id")
            .bind(run).bind(request).bind(actor).fetch_one(&mut **tx).await.expect("accepted decision");
        sqlx::query("savepoint decision_identity").execute(&mut **tx).await.expect("savepoint");
        assert!(
            sqlx::query("update run_decision_wait set action='skip' where id=$1")
                .bind(wait)
                .execute(&mut **tx)
                .await
                .is_err()
        );
        rollback_savepoint(tx, "decision_identity").await;
        if consumed {
            sqlx::query("update run_decision_wait set status='completed',revision=3 where id=$1")
                .bind(wait)
                .execute(&mut **tx)
                .await
                .expect("consume decision");
        }
        mark_decision_run_finished(tx, run, request).await;
        sqlx::query("savepoint terminal_decision").execute(&mut **tx).await.expect("savepoint");
        assert!(
            sqlx::query("update run_decision_wait set revision=revision+1 where id=$1")
                .bind(wait)
                .execute(&mut **tx)
                .await
                .is_err()
        );
        rollback_savepoint(tx, "terminal_decision").await;
        (run, wait)
    }

    async fn rollback_savepoint(tx: &mut Transaction<'_>, name: &str) {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("rollback to savepoint {name}")))
            .execute(&mut **tx)
            .await
            .expect("rollback");
    }

    async fn mark_decision_run_finished(tx: &mut Transaction<'_>, run: Uuid, request: Uuid) {
        sqlx::query("update run set status='succeeded',finished_at=now() where id=$1")
            .bind(run)
            .execute(&mut **tx)
            .await
            .expect("finish run");
        sqlx::query("update template_run_request set status='succeeded' where id=$1")
            .bind(request)
            .execute(&mut **tx)
            .await
            .expect("finish request");
    }

    #[tokio::test]
    async fn class_cleanup_rechecks_cutoffs_and_keeps_other_classes() {
        let url = std::env::var("URM_API_DATABASE_URL").expect("isolated product test database");
        let pool = crate::connect(&url).await.expect("migrations");
        let mut tx = pool.begin().await.expect("transaction");
        let suffix = Uuid::new_v4();
        let actor: Uuid = sqlx::query_scalar(
            "insert into principal(subject,display_name) values($1,$1) returning id",
        )
        .bind(format!("retention-{suffix}"))
        .fetch_one(&mut *tx)
        .await
        .expect("actor");
        let active: Uuid = sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at) values($1,$1,'fixture','running',now()-interval '100 days') returning id")
            .bind(format!("retention-active-{suffix}")).fetch_one(&mut *tx).await.expect("active run");
        let all = CleanupClasses { payload: true, logs: true, outputs: true };
        assert!(cleanup_classes(&mut tx, active, actor, all, None).await.is_err());
        let legacy: Uuid = sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at) values($1,$1,'urm.sync-source','succeeded',now()-interval '100 days') returning id")
            .bind(format!("retention-legacy-{suffix}")).fetch_one(&mut *tx).await.expect("terminal legacy sync");
        assert!(
            cleanup_classes(&mut tx, legacy, actor, all, Some((Some(1), Some(1), Some(1))))
                .await
                .is_err()
        );
        assert!(
            cleanup_classes(&mut tx, legacy, actor, all, None).await.expect("manual terminal sync")
        );
        let active_marker: bool =
            sqlx::query_scalar("select exists(select 1 from run_payload_cleanup where run_id=$1)")
                .bind(active)
                .fetch_one(&mut *tx)
                .await
                .expect("active marker");
        assert!(!active_marker);
        let run: Uuid = sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,finished_at,error) values($1,$1,'fixture','failed',now()-interval '100 days',now()-interval '90 days','log detail') returning id")
            .bind(format!("retention-{suffix}")).fetch_one(&mut *tx).await.expect("run");
        let step: Uuid = sqlx::query_scalar("insert into run_step(run_id,node_id,phase,name) values($1,'fixture','execution','fixture') returning id")
            .bind(run).fetch_one(&mut *tx).await.expect("step");
        sqlx::query("insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,detail,inputs,outputs,open_fingerprint) values($1,1,1,'failed',now(),'detail','{\"input\":1}','{\"output\":1}',decode('42','hex'))")
            .bind(step).execute(&mut *tx).await.expect("attempt");
        sqlx::query("insert into run_step_log(step_id,attempt,seq,at,level,message,stream,tool) values($1,1,1,now(),'info','log','log',null),($1,1,2,now(),'info','output','stdout','tool')")
            .bind(step).execute(&mut *tx).await.expect("logs");
        assert!(
            !cleanup_classes(&mut tx, run, actor, all, Some((Some(100), Some(100), Some(100))))
                .await
                .expect("not due")
        );
        assert!(
            cleanup_classes(&mut tx, run, actor, all, Some((Some(30), Some(100), Some(100))))
                .await
                .expect("payload due")
        );
        let row = sqlx::query("select inputs is null as payload_removed,detail is not null as logs_kept,outputs is not null as outputs_kept,open_fingerprint is null as fingerprint_removed from run_step_attempt where step_id=$1")
            .bind(step).fetch_one(&mut *tx).await.expect("attempt snapshot");
        for column in ["payload_removed", "logs_kept", "outputs_kept", "fingerprint_removed"] {
            assert!(row.get::<bool, _>(column));
        }
        assert!(
            !cleanup_classes(&mut tx, run, actor, all, Some((Some(30), Some(100), Some(100))))
                .await
                .expect("idempotent")
        );
        assert!(
            cleanup_classes(&mut tx, run, actor, all, Some((None, Some(30), None)))
                .await
                .expect("logs due")
        );
        let rows: Vec<String> =
            sqlx::query_scalar("select stream from run_step_log where step_id=$1 order by seq")
                .bind(step)
                .fetch_all(&mut *tx)
                .await
                .expect("remaining streams");
        assert_eq!(rows, ["stdout"]);
        assert!(
            cleanup_classes(&mut tx, run, actor, all, Some((None, None, Some(30))))
                .await
                .expect("outputs due")
        );
        let count: i64 = sqlx::query_scalar(
            "select count(*) from audit_event where run_id=$1 and action='run.data.cleaned'",
        )
        .bind(run)
        .fetch_one(&mut *tx)
        .await
        .expect("audit");
        assert_eq!(count, 3);
        tx.rollback().await.expect("discard fixture");
    }
}

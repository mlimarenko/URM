//! Durable late-form state. Outcome writers lock Request → Run → Step → Attempt → Wait.
//! Hint claims lock only Wait, and never acquire parent locks afterward.
//! Public values are validated before encryption; only API-minted references
//! cross the worker boundary. Delivery acknowledgements are hints, not outcomes.
//!
//! A decision contains all pinned checks (at most 32), each with at most 32
//! issues. The complete decision is retained for exact retry and never truncated.
//! Public correction diagnostics show at most 32 distinct nonsecret fields,
//! selecting the first issue per field in pinned check/result order. Overflow
//! still rejects the candidate: every check runs again after correction, so
//! unresolved fields appear in subsequent batches rather than being accepted.

use axum::{
    Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, postgres::PgRow, types::Uuid};
use subtle::ConstantTimeEq as _;
use tower_sessions::Session;
use utoipa::ToSchema;

use crate::{
    AppState, auth, form_schema,
    internal::{InternalError, InternalState},
    run_journal,
};

type Transaction<'a> = sqlx::Transaction<'a, sqlx::Postgres>;

pub(crate) fn router() -> Router<AppState> {
    Router::new().route("/api/runs/{id}/forms/{wait_id}", get(get_run_form_wait).post(submit_form))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OpenInput {
    step_id: Uuid,
    attempt: i32,
    #[serde(default = "empty_values")]
    initial_values: Value,
}

fn empty_values() -> Value {
    json!({})
}

fn proposal(schema: &Value, input: &Value) -> Result<Value, InternalError> {
    let mut sparse = schema.clone();
    sparse["required"] = json!([]);
    if input.as_object().is_none_or(|values| {
        values.keys().any(|name| form_schema::secret_fields(schema).contains(name))
    }) {
        return Err(conflict("form proposal must contain only nonsecret fields"));
    }
    let values = form_schema::validate_inputs(&sparse, input, form_schema::InputPolicy::Public)
        .map_err(|_| conflict("invalid form proposal"))?;
    Ok(Value::Object(values))
}

#[derive(Serialize, ToSchema)]
pub(crate) struct FormWait {
    #[serde(skip_serializing_if = "Option::is_none")]
    journal: Option<Value>,
    wait_id: Uuid,
    run_id: Uuid,
    step_id: Uuid,
    node_id: String,
    attempt: i32,
    status: String,
    revision: i64,
    delivery_revision: i64,
    submission_id: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339::option")]
    deadline_at: Option<time::OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    opened_at: time::OffsetDateTime,
    schema: Value,
    #[schema(schema_with = form_schema::optional_form_values_schema)]
    values: Option<Value>,
    #[schema(schema_with = form_schema::optional_form_values_schema)]
    initial_values: Option<Value>,
    diagnostics: Option<Value>,
    successor_id: Option<Uuid>,
    outcome: Option<String>,
    temporal_workflow_id: String,
    temporal_run_id: String,
}

const SELECT: &str = "select w.*, s.node_id, r.temporal_workflow_id, r.temporal_run_id, q.body as process_body, q.execution_manifest as process_manifest, \
    (select id from run_form_wait successor where successor.predecessor_id=w.id) as successor_id \
    from run_form_wait w join run_step s on s.id=w.step_id join run r on r.id=w.run_id \
    join template_run_request q on q.id=w.template_run_request_id where w.id=$1";

fn view(row: &PgRow, public: bool) -> FormWait {
    let mut values: Option<Value> = row.get("values");
    let schema: Value = row.get("schema");
    if public {
        redact_values(&mut values, &schema);
    }
    FormWait {
        journal: None,
        wait_id: row.get("id"),
        run_id: row.get("run_id"),
        step_id: row.get("step_id"),
        node_id: row.get("node_id"),
        attempt: row.get("attempt"),
        status: row.get("status"),
        revision: row.get("revision"),
        delivery_revision: row.get("delivery_revision"),
        submission_id: row.get("submission_id"),
        deadline_at: row.get("deadline_at"),
        opened_at: row.get("opened_at"),
        schema,
        values,
        initial_values: row.get("initial_values"),
        diagnostics: row.get("diagnostics"),
        successor_id: row.get("successor_id"),
        outcome: row.get("outcome"),
        temporal_workflow_id: row.get("temporal_workflow_id"),
        temporal_run_id: row.get("temporal_run_id"),
    }
}

async fn internal_view(tx: &mut Transaction<'_>, id: Uuid) -> Result<FormWait, InternalError> {
    let row = read(tx, id).await?;
    let mut result = view(&row, false);
    let (next_seq, next_invocation, artifact_bytes) =
        run_journal::cursors(tx, row.get("step_id"), row.get("attempt")).await?;
    result.journal = Some(
        json!({"next_seq":next_seq,"next_invocation":next_invocation,"artifact_bytes":artifact_bytes}),
    );
    Ok(result)
}

fn conflict(message: &str) -> InternalError {
    InternalError::Conflict(message.to_owned())
}

fn redact_values(values: &mut Option<Value>, schema: &Value) {
    if let Some(object) = values.as_mut().and_then(Value::as_object_mut) {
        for field in form_schema::secret_fields(schema) {
            object.remove(&field);
        }
    }
}

fn can_continue_tree(actor: &auth::principal::PrincipalAuthorization, row: &PgRow) -> bool {
    row.get::<Option<Value>, _>("process_manifest").is_some_and(|manifest| {
        crate::access::process::actor_can_start_pinned_tree(
            actor,
            &row.get("process_body"),
            &manifest,
        )
    })
}

async fn read(tx: &mut Transaction<'_>, id: Uuid) -> Result<PgRow, InternalError> {
    sqlx::query(SELECT).bind(id).fetch_optional(&mut **tx).await?.ok_or(InternalError::RunNotFound)
}

async fn lock(tx: &mut Transaction<'_>, id: Uuid) -> Result<PgRow, InternalError> {
    let row = read(tx, id).await?;
    let step: Uuid = row.get("step_id");
    let request = lock_request_for_step(tx, step).await?;
    let run = run_journal::lock_step(tx, step).await?;
    if run != row.get::<Uuid, _>("run_id")
        || request != row.get::<Uuid, _>("template_run_request_id")
    {
        return Err(conflict("form wait provenance is inconsistent"));
    }
    run_journal::lock_attempt(tx, step, row.get("attempt")).await?;
    sqlx::query("select id from run_form_wait where id=$1 for update")
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    read(tx, id).await
}

/// Request precedes Run to match the canonical terminal writer. Resolve the
/// immutable parent without locking a child; `lock_step` rechecks membership.
async fn lock_request_for_step(
    tx: &mut Transaction<'_>,
    step: Uuid,
) -> Result<Uuid, InternalError> {
    sqlx::query_scalar(
        "select q.id from template_run_request q join run r on r.template_run_request_id=q.id \
        join run_step s on s.run_id=r.id where s.id=$1 for update of q",
    )
    .bind(step)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(|| conflict("form wait requires immutable request provenance"))
}

pub(crate) async fn open(
    State(state): State<InternalState>,
    Path(temporal): Path<String>,
    payload: Result<Json<OpenInput>, JsonRejection>,
) -> Result<Json<FormWait>, InternalError> {
    let Json(input) =
        payload.map_err(|_| InternalError::InvalidInput("invalid form wait payload".into()))?;
    if input.attempt < 1 {
        return Err(InternalError::InvalidInput("attempt must be positive".into()));
    }
    let mut tx = state.pool.begin().await?;
    lock_request_for_step(&mut tx, input.step_id).await?;
    let run = run_journal::lock_step(&mut tx, input.step_id).await?;
    crate::run_payloads::ensure_retained(&mut tx, run).await?;
    let attempt = run_journal::lock_attempt(&mut tx, input.step_id, input.attempt).await?;
    let identity = sqlx::query("select r.status, r.workflow_type, r.is_dry_run, r.temporal_run_id, r.template_run_request_id, \
        q.requested_by_principal_id, q.execution_manifest, q.body, q.dry_run, q.temporal_run_id as request_temporal, \
        s.node_id,s.phase from run r join run_step s on s.run_id=r.id \
        join template_run_request q on q.id=r.template_run_request_id where r.id=$1 and s.id=$2")
        .bind(run).bind(input.step_id).fetch_optional(&mut *tx).await?
        .ok_or_else(|| conflict("form wait requires immutable request provenance"))?;
    if identity.get::<String, _>("temporal_run_id") != temporal
        || identity.get::<Option<String>, _>("request_temporal").as_deref()
            != Some(temporal.as_str())
        || identity.get::<bool, _>("is_dry_run")
        || identity.get::<bool, _>("dry_run")
        || identity.get::<String, _>("workflow_type") != crate::template_runs::WORKFLOW_TYPE
        || identity.get::<String, _>("phase") != "execution"
    {
        return Err(conflict("form wait does not belong to this execution"));
    }
    let owner: Uuid = identity.get("requested_by_principal_id");
    let node: String = identity.get("node_id");
    let manifest: Value = identity.get("execution_manifest");
    if !crate::execution_manifest::is_pinned(&manifest) {
        return Err(conflict("form wait requires a pinned execution manifest"));
    }
    let schema = manifest
        .get("late_forms")
        .and_then(|forms| forms.get(&node))
        .ok_or_else(|| conflict("node has no pinned late form"))?;
    form_schema::validate_form_schema(schema)
        .map_err(|_| conflict("pinned late form is invalid"))?;
    let existing: Option<Uuid> =
        sqlx::query_scalar("select id from run_form_wait where step_id=$1 and attempt=$2")
            .bind(input.step_id)
            .bind(input.attempt)
            .fetch_optional(&mut *tx)
            .await?;
    let id = if let Some(id) = existing {
        id
    } else {
        if identity.get::<String, _>("status") != "running"
            || attempt.get::<String, _>("status") != "running"
        {
            return Err(conflict("form wait requires a running attempt"));
        }
        let body: Value = identity.get("body");
        let (opened_at, deadline_at) = opening_times(&mut tx, &body, &node).await?;
        let initial_values = proposal(schema, &input.initial_values)?;
        sqlx::query_scalar(
            "insert into run_form_wait (run_id,step_id,attempt,template_run_request_id, \
            requested_by_principal_id,schema,deadline_at,opened_at,initial_values,diagnostics) values ($1,$2,$3,$4,$5,$6,$7,$8,$9,'[]') returning id",
        )
        .bind(run)
        .bind(input.step_id)
        .bind(input.attempt)
        .bind(identity.get::<Uuid, _>("template_run_request_id"))
        .bind(owner)
        .bind(schema)
        .bind(deadline_at)
        .bind(opened_at)
        .bind(initial_values)
        .fetch_one(&mut *tx)
        .await?
    };
    reconcile_authorized(&mut tx, id, &state).await?;
    let result = internal_view(&mut tx, id).await?;
    crate::wakeups::notify_run(&mut tx, run).await?;
    tx.commit().await?;
    state.wakeups.publish_run(run);
    Ok(Json(result))
}

/// One actual database opening instant owns both immutable timestamps.
async fn opening_times(
    tx: &mut Transaction<'_>,
    body: &Value,
    node: &str,
) -> Result<(time::OffsetDateTime, Option<time::OffsetDateTime>), InternalError> {
    let node = body
        .get("nodes")
        .and_then(Value::as_array)
        .and_then(|nodes| {
            nodes.iter().find(|item| item.get("id").and_then(Value::as_str) == Some(node))
        })
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("form"))
        .ok_or_else(|| conflict("pinned form node is unavailable"))?;
    let duration = node
        .get("timeout")
        .map(|timeout| {
            timeout
                .as_str()
                .and_then(crate::graph::form_timeout_duration)
                .ok_or_else(|| conflict("pinned form timeout is invalid"))
        })
        .transpose()?;
    let opened_at: time::OffsetDateTime =
        sqlx::query_scalar("select clock_timestamp()").fetch_one(&mut **tx).await?;
    let deadline_at = duration
        .map(|duration| {
            opened_at
                .checked_add(duration)
                .ok_or_else(|| conflict("form timeout exceeds timestamp range"))
        })
        .transpose()?;
    Ok((opened_at, deadline_at))
}

/// Reconcile external terminal state and the authoritative database clock.
async fn reconcile(tx: &mut Transaction<'_>, id: Uuid) -> Result<(), InternalError> {
    let row = read(tx, id).await?;
    if row.get::<String, _>("status") == "cleared" {
        if row.get::<Option<String>, _>("outcome").as_deref() == Some("completed") {
            require_live_run(tx, row.get("run_id")).await?;
        }
        return Ok(());
    }
    let terminal: bool = sqlx::query_scalar(
        "select r.status <> 'running' or r.cancel_requested_at is not null or a.status <> 'running' \
        from run r join run_step_attempt a on a.step_id=$2 and a.attempt=$3 where r.id=$1",
    )
    .bind(row.get::<Uuid, _>("run_id"))
    .bind(row.get::<Uuid, _>("step_id"))
    .bind(row.get::<i32, _>("attempt"))
    .fetch_one(&mut **tx)
    .await?;
    let expired: bool = sqlx::query_scalar(
        "select coalesce(deadline_at <= clock_timestamp(),false) from run_form_wait where id=$1",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    if terminal {
        clear(tx, &row, "run_terminal").await?;
    } else if expired {
        clear(tx, &row, "timeout").await?;
    }
    Ok(())
}

/// A completed wait's outcome stays immutable, but it grants no replay or
/// reference delivery after the parent execution ends or cancellation starts.
async fn require_live_run(tx: &mut Transaction<'_>, run: Uuid) -> Result<(), InternalError> {
    let live: bool = sqlx::query_scalar(
        "select status='running' and cancel_requested_at is null from run where id=$1",
    )
    .bind(run)
    .fetch_one(&mut **tx)
    .await?;
    if !live {
        return Err(conflict("form replay requires a live uncanceled run"));
    }
    Ok(())
}

async fn reconcile_authorized(
    tx: &mut Transaction<'_>,
    id: Uuid,
    state: &InternalState,
) -> Result<(), InternalError> {
    reconcile(tx, id).await?;
    let row = read(tx, id).await?;
    let cleared = row.get::<String, _>("status") == "cleared";
    if cleared && row.get::<Option<String>, _>("outcome").as_deref() != Some("completed") {
        return Ok(());
    }
    let actor = auth::principal::resolve_request_authorization(
        tx,
        state.auth.authorization_context(),
        row.get("template_run_request_id"),
    )
    .await?;
    if !actor.is_some_and(|actor| can_continue_tree(&actor, &row)) {
        if cleared {
            return Err(conflict("completed form replay authorization denied"));
        }
        clear(tx, &row, "authorization_denied").await?;
    }
    Ok(())
}

async fn clear(tx: &mut Transaction<'_>, row: &PgRow, outcome: &str) -> Result<(), InternalError> {
    crate::run_payloads::ensure_retained(tx, row.get("run_id")).await?;
    if row.get::<String, _>("status") == "cleared" {
        return Ok(());
    }
    let success = outcome == "completed";
    let mut outputs = if success { row.get::<Option<Value>, _>("values") } else { None };
    redact_values(&mut outputs, &row.get::<Value, _>("schema"));
    run_journal::finish_form_attempt(tx, row.get("step_id"), row.get("attempt"), outcome, outputs)
        .await?;
    sqlx::query("update run_form_wait set status='cleared',values=case when $2='completed' then values else null end,outcome=$2,revision=revision+1,updated_at=clock_timestamp() where id=$1")
        .bind(row.get::<Uuid,_>("id")).bind(outcome).execute(&mut **tx).await?;
    if matches!(outcome, "authorization_denied" | "timeout") {
        crate::internal::fail_template_run(tx, row.get("template_run_request_id"), outcome).await?;
    }
    Ok(())
}

pub(crate) async fn fetch(
    State(state): State<InternalState>,
    Path(id): Path<Uuid>,
) -> Result<Json<FormWait>, InternalError> {
    let mut tx = state.pool.begin().await?;
    let row = lock(&mut tx, id).await?;
    crate::run_payloads::ensure_retained(&mut tx, row.get("run_id")).await?;
    reconcile_authorized(&mut tx, id, &state).await?;
    let result = internal_view(&mut tx, id).await?;
    tx.commit().await?;
    Ok(Json(result))
}

#[derive(Serialize)]
pub(crate) struct DueWait {
    wait_id: Uuid,
    revision: i64,
    delivery_revision: i64,
    status: String,
    temporal_workflow_id: String,
    temporal_run_id: String,
}

/// Claim at most 100 oldest eligible hints for five seconds. Renewal moves failed
/// deliveries behind unclaimed work, even once the lease expires. Fetch remains
/// authoritative for active waits. Cleared hints carry only immutable routing
/// metadata, not replay values; ack never suppresses a waiting rights/deadline check.
pub(crate) async fn due(
    State(state): State<InternalState>,
) -> Result<Json<Vec<DueWait>>, InternalError> {
    let rows = sqlx::query("with candidates as ( \
        select id,next_delivery_at from run_form_wait where next_delivery_at <= statement_timestamp() \
        and (delivery_revision < revision or status='waiting') \
        order by next_delivery_at,id limit 100 for update skip locked), claimed as ( \
        update run_form_wait w set next_delivery_at=statement_timestamp()+interval '5 seconds' \
        from candidates c where w.id=c.id returning w.id,w.run_id,w.revision,w.delivery_revision,w.status) \
        select w.id,w.revision,w.delivery_revision,w.status,r.temporal_workflow_id,r.temporal_run_id \
        from claimed w join candidates c on c.id=w.id join run r on r.id=w.run_id \
        order by c.next_delivery_at,w.id")
        .fetch_all(&state.pool).await?;
    Ok(Json(
        rows.into_iter()
            .map(|row| DueWait {
                wait_id: row.get("id"),
                revision: row.get("revision"),
                delivery_revision: row.get("delivery_revision"),
                status: row.get("status"),
                temporal_workflow_id: row.get("temporal_workflow_id"),
                temporal_run_id: row.get("temporal_run_id"),
            })
            .collect(),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RevisionInput {
    revision: i64,
}

pub(crate) async fn ack(
    State(state): State<InternalState>,
    Path(id): Path<Uuid>,
    payload: Result<Json<RevisionInput>, JsonRejection>,
) -> Result<StatusCode, InternalError> {
    let Json(input) =
        payload.map_err(|_| InternalError::InvalidInput("invalid revision payload".into()))?;
    let mut tx = state.pool.begin().await?;
    let row = lock(&mut tx, id).await?;
    if input.revision < 1 || input.revision > row.get::<i64, _>("revision") {
        return Err(conflict("unknown delivery revision"));
    }
    sqlx::query(
        "update run_form_wait set delivery_revision=greatest(delivery_revision,$2) where id=$1",
    )
    .bind(id)
    .bind(input.revision)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn complete(
    State(state): State<InternalState>,
    Path(id): Path<Uuid>,
    payload: Result<Json<DecisionInput>, JsonRejection>,
) -> Result<Json<FormWait>, InternalError> {
    let Json(input) =
        payload.map_err(|_| InternalError::InvalidInput("invalid revision payload".into()))?;
    let mut tx = state.pool.begin().await?;
    let row = lock(&mut tx, id).await?;
    crate::run_payloads::ensure_retained(&mut tx, row.get("run_id")).await?;
    reconcile_authorized(&mut tx, id, &state).await?;
    let row = read(&mut tx, id).await?;
    let decision = serde_json::to_value(&input).map_err(|_| conflict("invalid form decision"))?;
    if !reconcile_decision_retry(&mut tx, &row, &decision, &state).await? {
        tx.commit().await?;
        return Err(conflict("form decision differs from recorded outcome"));
    }
    let status: String = row.get("status");
    if status == "cleared"
        && matches!(
            row.get::<Option<String>, _>("outcome").as_deref(),
            Some("completed" | "rejected")
        )
        && input.revision == row.get::<i64, _>("revision") - 1
    {
        // Exact retry of the accepted completion.
    } else if status == "submitted" && input.revision == row.get::<i64, _>("revision") {
        apply_decision(&mut tx, &row, &input, &decision).await?;
    } else {
        tx.commit().await?;
        return Err(conflict("form submission is not available at this revision"));
    }
    let result = internal_view(&mut tx, id).await?;
    let run_id: Uuid = result.run_id;
    crate::wakeups::notify_run(&mut tx, run_id).await?;
    tx.commit().await?;
    state.wakeups.publish_run(run_id);
    Ok(Json(result))
}

async fn apply_decision(
    tx: &mut Transaction<'_>,
    row: &PgRow,
    input: &DecisionInput,
    decision: &Value,
) -> Result<(), InternalError> {
    let issues = validate_decision(tx, row, input).await?;
    sqlx::query("update run_form_wait set decision=$2 where id=$1")
        .bind(row.get::<Uuid, _>("id"))
        .bind(decision)
        .execute(&mut **tx)
        .await?;
    if issues.is_empty() {
        clear(tx, row, "completed").await
    } else {
        reject(tx, row, Value::Array(issues)).await
    }
}

async fn reconcile_decision_retry(
    tx: &mut Transaction<'_>,
    row: &PgRow,
    decision: &Value,
    state: &InternalState,
) -> Result<bool, InternalError> {
    if row.get::<String, _>("status") != "cleared" {
        return Ok(true);
    }
    if row.get::<Option<Value>, _>("decision").as_ref() != Some(decision) {
        return Ok(false);
    }
    if let Some(successor) = row.get::<Option<Uuid>, _>("successor_id") {
        lock(tx, successor).await?;
        reconcile_authorized(tx, successor, state).await?;
    }
    Ok(true)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DecisionInput {
    revision: i64,
    #[serde(default)]
    checks: Vec<CheckDecision>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CheckDecision {
    check_id: String,
    valid: bool,
    issues: Vec<FieldIssue>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct FieldIssue {
    field: String,
    reason_code: IssueReason,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum IssueReason {
    Occupied,
    Invalid,
    Unavailable,
}

async fn validate_decision(
    tx: &mut Transaction<'_>,
    row: &PgRow,
    input: &DecisionInput,
) -> Result<Vec<Value>, InternalError> {
    let body: Value = sqlx::query_scalar("select body from template_run_request where id=$1")
        .bind(row.get::<Uuid, _>("template_run_request_id"))
        .fetch_one(&mut **tx)
        .await?;
    let node = body["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|node| node["id"].as_str() == Some(row.get::<String, _>("node_id").as_str()))
        .ok_or_else(|| conflict("form node is not pinned"))?;
    let expected: Vec<_> = node["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|check| check["id"].as_str())
        .collect();
    if expected.len() > 32
        || expected != input.checks.iter().map(|check| check.check_id.as_str()).collect::<Vec<_>>()
    {
        return Err(conflict("form decisions must cover exactly the pinned checks"));
    }
    let schema: Value = row.get("schema");
    validate_check_decisions(&schema, &input.checks)?;
    Ok(public_decision_issues(&input.checks))
}

fn validate_check_decisions(schema: &Value, checks: &[CheckDecision]) -> Result<(), InternalError> {
    let secrets = form_schema::secret_fields(schema);
    for check in checks {
        if check.valid != check.issues.is_empty() || check.issues.len() > 32 {
            return Err(conflict("inconsistent form check decision"));
        }
        for issue in &check.issues {
            if schema["properties"].get(&issue.field).is_none() || secrets.contains(&issue.field) {
                return Err(conflict("diagnostics must target declared nonsecret fields"));
            }
        }
    }
    Ok(())
}

fn public_decision_issues(checks: &[CheckDecision]) -> Vec<Value> {
    let mut issues = Vec::new();
    for check in checks {
        for issue in &check.issues {
            // One diagnostic per field, in pinned check/result order. Retain
            // the complete validated decision separately; this is only the public batch.
            if issues.len() < 32
                && !issues.iter().any(|existing: &Value| existing["field"] == issue.field)
            {
                issues.push(json!({"check_id":check.check_id,"field":issue.field,"reason_code":issue.reason_code}));
            }
        }
    }
    issues
}

#[cfg(test)]
mod decision_tests {
    use super::{
        CheckDecision, FieldIssue, IssueReason, public_decision_issues, validate_check_decisions,
    };
    use serde_json::{Value, json};

    fn full_decision() -> (Value, Vec<CheckDecision>) {
        let mut schema = json!({"properties":{}});
        let checks = (0..32)
            .map(|check| {
                let issues = (0..32)
                    .map(|ordinal| {
                        let field = format!("field{}", check * 32 + ordinal);
                        schema["properties"][&field] = json!({"type":"string"});
                        FieldIssue { field, reason_code: IssueReason::Occupied }
                    })
                    .collect();
                CheckDecision { check_id: format!("check{check}"), valid: false, issues }
            })
            .collect();
        (schema, checks)
    }

    #[test]
    fn full_decision_validates_tail_before_bounding_public_issues() {
        let (mut schema, checks) = full_decision();
        validate_check_decisions(&schema, &checks).unwrap();
        let issues = public_decision_issues(&checks);
        assert_eq!(issues.len(), 32);
        assert_eq!(
            issues[0],
            json!({"check_id":"check0","field":"field0","reason_code":"occupied"})
        );
        assert_eq!(issues[31]["field"], "field31");

        schema["properties"].as_object_mut().unwrap().remove("field1023");
        assert!(validate_check_decisions(&schema, &checks).is_err());
        schema["properties"]["field1023"] = json!({"type":"string","writeOnly":true});
        assert!(validate_check_decisions(&schema, &checks).is_err());
        schema["properties"]["field1023"] = json!({"type":"string"});
        let mut checks = checks;
        checks[31].valid = true;
        assert!(validate_check_decisions(&schema, &checks).is_err());
        checks[31].valid = false;
        checks[31]
            .issues
            .push(FieldIssue { field: "field0".into(), reason_code: IssueReason::Invalid });
        assert!(validate_check_decisions(&schema, &checks).is_err());
    }

    #[test]
    fn public_issues_keep_first_field_reason_and_pinned_check_order() {
        let checks: Vec<CheckDecision> = serde_json::from_value(json!([
            {"check_id":"first","valid":false,"issues":[
                {"field":"a","reason_code":"occupied"},
                {"field":"a","reason_code":"invalid"}]},
            {"check_id":"second","valid":false,"issues":[
                {"field":"a","reason_code":"unavailable"},
                {"field":"b","reason_code":"invalid"}]}
        ]))
        .unwrap();
        assert_eq!(
            public_decision_issues(&checks),
            vec![
                json!({"check_id":"first","field":"a","reason_code":"occupied"}),
                json!({"check_id":"second","field":"b","reason_code":"invalid"})
            ]
        );
    }
}

async fn reject(
    tx: &mut Transaction<'_>,
    row: &PgRow,
    diagnostics: Value,
) -> Result<(), InternalError> {
    let step: Uuid = row.get("step_id");
    let next = row
        .get::<i32, _>("attempt")
        .checked_add(1)
        .ok_or_else(|| conflict("form attempt ordinal exhausted"))?;
    let now: time::OffsetDateTime =
        sqlx::query_scalar("select clock_timestamp()").fetch_one(&mut **tx).await?;
    let name: String = sqlx::query_scalar("select name from run_step where id=$1")
        .bind(step)
        .fetch_one(&mut **tx)
        .await?;
    run_journal::finish_form_attempt(tx, step, row.get("attempt"), "rejected", None).await?;
    let opening = run_journal::OpenInput::human_successor(row.get("node_id"), name, next, now);
    run_journal::record_attempt(tx, step, &opening).await?;
    let mut carry: Value = row
        .get::<Option<Value>, _>("values")
        .ok_or_else(|| conflict("submitted form has no candidate"))?;
    if let Some(values) = carry.as_object_mut() {
        for field in form_schema::secret_fields(&row.get::<Value, _>("schema")) {
            values.remove(&field);
        }
    }
    sqlx::query("insert into run_form_wait (run_id,step_id,attempt,template_run_request_id,requested_by_principal_id,schema,deadline_at,opened_at,initial_values,diagnostics,predecessor_id) values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
        .bind(row.get::<Uuid,_>("run_id")).bind(step).bind(next).bind(row.get::<Uuid,_>("template_run_request_id"))
        .bind(row.get::<Uuid,_>("requested_by_principal_id")).bind(row.get::<Value,_>("schema"))
        .bind(row.get::<Option<time::OffsetDateTime>,_>("deadline_at")).bind(now).bind(carry).bind(diagnostics).bind(row.get::<Uuid,_>("id"))
        .execute(&mut **tx).await?;
    sqlx::query("update run_form_wait set status='cleared',outcome='rejected',revision=revision+1,updated_at=clock_timestamp() where id=$1")
        .bind(row.get::<Uuid,_>("id")).execute(&mut **tx).await?;
    Ok(())
}

pub(crate) enum FormError {
    Auth(auth::AuthError),
    Forbidden,
    Internal(InternalError),
}
impl From<InternalError> for FormError {
    fn from(error: InternalError) -> Self {
        Self::Internal(error)
    }
}
impl From<sqlx::Error> for FormError {
    fn from(error: sqlx::Error) -> Self {
        Self::Internal(error.into())
    }
}
impl IntoResponse for FormError {
    fn into_response(self) -> Response {
        match self {
            Self::Auth(error) => error.into_response(),
            Self::Forbidden => (StatusCode::FORBIDDEN, "form wait access denied").into_response(),
            Self::Internal(error) => error.into_response(),
        }
    }
}

async fn authorize(
    tx: &mut Transaction<'_>,
    row: &PgRow,
    actor: &auth::principal::PrincipalAuthorization,
    run: Uuid,
) -> Result<(), FormError> {
    if row.get::<Uuid, _>("run_id") != run
        || row.get::<Uuid, _>("requested_by_principal_id") != actor.principal_id
    {
        return Err(FormError::Forbidden);
    }
    if !can_continue_tree(actor, row) {
        if row.get::<String, _>("status") != "cleared" {
            let id: Uuid = row.get("id");
            reconcile(tx, id).await?;
            let current = read(tx, id).await?;
            clear(tx, &current, "authorization_denied").await?;
        }
        return Err(FormError::Forbidden);
    }
    Ok(())
}

#[utoipa::path(get,path="/api/runs/{id}/forms/{wait_id}",tag="runs",security(("session"=[])),
    params(("id"=Uuid,Path),("wait_id"=Uuid,Path)),
    responses((status=200,body=FormWait),(status=401),(status=403),(status=404),(status=409),(status=410),(status=500)))]
pub(crate) async fn get_run_form_wait(
    State(state): State<AppState>,
    session: Session,
    Path((run, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<FormWait>, FormError> {
    let actor =
        auth::principal::session_authorization(&session, &state).await.map_err(FormError::Auth)?;
    form_wait_for_principal(&state, &actor, run, id).await.map(Json)
}

/// The shared form-wait read: lock the wait row, authorize the actor against
/// the run, retain the run payloads before reconciling, then commit and return
/// the decided view. The session handler and the MCP surface both call it, so
/// neither can skip the authorization or the payload retention.
pub(crate) async fn form_wait_for_principal(
    state: &AppState,
    actor: &auth::principal::PrincipalAuthorization,
    run: Uuid,
    id: Uuid,
) -> Result<FormWait, FormError> {
    let mut tx = state.pool.begin().await?;
    let row = lock(&mut tx, id).await?;
    let access = authorize_request(&mut tx, state, &row, actor, run).await;
    // A credential missing a scope is not evidence that the owner lost it.
    // Reject before reconciliation; dropping this transaction preserves the wait.
    if access.is_ok() {
        crate::run_payloads::ensure_retained(&mut tx, row.get("run_id")).await?;
        reconcile(&mut tx, id).await?;
    }
    let result = view(&read(&mut tx, id).await?, true);
    tx.commit().await?;
    access?;
    Ok(result)
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SubmitInput {
    pub(crate) revision: i64,
    pub(crate) submission_id: Uuid,
    #[schema(schema_with = form_schema::form_values_schema)]
    pub(crate) values: Value,
}

#[utoipa::path(post,path="/api/runs/{id}/forms/{wait_id}",tag="runs",security(("session"=[])),
    params(("id"=Uuid,Path),("wait_id"=Uuid,Path)),request_body=SubmitInput,
    responses((status=200,body=FormWait),(status=400),(status=401),(status=403),(status=404),(status=409),(status=410),(status=500)))]
pub(crate) async fn submit_form(
    State(state): State<AppState>,
    session: Session,
    Path((run, id)): Path<(Uuid, Uuid)>,
    payload: Result<Json<SubmitInput>, JsonRejection>,
) -> Result<Json<FormWait>, FormError> {
    let actor =
        auth::principal::session_authorization(&session, &state).await.map_err(FormError::Auth)?;
    let Json(input) = payload
        .map_err(|_| InternalError::InvalidInput("invalid form submission payload".into()))?;
    submit_for_principal(&state, &actor, run, id, input).await
}

async fn authorize_request(
    tx: &mut Transaction<'_>,
    state: &AppState,
    row: &PgRow,
    actor: &auth::principal::PrincipalAuthorization,
    run: Uuid,
) -> Result<(), FormError> {
    if row.get::<Uuid, _>("run_id") != run
        || row.get::<Uuid, _>("requested_by_principal_id") != actor.principal_id
    {
        return Err(FormError::Forbidden);
    }
    if matches!(&actor.execution_authority, auth::principal::ExecutionAuthority::ApiToken { .. })
        && !can_continue_tree(actor, row)
    {
        return Err(FormError::Forbidden);
    }
    let owner = auth::principal::resolve_principal_authorization(
        &mut **tx,
        state.auth.authorization_context(),
        actor.principal_id,
    )
    .await?
    .ok_or(FormError::Forbidden)?;
    authorize(tx, row, &owner, run).await?;
    if !can_continue_tree(actor, row) {
        return Err(FormError::Forbidden);
    }
    let origin = auth::principal::resolve_request_authorization(
        tx,
        state.auth.authorization_context(),
        row.get("template_run_request_id"),
    )
    .await?
    .ok_or(FormError::Forbidden)?;
    authorize(tx, row, &origin, run).await
}

#[derive(Serialize)]
pub(crate) struct PendingFormsPage {
    items: Vec<FormWait>,
    next_offset: Option<i64>,
}

pub(crate) async fn pending_forms_for_principal(
    state: &AppState,
    actor: &auth::principal::PrincipalAuthorization,
    limit: Option<i64>,
    offset: Option<i64>,
) -> Result<PendingFormsPage, FormError> {
    let limit = limit.unwrap_or(50).clamp(1, 200);
    let offset = offset.unwrap_or(0).max(0);
    let next = offset
        .checked_add(limit)
        .ok_or_else(|| InternalError::InvalidInput("form page offset is too large".to_owned()))?;
    let mut tx = state.pool.begin().await?;
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *tx)
        .await?;
    let mut ids: Vec<Uuid> = sqlx::query_scalar(
        "select w.id from run_form_wait w where w.requested_by_principal_id=$1 and w.status='waiting' \
         and (w.deadline_at is null or w.deadline_at > now()) \
         and not exists (select 1 from run_payload_cleanup c where c.run_id=w.run_id) \
         order by w.opened_at, w.id limit $2 offset $3",
    ).bind(actor.principal_id).bind(limit + 1).bind(offset).fetch_all(&mut *tx).await?;
    let has_more = i64::try_from(ids.len()).unwrap_or(i64::MAX) > limit;
    if has_more {
        ids.pop();
    }
    let mut forms = Vec::new();
    for id in ids {
        let row = read(&mut tx, id).await?;
        let origin = auth::principal::resolve_request_authorization(
            &mut tx,
            state.auth.authorization_context(),
            row.get("template_run_request_id"),
        )
        .await?;
        if origin.is_some_and(|origin| can_continue_tree(&origin, &row))
            && can_continue_tree(actor, &row)
        {
            forms.push(view(&row, true));
        }
    }
    Ok(PendingFormsPage { items: forms, next_offset: has_more.then_some(next) })
}

pub(crate) async fn submit_for_principal(
    state: &AppState,
    actor: &auth::principal::PrincipalAuthorization,
    run: Uuid,
    id: Uuid,
    input: SubmitInput,
) -> Result<Json<FormWait>, FormError> {
    let mut tx = state.pool.begin().await?;
    let row = lock(&mut tx, id).await?;
    if let Err(error) = authorize_request(&mut tx, state, &row, actor, run).await {
        tx.commit().await?;
        return Err(error);
    }
    crate::run_payloads::ensure_retained(&mut tx, row.get("run_id")).await?;
    accept_submission(tx, state, actor, id, input).await
}

async fn accept_submission(
    mut tx: Transaction<'_>,
    state: &AppState,
    actor: &auth::principal::PrincipalAuthorization,
    id: Uuid,
    input: SubmitInput,
) -> Result<Json<FormWait>, FormError> {
    reconcile(&mut tx, id).await?;
    let row = read(&mut tx, id).await?;
    let schema: Value = row.get("schema");
    let mut values =
        form_schema::validate_inputs(&schema, &input.values, form_schema::InputPolicy::Public)
            .map_err(InternalError::InvalidInput)?;
    let origin = auth::principal::resolve_request_authorization(
        &mut tx,
        state.auth.authorization_context(),
        row.get("template_run_request_id"),
    )
    .await?
    .ok_or(FormError::Forbidden)?;
    for authorization in [actor, &origin] {
        crate::people::require_registry_input_permissions(authorization, &schema, &values)
            .map_err(|_| FormError::Forbidden)?;
    }
    // Identity binds the original typed answers, not the default-expanded
    // execution values. serde_json's object map gives stable key ordering.
    let fingerprint = input.values.to_string();
    // A submission UUID is an idempotency key, never a capability.
    if same_submission(&row, &input) {
        check_fingerprint(&row, &state.keyring, &fingerprint)?;
        let result = view(&row, true);
        tx.commit().await?;
        return Ok(Json(result));
    }
    if !waiting_at_revision(&row, input.revision) {
        tx.commit().await?;
        return Err(conflict("form wait is not waiting at this revision").into());
    }
    crate::people::admit_registry_inputs(
        &mut tx,
        state.auth.authorization_context(),
        actor.principal_id,
        &schema,
        &values,
    )
    .await
    .map_err(|error| match error {
        crate::people::RegistryInputError::Forbidden => FormError::Forbidden,
        crate::people::RegistryInputError::ManagedGroupUnavailable { field, detail } => {
            FormError::Internal(InternalError::InvalidInput(format!("field '{field}' {detail}")))
        }
        other => FormError::Internal(other.into()),
    })?;
    seal_values(&mut tx, &state.keyring, &schema, &mut values, row.get("template_run_request_id"))
        .await?;
    let encrypted_fingerprint =
        state.keyring.encrypt(fingerprint.as_bytes()).map_err(InternalError::Crypto)?;
    sqlx::query("update run_form_wait set status='submitted',submission_id=$2,values=$3,input_fingerprint_ciphertext=$4,input_fingerprint_nonce=$5,input_fingerprint_key_version=$6,revision=revision+1,updated_at=clock_timestamp() where id=$1")
        .bind(id).bind(input.submission_id).bind(Value::Object(values)).bind(encrypted_fingerprint.ciphertext)
        .bind(encrypted_fingerprint.nonce).bind(encrypted_fingerprint.key_version).execute(&mut *tx).await?;
    crate::secrets::insert_audit_event(
        &mut tx,
        actor.principal_id,
        "run.form.submit",
        &id.to_string(),
    )
    .await
    .map_err(InternalError::from)?;
    let run_id: Uuid = row.get("run_id");
    let result = view(&read(&mut tx, id).await?, true);
    crate::wakeups::notify_dispatch(&mut tx, crate::wakeups::TOPIC_FORMS).await?;
    crate::wakeups::notify_run(&mut tx, run_id).await?;
    tx.commit().await?;
    state.wakeups.publish_dispatch(crate::wakeups::TOPIC_FORMS);
    state.wakeups.publish_run(run_id);
    Ok(Json(result))
}

fn same_submission(row: &PgRow, input: &SubmitInput) -> bool {
    let status: String = row.get("status");
    let revision: i64 = row.get("revision");
    let accepted = (status == "submitted" && revision == 2)
        || (status == "cleared"
            && revision == 3
            && row.get::<Option<String>, _>("outcome").as_deref() == Some("completed"));
    accepted
        && input.revision == 1
        && row.get::<Option<Uuid>, _>("submission_id") == Some(input.submission_id)
}

fn waiting_at_revision(row: &PgRow, revision: i64) -> bool {
    row.get::<String, _>("status") == "waiting" && revision == row.get::<i64, _>("revision")
}

fn check_fingerprint(
    row: &PgRow,
    keyring: &crate::crypto::MasterKeyring,
    fingerprint: &str,
) -> Result<(), InternalError> {
    let ciphertext: Vec<u8> = row.get("input_fingerprint_ciphertext");
    let nonce: Vec<u8> = row.get("input_fingerprint_nonce");
    let plaintext = zeroize::Zeroizing::new(
        keyring
            .decrypt(&ciphertext, &nonce, row.get("input_fingerprint_key_version"))
            .map_err(InternalError::Crypto)?,
    );
    if plaintext.as_slice().ct_eq(fingerprint.as_bytes()).unwrap_u8() != 1 {
        return Err(conflict("submission id already names different inputs"));
    }
    Ok(())
}

/// Seal schema-declared secrets atomically with acceptance, never on a pool
/// connection outside the caller's transaction.
async fn seal_values(
    tx: &mut Transaction<'_>,
    keyring: &crate::crypto::MasterKeyring,
    schema: &Value,
    values: &mut serde_json::Map<String, Value>,
    owner: Uuid,
) -> Result<(), InternalError> {
    for field in form_schema::secret_fields(schema) {
        let Some(value) = values.get(&field).and_then(Value::as_str) else {
            continue;
        };
        let name = format!("run-form-{}-{field}", Uuid::new_v4());
        crate::secrets::store_secret(tx, keyring, &name, value, Some(owner)).await?;
        values.insert(field, json!(format!("secret://{name}")));
    }
    Ok(())
}

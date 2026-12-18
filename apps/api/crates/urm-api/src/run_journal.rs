//! Canonical step identity and attempt lifecycle. Every writer locks Run → Step
//! → Attempt. Attempt metadata has one owner: `run_step_attempt`.

use crate::internal::{InternalError, InternalState};
use axum::{
    Json,
    extract::{Path, State, rejection::JsonRejection},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Row, postgres::PgRow, types::Uuid};

type Transaction<'a> = sqlx::Transaction<'a, sqlx::Postgres>;

pub(crate) fn parse_step(raw: &str) -> Result<Uuid, InternalError> {
    raw.parse().map_err(|_| InternalError::InvalidInput("step_id must be a UUID".to_owned()))
}

pub(crate) fn micros(at: time::OffsetDateTime) -> time::OffsetDateTime {
    time::OffsetDateTime::from_unix_timestamp_nanos(
        at.unix_timestamp_nanos().div_euclid(1000) * 1000,
    )
    .expect("truncating a timestamp preserves its range")
}

/// Resolve the parent without locking a child first, then recheck membership
/// while holding the run lock. Payload cleanup uses the same lock order.
pub(crate) async fn lock_step(
    tx: &mut Transaction<'_>,
    step_id: Uuid,
) -> Result<Uuid, InternalError> {
    let parent: Option<Uuid> = sqlx::query_scalar("select run_id from run_step where id=$1")
        .bind(step_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(InternalError::from)?;
    let parent = parent.ok_or(InternalError::UnknownStep)?;
    sqlx::query("select id from run where id=$1 for update")
        .bind(parent)
        .fetch_optional(&mut **tx)
        .await
        .map_err(InternalError::from)?
        .ok_or(InternalError::UnknownRun)?;
    lock_step_in_run(tx, parent, step_id).await?;
    Ok(parent)
}

/// The caller already holds this Run. Check membership in the child-lock
/// query; never resolve and lock another parent from an untrusted Step UUID.
pub(crate) async fn lock_step_in_run(
    tx: &mut Transaction<'_>,
    run_id: Uuid,
    step_id: Uuid,
) -> Result<(), InternalError> {
    sqlx::query("select id from run_step where id=$1 and run_id=$2 for update")
        .bind(step_id)
        .bind(run_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(InternalError::from)?
        .ok_or(InternalError::UnknownStep)?;
    Ok(())
}

pub(crate) async fn lock_attempt(
    tx: &mut Transaction<'_>,
    step_id: Uuid,
    attempt: i32,
) -> Result<PgRow, InternalError> {
    sqlx::query(
        "select id, max_attempts, status, started_at, finished_at, detail, \
                 inputs::text as inputs, outputs::text as outputs from run_step_attempt \
                 where step_id=$1 and attempt=$2 for update",
    )
    .bind(step_id)
    .bind(attempt)
    .fetch_optional(&mut **tx)
    .await
    .map_err(InternalError::from)?
    .ok_or(InternalError::UnknownStep)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OpenInput {
    node_id: String,
    #[serde(default = "first_occurrence", skip_serializing_if = "is_first_occurrence")]
    occurrence: i32,
    phase: String,
    name: String,
    attempt: i32,
    #[serde(deserialize_with = "deserialize_attempt_limit")]
    max_attempts: Option<i32>,
    #[serde(with = "time::serde::rfc3339")]
    started_at: time::OffsetDateTime,
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    inputs: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    accepted_inputs: Option<crate::resource_contract::ResourceOperationIntent>,
}

fn first_occurrence() -> i32 {
    1
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "Serde's skip_serializing_if callback borrows the field"
)]
fn is_first_occurrence(occurrence: &i32) -> bool {
    *occurrence == 1
}

fn contains_secret_uri(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains("secret://"),
        Value::Array(items) => items.iter().any(contains_secret_uri),
        Value::Object(items) => items.values().any(contains_secret_uri),
        _ => false,
    }
}

#[derive(Serialize)]
pub(crate) struct Opened {
    step_id: String,
    attempt_id: String,
    next_seq: i32,
    next_invocation: i32,
    artifact_bytes: i64,
}

impl OpenInput {
    pub(crate) fn human_successor(
        node_id: String,
        name: String,
        attempt: i32,
        started_at: time::OffsetDateTime,
    ) -> Self {
        Self {
            node_id,
            occurrence: 1,
            phase: "execution".into(),
            name,
            attempt,
            max_attempts: None,
            started_at: micros(started_at),
            detail: None,
            inputs: None,
            accepted_inputs: None,
        }
    }
}

/// Finish a form-owned attempt under the caller's canonical locks.
pub(crate) async fn finish_form_attempt(
    tx: &mut Transaction<'_>,
    step: Uuid,
    attempt: i32,
    outcome: &str,
    outputs: Option<Value>,
) -> Result<(), InternalError> {
    sqlx::query("update run_step_attempt set status=$3,finished_at=clock_timestamp(),detail=$4,outputs=$5 where step_id=$1 and attempt=$2 and status='running'")
        .bind(step).bind(attempt).bind(if outcome=="completed" {"succeeded"} else {"failed"}).bind(outcome).bind(outputs).execute(&mut **tx).await?;
    Ok(())
}

/// The key is required even when its explicit value is null.
fn deserialize_attempt_limit<'de, D>(deserializer: D) -> Result<Option<i32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<i32>::deserialize(deserializer)
}

async fn require_human_form(
    tx: &mut Transaction<'_>,
    run: Uuid,
    input: &OpenInput,
) -> Result<(), InternalError> {
    let human: bool = sqlx::query_scalar(
        "select exists(select 1 from run r join template_run_request q on q.id=r.template_run_request_id \
         where r.id=$1 and r.workflow_type='urm.run-template' and not r.is_dry_run and not q.dry_run \
         and q.temporal_run_id=r.temporal_run_id and q.execution_manifest->>'state'='pinned' \
         and q.execution_manifest->'late_forms' ? $2 \
         and exists(select 1 from jsonb_array_elements(q.body->'nodes') n \
                    where n->>'id'=$2 and n->>'type'='form'))",
    )
    .bind(run)
    .bind(&input.node_id)
    .fetch_one(&mut **tx)
    .await?;
    // Successors belong to the form-decision transaction, not arbitrary worker
    // retries of journal/open. This entrypoint opens only the initial wait.
    if input.phase != "execution" || input.occurrence != 1 || input.attempt != 1 || !human {
        return Err(InternalError::InvalidInput(
            "nullable attempt limit requires a pinned human form".to_owned(),
        ));
    }
    Ok(())
}

async fn require_action_authority(
    tx: &mut Transaction<'_>,
    state: &InternalState,
    run_id: Uuid,
    node_id: &str,
) -> Result<(), InternalError> {
    let row = sqlx::query("select r.workflow_type,r.is_dry_run,r.temporal_run_id,r.temporal_workflow_id,r.template_run_request_id, q.dry_run as request_dry_run,q.temporal_run_id as request_temporal,q.body,q.execution_manifest from run r left join template_run_request q on q.id=r.template_run_request_id where r.id=$1")
        .bind(run_id).fetch_one(&mut **tx).await?;
    if row.get::<String, _>("workflow_type") != crate::template_runs::WORKFLOW_TYPE
        || row.get::<bool, _>("is_dry_run")
    {
        return Ok(());
    }
    let denied =
        || InternalError::Unprocessable("template execution authority is unavailable".to_owned());
    let request_id: Uuid =
        row.get::<Option<Uuid>, _>("template_run_request_id").ok_or_else(denied)?;
    if row.get::<Option<bool>, _>("request_dry_run") != Some(false)
        || row.get::<Option<String>, _>("request_temporal").as_deref()
            != Some(row.get::<String, _>("temporal_run_id").as_str())
        || row.get::<String, _>("temporal_workflow_id") != format!("template-run-{request_id}")
    {
        return Err(denied());
    }
    let body: Value = row.try_get("body").map_err(|_| denied())?;
    let manifest: Value = row.try_get("execution_manifest").map_err(|_| denied())?;
    if !crate::execution_manifest::is_pinned(&manifest) {
        return Err(denied());
    }
    let nodes = body.get("nodes").and_then(Value::as_array).ok_or_else(denied)?;
    let matching: Vec<_> = nodes
        .iter()
        .filter(|node| node.get("id").and_then(Value::as_str) == Some(node_id))
        .collect();
    let [node] = matching.as_slice() else { return Err(denied()) };
    if node.get("type").and_then(Value::as_str) != Some("action") {
        return Ok(());
    }
    let actor = crate::auth::principal::resolve_request_authorization(
        tx,
        state.auth.authorization_context(),
        request_id,
    )
    .await?
    .ok_or_else(denied)?;
    if !crate::access::process::actor_can_start_pinned_tree(&actor, &body, &manifest) {
        return Err(denied());
    }
    Ok(())
}

pub(crate) async fn open(
    State(state): State<InternalState>,
    Path(temporal_run_id): Path<String>,
    payload: Result<Json<OpenInput>, JsonRejection>,
) -> Result<Json<Opened>, InternalError> {
    let Json(mut input) = payload
        .map_err(|_| InternalError::InvalidInput("invalid journal opening payload".to_owned()))?;
    if temporal_run_id.trim().is_empty()
        || input.node_id.trim().is_empty()
        || input.occurrence < 1
        || input.name.trim().is_empty()
        || !matches!(input.phase.as_str(), "execution" | "compensation")
        || input.attempt < 1
        || input.max_attempts.is_some_and(|limit| limit < input.attempt)
    {
        return Err(InternalError::InvalidInput(
            "invalid journal identity or attempt bounds".to_owned(),
        ));
    }
    input.started_at = micros(input.started_at);
    let mut tx = state.pool.begin().await.map_err(InternalError::from)?;
    let run_id: Uuid = sqlx::query_scalar("select id from run where temporal_run_id=$1 for update")
        .bind(temporal_run_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(InternalError::from)?
        .ok_or(InternalError::UnknownRun)?;
    crate::run_payloads::ensure_retained(&mut tx, run_id).await?;
    if input.max_attempts.is_none() {
        require_human_form(&mut tx, run_id, &input).await?;
    }
    require_action_authority(&mut tx, &state, run_id, &input.node_id).await?;
    validate_accepted_intent(&mut tx, run_id, &input).await?;
    let accepted =
        input.accepted_inputs.as_ref().map(serde_json::to_value).transpose().map_err(|_| {
            InternalError::InvalidInput("invalid accepted resource intent".to_owned())
        })?;
    let inserted = sqlx::query_scalar::<_, Uuid>(
        "insert into run_step (run_id,node_id,phase,name,occurrence,accepted_inputs) \
         values ($1,$2,$3,$4,$5,$6) on conflict (run_id,node_id,phase,occurrence) do nothing returning id",
    )
    .bind(run_id)
    .bind(&input.node_id)
    .bind(&input.phase)
    .bind(&input.name)
    .bind(input.occurrence)
    .bind(&accepted)
    .fetch_optional(&mut *tx)
    .await
    .map_err(InternalError::from)?;
    let step = sqlx::query(
        "select id,name,accepted_inputs is not distinct from $5::jsonb as same_inputs from run_step where run_id=$1 and node_id=$2 and phase=$3 and occurrence=$4 for update",
    )
    .bind(run_id)
    .bind(&input.node_id)
    .bind(&input.phase)
    .bind(input.occurrence)
    .bind(&accepted)
    .fetch_one(&mut *tx)
    .await
    .map_err(InternalError::from)?;
    let step_id: Uuid = step.get("id");
    if inserted.is_none() && step.get::<String, _>("name") != input.name {
        return Err(InternalError::Conflict(
            "step label differs from recorded identity".to_owned(),
        ));
    }
    if !step.get::<bool, _>("same_inputs") {
        return Err(InternalError::Conflict("accepted resource intent differs".to_owned()));
    }
    let attempt = record_attempt(&mut tx, step_id, &input).await?;
    let (next_seq, next_invocation, artifact_bytes) =
        cursors(&mut tx, step_id, input.attempt).await?;
    let attempt_id = attempt.get::<Uuid, _>("id").to_string();
    crate::wakeups::notify_run(&mut tx, run_id).await.map_err(InternalError::from)?;
    tx.commit().await.map_err(InternalError::from)?;
    state.wakeups.publish_run(run_id);
    Ok(Json(Opened {
        step_id: step_id.to_string(),
        attempt_id,
        next_seq,
        next_invocation,
        artifact_bytes,
    }))
}

async fn validate_accepted_intent(
    tx: &mut Transaction<'_>,
    run_id: Uuid,
    input: &OpenInput,
) -> Result<(), InternalError> {
    let Some(intent) = &input.accepted_inputs else {
        return Ok(());
    };
    let is_plan: bool = sqlx::query_scalar(
        "select exists(select 1 from run r join template_run_request q on q.id=r.template_run_request_id \
         where r.id=$1 and r.workflow_type='urm.run-template' and not r.is_dry_run and not q.dry_run \
         and q.execution_manifest->>'state'='pinned' and exists(select 1 from jsonb_array_elements(q.body->'nodes') n \
         where n->>'id'=$2 and n->>'type'='action' and n->>'action'='resource.plan'))",
    )
    .bind(run_id)
    .bind(&input.node_id)
    .fetch_one(&mut **tx)
    .await?;
    let public_values = serde_json::to_value(&intent.values)
        .map_err(|_| InternalError::InvalidInput("invalid accepted resource intent".to_owned()))?;
    if !is_plan
        || input.phase != "execution"
        || input.max_attempts.is_none()
        || contains_secret_uri(&public_values)
        || intent.secret_refs.iter().any(|(name, value)| {
            intent.values.contains_key(name)
                || value.strip_prefix("secret://").is_none_or(|suffix| suffix.trim().is_empty())
        })
    {
        return Err(InternalError::InvalidInput("invalid accepted resource intent".to_owned()));
    }
    Ok(())
}

pub(crate) async fn cursors(
    tx: &mut Transaction<'_>,
    step_id: Uuid,
    ordinal: i32,
) -> Result<(i32, i32, i64), InternalError> {
    let next_seq: i32 = sqlx::query_scalar(
        "select coalesce(max(seq),0)+1 from run_step_log where step_id=$1 and attempt=$2",
    )
    .bind(step_id)
    .bind(ordinal)
    .fetch_one(&mut **tx)
    .await
    .map_err(InternalError::from)?;
    let next_invocation: i32 = sqlx::query_scalar(
        "select coalesce(max(invocation),0)+1 from run_tool_result where step_id=$1 and attempt=$2",
    )
    .bind(step_id)
    .bind(ordinal)
    .fetch_one(&mut **tx)
    .await
    .map_err(InternalError::from)?;
    let artifact_bytes: i64 = sqlx::query_scalar(
        "select coalesce(sum(bytes),0)::bigint from run_tool_artifact where step_id=$1 and attempt=$2",
    ).bind(step_id).bind(ordinal).fetch_one(&mut **tx).await.map_err(InternalError::from)?;
    Ok((next_seq, next_invocation, artifact_bytes))
}

/// One transaction-bound attempt insert/retry owner. The caller must hold the
/// canonical Run → Step locks and validate the node's limit classification.
pub(crate) async fn record_attempt(
    tx: &mut Transaction<'_>,
    step_id: Uuid,
    input: &OpenInput,
) -> Result<PgRow, InternalError> {
    let fingerprint =
        serde_json::to_string(input).map_err(|error| InternalError::Database(error.to_string()))?;
    sqlx::query("insert into run_step_attempt (step_id,attempt,max_attempts,status,started_at,detail,inputs,open_fingerprint) \
         values ($1,$2,$3,'running',$4,$5,$6::jsonb,sha256(convert_to($7,'UTF8'))) \
         on conflict (step_id,attempt) do nothing")
        .bind(step_id).bind(input.attempt).bind(input.max_attempts).bind(input.started_at)
        .bind(&input.detail).bind(input.inputs.as_ref().map(Value::to_string)).bind(&fingerprint)
        .execute(&mut **tx).await?;
    let row = sqlx::query(
        "select id, open_fingerprint=sha256(convert_to($3,'UTF8')) as same \
         from run_step_attempt where step_id=$1 and attempt=$2 for update",
    )
    .bind(step_id)
    .bind(input.attempt)
    .bind(fingerprint)
    .fetch_one(&mut **tx)
    .await?;
    if !row.get::<bool, _>("same") {
        return Err(InternalError::Conflict("attempt opening payload differs".to_owned()));
    }
    Ok(row)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CloseInput {
    status: String,
    #[serde(with = "time::serde::rfc3339")]
    finished_at: time::OffsetDateTime,
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    inputs: Option<Value>,
    #[serde(default)]
    outputs: Option<Value>,
}

pub(crate) async fn close(
    State(state): State<InternalState>,
    Path((step, attempt)): Path<(String, i32)>,
    payload: Result<Json<CloseInput>, JsonRejection>,
) -> Result<axum::http::StatusCode, InternalError> {
    let Json(input) = payload
        .map_err(|_| InternalError::InvalidInput("invalid journal closing payload".to_owned()))?;
    let step_id = parse_step(&step)?;
    if attempt < 1 || !matches!(input.status.as_str(), "succeeded" | "failed" | "planned") {
        return Err(InternalError::InvalidInput("invalid terminal attempt status".to_owned()));
    }
    let mut tx = state.pool.begin().await.map_err(InternalError::from)?;
    let run = lock_step(&mut tx, step_id).await?;
    crate::run_payloads::ensure_retained(&mut tx, run).await?;
    let row = lock_attempt(&mut tx, step_id, attempt).await?;
    let finished_at = micros(input.finished_at);
    if finished_at < row.get::<time::OffsetDateTime, _>("started_at") {
        return Err(InternalError::InvalidInput("finished_at precedes started_at".to_owned()));
    }
    let inputs = input.inputs.as_ref().map(Value::to_string);
    let outputs = input.outputs.as_ref().map(Value::to_string);
    if row.get::<String, _>("status") == "running" {
        sqlx::query("update run_step_attempt set status=$3,finished_at=$4,detail=$5,inputs=$6::jsonb,outputs=$7::jsonb \
            where step_id=$1 and attempt=$2")
            .bind(step_id).bind(attempt).bind(&input.status).bind(finished_at).bind(&input.detail)
            .bind(inputs).bind(outputs).execute(&mut *tx).await.map_err(InternalError::from)?;
    } else {
        let same: bool = sqlx::query_scalar(
            "select status=$3 and finished_at=$4 and detail is not distinct from $5 \
             and inputs is not distinct from $6::jsonb and outputs is not distinct from $7::jsonb \
             from run_step_attempt where step_id=$1 and attempt=$2",
        )
        .bind(step_id)
        .bind(attempt)
        .bind(&input.status)
        .bind(finished_at)
        .bind(&input.detail)
        .bind(&inputs)
        .bind(&outputs)
        .fetch_one(&mut *tx)
        .await
        .map_err(InternalError::from)?;
        if !same {
            return Err(InternalError::Conflict("terminal attempt payload differs".to_owned()));
        }
    }
    crate::wakeups::notify_run(&mut tx, run).await.map_err(InternalError::from)?;
    tx.commit().await.map_err(InternalError::from)?;
    state.wakeups.publish_run(run);
    Ok(axum::http::StatusCode::NO_CONTENT)
}

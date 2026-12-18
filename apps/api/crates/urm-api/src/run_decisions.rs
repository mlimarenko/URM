//! Durable approval/pause decision waits (`URM-233`).
//!
//! An `approval` node and an `action` node with `on_fail: pause` both stop the
//! interpreter until a person decides. The worker opens the wait through the
//! internal API, re-reads its authoritative state and acknowledges consumption
//! before advancing; the browser reads the same waits through `runs.read` and
//! decides them through `runs.decide`. A retry of `open` returns the recorded
//! wait, so the initial deadline the API computed never restarts.
//!
//! Wait identity is `(run, node, occurrence, kind)`. `revision` counts accepted
//! state changes; the worker consumes a decision only at the revision it read,
//! and an exact retry of the same terminal outcome at the revision it observed
//! (or its predecessor, when the API fenced the wait first) is replayed instead
//! of applied twice. `decision_id` is the caller's idempotency token: one token
//! can decide one wait, and an exact retry with the same token, action and
//! revision returns the recorded decision.
//!
//! Ordering follows the canonical writer: Request → Run → Wait. Every mutation
//! locks the owning request and run through [`crate::run_payloads::lock_run`]
//! before it touches a wait row, so a concurrent cancellation, completion or
//! erasure is serialized against it. A terminal or cancel-requested run fences
//! new decisions by moving the wait to `canceled`; a passed stored deadline
//! moves a still-undecided wait to `expired`. A recorded decision survives
//! either fence, so a late consumer still reads what was decided.
//!
//! Assignments are resolved once, from the rendered `role:<role-name>` /
//! `principal:<subject>` list the worker supplies: unknown roles, unknown or
//! ambiguous subjects, empty identifiers and an empty approval list are
//! rejected before the wait exists. An approval requires `runs.decide` and the
//! caller's current assignment; a paused action requires `runs.decide` alone.
//!
//! `timeout_seconds` is a finite nonnegative number, not an integer: the author
//! duration subset accepts `0.5s`, and Postgres builds the deadline from that
//! number with `make_interval(secs => …)`, so a fractional timeout keeps its
//! millisecond precision. Values above [`MAX_TIMEOUT_SECONDS`] are rejected at
//! the boundary rather than stored as an unrepresentable instant.

use axum::{
    Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, postgres::PgRow, types::Uuid};
use utoipa::ToSchema;

use crate::{
    AppState,
    auth::principal::{PrincipalAuthorization, resolve_principal_authorization},
    internal::{InternalError, InternalState},
    rbac::{Guard, Permission, RunsDecide, RunsRead},
};

type Transaction<'a> = sqlx::Transaction<'a, sqlx::Postgres>;

/// A wait never exists without an owner, so the public and internal readers
/// share one select list instead of drifting apart.
const SELECT_WAIT: &str = "select id,run_id,template_run_request_id,node_id,occurrence,kind,status,\
    revision,action,decision_id,decision_revision,decided_by_principal_id,assignees,deadline_at,opened_at \
    from run_decision_wait where id=$1";
const SELECT_RUN_WAITS: &str = "select id,run_id,template_run_request_id,node_id,occurrence,kind,status,\
    revision,action,decision_id,decision_revision,decided_by_principal_id,assignees,deadline_at,opened_at \
    from run_decision_wait where run_id=$1 order by opened_at,id";

/// One rendered assignee list is bounded: a longer list is a payload, not a
/// configuration, and every identifier names one concrete role or principal.
const MAX_ASSIGNEES: usize = 32;
const MAX_IDENTIFIER_CHARS: usize = 128;

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/runs/{id}/decisions", get(list_decisions))
        .route("/api/runs/{id}/decisions/{wait_id}", post(decide))
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DecisionKind {
    Approval,
    Pause,
}

impl DecisionKind {
    fn from_stored(value: &str) -> Option<Self> {
        match value {
            "approval" => Some(Self::Approval),
            "pause" => Some(Self::Pause),
            _ => None,
        }
    }

    fn as_stored(self) -> &'static str {
        match self {
            Self::Approval => "approval",
            Self::Pause => "pause",
        }
    }

    fn allows(self, action: WaitAction) -> bool {
        match self {
            Self::Approval => matches!(action, WaitAction::Approve | WaitAction::Reject),
            Self::Pause => matches!(action, WaitAction::Resume | WaitAction::Skip),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WaitStatus {
    Waiting,
    Decided,
    Completed,
    Canceled,
    Expired,
}

impl WaitStatus {
    fn from_stored(value: &str) -> Option<Self> {
        match value {
            "waiting" => Some(Self::Waiting),
            "decided" => Some(Self::Decided),
            "completed" => Some(Self::Completed),
            "canceled" => Some(Self::Canceled),
            "expired" => Some(Self::Expired),
            _ => None,
        }
    }

    fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Canceled | Self::Expired)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WaitAction {
    Approve,
    Reject,
    Resume,
    Skip,
}

impl WaitAction {
    fn from_stored(value: &str) -> Option<Self> {
        match value {
            "approve" => Some(Self::Approve),
            "reject" => Some(Self::Reject),
            "resume" => Some(Self::Resume),
            "skip" => Some(Self::Skip),
            _ => None,
        }
    }

    fn as_stored(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Reject => "reject",
            Self::Resume => "resume",
            Self::Skip => "skip",
        }
    }
}

/// The API's own ceiling for one decision wait: ten years. A longer approval
/// timeout is a configuration error, not a pending decision, and ten years
/// stays far inside every supported timestamp range while leaving the graph's
/// wider form duration subset untouched.
const MAX_TIMEOUT_SECONDS: f64 = 315_360_000.0;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OpenInput {
    node_id: String,
    occurrence: i32,
    kind: DecisionKind,
    assignees: String,
    /// Fractional seconds are part of the author contract: an approval timeout
    /// may be `0.5s`, and the API must not round it away.
    timeout_seconds: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CompleteInput {
    revision: i64,
    outcome: TerminalOutcome,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum TerminalOutcome {
    Consumed,
    Canceled,
    Expired,
}

impl TerminalOutcome {
    fn status(self) -> WaitStatus {
        match self {
            Self::Consumed => WaitStatus::Completed,
            Self::Canceled => WaitStatus::Canceled,
            Self::Expired => WaitStatus::Expired,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub(crate) struct DecisionWait {
    wait_id: Uuid,
    run_id: Uuid,
    node_id: String,
    occurrence: i32,
    kind: DecisionKind,
    status: WaitStatus,
    revision: i64,
    action: Option<WaitAction>,
    #[serde(with = "time::serde::rfc3339")]
    opened_at: time::OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    deadline_at: Option<time::OffsetDateTime>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct DecisionWaitItem {
    wait_id: Uuid,
    run_id: Uuid,
    node_id: String,
    occurrence: i32,
    kind: DecisionKind,
    status: WaitStatus,
    revision: i64,
    action: Option<WaitAction>,
    #[serde(with = "time::serde::rfc3339")]
    opened_at: time::OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    deadline_at: Option<time::OffsetDateTime>,
    /// The actions this caller may take on this wait right now. An empty list
    /// never authorizes a mutation; it only says nothing is permitted.
    allowed_actions: Vec<WaitAction>,
}

impl DecisionWaitItem {
    fn new(wait: DecisionWait, allowed_actions: Vec<WaitAction>) -> Self {
        Self {
            wait_id: wait.wait_id,
            run_id: wait.run_id,
            node_id: wait.node_id,
            occurrence: wait.occurrence,
            kind: wait.kind,
            status: wait.status,
            revision: wait.revision,
            action: wait.action,
            opened_at: wait.opened_at,
            deadline_at: wait.deadline_at,
            allowed_actions,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub(crate) struct DecisionWaitList {
    items: Vec<DecisionWaitItem>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DecisionInput {
    decision_id: Uuid,
    expected_revision: i64,
    action: WaitAction,
}

fn conflict(message: &str) -> InternalError {
    InternalError::Conflict(message.to_owned())
}

fn invalid(message: &str) -> InternalError {
    InternalError::InvalidInput(message.to_owned())
}

fn view(row: &PgRow) -> Result<DecisionWait, InternalError> {
    let kind = DecisionKind::from_stored(&row.get::<String, _>("kind"))
        .ok_or_else(|| InternalError::Database("stored decision kind is unknown".to_owned()))?;
    let status = WaitStatus::from_stored(&row.get::<String, _>("status"))
        .ok_or_else(|| InternalError::Database("stored decision status is unknown".to_owned()))?;
    let action = row
        .get::<Option<String>, _>("action")
        .map(|value| {
            WaitAction::from_stored(&value).ok_or_else(|| {
                InternalError::Database("stored decision action is unknown".to_owned())
            })
        })
        .transpose()?;
    Ok(DecisionWait {
        wait_id: row.get("id"),
        run_id: row.get("run_id"),
        node_id: row.get("node_id"),
        occurrence: row.get("occurrence"),
        kind,
        status,
        revision: row.get("revision"),
        action,
        opened_at: row.get("opened_at"),
        deadline_at: row.get("deadline_at"),
    })
}

async fn read_wait(tx: &mut Transaction<'_>, id: Uuid) -> Result<PgRow, InternalError> {
    sqlx::query(SELECT_WAIT)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(InternalError::DecisionWaitNotFound)
}

async fn read_wait_for_run(
    tx: &mut Transaction<'_>,
    id: Uuid,
    run: Uuid,
) -> Result<PgRow, InternalError> {
    let row = read_wait(tx, id).await?;
    if row.get::<Uuid, _>("run_id") != run {
        return Err(InternalError::DecisionWaitNotFound);
    }
    Ok(row)
}

/// Locks Request → Run → Wait for one existing wait. The wait is read first
/// only to learn its immutable parents; the locked re-read is authoritative.
async fn lock_wait(tx: &mut Transaction<'_>, id: Uuid) -> Result<PgRow, InternalError> {
    let row = read_wait(tx, id).await?;
    let run: Uuid = row.get("run_id");
    let request: Uuid = row.get("template_run_request_id");
    let locked = crate::run_payloads::lock_run(tx, run).await?;
    if locked != Some(request) {
        return Err(conflict("decision wait provenance is inconsistent"));
    }
    sqlx::query("select id from run_decision_wait where id=$1 for update")
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    read_wait(tx, id).await
}

/// Moves an active wait to its fenced terminal state. A recorded decision is
/// retained: the worker still reads what was decided, and only its consumption
/// is refused once the run is terminal.
async fn reconcile(tx: &mut Transaction<'_>, row: &PgRow) -> Result<(), InternalError> {
    let status = WaitStatus::from_stored(&row.get::<String, _>("status"))
        .ok_or_else(|| InternalError::Database("stored decision status is unknown".to_owned()))?;
    if status.is_terminal() {
        return Ok(());
    }
    let state = sqlx::query(
        "select r.status <> 'running' or r.cancel_requested_at is not null as terminal, \
         coalesce(w.deadline_at <= clock_timestamp(), false) as expired \
         from run r join run_decision_wait w on w.run_id=r.id where w.id=$1",
    )
    .bind(row.get::<Uuid, _>("id"))
    .fetch_one(&mut **tx)
    .await?;
    let next = if state.get::<bool, _>("terminal") {
        Some("canceled")
    } else if status == WaitStatus::Waiting && state.get::<bool, _>("expired") {
        Some("expired")
    } else {
        None
    };
    if let Some(next) = next {
        sqlx::query(
            "update run_decision_wait set status=$2,revision=revision+1,updated_at=clock_timestamp() \
             where id=$1",
        )
        .bind(row.get::<Uuid, _>("id"))
        .bind(next)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

async fn opening_times(
    tx: &mut Transaction<'_>,
    timeout: Option<f64>,
) -> Result<(time::OffsetDateTime, Option<time::OffsetDateTime>), InternalError> {
    let (opened_at, deadline_at): (time::OffsetDateTime, Option<time::OffsetDateTime>) =
        sqlx::query_as(
            "select at, case when $1::double precision is null then null \
             else at + make_interval(secs => $1::double precision) end \
             from (select clock_timestamp() as at) opened",
        )
        .bind(timeout)
        .fetch_one(&mut **tx)
        .await?;
    Ok((opened_at, deadline_at))
}

#[derive(Debug, PartialEq, Eq)]
enum Assignment {
    Role(String),
    Principal(String),
}

/// Splits the rendered assignee list. Empty identifiers, unknown prefixes,
/// oversized identifiers and oversized lists are rejected here; existence is
/// checked against the live role/principal catalog by [`resolve_assignment`].
fn rendered_assignees(rendered: &str) -> Result<Vec<Assignment>, InternalError> {
    let mut assignees: Vec<Assignment> = Vec::new();
    for token in rendered.split(',') {
        let token = token.trim();
        if token.is_empty() {
            return Err(invalid("assignee list contains an empty identifier"));
        }
        let assignment = if let Some(name) = token.strip_prefix("role:") {
            Assignment::Role(identifier("role", name)?)
        } else if let Some(subject) = token.strip_prefix("principal:") {
            Assignment::Principal(identifier("principal", subject)?)
        } else {
            return Err(invalid("assignee must be role:<role-name> or principal:<subject>"));
        };
        if !assignees.contains(&assignment) {
            if assignees.len() >= MAX_ASSIGNEES {
                return Err(invalid("assignee list exceeds 32 identifiers"));
            }
            assignees.push(assignment);
        }
    }
    if assignees.is_empty() {
        return Err(invalid("approval requires at least one assignee"));
    }
    Ok(assignees)
}

fn identifier(kind: &str, value: &str) -> Result<String, InternalError> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > MAX_IDENTIFIER_CHARS {
        return Err(invalid(&format!(
            "{kind} assignee must be 1 to {MAX_IDENTIFIER_CHARS} characters"
        )));
    }
    Ok(value.to_owned())
}

/// Resolves every identifier against the live catalog and records the
/// canonical assignment. An ambiguous `principal:<subject>` (one subject in two
/// identity providers) is not an authorization contract and is rejected.
async fn resolve_assignment(
    tx: &mut Transaction<'_>,
    assignees: &[Assignment],
) -> Result<Value, InternalError> {
    let roles: Vec<String> = assignees
        .iter()
        .filter_map(|item| match item {
            Assignment::Role(name) => Some(name.clone()),
            Assignment::Principal(_) => None,
        })
        .collect();
    if !roles.is_empty() {
        let known: Vec<String> = sqlx::query_scalar("select name from role where name=any($1)")
            .bind(&roles)
            .fetch_all(&mut **tx)
            .await?;
        if let Some(missing) = roles.iter().find(|name| !known.contains(name)) {
            return Err(invalid(&format!("unknown assignee role: {missing}")));
        }
    }
    let subjects: Vec<String> = assignees
        .iter()
        .filter_map(|item| match item {
            Assignment::Principal(subject) => Some(subject.clone()),
            Assignment::Role(_) => None,
        })
        .collect();
    let principals: Vec<(Uuid, String)> = if subjects.is_empty() {
        Vec::new()
    } else {
        sqlx::query_as("select id, subject from principal where subject=any($1)")
            .bind(&subjects)
            .fetch_all(&mut **tx)
            .await?
    };
    let mut resolved = Vec::with_capacity(assignees.len());
    for assignment in assignees {
        match assignment {
            Assignment::Role(name) => resolved.push(json!({"kind":"role","name":name})),
            Assignment::Principal(subject) => {
                let mut matches = principals.iter().filter(|(_, found)| found == subject);
                let (Some((id, _)), None) = (matches.next(), matches.next()) else {
                    return Err(invalid(&format!(
                        "unknown or ambiguous principal assignee: {subject}"
                    )));
                };
                resolved.push(json!({"kind":"principal","id":id.to_string(),"subject":subject}));
            }
        }
    }
    Ok(Value::Array(resolved))
}

fn validate_node(body: &Value, node_id: &str, kind: DecisionKind) -> Result<(), InternalError> {
    let node = body
        .get("nodes")
        .and_then(Value::as_array)
        .and_then(|nodes| {
            nodes.iter().find(|node| node.get("id").and_then(Value::as_str) == Some(node_id))
        })
        .ok_or_else(|| conflict("decision node is not pinned in the request body"))?;
    let node_type = node.get("type").and_then(Value::as_str);
    match kind {
        DecisionKind::Approval if node_type == Some("approval") => Ok(()),
        DecisionKind::Pause
            if node_type == Some("action")
                && node.get("on_fail").and_then(Value::as_str) == Some("pause") =>
        {
            Ok(())
        }
        DecisionKind::Approval => {
            Err(conflict("approval decision requires a pinned approval node"))
        }
        DecisionKind::Pause => {
            Err(conflict("pause decision requires a pinned action node with on_fail pause"))
        }
    }
}

fn validate_open_input(input: &OpenInput) -> Result<(), InternalError> {
    if input.occurrence < 1 {
        return Err(invalid("occurrence must be positive"));
    }
    if input.node_id.is_empty()
        || input.node_id.trim() != input.node_id
        || input.node_id.chars().count() > 256
    {
        return Err(invalid("node_id must be a non-blank pinned node id"));
    }
    if input.timeout_seconds.is_some_and(|seconds| {
        !seconds.is_finite() || seconds < 0.0 || seconds >= MAX_TIMEOUT_SECONDS
    }) {
        return Err(invalid("timeout_seconds must be a finite nonnegative number of seconds"));
    }
    Ok(())
}

/// Resolves the frozen execution behind one worker request and locks
/// Request → Run before any wait row is touched.
async fn pinned_run(
    tx: &mut Transaction<'_>,
    temporal: &str,
    node_id: &str,
    kind: DecisionKind,
) -> Result<(Uuid, Uuid), InternalError> {
    let identity = sqlx::query(
        "select r.id,r.template_run_request_id,r.is_dry_run,r.workflow_type, \
         r.temporal_run_id,q.temporal_run_id as request_temporal,q.body \
         from run r join template_run_request q on q.id=r.template_run_request_id \
         where r.temporal_run_id=$1",
    )
    .bind(temporal)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(InternalError::UnknownRun)?;
    let request_temporal: Option<String> = identity.get("request_temporal");
    if identity.get::<String, _>("temporal_run_id") != temporal
        || request_temporal.as_deref() != Some(temporal)
        || identity.get::<bool, _>("is_dry_run")
        || identity.get::<String, _>("workflow_type") != crate::template_runs::WORKFLOW_TYPE
    {
        return Err(conflict("decision wait does not belong to this execution"));
    }
    let run: Uuid = identity.get("id");
    let request: Uuid = identity.get("template_run_request_id");
    validate_node(&identity.get::<Value, _>("body"), node_id, kind)?;
    if crate::run_payloads::lock_run(tx, run).await? != Some(request) {
        return Err(conflict("decision wait provenance is inconsistent"));
    }
    crate::run_payloads::ensure_retained(tx, run).await?;
    Ok((run, request))
}

/// Inserts the one wait for a new identity. Assignment and deadline are written
/// once; a later retry returns this row untouched.
async fn create_wait(
    tx: &mut Transaction<'_>,
    run: Uuid,
    request: Uuid,
    input: &OpenInput,
) -> Result<Uuid, InternalError> {
    let assignees = match input.kind {
        DecisionKind::Approval => {
            resolve_assignment(tx, &rendered_assignees(&input.assignees)?).await?
        }
        DecisionKind::Pause => {
            if !input.assignees.trim().is_empty() {
                return Err(invalid("a pause decision takes no assignees"));
            }
            json!([])
        }
    };
    let (opened_at, deadline_at) = opening_times(tx, input.timeout_seconds).await?;
    Ok(sqlx::query_scalar(
        "insert into run_decision_wait (run_id,template_run_request_id,node_id,occurrence,kind, \
         assignees,opened_at,deadline_at) values ($1,$2,$3,$4,$5,$6,$7,$8) returning id",
    )
    .bind(run)
    .bind(request)
    .bind(&input.node_id)
    .bind(input.occurrence)
    .bind(input.kind.as_stored())
    .bind(assignees)
    .bind(opened_at)
    .bind(deadline_at)
    .fetch_one(&mut **tx)
    .await?)
}

/// `POST /internal/runs/{temporal_run_id}/decisions/open` — opens or returns
/// the one wait for this run, node occurrence and kind. The deadline is
/// computed once, at the insert, from the fractional timeout; a retry never
/// restarts it.
pub(crate) async fn open(
    State(state): State<InternalState>,
    Path(temporal): Path<String>,
    payload: Result<Json<OpenInput>, JsonRejection>,
) -> Result<Json<DecisionWait>, InternalError> {
    let Json(input) = payload.map_err(|_| invalid("invalid decision wait payload"))?;
    validate_open_input(&input)?;
    let mut tx = state.pool.begin().await?;
    let (run, request) = pinned_run(&mut tx, &temporal, &input.node_id, input.kind).await?;
    let existing: Option<Uuid> = sqlx::query_scalar(
        "select id from run_decision_wait where run_id=$1 and node_id=$2 and occurrence=$3 and kind=$4",
    )
    .bind(run)
    .bind(&input.node_id)
    .bind(input.occurrence)
    .bind(input.kind.as_stored())
    .fetch_optional(&mut *tx)
    .await?;
    let id = match existing {
        Some(id) => id,
        None => create_wait(&mut tx, run, request, &input).await?,
    };
    sqlx::query("select id from run_decision_wait where id=$1 for update")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    let row = read_wait(&mut tx, id).await?;
    reconcile(&mut tx, &row).await?;
    let result = view(&read_wait(&mut tx, id).await?)?;
    crate::wakeups::notify_run(&mut tx, run).await?;
    tx.commit().await?;
    state.wakeups.publish_run(run);
    Ok(Json(result))
}

#[derive(Serialize)]
pub(crate) struct DueDecisionWait {
    wait_id: Uuid,
    revision: i64,
    status: String,
    temporal_workflow_id: String,
    temporal_run_id: String,
}

/// Lists decision waits that are decided, expired or belong to a canceled run
/// so the worker dispatcher can signal their workflows immediately.
pub(crate) async fn due(
    State(state): State<InternalState>,
) -> Result<Json<Vec<DueDecisionWait>>, InternalError> {
    let rows = sqlx::query(
        "select w.id, w.revision, w.status, r.temporal_workflow_id, r.temporal_run_id \
         from run_decision_wait w join run r on r.id = w.run_id \
         where w.status = 'decided' \
            or (w.status = 'waiting' and ( \
                (w.deadline_at is not null and w.deadline_at <= statement_timestamp()) \
                or r.cancel_requested_at is not null \
            )) \
         order by w.updated_at, w.id limit 100",
    )
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(
        rows.into_iter()
            .map(|row| DueDecisionWait {
                wait_id: row.get("id"),
                revision: row.get("revision"),
                status: row.get("status"),
                temporal_workflow_id: row.get("temporal_workflow_id"),
                temporal_run_id: row.get("temporal_run_id"),
            })
            .collect(),
    ))
}
pub(crate) async fn fetch(
    State(state): State<InternalState>,
    Path(wait_id): Path<String>,
) -> Result<Json<DecisionWait>, InternalError> {
    let id: Uuid = wait_id.parse().map_err(|_| InternalError::DecisionWaitNotFound)?;
    let mut tx = state.pool.begin().await?;
    let row = lock_wait(&mut tx, id).await?;
    crate::run_payloads::ensure_retained(&mut tx, row.get("run_id")).await?;
    reconcile(&mut tx, &row).await?;
    let result = view(&read_wait(&mut tx, id).await?)?;
    tx.commit().await?;
    Ok(Json(result))
}

/// `POST /internal/run-decisions/{wait_id}/complete` — the worker acknowledges
/// a recorded decision (`consumed`), reports its own termination (`canceled`)
/// or confirms the API-fenced expiry (`expired`). Only the revision the caller
/// observed is accepted; a terminal retry with the same outcome is replayed.
pub(crate) async fn complete(
    State(state): State<InternalState>,
    Path(wait_id): Path<String>,
    payload: Result<Json<CompleteInput>, JsonRejection>,
) -> Result<Json<DecisionWait>, InternalError> {
    let Json(input) = payload.map_err(|_| invalid("invalid decision completion payload"))?;
    if input.revision < 1 {
        return Err(invalid("revision must be positive"));
    }
    let id: Uuid = wait_id.parse().map_err(|_| InternalError::DecisionWaitNotFound)?;
    let mut tx = state.pool.begin().await?;
    let row = lock_wait(&mut tx, id).await?;
    crate::run_payloads::ensure_retained(&mut tx, row.get("run_id")).await?;
    reconcile(&mut tx, &row).await?;
    let row = read_wait(&mut tx, id).await?;
    let status = WaitStatus::from_stored(&row.get::<String, _>("status"))
        .ok_or_else(|| InternalError::Database("stored decision status is unknown".to_owned()))?;
    if status.is_terminal() {
        let revision: i64 = row.get("revision");
        if status != input.outcome.status()
            || (input.revision != revision && input.revision != revision - 1)
        {
            return Err(conflict("decision wait finished with another outcome"));
        }
    } else if input.revision != row.get::<i64, _>("revision") {
        return Err(conflict("decision wait revision changed"));
    } else {
        let next = match input.outcome {
            TerminalOutcome::Consumed if status == WaitStatus::Decided => "completed",
            TerminalOutcome::Consumed => {
                return Err(conflict("decision wait has no recorded decision"));
            }
            TerminalOutcome::Canceled => "canceled",
            TerminalOutcome::Expired => {
                return Err(conflict("decision expiry is owned by the API"));
            }
        };
        sqlx::query(
            "update run_decision_wait set status=$2,revision=revision+1,updated_at=clock_timestamp() \
             where id=$1",
        )
        .bind(id)
        .bind(next)
        .execute(&mut *tx)
        .await?;
    }
    let run_id: Uuid = row.get("run_id");
    let result = view(&read_wait(&mut tx, id).await?)?;
    crate::wakeups::notify_run(&mut tx, run_id).await?;
    tx.commit().await?;
    state.wakeups.publish_run(run_id);
    Ok(Json(result))
}

/// `GET /api/runs/{id}/decisions` — the run's waits, fenced to their current
/// terminal state, with the actions this caller may actually take.
#[utoipa::path(
    get,
    path = "/api/runs/{id}/decisions",
    tag = "runs",
    security(("session" = [])),
    params(("id" = String, Path, description = "UUID of the run")),
    responses(
        (status = 200, body = DecisionWaitList),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 410, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn list_decisions(
    State(state): State<AppState>,
    guard: Guard<RunsRead>,
    Path(id): Path<String>,
) -> Result<Json<DecisionWaitList>, DecisionError> {
    let run: Uuid =
        id.parse().map_err(|_| DecisionError::InvalidInput("id must be a UUID".to_owned()))?;
    let mut tx = state.pool.begin().await.map_err(DecisionError::from)?;
    crate::run_payloads::lock_run(&mut tx, run).await.map_err(DecisionError::from)?;
    crate::run_payloads::ensure_retained(&mut tx, run).await.map_err(DecisionError::from)?;
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "select id from run_decision_wait where run_id=$1 order by id for update",
    )
    .bind(run)
    .fetch_all(&mut *tx)
    .await
    .map_err(DecisionError::from)?;
    for id in &ids {
        let row = read_wait(&mut tx, *id).await.map_err(DecisionError::from)?;
        reconcile(&mut tx, &row).await.map_err(DecisionError::from)?;
    }
    let rows = sqlx::query(SELECT_RUN_WAITS)
        .bind(run)
        .fetch_all(&mut *tx)
        .await
        .map_err(DecisionError::from)?;
    let actor = resolve_principal_authorization(
        &mut *tx,
        state.auth.authorization_context(),
        guard.principal_id,
    )
    .await
    .map_err(|error| DecisionError::Database(error.to_string()))?;
    let items = rows
        .iter()
        .map(|row| {
            Ok(DecisionWaitItem::new(
                view(row).map_err(DecisionError::from)?,
                permitted_actions(row, actor.as_ref()),
            ))
        })
        .collect::<Result<Vec<_>, DecisionError>>()?;
    tx.commit().await.map_err(DecisionError::from)?;
    Ok(Json(DecisionWaitList { items }))
}

/// `POST /api/runs/{id}/decisions/{wait_id}` — records one decision. An exact
/// retry returns the recorded decision; a changed token, action or revision is
/// a conflict, and a token that already decided another wait is refused.
#[utoipa::path(
    post,
    path = "/api/runs/{id}/decisions/{wait_id}",
    tag = "runs",
    security(("session" = [])),
    params(
        ("id" = String, Path, description = "UUID of the run"),
        ("wait_id" = String, Path, description = "UUID of the decision wait"),
    ),
    request_body = DecisionInput,
    responses(
        (status = 200, body = DecisionWaitItem),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 409, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 410, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn decide(
    State(state): State<AppState>,
    guard: Guard<RunsDecide>,
    Path((id, wait_id)): Path<(String, String)>,
    payload: Result<Json<DecisionInput>, JsonRejection>,
) -> Result<Json<DecisionWaitItem>, DecisionError> {
    let Json(input) =
        payload.map_err(|_| DecisionError::InvalidInput("invalid decision payload".to_owned()))?;
    if input.expected_revision < 1 {
        return Err(DecisionError::InvalidInput("expected_revision must be positive".to_owned()));
    }
    let run: Uuid =
        id.parse().map_err(|_| DecisionError::InvalidInput("id must be a UUID".to_owned()))?;
    let wait: Uuid = wait_id
        .parse()
        .map_err(|_| DecisionError::InvalidInput("wait_id must be a UUID".to_owned()))?;
    let mut tx = state.pool.begin().await.map_err(DecisionError::from)?;
    crate::run_payloads::lock_run(&mut tx, run).await.map_err(DecisionError::from)?;
    crate::run_payloads::ensure_retained(&mut tx, run).await.map_err(DecisionError::from)?;
    read_wait_for_run(&mut tx, wait, run).await.map_err(DecisionError::from)?;
    sqlx::query("select id from run_decision_wait where id=$1 for update")
        .bind(wait)
        .fetch_one(&mut *tx)
        .await
        .map_err(DecisionError::from)?;
    let row = read_wait(&mut tx, wait).await.map_err(DecisionError::from)?;
    let actor = resolve_principal_authorization(
        &mut *tx,
        state.auth.authorization_context(),
        guard.principal_id,
    )
    .await
    .map_err(|error| DecisionError::Database(error.to_string()))?
    .ok_or(DecisionError::Forbidden)?;
    if !actor.holds(<RunsDecide as Permission>::NAME) {
        return Err(DecisionError::Forbidden);
    }
    reconcile(&mut tx, &row).await.map_err(DecisionError::from)?;
    match recorded_decision(&mut tx, wait, &input, &actor).await? {
        Recorded::Replayed => {}
        Recorded::Fresh(row) => record(&mut tx, &row, run, &input, &actor).await?,
    }
    let row = read_wait(&mut tx, wait).await.map_err(DecisionError::from)?;
    let item = DecisionWaitItem::new(
        view(&row).map_err(DecisionError::from)?,
        permitted_actions(&row, Some(&actor)),
    );
    commit_decision_notify(tx, &state.wakeups, run).await?;
    Ok(Json(item))
}

async fn commit_decision_notify(
    mut tx: Transaction<'_>,
    wakeups: &crate::wakeups::WakeupHub,
    run: Uuid,
) -> Result<(), DecisionError> {
    crate::wakeups::notify_dispatch(&mut tx, crate::wakeups::TOPIC_DECISIONS)
        .await
        .map_err(DecisionError::from)?;
    crate::wakeups::notify_run(&mut tx, run).await.map_err(DecisionError::from)?;
    tx.commit().await.map_err(DecisionError::from)?;
    wakeups.publish_dispatch(crate::wakeups::TOPIC_DECISIONS);
    wakeups.publish_run(run);
    Ok(())
}

enum Recorded {
    Replayed,
    Fresh(PgRow),
}

/// Decides whether this call records a new decision or replays an exact one,
/// and refuses every changed or already-used identity.
async fn recorded_decision(
    tx: &mut Transaction<'_>,
    id: Uuid,
    input: &DecisionInput,
    actor: &PrincipalAuthorization,
) -> Result<Recorded, DecisionError> {
    let row = read_wait(tx, id).await.map_err(DecisionError::from)?;
    let stored: Option<Uuid> = row.get("decision_id");
    if let Some(stored) = stored {
        let matches = stored == input.decision_id
            && row.get::<Option<String>, _>("action").as_deref() == Some(input.action.as_stored())
            && row.get::<Option<i64>, _>("decision_revision") == Some(input.expected_revision);
        return if matches {
            Ok(Recorded::Replayed)
        } else if stored == input.decision_id {
            Err(DecisionError::Conflict(
                "decision retry differs from the recorded decision".to_owned(),
            ))
        } else {
            Err(DecisionError::Conflict("decision wait is already decided".to_owned()))
        };
    }
    let status = WaitStatus::from_stored(&row.get::<String, _>("status"))
        .ok_or_else(|| DecisionError::Database("stored decision status is unknown".to_owned()))?;
    if status != WaitStatus::Waiting {
        return Err(DecisionError::Conflict("decision wait is no longer waiting".to_owned()));
    }
    if input.expected_revision != row.get::<i64, _>("revision") {
        return Err(DecisionError::Conflict("decision wait revision changed".to_owned()));
    }
    let kind = DecisionKind::from_stored(&row.get::<String, _>("kind"))
        .ok_or_else(|| DecisionError::Database("stored decision kind is unknown".to_owned()))?;
    if !kind.allows(input.action) {
        return Err(DecisionError::Conflict("action does not decide this wait".to_owned()));
    }
    if kind == DecisionKind::Approval
        && !assignment_allows(&row.get::<Value, _>("assignees"), actor)
    {
        return Err(DecisionError::Forbidden);
    }
    let foreign: Option<Uuid> =
        sqlx::query_scalar("select id from run_decision_wait where decision_id=$1")
            .bind(input.decision_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(DecisionError::from)?;
    if foreign.is_some_and(|other| other != id) {
        return Err(DecisionError::Conflict(
            "decision identity belongs to another wait".to_owned(),
        ));
    }
    Ok(Recorded::Fresh(row))
}

async fn record(
    tx: &mut Transaction<'_>,
    row: &PgRow,
    run: Uuid,
    input: &DecisionInput,
    actor: &PrincipalAuthorization,
) -> Result<(), DecisionError> {
    let id: Uuid = row.get("id");
    sqlx::query(
        "update run_decision_wait set status='decided',action=$2,decision_id=$3, \
         decision_revision=$4,decided_by_principal_id=$5,decided_at=clock_timestamp(), \
         revision=revision+1,updated_at=clock_timestamp() where id=$1",
    )
    .bind(id)
    .bind(input.action.as_stored())
    .bind(input.decision_id)
    .bind(input.expected_revision)
    .bind(actor.principal_id)
    .execute(&mut **tx)
    .await
    .map_err(|error| {
        if is_unique_violation(&error) {
            DecisionError::Conflict("decision identity belongs to another wait".to_owned())
        } else {
            DecisionError::Database(error.to_string())
        }
    })?;
    let temporal: String = sqlx::query_scalar("select temporal_run_id from run where id=$1")
        .bind(run)
        .fetch_one(&mut **tx)
        .await
        .map_err(DecisionError::from)?;
    let target = format!(
        "run {temporal} wait {id} node {} occurrence {} {} {} decision {}",
        row.get::<String, _>("node_id"),
        row.get::<i32, _>("occurrence"),
        row.get::<String, _>("kind"),
        input.action.as_stored(),
        input.decision_id,
    );
    sqlx::query(
        "insert into audit_event (actor_principal_id,action,target,run_id) values ($1,$2,$3,$4)",
    )
    .bind(actor.principal_id)
    .bind("run.decision")
    .bind(target)
    .bind(run)
    .execute(&mut **tx)
    .await
    .map_err(DecisionError::from)?;
    Ok(())
}

fn is_unique_violation(error: &sqlx::Error) -> bool {
    error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref() == Some("23505")
}

/// `true` when the recorded assignment names the caller's live role or one of
/// their principal identities.
fn assignment_allows(assignees: &Value, actor: &PrincipalAuthorization) -> bool {
    assignees.as_array().is_some_and(|items| {
        items.iter().any(|item| match item.get("kind").and_then(Value::as_str) {
            Some("role") => item.get("name").and_then(Value::as_str) == actor.role.as_deref(),
            Some("principal") => {
                item.get("id").and_then(Value::as_str).and_then(|id| id.parse::<Uuid>().ok())
                    == Some(actor.principal_id)
            }
            _ => false,
        })
    })
}

fn permitted_actions(row: &PgRow, actor: Option<&PrincipalAuthorization>) -> Vec<WaitAction> {
    if row.get::<String, _>("status") != "waiting" {
        return Vec::new();
    }
    let Some(actor) = actor.filter(|actor| actor.holds(<RunsDecide as Permission>::NAME)) else {
        return Vec::new();
    };
    match row.get::<String, _>("kind").as_str() {
        "approval" if assignment_allows(&row.get::<Value, _>("assignees"), actor) => {
            vec![WaitAction::Approve, WaitAction::Reject]
        }
        "pause" => vec![WaitAction::Resume, WaitAction::Skip],
        _ => Vec::new(),
    }
}

#[derive(Debug)]
pub(crate) enum DecisionError {
    InvalidInput(String),
    NotFound,
    Forbidden,
    Conflict(String),
    PayloadRemoved,
    Database(String),
}

impl From<sqlx::Error> for DecisionError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error.to_string())
    }
}

impl From<InternalError> for DecisionError {
    fn from(error: InternalError) -> Self {
        match error {
            InternalError::DecisionWaitNotFound | InternalError::RunNotFound => Self::NotFound,
            InternalError::PayloadRemoved => Self::PayloadRemoved,
            InternalError::InvalidInput(detail) => Self::InvalidInput(detail),
            InternalError::Conflict(detail) => Self::Conflict(detail),
            InternalError::Database(detail) => Self::Database(detail),
            other => Self::Database(other.to_string()),
        }
    }
}

impl IntoResponse for DecisionError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::InvalidInput(detail) => (StatusCode::BAD_REQUEST, detail),
            Self::NotFound => (StatusCode::NOT_FOUND, "no decision wait with this id".to_owned()),
            Self::Forbidden => {
                (StatusCode::FORBIDDEN, "decision is not permitted for this caller".to_owned())
            }
            Self::Conflict(detail) => (StatusCode::CONFLICT, detail),
            Self::PayloadRemoved => (StatusCode::GONE, "run payload was removed".to_owned()),
            Self::Database(detail) => {
                tracing::warn!(%detail, "decision database operation failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_owned())
            }
        };
        (status, message).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::{Assignment, DecisionKind, WaitAction, rendered_assignees};

    #[test]
    fn rendered_assignees_accepts_explicit_roles_and_principals_in_order() {
        let assignees =
            rendered_assignees(" role:urm-operator , principal:alice,role:urm-operator ").unwrap();
        assert_eq!(
            assignees,
            vec![
                Assignment::Role("urm-operator".to_owned()),
                Assignment::Principal("alice".to_owned()),
            ]
        );
    }

    #[test]
    fn rendered_assignees_rejects_empty_unknown_and_oversized_identifiers() {
        for rendered in [
            "",
            "   ",
            "urm-operator",
            "urm-admin",
            "role:",
            "principal:",
            "role:a,,principal:b",
            &format!("role:{}", "x".repeat(129)),
        ] {
            assert!(rendered_assignees(rendered).is_err(), "{rendered}");
        }
        let many = (0..33).map(|index| format!("role:r{index}")).collect::<Vec<_>>().join(",");
        assert!(rendered_assignees(&many).is_err());
        let full = (0..32).map(|index| format!("role:r{index}")).collect::<Vec<_>>().join(",");
        assert!(rendered_assignees(&full).is_ok());
    }

    #[test]
    fn only_the_kind_s_own_actions_are_accepted() {
        assert!(DecisionKind::Approval.allows(WaitAction::Approve));
        assert!(DecisionKind::Approval.allows(WaitAction::Reject));
        assert!(!DecisionKind::Approval.allows(WaitAction::Resume));
        assert!(DecisionKind::Pause.allows(WaitAction::Resume));
        assert!(DecisionKind::Pause.allows(WaitAction::Skip));
        assert!(!DecisionKind::Pause.allows(WaitAction::Approve));
    }
}

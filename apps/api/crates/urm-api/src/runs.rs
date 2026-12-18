//! `/api/runs` — history of worker-executed workflow runs, behind
//! `rbac::Guard<RunsRead>` (`runs.read` in `migrations/0001_init.sql`'s
//! `permission` catalog). `GET /api/runs` lists runs; `GET /api/runs/{id}`
//! returns one run with the ordered steps the worker reported for it
//! (`migrations/0001_init.sql`).
//!
//! `POST /api/runs/{id}/cancel` (`migrations/0001_init.sql`) is the one
//! mutation: behind `rbac::Guard<RunsCancel>` (`runs.cancel`) it stamps the
//! request on the run and writes an `audit_event` in the same transaction.
//! It also closes this process's own access assignments through the canonical
//! domain safety intent. The worker alone talks to Temporal and reconciles
//! ownership-fenced directory removals.
//!
//! The worker reports each run through `POST /internal/runs`
//! (`internal.rs`), which upserts by `temporal_run_id`. The browser never asks
//! the workflow engine itself — the engine is the execution system, not the
//! portal's source of truth.
//!
//! Listing is server-paginated the same way `audit.rs` paginates — the
//! `limit`/`offset` caps and the 400-on-overflow choice mirror that module's
//! "no full dumps into the SPA" discipline. `order by started_at desc, id
//! desc` is a stable order for paging: a caller walking pages never sees a row
//! twice or misses one when two runs share a start timestamp. The count and
//! the page run on one `repeatable read` snapshot, so `total` and `items`
//! describe the same moment even while the worker keeps reporting runs.
//!
//! The table also filters by column server-side: `filters` is one JSON query
//! parameter ([`crate::table_filters`]) keyed by the table's own column ids,
//! validated before any statement runs and `ANDed` with the global parameters.
//! `template_name` is the exact template a run executed — the scope the process
//! card needs without fetching a page and filtering it in the browser.
//!
//! Every id is serialized as `String` and timestamps as RFC 3339 text — the
//! same wire conventions `people.rs` documents (the workspace's `uuid` and
//! `time` deps have no `serde-human-readable` feature).
//!
//! `GET /api/runs/{id}/events` is the run detail page's single live-update
//! path: a Server-Sent Events stream behind the same `runs.read` guard that
//! starts with the current snapshot and then emits only what changed, ending
//! on the run's terminal state or a fixed lifetime bound. Re-reading the run
//! is the only way the portal learns a worker advanced it — the engine is not
//! a source the browser is allowed to poll.

use std::{collections::BTreeMap, convert::Infallible, future::Future, time::Duration};

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{
        IntoResponse,
        sse::{Event, KeepAlive, KeepAliveStream, Sse},
    },
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, QueryBuilder, Row as _};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tracing::warn;
use utoipa::ToSchema;

use crate::{
    AppState,
    error_reporting::ErrorReporting,
    rbac::{Guard, RunsCancel, RunsRead, TemplatesPublish},
    secrets::insert_audit_event,
    table_filters::{Field, Filters, Kind},
};

pub(crate) fn router() -> Router<AppState> {
    let detail = get(get_run);
    let detail = if let Some(reporting) = ErrorReporting::from_env() {
        detail.layer(Extension(reporting))
    } else {
        detail
    };
    Router::new()
        .route("/api/runs", get(list_runs).post(crate::template_runs::start_run))
        .route("/api/runs/{id}", detail)
        .route("/api/runs/{id}/graph", get(get_run_graph))
        .route("/api/runs/{id}/events", get(run_events))
        .route("/api/runs/{id}/steps/{step_id}/logs", get(get_run_step_logs))
        .route("/api/runs/{id}/cancel", post(cancel_run))
}

/// Hard upper bound on `limit`, applied regardless of what the caller
/// requests. Matches the audit trail's window: a run list is read in wide
/// slices, but 200 rows is still far short of a full dump.
const MAX_PAGE_SIZE: i64 = 200;
const DEFAULT_PAGE_SIZE: i64 = 50;
/// Upper bound on `offset`. Rejected with 400 rather than clamped (the choice
/// `limit` gets) — the same honesty `audit.rs` documents for its own cap.
const MAX_OFFSET: i64 = 10_000;
/// Upper bound on every global filter parameter, in characters after trimming —
/// a longer string is not a filter, it is a payload.
const MAX_FILTER_LEN: usize = 100;

/// Default and maximum `limit` for the ordered step-log read. A log window is
/// read in batches while a worker writes; 200 lines is one screenful and 500
/// the hard ceiling, rejected with a 400 rather than clamped so a caller that
/// asked for more never mistakes a clamped page for the whole log.
const STEP_LOG_DEFAULT_LIMIT: i64 = 200;
const STEP_LOG_MAX_LIMIT: i64 = 500;

/// The `status` values `migrations/0001_init.sql`'s check constraint permits.
/// Kept here so an unknown value is a 400 at the boundary instead of a query
/// that silently returns nothing.
const STATUSES: [&str; 4] = ["running", "succeeded", "failed", "canceled"];

/// Process text searches names, not hidden workflow codes. The type selector
/// sends the canonical `workflow_type` separately from its localized label.
const RUN_PROCESS: &str = "concat_ws(' ', run.template_name, source.name)";

/// The elapsed seconds the duration cell formats: non-negative, rounded to whole
/// seconds like `formatDuration`, and measured against `now()` for a run that has
/// not finished — the transaction timestamp, so count and page see one instant.
const RUN_DURATION: &str = "greatest(0, \
     round(extract(epoch from (coalesce(run.finished_at, now()) - run.started_at)))) \
     ::double precision";

/// The two values the `mode` column offers: the dry-run badge the cell shows, or
/// `live` for the dash.
const RUN_MODES: [&str; 2] = ["dry_run", "live"];

/// The columns the SPA run table offers, keyed by its own column ids; any other
/// column is rejected before SQL. `started` is the UTC calendar day of
/// `started_at`, the day the date filter compares.
const FILTER_FIELDS: &[Field] = &[
    Field { name: "process", expression: RUN_PROCESS, kind: Kind::Text },
    Field { name: "status", expression: "run.status", kind: Kind::Enum(&STATUSES) },
    Field {
        name: "started",
        expression: "(run.started_at at time zone 'utc')::date",
        kind: Kind::Date,
    },
    Field { name: "duration", expression: RUN_DURATION, kind: Kind::Number },
    Field {
        name: "mode",
        expression: "case when run.is_dry_run then 'dry_run' else 'live' end",
        kind: Kind::Enum(&RUN_MODES),
    },
];

/// The global `GET /api/runs` scope, validated in [`runs_page`] before any
/// statement runs.
struct RunScope {
    workflow_type: Option<String>,
    status: Option<String>,
    source_id: Option<sqlx::types::Uuid>,
    temporal_run_id: Option<String>,
    template_name: Option<String>,
}

/// One validated `GET /api/runs` page: the window, the global scope and the
/// column filters.
struct RunsPagePlan {
    limit: i64,
    offset: i64,
    scope: RunScope,
    filters: Filters,
}

impl RunsPagePlan {
    fn validated(query: &ListRunsQuery) -> Result<Self, RunsError> {
        let limit = query.limit.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE);
        let offset = query.offset.unwrap_or(0).max(0);
        if offset > MAX_OFFSET {
            return Err(RunsError::InvalidInput(format!("offset must be at most {MAX_OFFSET}")));
        }

        let workflow_type = bounded_filter("workflow_type", query.workflow_type.as_deref())?;
        let status = match optional_filter(query.status.as_deref()) {
            None => None,
            Some(text) => {
                if !STATUSES.contains(&text.as_str()) {
                    return Err(RunsError::InvalidInput(format!(
                        "status must be one of {}",
                        STATUSES.join(", ")
                    )));
                }
                Some(text)
            }
        };
        let source_id = query
            .source_id
            .as_deref()
            .map(str::trim)
            .filter(|candidate| !candidate.is_empty())
            .map(str::parse::<sqlx::types::Uuid>)
            .transpose()
            .map_err(|_| RunsError::InvalidInput("source_id must be a UUID".to_owned()))?;
        let temporal_run_id = bounded_filter("temporal_run_id", query.temporal_run_id.as_deref())?;
        let template_name = bounded_filter("template_name", query.template_name.as_deref())?;
        let filters = Filters::parse(query.filters.as_deref(), FILTER_FIELDS)
            .map_err(RunsError::InvalidInput)?;
        Ok(Self {
            limit,
            offset,
            scope: RunScope { workflow_type, status, source_id, temporal_run_id, template_name },
            filters,
        })
    }
}

/// A trimmed, length-bounded filter parameter: a longer string is not a filter,
/// it is a payload — the same boundary `audit.rs` draws.
fn bounded_filter(name: &str, value: Option<&str>) -> Result<Option<String>, RunsError> {
    match optional_filter(value) {
        None => Ok(None),
        Some(text) => {
            if text.chars().count() > MAX_FILTER_LEN {
                return Err(RunsError::InvalidInput(format!(
                    "{name} must be at most {MAX_FILTER_LEN} characters"
                )));
            }
            Ok(Some(text))
        }
    }
}

/// Appends the global parameters and then `filters`, so count and page select
/// the same rows.
fn push_run_scope(builder: &mut QueryBuilder<Postgres>, scope: &RunScope, filters: &Filters) {
    // Each value is bound twice (`$n is null or <column> = $m`): `QueryBuilder`
    // numbers its own placeholders, and an absent filter must stay a no-op.
    // `run.source_id` is nullable, so the `is null` branch is what keeps a
    // sourceless run in an unscoped listing.
    builder.push(" where (");
    builder.push_bind(scope.workflow_type.clone());
    builder.push("::text is null or run.workflow_type = ");
    builder.push_bind(scope.workflow_type.clone());
    builder.push(") and (");
    builder.push_bind(scope.status.clone());
    builder.push("::text is null or run.status = ");
    builder.push_bind(scope.status.clone());
    builder.push(") and (");
    builder.push_bind(scope.source_id);
    builder.push("::uuid is null or run.source_id = ");
    builder.push_bind(scope.source_id);
    builder.push(") and (");
    builder.push_bind(scope.temporal_run_id.clone());
    builder.push("::text is null or run.temporal_run_id = ");
    builder.push_bind(scope.temporal_run_id.clone());
    builder.push(") and (");
    builder.push_bind(scope.template_name.clone());
    builder.push("::text is null or run.template_name = ");
    builder.push_bind(scope.template_name.clone());
    builder.push(")");
    filters.push(builder);
}

/// The maximum lifetime of one `/api/runs/{id}/events` stream: five minutes,
/// announced to the client as `lifetime_seconds: 300`. A browser tab left open
/// must not pin a database read forever, so the producer reports `end: bound`
/// at this deadline and the client reconnects.
const RUN_EVENTS_LIFETIME: Duration = Duration::from_mins(5);
/// Advertised poll cadence in the SSE `open` frame (kept for client contract
/// compatibility); the server actually wakes up immediately via `WakeupHub` and
/// falls back to [`RUN_EVENTS_FALLBACK_POLL`] when idle.
const RUN_EVENTS_POLL: Duration = Duration::from_secs(2);
const RUN_EVENTS_FALLBACK_POLL: Duration = Duration::from_secs(10);

// The count and the page share one FROM basis and one predicate builder.
// `left join source` — never `join` — so a run whose source is null or deleted
// still lists with `source_name: null` instead of vanishing from history, and
// the `process` column can read the same joined `source.name` in both
// statements.
const COUNT_BASE: &str = "select count(*) from run \
     left join source on source.id = run.source_id";
// The select list and the two `left join`s are repeated literally in the two
// queries that return a run: the shared `GET /api/runs` read below and
// `GET /api/runs/{id}`. The principal join mirrors the source join — `left`,
// never inner, so a deleted requester leaves `cancel_requested_by: null`
// instead of dropping the run.
const LIST_BASE: &str = "select run.id, run.temporal_workflow_id, run.temporal_run_id, \
             (select cleaned_at from run_payload_cleanup where run_id=run.id) as payload_cleaned_at, \
             run_payload_cleanup_unavailable_reason(run.id) as payload_cleanup_unavailable_reason, \
            run.workflow_type, run.source_id, source.name as source_name, run.status, \
            run.started_at, run.finished_at, run.error, run.cancel_requested_at, \
            run.is_dry_run, run.template_name, run.template_revision, run.template_run_request_id, \
            run.schedule_id, \
            principal.subject as cancel_requested_by_subject, \
            principal.display_name as cancel_requested_by_display_name \
     from run \
     left join source on source.id = run.source_id \
     left join principal on principal.id = run.cancel_requested_by_principal_id";
// One run by primary key, with the same joins as the list — a deleted source
// must not turn the run's own card into a 404.
const GET_RUN_QUERY: &str = "select run.id, run.temporal_workflow_id, run.temporal_run_id, \
             (select cleaned_at from run_payload_cleanup where run_id=run.id) as payload_cleaned_at, \
             run_payload_cleanup_unavailable_reason(run.id) as payload_cleanup_unavailable_reason, \
            run.workflow_type, run.source_id, source.name as source_name, run.status, \
            run.started_at, run.finished_at, run.error, run.cancel_requested_at, \
            run.is_dry_run, run.template_name, run.template_revision, run.template_run_request_id, \
            run.schedule_id, \
            principal.subject as cancel_requested_by_subject, \
            principal.display_name as cancel_requested_by_display_name \
     from run \
     left join source on source.id = run.source_id \
     left join principal on principal.id = run.cancel_requested_by_principal_id \
     where run.id = $1";
// Identity and attempt metadata come from one statement snapshot.
const STEPS_QUERY: &str = "select s.id, s.name, s.node_id, s.phase, \
     (select w.id from run_form_wait w where w.run_id=s.run_id and w.step_id=s.id \
      and w.attempt=(select max(a.attempt) from run_step_attempt a where a.step_id=s.id)) as form_wait_id, \
      coalesce((select jsonb_agg(to_jsonb(a) order by a.attempt) \
                from run_step_attempt a where a.step_id=s.id), '[]'::jsonb)::text as attempts \
      from run_step s where s.run_id=$1 \
      order by (select min(started_at) from run_step_attempt where step_id=s.id), s.id";

/// Reads column `name` of `row` as a `uuid` and renders it as a `String` —
/// the module-doc convention (the workspace's `uuid` dep has no serde
/// feature).
fn uuid_col(row: &sqlx::postgres::PgRow, name: &str) -> String {
    row.get::<sqlx::types::Uuid, _>(name).to_string()
}

/// Trimmed filter value, or `None` when blank — the same normalization
/// `audit.rs` applies, so an empty filter field sends no constraint rather
/// than a match-nothing literal.
fn optional_filter(value: Option<&str>) -> Option<String> {
    match value.map(str::trim) {
        None | Some("") => None,
        Some(text) => Some(text.to_owned()),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct ListRunsQuery {
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    offset: Option<i64>,
    #[serde(default)]
    workflow_type: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    source_id: Option<String>,
    #[serde(default)]
    temporal_run_id: Option<String>,
    /// Exact `run.template_name`: the template the run executed, which only a
    /// template run carries (`null` otherwise).
    #[serde(default)]
    template_name: Option<String>,
    /// Column filters as one JSON object; see [`FILTER_FIELDS`] for the columns
    /// a caller may name.
    #[serde(default)]
    filters: Option<String>,
}

/// The principal who asked for a cancellation, joined from
/// `run.cancel_requested_by_principal_id`. Same `subject`/`display_name` pair
/// the audit trail shows for an actor.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct CancelRequestedBy {
    subject: String,
    display_name: String,
}

#[derive(Debug, Serialize, ToSchema, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub(crate) enum PayloadCleanupUnavailableReason {
    Running,
    IdentityUnavailable,
    LifecyclePending,
    ResourceOperationRetained,
}

/// One reported run. `source_id`/`source_name`/`finished_at`/`error` and the
/// two cancellation columns are always present on the wire and `null` when
/// they do not apply — a reader must be able to tell "no source" or "nobody
/// asked to cancel" apart from a forgotten join.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct RunSummary {
    #[schema(required = true)]
    #[serde(with = "time::serde::rfc3339::option")]
    payload_cleaned_at: Option<time::OffsetDateTime>,
    payload_cleanup_available: bool,
    #[schema(required = true)]
    payload_cleanup_unavailable_reason: Option<PayloadCleanupUnavailableReason>,
    id: String,
    temporal_workflow_id: String,
    temporal_run_id: String,
    workflow_type: String,
    source_id: Option<String>,
    source_name: Option<String>,
    /// `true` for a dry run the API planned without touching a provider,
    /// `false` for every worker-executed run.
    is_dry_run: bool,
    /// The template this run executed, `null` when it was not a template run.
    template_name: Option<String>,
    /// The accepted template revision this run executed, `null` when it was
    /// not a template run.
    template_revision: Option<i64>,
    /// Immutable accepted snapshot identity, absent only for non-template runs.
    template_run_request_id: Option<String>,
    /// The schedule that fired this run, `null` when it was started by hand or
    /// was not a template run. Lets the list mark a scheduled run.
    schedule_id: Option<String>,
    status: String,
    #[serde(with = "time::serde::rfc3339")]
    started_at: time::OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    finished_at: Option<time::OffsetDateTime>,
    error: Option<String>,
    /// When a cancellation was requested from the portal, `null` if never.
    #[serde(with = "time::serde::rfc3339::option")]
    cancel_requested_at: Option<time::OffsetDateTime>,
    /// Who asked, `null` when nobody did or the principal was deleted. Always
    /// present so the SPA can distinguish the two.
    #[schema(required = true)]
    cancel_requested_by: Option<CancelRequestedBy>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct RunList {
    items: Vec<RunSummary>,
    /// Counts every run matching the filters, ignoring `limit`/`offset` —
    /// the pagination denominator the SPA renders.
    total: i64,
}

#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RunStepPhase {
    Execution,
    Compensation,
}

#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RunStepStatus {
    Running,
    Succeeded,
    Failed,
    Planned,
}

#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
pub(crate) struct RunStepAttemptSummary {
    id: String,
    attempt: i32,
    #[schema(required = true)]
    max_attempts: Option<i32>,
    status: RunStepStatus,
    #[serde(with = "time::serde::rfc3339")]
    started_at: time::OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    #[schema(required = true)]
    finished_at: Option<time::OffsetDateTime>,
    #[schema(required = true)]
    detail: Option<String>,
    #[schema(required = true)]
    inputs: Option<serde_json::Value>,
    #[schema(required = true)]
    outputs: Option<serde_json::Value>,
}

/// UUID-addressed step; latest metadata is derived from its recorded attempts.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct RunStepSummary {
    id: String,
    name: String,
    node_id: String,
    phase: RunStepPhase,
    status: RunStepStatus,
    attempt: i32,
    /// Durable form wait for this step's latest recorded attempt. Its protected
    /// schema and answer are available only through the form endpoint.
    #[schema(required = true)]
    form_wait_id: Option<String>,
    #[schema(required = true)]
    max_attempts: Option<i32>,
    #[serde(with = "time::serde::rfc3339")]
    started_at: time::OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    #[schema(required = true)]
    finished_at: Option<time::OffsetDateTime>,
    #[schema(required = true)]
    detail: Option<String>,
    /// The resolved action inputs the worker reported for this step, `null`
    /// when it reported none. Already secret-free when it arrived; the API
    /// stores and serves it verbatim.
    #[schema(required = true)]
    inputs: Option<serde_json::Value>,
    /// The sanitized action outputs the worker reported for this step, `null`
    /// when it reported none.
    #[schema(required = true)]
    outputs: Option<serde_json::Value>,
    attempts: Vec<RunStepAttemptSummary>,
}

/// One run and the ordered steps reported for it. The run is nested under
/// `run` rather than flattened so `RunSummary` stays the single shape the list
/// and the detail view share.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct RunDetail {
    run: RunSummary,
    steps: Vec<RunStepSummary>,
}

impl RunDetail {
    /// Splits one detail into its run and steps for the SSE stream.
    pub(crate) fn into_parts(self) -> (RunSummary, Vec<RunStepSummary>) {
        (self.run, self.steps)
    }
}

/// Query string of `GET /api/runs/{id}/steps/{step_id}/logs`. `after` is the
/// exclusive seq cursor a previous page returned as `next_after`; `attempt`
/// selects one retry of the step and defaults to its current attempt; `limit`
/// is the page size.
#[derive(Debug, Deserialize)]
pub(crate) struct RunStepLogsQuery {
    #[serde(default)]
    after: Option<i32>,
    #[serde(default)]
    attempt: Option<i32>,
    #[serde(default)]
    limit: Option<i64>,
}

/// One log line of one step attempt, ordered by `seq`. The worker wrote it;
/// the API only stored and paginates it.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct RunStepLogItem {
    seq: i32,
    #[serde(with = "time::serde::rfc3339")]
    at: time::OffsetDateTime,
    level: String,
    message: String,
    /// `log`, `stdout` or `stderr`; captured streams always identify their tool.
    stream: String,
    tool: Option<String>,
    provider: Option<String>,
}

/// One page of a step's log for one attempt.
///
/// `next_after` is the seq of the last returned line on any non-empty page,
/// whether or not more rows exist: a live follow reconnect resumes from the
/// last line it saw even at the present end, so `has_more` says "more rows
/// exist past this cursor now" rather than "the cursor is usable". An empty
/// page carries the request's own `after` back — `null` when none was given —
/// so a poller keeps its position. If both stream classes were cleaned, the
/// page is empty and its cursor is `null`. `attempt` echoes the attempt this page
/// describes; `has_more` comes from asking for one row more than `limit`.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct RunStepLogPage {
    #[schema(required = true)]
    #[serde(with = "time::serde::rfc3339::option")]
    log_cleaned_at: Option<time::OffsetDateTime>,
    #[schema(required = true)]
    #[serde(with = "time::serde::rfc3339::option")]
    output_cleaned_at: Option<time::OffsetDateTime>,
    items: Vec<RunStepLogItem>,
    #[schema(required = true)]
    next_after: Option<i32>,
    attempt: i32,
    has_more: bool,
}

#[utoipa::path(
    get,
    path = "/api/runs",
    tag = "runs",
    security(("session" = [])),
    params(
        ("limit" = Option<i64>, Query, minimum = 1, maximum = 200, description = "Defaults to 50; the server clamps all values to 1..=200"),
        ("offset" = Option<i64>, Query, minimum = 0, maximum = 10000, description = "Defaults to 0; negative values become 0; values above 10000 are rejected with 400"),
        ("workflow_type" = Option<String>, Query, maximum = 100, description = "Exact match on the workflow type"),
        ("status" = Option<String>, Query, description = "One of running, succeeded, failed, canceled"),
        ("source_id" = Option<String>, Query, description = "UUID of the source the run belongs to"),
        ("temporal_run_id" = Option<String>, Query, maximum = 100, description = "Exact Temporal run ID"),
        ("template_name" = Option<String>, Query, maximum = 100, description = "Exact name of the template the run executed"),
        ("filters" = Option<String>, Query, description = "Column filters as a JSON object keyed by the table's column ids (`process`, `status`, `started`, `duration`, `mode`) with optional `text`, `values`, `from` and `to` members; `process` matches the template or source name shown in the cell, while process type uses the separate `workflow_type` parameter; `duration` matches the elapsed seconds it formats; ANDed with the global parameters and applied to `total` as well as the page"),
    ),
    responses(
        (status = 200, body = RunList),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn list_runs(
    State(state): State<AppState>,
    _guard: Guard<RunsRead>,
    Query(query): Query<ListRunsQuery>,
) -> Result<Json<RunList>, RunsError> {
    runs_page(&state.pool, query).await.map(Json)
}

/// The shared `GET /api/runs` read: the same filter validation and the same
/// one-snapshot COUNT/LIST pair for the session route and the MCP surface.
pub(crate) async fn runs_page(
    pool: &sqlx::PgPool,
    query: ListRunsQuery,
) -> Result<RunList, RunsError> {
    let plan = RunsPagePlan::validated(&query)?;

    // COUNT and LIST run on one REPEATABLE READ snapshot, exactly as
    // `audit.rs` explains: two independent statements could disagree on
    // `total` vs. the page whenever the worker reported a run between them.
    let mut tx = pool.begin().await.map_err(|error| RunsError::Database(error.to_string()))?;
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *tx)
        .await
        .map_err(|error| RunsError::Database(error.to_string()))?;

    let mut count = QueryBuilder::<Postgres>::new(COUNT_BASE);
    push_run_scope(&mut count, &plan.scope, &plan.filters);
    let total: i64 = count
        .build_query_scalar::<i64>()
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| RunsError::Database(error.to_string()))?;

    let mut page = QueryBuilder::<Postgres>::new(LIST_BASE);
    push_run_scope(&mut page, &plan.scope, &plan.filters);
    page.push(" order by run.started_at desc, run.id desc limit ");
    page.push_bind(plan.limit);
    page.push(" offset ");
    page.push_bind(plan.offset);
    let rows = page
        .build()
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| RunsError::Database(error.to_string()))?;

    tx.commit().await.map_err(|error| RunsError::Database(error.to_string()))?;

    let items = rows.iter().map(run_summary).collect();

    Ok(RunList { items, total })
}

/// Maps one joined `run` row to the wire shape both the list and the detail
/// view serve — one reader, so the two can never drift.
fn run_summary(row: &sqlx::postgres::PgRow) -> RunSummary {
    let subject: Option<String> = row.get("cancel_requested_by_subject");
    let display_name: Option<String> = row.get("cancel_requested_by_display_name");
    let cancel_requested_by = match (subject, display_name) {
        (Some(subject), Some(display_name)) => Some(CancelRequestedBy { subject, display_name }),
        _ => None,
    };
    RunSummary {
        payload_cleaned_at: row.get("payload_cleaned_at"),
        payload_cleanup_available: row
            .get::<Option<PayloadCleanupUnavailableReason>, _>("payload_cleanup_unavailable_reason")
            .is_none()
            && row.get::<Option<time::OffsetDateTime>, _>("payload_cleaned_at").is_none(),
        payload_cleanup_unavailable_reason: row.get("payload_cleanup_unavailable_reason"),
        id: uuid_col(row, "id"),
        temporal_workflow_id: row.get("temporal_workflow_id"),
        temporal_run_id: row.get("temporal_run_id"),
        workflow_type: row.get("workflow_type"),
        source_id: row.get::<Option<sqlx::types::Uuid>, _>("source_id").map(|id| id.to_string()),
        source_name: row.get("source_name"),
        is_dry_run: row.get("is_dry_run"),
        template_name: row.get("template_name"),
        template_revision: row.get("template_revision"),
        template_run_request_id: row
            .get::<Option<sqlx::types::Uuid>, _>("template_run_request_id")
            .map(|id| id.to_string()),
        schedule_id: row
            .get::<Option<sqlx::types::Uuid>, _>("schedule_id")
            .map(|id| id.to_string()),
        status: row.get("status"),
        started_at: row.get("started_at"),
        finished_at: row.get("finished_at"),
        error: row.get("error"),
        cancel_requested_at: row.get("cancel_requested_at"),
        cancel_requested_by,
    }
}

/// `GET /api/runs/{id}` — one run and its ordered steps. A syntactically
/// invalid id is a 400 (the same boundary answer `people::get_person` gives);
/// a valid UUID that names no run is a 404.
#[utoipa::path(
    get,
    path = "/api/runs/{id}",
    tag = "runs",
    security(("session" = [])),
    params(("id" = String, Path, description = "UUID of the run")),
    responses(
        (status = 200, body = RunDetail),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn get_run(
    State(state): State<AppState>,
    _guard: Guard<RunsRead>,
    Path(id): Path<String>,
    reporting: Option<Extension<ErrorReporting>>,
) -> Result<Json<RunDetail>, RunsError> {
    read_run_detail(&state.pool, &id, reporting.as_deref()).await
}

pub(crate) async fn read_run_detail(
    pool: &sqlx::PgPool,
    id: &str,
    reporting: Option<&ErrorReporting>,
) -> Result<Json<RunDetail>, RunsError> {
    let run_id: sqlx::types::Uuid =
        id.parse().map_err(|_| RunsError::InvalidInput("id must be a UUID".to_owned()))?;

    run_detail_by_id(pool, run_id)
        .await
        .inspect_err(|error| {
            if let RunsError::Database(_) = error
                && let Some(reporting) = reporting
            {
                reporting.run_read_failed(line!(), column!());
            }
        })
        .map(Json)
}

/// The graph accepted for this execution, independent of current authoring.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct RunGraph {
    body: serde_json::Value,
}

/// Preserve both run visibility and the template-content read permission. The
/// snapshot and cleanup marker are read in one statement, never from authoring.
#[utoipa::path(
    get,
    path = "/api/runs/{id}/graph",
    tag = "runs",
    security(("session" = [])),
    params(("id" = String, Path, description = "UUID of the run")),
    responses(
        (status = 200, body = RunGraph),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 410, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn get_run_graph(
    State(state): State<AppState>,
    _run_guard: Guard<RunsRead>,
    _template_guard: Guard<TemplatesPublish>,
    Path(id): Path<String>,
) -> Result<Json<RunGraph>, RunsError> {
    let run_id: sqlx::types::Uuid =
        id.parse().map_err(|_| RunsError::InvalidInput("id must be a UUID".to_owned()))?;
    let row = sqlx::query(
        "select q.body::text as body, \
         exists(select 1 from run_payload_cleanup where run_id=r.id and cleaned_at is not null) as removed \
         from run r left join template_run_request q on q.id=r.template_run_request_id \
         where r.id=$1 and r.workflow_type=$2",
    )
    .bind(run_id)
    .bind(crate::template_runs::WORKFLOW_TYPE)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| RunsError::Database(error.to_string()))?
    .ok_or(RunsError::NotFound)?;
    if row.get::<bool, _>("removed") {
        return Err(RunsError::PayloadRemoved);
    }
    let body_text: Option<String> = row.get("body");
    let body: serde_json::Value = serde_json::from_str(&body_text.ok_or(RunsError::NotFound)?)
        .map_err(|error| RunsError::Database(format!("stored graph is not JSON: {error}")))?;
    if body.as_object().is_none_or(serde_json::Map::is_empty) {
        return Err(RunsError::NotFound);
    }
    Ok(Json(RunGraph { body }))
}

/// `GET /api/runs/{id}/steps/{step_id}/logs` — one ordered page of a step
/// attempt's log, behind [`RunsRead`] (`migrations/0001_init.sql`).
///
/// The read is a keyset walk over the log's primary key
/// `(step_id, attempt, seq)`: rows with `seq > after`, ascending, so
/// a caller walking pages neither repeats nor skips a line even while the
/// worker keeps appending. `after` omitted starts at the first line;
/// `attempt` omitted follows the latest recorded attempt. A page asks for
/// `limit + 1` rows: the extra row proves `has_more` without a second count.
/// `next_after` is the last returned line's `seq` on any non-empty page — even
/// when `has_more` is false, so a live follow can reconnect from the last line
/// it saw — and an empty page echoes the request's `after` back unless both
/// stream classes were cleaned, in which case the cursor is null.
///
/// A syntactically invalid id is a 400, as is a negative `after`, an `attempt`
/// below 1 and a `limit` outside `1..=500`; a valid id whose run or step does
/// not exist is a 404 — the log of a step the run never reported is not an
/// empty log.
#[utoipa::path(
    get,
    path = "/api/runs/{id}/steps/{step_id}/logs",
    tag = "runs",
    security(("session" = [])),
    params(
        ("id" = String, Path, description = "UUID of the run"),
        ("step_id" = String, Path, description = "UUID of the step within the run"),
        ("after" = Option<i32>, Query, minimum = 0, description = "Return lines with seq greater than this; omitted starts at the first line and an empty page echoes it back as next_after"),
        ("attempt" = Option<i32>, Query, minimum = 1, description = "Retry of the step to read; omitted follows the step's current attempt"),
        ("limit" = Option<i64>, Query, minimum = 1, maximum = 500, description = "Defaults to 200; values outside 1..=500 are rejected with 400"),
    ),
    responses(
        (status = 200, body = RunStepLogPage),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn get_run_step_logs(
    State(state): State<AppState>,
    _guard: Guard<RunsRead>,
    Path((id, step)): Path<(String, String)>,
    Query(query): Query<RunStepLogsQuery>,
) -> Result<Json<RunStepLogPage>, RunsError> {
    let run_id: sqlx::types::Uuid =
        id.parse().map_err(|_| RunsError::InvalidInput("id must be a UUID".to_owned()))?;
    let step_id: sqlx::types::Uuid =
        step.parse().map_err(|_| RunsError::InvalidInput("step_id must be a UUID".to_owned()))?;
    step_logs(&state.pool, run_id, step_id, query).await.map(Json)
}

/// The shared step-log page read: one keyset walk over the same rows for the
/// session route and the MCP surface.
pub(crate) async fn step_logs(
    pool: &sqlx::PgPool,
    run_id: sqlx::types::Uuid,
    step_id: sqlx::types::Uuid,
    query: RunStepLogsQuery,
) -> Result<RunStepLogPage, RunsError> {
    let after = query.after.unwrap_or(0);
    if after < 0 {
        return Err(RunsError::InvalidInput("after must be zero or greater".to_owned()));
    }
    if query.attempt.is_some_and(|attempt| attempt < 1) {
        return Err(RunsError::InvalidInput("attempt must be at least 1".to_owned()));
    }
    let limit = query.limit.unwrap_or(STEP_LOG_DEFAULT_LIMIT);
    if !(1..=STEP_LOG_MAX_LIMIT).contains(&limit) {
        return Err(RunsError::InvalidInput(format!(
            "limit must be between 1 and {STEP_LOG_MAX_LIMIT}"
        )));
    }

    let mut tx = pool.begin().await.map_err(|error| RunsError::Database(error.to_string()))?;
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *tx)
        .await
        .map_err(|error| RunsError::Database(error.to_string()))?;
    // One read answers both questions: whether the step exists and which
    // attempt is current. A missing run and a missing step are the same 404 —
    // the caller cannot address a step that the run never reported.
    let current_attempt: Option<Option<i32>> = sqlx::query_scalar(
        "select (select max(attempt) from run_step_attempt where step_id=s.id) \
         from run_step s where s.run_id=$1 and s.id=$2",
    )
    .bind(run_id)
    .bind(step_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| RunsError::Database(error.to_string()))?;
    let current_attempt = current_attempt.ok_or(RunsError::NotFound)?;
    let attempt = query
        .attempt
        .or(current_attempt)
        .ok_or_else(|| RunsError::Database("recorded step has no attempt".to_owned()))?;

    // `limit + 1` rows: the extra one is dropped and only sets `has_more`, so
    // the page size and the "is there more" answer can never disagree.
    let rows = sqlx::query(
        "select seq, at, level, message, stream, tool, provider from run_step_log \
         where step_id = $1 and attempt = $2 and seq > $3 \
         order by seq asc limit $4",
    )
    .bind(step_id)
    .bind(attempt)
    .bind(after)
    .bind(limit + 1)
    .fetch_all(&mut *tx)
    .await
    .map_err(|error| RunsError::Database(error.to_string()))?;

    let keep = usize::try_from(limit).unwrap_or(usize::MAX);
    let has_more = rows.len() > keep;
    let items: Vec<RunStepLogItem> = rows
        .iter()
        .take(keep)
        .map(|row| RunStepLogItem {
            seq: row.get("seq"),
            at: row.get("at"),
            level: row.get("level"),
            message: row.get("message"),
            stream: row.get("stream"),
            tool: row.get("tool"),
            provider: row.get("provider"),
        })
        .collect();
    let next_after = items.last().map(|item| item.seq).or(query.after);

    let cleaned = sqlx::query("select log_at,output_at from run_payload_cleanup where run_id=$1")
        .bind(run_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| RunsError::Database(error.to_string()))?;
    let log_cleaned_at = cleaned.as_ref().and_then(|row| row.get("log_at"));
    let output_cleaned_at = cleaned.as_ref().and_then(|row| row.get("output_at"));
    tx.commit().await.map_err(|error| RunsError::Database(error.to_string()))?;
    let both_cleaned = log_cleaned_at.is_some() && output_cleaned_at.is_some();
    Ok(RunStepLogPage {
        items: if both_cleaned { Vec::new() } else { items },
        next_after: if both_cleaned { None } else { next_after },
        attempt,
        has_more: has_more && !both_cleaned,
        log_cleaned_at,
        output_cleaned_at,
    })
}

/// `GET /api/runs/{id}/events` — the run detail page's live-update path, a
/// Server-Sent Events stream behind [`RunsRead`]. A syntactically invalid id
/// is a 400 and a valid UUID that names no run is a 404, both answered before
/// the response switches to a 200 stream: a missing run must not look like a
/// stream that simply has nothing to say yet.
///
/// The handler reads the run once (so a missing run fails before streaming)
/// and hands a clone of the pool to a producer task; the response body is the
/// channel's receiver. Events, in order: `open` (the announced bound and poll
/// interval), then `run`/`step` deltas as they change, then exactly one `end`
/// whose `reason` is `finished` (terminal run), `bound` (lifetime reached) or
/// `error` (a read failed mid-stream). The 15-second keep-alive is emitted by
/// the SSE layer, not the producer, so the browser sees liveness even while a
/// run has nothing new to report.
#[utoipa::path(
    get,
    path = "/api/runs/{id}/events",
    tag = "runs",
    security(("session" = [])),
    params(("id" = String, Path, description = "UUID of the run")),
    responses(
        (status = 200, body = String, content_type = "text/event-stream"),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn run_events(
    State(state): State<AppState>,
    _guard: Guard<RunsRead>,
    Path(id): Path<String>,
) -> Result<Sse<KeepAliveStream<ReceiverStream<Result<Event, Infallible>>>>, RunsError> {
    let run_id: sqlx::types::Uuid =
        id.parse().map_err(|_| RunsError::InvalidInput("id must be a UUID".to_owned()))?;

    // A 404 before the 200 stream exists: a missing run must never be
    // indistinguishable from a run whose first update has not arrived.
    run_detail_by_id(&state.pool, run_id).await?;

    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(16);
    let wakeups = state.wakeups.subscribe_runs();
    // The closure owns a cloned pool and returns an owned future so the
    // producer can outlive this handler's `State` and still read.
    let pool = state.pool.clone();
    let load = move || {
        let pool = pool.clone();
        async move { run_detail_by_id(&pool, run_id).await }
    };
    tokio::spawn(stream_run_events(
        load,
        RunEventsSchedule {
            lifetime: RUN_EVENTS_LIFETIME,
            announced_poll: RUN_EVENTS_POLL,
            fallback_poll: RUN_EVENTS_FALLBACK_POLL,
        },
        run_id,
        wakeups,
        tx,
    ));

    Ok(Sse::new(ReceiverStream::new(rx))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

struct RunEventsSchedule {
    lifetime: Duration,
    announced_poll: Duration,
    fallback_poll: Duration,
}

/// Drives one [`run_events`] stream using `WakeupHub` notifications with a
/// bounded fallback poll interval.
async fn stream_run_events<F, Fut>(
    mut load: F,
    schedule: RunEventsSchedule,
    run_id: sqlx::types::Uuid,
    mut wakeups: tokio::sync::broadcast::Receiver<sqlx::types::Uuid>,
    tx: mpsc::Sender<Result<Event, Infallible>>,
) where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<RunDetail, RunsError>>,
{
    let deadline = tokio::time::Instant::now() + schedule.lifetime;
    let open = serde_json::json!({
        "lifetime_seconds": schedule.lifetime.as_secs(),
        "poll_seconds": schedule.announced_poll.as_secs(),
    });
    if !send_event(&tx, "open", &open.to_string()).await {
        return;
    }

    let mut last_run: Option<String> = None;
    let mut last_steps: BTreeMap<String, String> = BTreeMap::new();

    loop {
        if tx.is_closed() {
            return;
        }

        if tokio::time::Instant::now() >= deadline {
            send_end(&tx, "bound").await;
            return;
        }

        let Ok(detail) = load().await else {
            send_end(&tx, "error").await;
            return;
        };
        let (run, steps) = detail.into_parts();

        if !emit_run(&tx, &mut last_run, &run).await {
            return;
        }
        if !emit_steps(&tx, &mut last_steps, steps).await {
            return;
        }

        if is_terminal(&run.status) {
            send_end(&tx, "finished").await;
            return;
        }

        wait_for_run_wakeup(&mut wakeups, run_id, schedule.fallback_poll, deadline).await;
    }
}

async fn wait_for_run_wakeup(
    wakeups: &mut tokio::sync::broadcast::Receiver<sqlx::types::Uuid>,
    run_id: sqlx::types::Uuid,
    fallback_poll: Duration,
    deadline: tokio::time::Instant,
) {
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return;
        }
        let timeout = fallback_poll.min(remaining);
        tokio::select! {
            () = tokio::time::sleep(timeout) => return,
            result = wakeups.recv() => {
                match result {
                    Ok(id) if id == run_id => return,
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => return,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        tokio::time::sleep(timeout).await;
                        return;
                    }
                }
            }
        }
    }
}

/// Whether `status` is one the stream stops after. The worker reports the run
/// once, so a stream that missed the transition still ends on the next poll.
fn is_terminal(status: &str) -> bool {
    matches!(status, "succeeded" | "failed" | "canceled")
}

/// Emits one run snapshot when it differs from the last one sent. `false` means
/// the producer must stop: a serialization failure has already sent the `error`
/// end event, and a failed send means the receiver is gone.
async fn emit_run(
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    last_sent: &mut Option<String>,
    run: &RunSummary,
) -> bool {
    let Ok(run_json) = serde_json::to_string(run) else {
        send_end(tx, "error").await;
        return false;
    };
    if last_sent.as_deref() != Some(run_json.as_str()) && !send_event(tx, "run", &run_json).await {
        return false;
    }
    *last_sent = Some(run_json);
    true
}

/// Emits every changed UUID-addressed step snapshot.
async fn emit_steps(
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    last_sent: &mut BTreeMap<String, String>,
    steps: Vec<RunStepSummary>,
) -> bool {
    let mut current = BTreeMap::new();
    for step in steps {
        let id = step.id.clone();
        let Ok(step_json) = serde_json::to_string(&step) else {
            send_end(tx, "error").await;
            return false;
        };
        let changed = last_sent.get(&id).map(String::as_str) != Some(step_json.as_str());
        if changed && !send_event(tx, "step", &step_json).await {
            return false;
        }
        current.insert(id, step_json);
    }
    *last_sent = current;
    true
}

/// Sends one named SSE event; `false` means the receiver is gone, so the
/// producer must stop.
async fn send_event(
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    name: &str,
    payload: &str,
) -> bool {
    tx.send(Ok(Event::default().event(name).data(payload))).await.is_ok()
}

/// Sends the terminal `end` event with `reason`. A failed send is ignored: the
/// producer is stopping either way and the receiver is already gone.
async fn send_end(tx: &mpsc::Sender<Result<Event, Infallible>>, reason: &str) {
    let payload = serde_json::json!({ "reason": reason }).to_string();
    let _ = tx.send(Ok(Event::default().event("end").data(payload))).await;
}

/// Loads one run and its ordered steps by primary key — the shared reader
/// behind `get_run`, `run_events` and the template-run dry run, which
/// materialises a run and immediately returns the same shape instead of
/// duplicating the queries.
pub(crate) async fn run_detail_by_id(
    pool: &sqlx::PgPool,
    run_id: sqlx::types::Uuid,
) -> Result<RunDetail, RunsError> {
    let mut tx = pool.begin().await.map_err(|error| RunsError::Database(error.to_string()))?;
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *tx)
        .await
        .map_err(|error| RunsError::Database(error.to_string()))?;
    let row = sqlx::query(GET_RUN_QUERY)
        .bind(run_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| RunsError::Database(error.to_string()))?
        .ok_or(RunsError::NotFound)?;

    let step_rows = sqlx::query(STEPS_QUERY)
        .bind(run_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| RunsError::Database(error.to_string()))?;

    let steps = step_rows.iter().map(step_from_row).collect::<Result<Vec<_>, RunsError>>()?;
    tx.commit().await.map_err(|error| RunsError::Database(error.to_string()))?;

    Ok(RunDetail { run: run_summary(&row), steps })
}

fn step_from_row(row: &sqlx::postgres::PgRow) -> Result<RunStepSummary, RunsError> {
    let attempts: Vec<RunStepAttemptSummary> =
        serde_json::from_str(&row.get::<String, _>("attempts"))
            .map_err(|error| RunsError::Database(format!("invalid stored attempt: {error}")))?;
    let phase = match row.get::<String, _>("phase").as_str() {
        "execution" => RunStepPhase::Execution,
        "compensation" => RunStepPhase::Compensation,
        _ => return Err(RunsError::Database("invalid stored step phase".to_owned())),
    };
    let latest = attempts
        .last()
        .ok_or_else(|| RunsError::Database("recorded step has no attempt".to_owned()))?;
    Ok(RunStepSummary {
        id: row.get::<sqlx::types::Uuid, _>("id").to_string(),
        name: row.get("name"),
        node_id: row.get("node_id"),
        phase,
        status: latest.status.clone(),
        attempt: latest.attempt,
        form_wait_id: row
            .get::<Option<sqlx::types::Uuid>, _>("form_wait_id")
            .map(|id| id.to_string()),
        max_attempts: latest.max_attempts,
        started_at: latest.started_at,
        finished_at: latest.finished_at,
        detail: latest.detail.clone(),
        inputs: latest.inputs.clone(),
        outputs: latest.outputs.clone(),
        attempts,
    })
}

/// `POST /api/runs/{id}/cancel` — asks that a run in state `running` be
/// stopped. Only `running` qualifies: a terminal run has nothing to cancel,
/// and answering `409` with a reason is the honest boundary answer rather than
/// a silent no-op the caller cannot distinguish from success.
///
/// A syntactically invalid id is a 400, a valid UUID that names no run is a
/// 404. On success both cancellation columns are stamped and an
/// `audit_event run.cancel_requested` is written **in the same transaction** —
/// a stamp without its audit record, or the reverse, would let the trail
/// disagree with the run. The audit target is the run's `temporal_run_id`, the
/// identifier an operator can search for without the portal.
///
/// The handler does not talk to Temporal. It records the request; the worker
/// observes it (`GET /internal/runs/cancel-requested`) and turns it into an
/// actual cancellation — the portal cannot reach the engine, and the engine
/// stays the execution system.
#[utoipa::path(
    post,
    path = "/api/runs/{id}/cancel",
    tag = "runs",
    security(("session" = [])),
    params(("id" = String, Path, description = "UUID of the run")),
    responses(
        (status = 200, body = RunSummary),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 409, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn cancel_run(
    State(state): State<AppState>,
    guard: Guard<RunsCancel>,
    Path(id): Path<String>,
) -> Result<Json<RunSummary>, RunsError> {
    let run_id: sqlx::types::Uuid =
        id.parse().map_err(|_| RunsError::InvalidInput("id must be a UUID".to_owned()))?;

    let mut tx =
        state.pool.begin().await.map_err(|error| RunsError::Database(error.to_string()))?;

    // `for update` serializes the read and the stamp against a concurrent
    // cancellation: without it two requests could both read `running` and both
    // write an audit row for one intended stop.
    crate::run_payloads::lock_run(&mut tx, run_id).await.map_err(RunsError::from_cancel_lock)?;
    let row = sqlx::query("select status, temporal_run_id, cancel_requested_at, cancel_requested_by_principal_id from run where id = $1")
        .bind(run_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| RunsError::Database(error.to_string()))?
        .ok_or(RunsError::NotFound)?;

    require_cancelable_status(&row.get::<String, _>("status"))?;
    let temporal_run_id: String = row.get("temporal_run_id");

    let actor =
        stamp_cancel_intent(&mut tx, run_id, guard.principal_id, &row, &temporal_run_id).await?;
    crate::access::cancellation::close_created_grants(&mut tx, run_id, actor)
        .await
        .map_err(|error| RunsError::Database(format!("{error:?}")))?;

    commit_cancel_notify(tx, &state.wakeups, run_id).await?;

    // Identifiers only: the requester's subject is already the audit target's
    // neighbour and adds nothing.
    tracing::info!(%run_id, %temporal_run_id, "run cancellation requested");

    let row = sqlx::query(GET_RUN_QUERY)
        .bind(run_id)
        .fetch_one(&state.pool)
        .await
        .map_err(|error| RunsError::Database(error.to_string()))?;

    Ok(Json(run_summary(&row)))
}

async fn commit_cancel_notify(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    wakeups: &crate::wakeups::WakeupHub,
    run_id: sqlx::types::Uuid,
) -> Result<(), RunsError> {
    crate::wakeups::notify_dispatch(&mut tx, crate::wakeups::TOPIC_CANCELS)
        .await
        .map_err(|error| RunsError::Database(error.to_string()))?;
    crate::wakeups::notify_run(&mut tx, run_id)
        .await
        .map_err(|error| RunsError::Database(error.to_string()))?;
    tx.commit().await.map_err(|error| RunsError::Database(error.to_string()))?;
    wakeups.publish_dispatch(crate::wakeups::TOPIC_CANCELS);
    wakeups.publish_run(run_id);
    Ok(())
}

fn require_cancelable_status(status: &str) -> Result<(), RunsError> {
    if status != "running" {
        return Err(RunsError::Conflict(format!(
            "only a running run can be cancelled; this run is {status}"
        )));
    }
    Ok(())
}

/// The locked Run owns one cancellation intent and audit, even across retries
/// by another actor. Assignment closure uses that same original principal.
async fn stamp_cancel_intent(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run_id: sqlx::types::Uuid,
    actor: sqlx::types::Uuid,
    row: &sqlx::postgres::PgRow,
    temporal_run_id: &str,
) -> Result<Option<sqlx::types::Uuid>, RunsError> {
    if row.get::<Option<time::OffsetDateTime>, _>("cancel_requested_at").is_some() {
        return Ok(row.get("cancel_requested_by_principal_id"));
    }
    sqlx::query("update run set cancel_requested_at=now(),cancel_requested_by_principal_id=$2,updated_at=now() where id=$1")
        .bind(run_id).bind(actor).execute(&mut **tx).await
        .map_err(|error|RunsError::Database(error.to_string()))?;
    insert_audit_event(tx, actor, "run.cancel_requested", temporal_run_id)
        .await
        .map_err(|error| RunsError::Database(error.to_string()))?;
    Ok(Some(actor))
}

#[derive(Debug)]
pub(crate) enum RunsError {
    InvalidInput(String),
    NotFound,
    PayloadRemoved,
    Conflict(String),
    Database(String),
}

impl RunsError {
    fn from_cancel_lock(error: crate::internal::InternalError) -> Self {
        match error {
            crate::internal::InternalError::RunNotFound => Self::NotFound,
            crate::internal::InternalError::Conflict(message) => Self::Conflict(message),
            crate::internal::InternalError::Database(message) => Self::Database(message),
            _ => Self::Database("run cancellation lock failed".to_owned()),
        }
    }
}

impl IntoResponse for RunsError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = match self {
            Self::InvalidInput(detail) => (StatusCode::BAD_REQUEST, detail),
            Self::NotFound => (StatusCode::NOT_FOUND, "no run with this id".to_owned()),
            Self::PayloadRemoved => (StatusCode::GONE, "run payload was removed".to_owned()),
            Self::Conflict(detail) => (StatusCode::CONFLICT, detail),
            Self::Database(detail) => {
                warn!(%detail, "runs database operation failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_owned())
            }
        };
        (status, message).into_response()
    }
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::{CancelRequestedBy, RunDetail, RunEventsSchedule, RunSummary, stream_run_events};

    #[test]
    fn only_running_status_is_cancelable() {
        assert!(super::require_cancelable_status("running").is_ok());
        for status in ["planned", "succeeded", "failed", "canceled"] {
            assert!(matches!(
                super::require_cancelable_status(status),
                Err(super::RunsError::Conflict(_))
            ));
        }
    }

    /// A `running` run with no steps, so the producer keeps polling instead of
    /// ending on a terminal state — the fixture for the lifetime-bound test.
    fn running_detail() -> RunDetail {
        RunDetail {
            run: RunSummary {
                payload_cleaned_at: None,
                payload_cleanup_available: false,
                payload_cleanup_unavailable_reason: Some(
                    super::PayloadCleanupUnavailableReason::Running,
                ),
                id: "id".to_owned(),
                temporal_workflow_id: "workflow".to_owned(),
                temporal_run_id: "run".to_owned(),
                workflow_type: "urm.sync-source".to_owned(),
                source_id: None,
                source_name: None,
                is_dry_run: false,
                template_name: None,
                template_revision: None,
                template_run_request_id: None,
                schedule_id: None,
                status: "running".to_owned(),
                started_at: datetime!(2026-04-01 09:15:00 UTC),
                finished_at: None,
                error: None,
                cancel_requested_at: None,
                cancel_requested_by: None,
            },
            steps: Vec::new(),
        }
    }

    /// The producer ends at its lifetime bound even while the run is still
    /// `running` — the deterministic bound the integration test cannot pin
    /// without waiting out the real [`super::RUN_EVENTS_LIFETIME`]. It drives
    /// the same producer the endpoint spawns, with a 40 ms lifetime and no
    /// database.
    #[tokio::test]
    async fn stream_run_events_ends_at_the_lifetime_bound() {
        use std::time::Duration;

        use axum::response::IntoResponse as _;
        use http_body_util::BodyExt as _;
        use tokio::sync::mpsc;

        let load = || async { Ok(running_detail()) };
        let (tx, rx) = mpsc::channel(16);
        let (_wakeup_tx, wakeup_rx) = tokio::sync::broadcast::channel(4);
        let producer = tokio::spawn(stream_run_events(
            load,
            RunEventsSchedule {
                lifetime: Duration::from_millis(40),
                announced_poll: Duration::from_millis(10),
                fallback_poll: Duration::from_millis(10),
            },
            sqlx::types::Uuid::nil(),
            wakeup_rx,
            tx,
        ));
        let response =
            axum::response::sse::Sse::new(tokio_stream::wrappers::ReceiverStream::new(rx))
                .into_response();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("the bounded producer closes the body")
            .to_bytes();
        producer.await.expect("the producer task finishes");

        let body = String::from_utf8_lossy(&bytes);
        assert!(body.contains("event: end"), "the stream ends at the bound: {body}");
        assert!(body.contains("\"reason\":\"bound\""), "the bound reason is reported: {body}");
    }

    /// An abandoned stream stops within one poll interval instead of reading the
    /// database until the lifetime bound. Dropping the receiver makes
    /// `tx.is_closed()` true at the top of the next iteration, so the producer
    /// returns; the 3600 s lifetime and the 300 ms probe keep a regression a
    /// fast failure instead of a hang.
    #[tokio::test]
    async fn stream_run_events_stops_after_the_receiver_is_dropped() {
        use std::{
            sync::{
                Arc,
                atomic::{AtomicUsize, Ordering},
            },
            time::Duration,
        };

        use tokio::sync::mpsc;

        let loads = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&loads);
        let load = move || {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(running_detail())
            }
        };
        let (tx, rx) = mpsc::channel(16);
        let (_wakeup_tx, wakeup_rx) = tokio::sync::broadcast::channel(4);
        let producer = tokio::spawn(stream_run_events(
            load,
            RunEventsSchedule {
                lifetime: Duration::from_hours(1),
                announced_poll: Duration::from_millis(10),
                fallback_poll: Duration::from_millis(10),
            },
            sqlx::types::Uuid::nil(),
            wakeup_rx,
            tx,
        ));

        // With a live receiver the producer keeps reading; prove that before
        // dropping the receiver so the test cannot pass by never looping.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            loads.load(Ordering::SeqCst) >= 2,
            "the producer polls while the receiver lives (loads={})",
            loads.load(Ordering::SeqCst)
        );

        drop(rx);
        let stopped = tokio::time::timeout(Duration::from_millis(300), producer).await;
        assert!(
            stopped.is_ok(),
            "producer did not stop after the receiver was dropped (loads={})",
            loads.load(Ordering::SeqCst)
        );
    }

    /// `time::OffsetDateTime` has no fixed wire format on its own — pin the
    /// actual shape the SPA (the only consumer) will parse, the same guard
    /// `audit.rs` provides.
    #[test]
    fn timestamps_serialize_as_rfc_3339() {
        let run = RunSummary {
            payload_cleaned_at: None,
            payload_cleanup_available: false,
            payload_cleanup_unavailable_reason: Some(
                super::PayloadCleanupUnavailableReason::Running,
            ),
            id: "id".to_owned(),
            temporal_workflow_id: "workflow".to_owned(),
            temporal_run_id: "run".to_owned(),
            workflow_type: "urm.sync-source".to_owned(),
            source_id: Some("source".to_owned()),
            source_name: Some("directory".to_owned()),
            is_dry_run: true,
            template_name: Some("onboarding".to_owned()),
            template_revision: Some(2),
            template_run_request_id: Some("request".to_owned()),
            schedule_id: Some("schedule".to_owned()),
            status: "succeeded".to_owned(),
            started_at: datetime!(2026-04-01 09:15:00 UTC),
            finished_at: Some(datetime!(2026-04-01 09:16:00 UTC)),
            error: None,
            cancel_requested_at: Some(datetime!(2026-04-01 09:17:00 UTC)),
            cancel_requested_by: Some(CancelRequestedBy {
                subject: "operator".to_owned(),
                display_name: "Olga".to_owned(),
            }),
        };

        let value = serde_json::to_value(&run).expect("RunSummary serializes");

        assert_eq!(value["started_at"], "2026-04-01T09:15:00Z", "{value}");
        assert_eq!(value["finished_at"], "2026-04-01T09:16:00Z", "{value}");
        assert_eq!(value["error"], serde_json::Value::Null, "{value}");
        assert_eq!(
            value["cancel_requested_at"], "2026-04-01T09:17:00Z",
            "a requested cancellation must serialize as RFC 3339 text: {value}"
        );
        assert_eq!(value["cancel_requested_by"]["display_name"], "Olga", "{value}");
        assert_eq!(value["is_dry_run"], true, "{value}");
        assert_eq!(value["template_name"], "onboarding", "{value}");
        assert_eq!(value["template_revision"], 2, "{value}");
        assert_eq!(value["template_run_request_id"], "request", "{value}");
        assert!(value.get("template_version_id").is_none(), "{value}");
    }

    /// A run with no source serializes `source_id`/`source_name` as `null`,
    /// not as omitted keys — a reader must be able to tell "no source" apart
    /// from a forgotten join.
    #[test]
    fn source_columns_are_null_when_there_is_no_source() {
        let run = RunSummary {
            payload_cleaned_at: None,
            payload_cleanup_available: false,
            payload_cleanup_unavailable_reason: Some(
                super::PayloadCleanupUnavailableReason::Running,
            ),
            id: "id".to_owned(),
            temporal_workflow_id: "workflow".to_owned(),
            temporal_run_id: "run".to_owned(),
            workflow_type: "urm.sync-source".to_owned(),
            source_id: None,
            source_name: None,
            is_dry_run: false,
            template_name: None,
            template_revision: None,
            template_run_request_id: None,
            schedule_id: None,
            status: "running".to_owned(),
            started_at: datetime!(2026-04-01 09:15:00 UTC),
            finished_at: None,
            error: None,
            cancel_requested_at: None,
            cancel_requested_by: None,
        };

        let value = serde_json::to_value(&run).expect("RunSummary serializes");

        assert_eq!(value["source_id"], serde_json::Value::Null, "{value}");
        assert_eq!(value["source_name"], serde_json::Value::Null, "{value}");
        assert_eq!(value["finished_at"], serde_json::Value::Null, "{value}");
        assert_eq!(value["cancel_requested_at"], serde_json::Value::Null, "{value}");
        assert_eq!(value["cancel_requested_by"], serde_json::Value::Null, "{value}");
        assert_eq!(value["is_dry_run"], false, "{value}");
        assert_eq!(value["template_name"], serde_json::Value::Null, "{value}");
        assert_eq!(value["template_revision"], serde_json::Value::Null, "{value}");
    }
}

//! Persisted retention policy and the API-owned bounded cleanup loop.
use std::{sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::{State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row, postgres::PgRow};
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    AppState,
    auth::{AuthState, principal::resolve_principal_authorization},
    rbac::{Guard, RunsDataCleanup, SettingsManage},
    run_payloads::{self, CleanupClasses},
};

const BATCH_LIMIT: usize = 25;
const SCAN_LIMIT: usize = 100;
const INTERVAL_SECONDS: u64 = 60;
const HISTORY_LIMIT: usize = 50;

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/settings/retention", get(get_policy).put(put_policy))
        .route("/api/settings/retention/preview", post(preview))
        .route("/api/settings/retention/history", get(history))
}

#[derive(Clone, Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetentionPolicyInput {
    expected_revision: i64,
    enabled: bool,
    #[schema(required = true)]
    #[serde(deserialize_with = "required_days")]
    payload_days: Option<i32>,
    #[schema(required = true)]
    #[serde(deserialize_with = "required_days")]
    log_days: Option<i32>,
    #[schema(required = true)]
    #[serde(deserialize_with = "required_days")]
    output_days: Option<i32>,
}

fn required_days<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<i32>, D::Error> {
    Option::<i32>::deserialize(deserializer)
}

impl RetentionPolicyInput {
    fn validate(&self) -> Result<(), RetentionError> {
        if self.expected_revision < 1
            || [self.payload_days, self.log_days, self.output_days]
                .into_iter()
                .flatten()
                .any(|days| !(1..=36500).contains(&days))
            || (self.enabled
                && self.payload_days.is_none()
                && self.log_days.is_none()
                && self.output_days.is_none())
        {
            return Err(RetentionError::Invalid);
        }
        Ok(())
    }
}

#[derive(Serialize, ToSchema)]
pub(crate) struct RetentionPolicy {
    revision: i64,
    enabled: bool,
    #[schema(required = true)]
    payload_days: Option<i32>,
    #[schema(required = true)]
    log_days: Option<i32>,
    #[schema(required = true)]
    output_days: Option<i32>,
    #[serde(with = "time::serde::rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    updated_at: OffsetDateTime,
    batch_limit: usize,
    interval_seconds: u64,
}

impl RetentionPolicy {
    fn from_row(row: &PgRow) -> Self {
        Self {
            revision: row.get("revision"),
            enabled: row.get("enabled"),
            payload_days: row.get("payload_days"),
            log_days: row.get("log_days"),
            output_days: row.get("output_days"),
            updated_at: row.get("updated_at"),
            batch_limit: BATCH_LIMIT,
            interval_seconds: INTERVAL_SECONDS,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub(crate) struct RetentionPreview {
    policy_revision: i64,
    #[serde(with = "time::serde::rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    as_of: OffsetDateTime,
    candidate_runs: usize,
    payload_runs: usize,
    log_runs: usize,
    output_runs: usize,
    batch_limit: usize,
    has_more: bool,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RetentionStatus {
    Completed,
    Partial,
    Failed,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct RetentionApplication {
    id: Uuid,
    policy_revision: i64,
    #[serde(with = "time::serde::rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    started_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    finished_at: OffsetDateTime,
    status: RetentionStatus,
    selected_runs: i32,
    cleaned_runs: i32,
    failed_runs: i32,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct RetentionHistory {
    items: Vec<RetentionApplication>,
    has_more: bool,
}

pub(crate) enum RetentionError {
    Invalid,
    Conflict,
    Corrupt,
    Database(sqlx::Error),
}
impl From<sqlx::Error> for RetentionError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}
impl IntoResponse for RetentionError {
    fn into_response(self) -> Response {
        match self {
            Self::Invalid => (StatusCode::BAD_REQUEST, "invalid retention policy").into_response(),
            Self::Conflict => {
                (StatusCode::CONFLICT, "retention policy revision changed").into_response()
            }
            Self::Database(_error) => {
                tracing::error!("retention database operation failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "retention operation failed").into_response()
            }
            Self::Corrupt => {
                (StatusCode::INTERNAL_SERVER_ERROR, "retention operation failed").into_response()
            }
        }
    }
}

#[utoipa::path(get, path="/api/settings/retention", tag="settings", security(("session"=[])), responses((status=200,body=RetentionPolicy),(status=401),(status=403),(status=500)))]
pub(crate) async fn get_policy(
    State(state): State<AppState>,
    _settings: Guard<SettingsManage>,
    _cleanup: Guard<RunsDataCleanup>,
) -> Result<Json<RetentionPolicy>, RetentionError> {
    let row = sqlx::query("select * from retention_policy where singleton")
        .fetch_one(&state.pool)
        .await?;
    Ok(Json(RetentionPolicy::from_row(&row)))
}

#[utoipa::path(put, path="/api/settings/retention", tag="settings", security(("session"=[])), request_body=RetentionPolicyInput, responses((status=200,body=RetentionPolicy),(status=400),(status=401),(status=403),(status=409),(status=500)))]
pub(crate) async fn put_policy(
    State(state): State<AppState>,
    settings: Guard<SettingsManage>,
    _cleanup: Guard<RunsDataCleanup>,
    input: Result<Json<RetentionPolicyInput>, JsonRejection>,
) -> Result<Json<RetentionPolicy>, RetentionError> {
    let Json(input) = input.map_err(|_| RetentionError::Invalid)?;
    input.validate()?;
    let mut tx = state.pool.begin().await?;
    let row = sqlx::query("select * from retention_policy where singleton for update")
        .fetch_one(&mut *tx)
        .await?;
    let current = RetentionPolicy::from_row(&row);
    if current.revision != input.expected_revision {
        return Err(RetentionError::Conflict);
    }
    if (current.enabled, current.payload_days, current.log_days, current.output_days)
        != (input.enabled, input.payload_days, input.log_days, input.output_days)
    {
        sqlx::query("update retention_policy set revision=revision+1,enabled=$1,payload_days=$2,log_days=$3,output_days=$4,updated_at=clock_timestamp(),enabled_by=case when $1 then $5 else null end,cursor_finished_at=null,cursor_run_id=null where singleton")
            .bind(input.enabled).bind(input.payload_days).bind(input.log_days).bind(input.output_days).bind(settings.principal_id).execute(&mut *tx).await?;
        sqlx::query("insert into audit_event(actor_principal_id,action,target) values($1,'settings.retention.updated','retention policy')")
            .bind(settings.principal_id).execute(&mut *tx).await?;
    }
    let row =
        sqlx::query("select * from retention_policy where singleton").fetch_one(&mut *tx).await?;
    let saved = RetentionPolicy::from_row(&row);
    tx.commit().await?;
    Ok(Json(saved))
}

struct ScanPage {
    rows: Vec<PgRow>,
    has_more_keys: bool,
}

#[derive(Default)]
struct ScanProgress {
    cursor: Option<(OffsetDateTime, Uuid)>,
    attempted: usize,
}

impl ScanProgress {
    // Skipped rows advance immediately. A candidate advances only after its
    // savepoint completes, whether cleanup succeeded, failed or was a no-op.
    fn examine(&mut self, at: OffsetDateTime, id: Uuid, candidate: bool) -> bool {
        if candidate && self.attempted == BATCH_LIMIT {
            return false;
        }
        if !candidate {
            self.cursor = Some((at, id));
        }
        true
    }

    fn attempted(&mut self, at: OffsetDateTime, id: Uuid) {
        self.attempted += 1;
        self.cursor = Some((at, id));
    }
}

fn is_candidate(row: &PgRow) -> bool {
    row.get::<bool, _>("eligible")
        && (row.get::<bool, _>("payload")
            || row.get::<bool, _>("logs")
            || row.get::<bool, _>("outputs"))
}

// Two index ranges, each limited before the expensive lifecycle check. The
// sentinel means more keys, not necessarily another eligible candidate.
async fn scan_page(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    as_of: OffsetDateTime,
    input: &RetentionPolicyInput,
    cursor_at: Option<OffsetDateTime>,
    cursor_id: Option<Uuid>,
) -> Result<ScanPage, sqlx::Error> {
    let limit = i64::try_from(SCAN_LIMIT + 1).expect("scan bound fits i64");
    let mut keys: Vec<Uuid> = if let (Some(at), Some(id)) = (cursor_at, cursor_id) {
        sqlx::query_scalar("select id from run where status in ('succeeded','failed','canceled') and finished_at is not null and (finished_at,id)>($1,$2) order by finished_at,id limit $3")
            .bind(at).bind(id).bind(limit).fetch_all(&mut **tx).await?
    } else {
        sqlx::query_scalar("select id from run where status in ('succeeded','failed','canceled') and finished_at is not null order by finished_at,id limit $1")
            .bind(limit).fetch_all(&mut **tx).await?
    };
    if let (Some(at), Some(id)) = (cursor_at, cursor_id)
        && keys.len() < SCAN_LIMIT + 1
    {
        let remaining = limit - i64::try_from(keys.len()).expect("page length fits i64");
        let wrapped: Vec<Uuid> = sqlx::query_scalar("select id from run where status in ('succeeded','failed','canceled') and finished_at is not null and (finished_at,id)<=($1,$2) order by finished_at,id limit $3")
                .bind(at).bind(id).bind(remaining).fetch_all(&mut **tx).await?;
        keys.extend(wrapped);
    }
    let has_more_keys = keys.len() > SCAN_LIMIT;
    keys.truncate(SCAN_LIMIT);
    let rows = sqlx::query("select r.id,r.finished_at, \
        ($3::int is not null and r.finished_at <= $2 - make_interval(days => $3) and c.payload_at is null) as payload, \
        ($4::int is not null and r.finished_at <= $2 - make_interval(days => $4) and c.log_at is null) as logs, \
        ($5::int is not null and r.finished_at <= $2 - make_interval(days => $5) and c.output_at is null) as outputs, \
        case when (($3::int is not null and r.finished_at <= $2 - make_interval(days => $3) and c.payload_at is null) \
            or ($4::int is not null and r.finished_at <= $2 - make_interval(days => $4) and c.log_at is null) \
            or ($5::int is not null and r.finished_at <= $2 - make_interval(days => $5) and c.output_at is null)) \
          then run_payload_cleanup_unavailable_reason(r.id) is null else false end as eligible \
        from unnest($1::uuid[]) with ordinality as p(id,ordinal) join run r on r.id=p.id \
        left join run_payload_cleanup c on c.run_id=r.id order by p.ordinal")
        .bind(&keys)
        .bind(as_of)
        .bind(input.payload_days)
        .bind(input.log_days)
        .bind(input.output_days)
        .fetch_all(&mut **tx)
        .await?;
    Ok(ScanPage { rows, has_more_keys })
}

#[utoipa::path(post, path="/api/settings/retention/preview", tag="settings", security(("session"=[])), request_body=RetentionPolicyInput, responses((status=200,body=RetentionPreview),(status=400),(status=401),(status=403),(status=409),(status=500)))]
pub(crate) async fn preview(
    State(state): State<AppState>,
    _settings: Guard<SettingsManage>,
    _cleanup: Guard<RunsDataCleanup>,
    input: Result<Json<RetentionPolicyInput>, JsonRejection>,
) -> Result<Json<RetentionPreview>, RetentionError> {
    let Json(input) = input.map_err(|_| RetentionError::Invalid)?;
    input.validate()?;
    let mut tx = state.pool.begin().await?;
    sqlx::query("set local statement_timeout='5s'").execute(&mut *tx).await?;
    let policy = sqlx::query(
        "select *,clock_timestamp() as as_of from retention_policy where singleton for share",
    )
    .fetch_one(&mut *tx)
    .await?;
    let revision: i64 = policy.get("revision");
    if revision != input.expected_revision {
        return Err(RetentionError::Conflict);
    }
    let as_of = policy.get("as_of");
    let current = RetentionPolicy::from_row(&policy);
    let unchanged = (current.enabled, current.payload_days, current.log_days, current.output_days)
        == (input.enabled, input.payload_days, input.log_days, input.output_days);
    let page = scan_page(
        &mut tx,
        as_of,
        &input,
        if unchanged { policy.get("cursor_finished_at") } else { None },
        if unchanged { policy.get("cursor_run_id") } else { None },
    )
    .await?;
    let candidate_count = page.rows.iter().filter(|row| is_candidate(row)).count();
    let selected = page.rows.iter().filter(|row| is_candidate(row)).take(BATCH_LIMIT);
    let mut result = RetentionPreview {
        policy_revision: revision,
        as_of,
        candidate_runs: 0,
        payload_runs: 0,
        log_runs: 0,
        output_runs: 0,
        batch_limit: BATCH_LIMIT,
        has_more: page.has_more_keys || candidate_count > BATCH_LIMIT,
    };
    for row in selected {
        result.candidate_runs += 1;
        result.payload_runs += usize::from(row.get::<bool, _>("payload"));
        result.log_runs += usize::from(row.get::<bool, _>("logs"));
        result.output_runs += usize::from(row.get::<bool, _>("outputs"));
    }
    tx.commit().await?;
    Ok(Json(result))
}

#[utoipa::path(get, path="/api/settings/retention/history", tag="settings", security(("session"=[])), responses((status=200,body=RetentionHistory),(status=401),(status=403),(status=500)))]
pub(crate) async fn history(
    State(state): State<AppState>,
    _settings: Guard<SettingsManage>,
    _cleanup: Guard<RunsDataCleanup>,
) -> Result<Json<RetentionHistory>, RetentionError> {
    let rows = sqlx::query(
        "select * from retention_application order by started_at desc,id desc limit 51",
    )
    .fetch_all(&state.pool)
    .await?;
    let has_more = rows.len() > HISTORY_LIMIT;
    let items = rows
        .into_iter()
        .take(HISTORY_LIMIT)
        .map(|row| {
            Ok(RetentionApplication {
                id: row.get("id"),
                policy_revision: row.get("policy_revision"),
                started_at: row.get("started_at"),
                finished_at: row.get("finished_at"),
                status: match row.get::<String, _>("status").as_str() {
                    "completed" => RetentionStatus::Completed,
                    "partial" => RetentionStatus::Partial,
                    "failed" => RetentionStatus::Failed,
                    _ => return Err(RetentionError::Corrupt),
                },
                selected_runs: row.get("selected_runs"),
                cleaned_runs: row.get("cleaned_runs"),
                failed_runs: row.get("failed_runs"),
            })
        })
        .collect::<Result<Vec<_>, RetentionError>>()?;
    Ok(Json(RetentionHistory { items, has_more }))
}

/// Ticks the cleanup schedule: one tick reserves its slot, runs one bounded
/// batch and records the fact of a failure. It never records the failure's
/// error, which may quote sensitive row values.
pub(crate) async fn scheduler(pool: PgPool, auth: Arc<AuthState>) {
    let mut interval = tokio::time::interval(Duration::from_secs(INTERVAL_SECONDS));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        let started = OffsetDateTime::now_utc();
        let mut observed_revision = None;
        if !batch_completed(&pool, &auth, started, &mut observed_revision).await {
            // The underlying database error can quote sensitive row values.
            tracing::error!("retention batch failed before its summary committed");
            record_failed_tick(&pool, observed_revision, started).await;
        }
    }
}

/// Runs one batch under the tick budget; `false` when it did not finish before
/// its summary committed.
async fn batch_completed(
    pool: &PgPool,
    auth: &AuthState,
    started: OffsetDateTime,
    observed_revision: &mut Option<i64>,
) -> bool {
    matches!(
        tokio::time::timeout(
            Duration::from_secs(55),
            run_batch(pool, auth, started, observed_revision)
        )
        .await,
        Ok(Ok(()))
    )
}

/// Record a failed history row only if the batch reached its policy revision.
async fn record_failed_tick(pool: &PgPool, revision: Option<i64>, started: OffsetDateTime) {
    let Some(revision) = revision else {
        return;
    };
    let failure = ApplicationRecord::failed();
    let write = record_application(pool, revision, started, &failure);
    if !matches!(tokio::time::timeout(Duration::from_secs(3), write).await, Ok(Ok(()))) {
        tracing::error!("retention failure summary could not be saved");
    }
}

/// One `retention_application` row: the status a batch reported and the runs it
/// selected, cleaned and failed.
struct ApplicationRecord {
    status: &'static str,
    selected: i32,
    cleaned: i32,
    failed: i32,
}

impl ApplicationRecord {
    /// The row a batch writes when it could not finish its own summary.
    fn failed() -> Self {
        Self { status: "failed", selected: 0, cleaned: 0, failed: 0 }
    }
}

/// Writes one history row through the caller's connection or pool.
async fn record_application<'e, E>(
    executor: E,
    revision: i64,
    started: OffsetDateTime,
    record: &ApplicationRecord,
) -> Result<(), sqlx::Error>
where
    E: sqlx::PgExecutor<'e>,
{
    sqlx::query("insert into retention_application(policy_revision,started_at,finished_at,status,selected_runs,cleaned_runs,failed_runs) values($1,$2,clock_timestamp(),$3,$4,$5,$6)")
        .bind(revision).bind(started).bind(record.status)
        .bind(record.selected).bind(record.cleaned).bind(record.failed)
        .execute(executor).await?;
    Ok(())
}

/// Runs one batch: reserve the slot, then hold the policy row and apply it.
async fn run_batch(
    pool: &PgPool,
    auth: &AuthState,
    started: OffsetDateTime,
    observed_revision: &mut Option<i64>,
) -> Result<(), RetentionError> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    let Some(reserved_revision) = reserve_due(pool).await? else {
        return Ok(());
    };
    let mut tx = pool.begin().await?;
    limit_batch(&mut tx).await?;
    let Some(policy) = lock_policy(&mut tx).await? else {
        return Ok(());
    };
    if !policy.get::<bool, _>("enabled") || policy.get::<i64, _>("revision") != reserved_revision {
        return Ok(());
    }
    let revision: i64 = policy.get("revision");
    *observed_revision = Some(revision);
    apply_batch(&mut tx, auth, &policy, started, deadline).await?;
    // A lost COMMIT response has an unknown outcome: no second failure row.
    *observed_revision = None;
    tx.commit().await?;
    Ok(())
}

/// Sets the budgets one batch runs under: a contended policy row or a slow
/// statement fails fast instead of stalling the tick.
async fn limit_batch(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> Result<(), sqlx::Error> {
    sqlx::query("set local lock_timeout='500ms'").execute(&mut **tx).await?;
    sqlx::query("set local statement_timeout='3s'").execute(&mut **tx).await?;
    Ok(())
}

/// Holds the policy row for this batch without waiting: a concurrent instance
/// already owns it and this tick has nothing to do.
async fn lock_policy(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<Option<PgRow>, sqlx::Error> {
    sqlx::query("select *,clock_timestamp() as as_of from retention_policy where singleton for update skip locked")
        .fetch_optional(&mut **tx)
        .await
}

/// Re-authorizes the policy actor inside the batch transaction: an actor whose
/// grants are gone fails closed before any candidate changes.
async fn authorized(
    connection: &mut sqlx::PgConnection,
    auth: &AuthState,
    actor: Uuid,
) -> Result<bool, sqlx::Error> {
    let snapshot =
        resolve_principal_authorization(connection, auth.authorization_context(), actor).await?;
    Ok(snapshot.is_some_and(|snapshot| {
        snapshot.holds("settings.manage") && snapshot.holds("runs.data.cleanup")
    }))
}

/// What one scan page's cleanup loop did, with the cursor it advanced.
#[derive(Default)]
struct BatchOutcome {
    cleaned: i32,
    failed: i32,
    progress: ScanProgress,
}

impl BatchOutcome {
    /// The status the history row reports after `selected` candidates.
    fn status(&self, selected: usize) -> &'static str {
        if self.failed == 0 && self.progress.attempted == selected {
            "completed"
        } else if self.cleaned == 0 {
            "failed"
        } else {
            "partial"
        }
    }
}

/// The transactional half of one batch: authorization, the bounded scan, one
/// savepoint per candidate, the cursor and the history row.
async fn apply_batch(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    auth: &AuthState,
    policy: &PgRow,
    started: OffsetDateTime,
    deadline: tokio::time::Instant,
) -> Result<(), RetentionError> {
    let actor: Uuid = policy.get("enabled_by");
    let revision: i64 = policy.get("revision");
    if !authorized(tx, auth, actor).await? {
        record_application(&mut **tx, revision, started, &ApplicationRecord::failed()).await?;
        return Ok(());
    }
    let input = RetentionPolicyInput {
        expected_revision: revision,
        enabled: true,
        payload_days: policy.get("payload_days"),
        log_days: policy.get("log_days"),
        output_days: policy.get("output_days"),
    };
    let page = scan_page(
        tx,
        policy.get("as_of"),
        &input,
        policy.get("cursor_finished_at"),
        policy.get("cursor_run_id"),
    )
    .await?;
    let selected = page.rows.iter().filter(|row| is_candidate(row)).count().min(BATCH_LIMIT);
    let outcome = cleanup_page(tx, &page.rows, actor, &input, deadline).await?;
    persist_cursor(tx, &outcome.progress).await?;
    if selected == 0 {
        return Ok(());
    }
    let record = ApplicationRecord {
        status: outcome.status(selected),
        selected: i32::try_from(selected).expect("batch bound fits i32"),
        cleaned: outcome.cleaned,
        failed: outcome.failed,
    };
    record_application(&mut **tx, revision, started, &record).await?;
    Ok(())
}

/// Cleans the eligible runs of one scan page: each candidate gets its own
/// savepoint, and the cursor advances past every key the loop examined.
async fn cleanup_page(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    scanned: &[PgRow],
    actor: Uuid,
    input: &RetentionPolicyInput,
    deadline: tokio::time::Instant,
) -> Result<BatchOutcome, sqlx::Error> {
    let mut outcome = BatchOutcome::default();
    for row in scanned {
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        let candidate = is_candidate(row);
        let run: Uuid = row.get("id");
        let at: OffsetDateTime = row.get("finished_at");
        if !outcome.progress.examine(at, run, candidate) {
            break;
        }
        if !candidate {
            continue;
        }
        match cleanup_run(tx, row, actor, input).await? {
            Cleanup::Changed => outcome.cleaned += 1,
            Cleanup::Unchanged => {}
            Cleanup::Failed => outcome.failed += 1,
        }
        outcome.progress.attempted(at, run);
    }
    Ok(outcome)
}

/// How one candidate's savepoint ended.
enum Cleanup {
    /// The run's payload classes were cleaned.
    Changed,
    /// Nothing was left to clean under this policy.
    Unchanged,
    /// The cleanup failed and its savepoint was rolled back.
    Failed,
}

/// Cleans one candidate inside its own savepoint. A failed cleanup rolls back to
/// that savepoint, so the batch and its remaining candidates stay usable.
async fn cleanup_run(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    row: &PgRow,
    actor: Uuid,
    input: &RetentionPolicyInput,
) -> Result<Cleanup, sqlx::Error> {
    let run: Uuid = row.get("id");
    let classes = CleanupClasses {
        payload: row.get("payload"),
        logs: row.get("logs"),
        outputs: row.get("outputs"),
    };
    sqlx::query("savepoint retention_run").execute(&mut **tx).await?;
    let cleanup = run_payloads::cleanup_classes(
        tx,
        run,
        actor,
        classes,
        Some((input.payload_days, input.log_days, input.output_days)),
    )
    .await;
    let outcome = match cleanup {
        Ok(true) => Cleanup::Changed,
        Ok(false) => Cleanup::Unchanged,
        Err(_) => {
            sqlx::query("rollback to savepoint retention_run").execute(&mut **tx).await?;
            Cleanup::Failed
        }
    };
    sqlx::query("release savepoint retention_run").execute(&mut **tx).await?;
    Ok(outcome)
}

async fn persist_cursor(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    progress: &ScanProgress,
) -> Result<(), sqlx::Error> {
    if let Some((at, id)) = progress.cursor {
        sqlx::query(
            "update retention_policy set cursor_finished_at=$1,cursor_run_id=$2 where singleton",
        )
        .bind(at)
        .bind(id)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

// Reserve the interval in its own committed transaction. A crash or rollback
// of the subsequent batch cannot turn this slot into another immediate tick.
async fn reserve_due(pool: &PgPool) -> Result<Option<i64>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("set local lock_timeout='500ms'").execute(&mut *tx).await?;
    sqlx::query("set local statement_timeout='3s'").execute(&mut *tx).await?;
    let row = sqlx::query("select revision,next_due_at <= clock_timestamp() as due from retention_policy where singleton for update skip locked")
        .fetch_optional(&mut *tx).await?;
    let Some(row) = row else {
        return Ok(None);
    };
    if !row.get::<bool, _>("due") {
        return Ok(None);
    }
    let revision = row.get("revision");
    sqlx::query("update retention_policy set next_due_at=clock_timestamp()+interval '60 seconds' where singleton")
        .execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Some(revision))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> RetentionPolicyInput {
        RetentionPolicyInput {
            expected_revision: 1,
            enabled: false,
            payload_days: None,
            log_days: None,
            output_days: None,
        }
    }

    /// Asserts one batch's persisted history, statuses and retained bytes.
    fn assert_batch_history(revoked: &RevokedRound, partial: &PartialRound, later: &LaterRounds) {
        assert!(revoked.result.is_ok() && revoked.runs_unmarked);
        assert_eq!(revoked.status, "failed");
        assert!(partial.result.is_ok() && later.retry.is_ok() && later.other_classes.is_ok());
        assert_eq!(partial.history.get::<String, _>("status"), "partial");
        assert_eq!(
            (
                partial.history.get::<i32, _>("selected_runs"),
                partial.history.get::<i32, _>("cleaned_runs"),
                partial.history.get::<i32, _>("failed_runs")
            ),
            (2, 1, 1)
        );
        assert!(!partial.failed_unmarked && partial.failed_payload_intact && partial.advanced);
        assert!(
            partial.successful.get::<bool, _>("payload_gone")
                && partial.successful.get::<bool, _>("log_kept")
                && partial.successful.get::<bool, _>("output_kept")
        );
        assert_eq!(later.counts, vec![1, 1]);
        assert!(later.erased);
        assert_eq!(later.final_counts, vec![2, 2]);
    }

    #[tokio::test]
    async fn batch_reauthorizes_rolls_back_failed_run_and_retries_idempotently() {
        let batch = enabled_batch().await;
        let mut observed = None;
        let revoked = revoked_authority_fails_closed(&batch, &mut observed).await;
        let partial = narrow_audit_failure_is_rolled_back(&batch, &mut observed).await;
        let later = later_rounds(&batch, &mut observed).await;
        // Restore the singleton before asserting, so a failing assertion cannot leave scheduling enabled.
        restore_policy(&batch).await;
        assert_batch_history(&revoked, &partial, &later);
    }

    /// The singleton policy and the two terminal runs one scheduled batch applies to.
    struct EnabledBatch {
        pool: PgPool,
        auth: AuthState,
        original: PgRow,
        runs: Vec<(Uuid, Uuid)>,
        cursor: OffsetDateTime,
        group: String,
        role: Uuid,
        suffix: Uuid,
    }

    /// Enables the singleton policy over two terminal runs whose actor holds the
    /// batch permissions.
    async fn enabled_batch() -> EnabledBatch {
        let url = std::env::var("URM_API_DATABASE_URL").expect("isolated retention test database");
        let pool = crate::connect(&url).await.expect("migrations");
        let original = sqlx::query("select * from retention_policy where singleton")
            .fetch_one(&pool)
            .await
            .expect("policy");
        assert!(
            !original.get::<bool, _>("enabled"),
            "test requires an isolated database with disabled retention"
        );
        let suffix = Uuid::new_v4();
        let group = format!("retention-batch-{suffix}");
        let actor: Uuid = sqlx::query_scalar("insert into principal(subject,display_name,oidc_issuer,oidc_groups,oidc_issued_at,authorization_verified_at,evidence_revision) values($1,$1,'http://oidc.invalid',array[$1],1,now(),1) returning id")
            .bind(&group).fetch_one(&pool).await.expect("verified actor");
        let role: Uuid = sqlx::query_scalar("insert into role(name) values($1) returning id")
            .bind(&group)
            .fetch_one(&pool)
            .await
            .expect("role");
        sqlx::query("insert into role_permission(role_id,permission_id) select $1,id from permission where name in ('settings.manage','runs.data.cleanup')")
            .bind(role).execute(&pool).await.expect("permissions");
        sqlx::query("insert into group_role_mapping(group_name,role_id) values($1,$2)")
            .bind(&group)
            .bind(role)
            .execute(&pool)
            .await
            .expect("mapping");
        let mut runs = Vec::new();
        for day in [2_i32, 3_i32] {
            let name = format!("retention-batch-{suffix}-{day}");
            let run: Uuid = sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,finished_at,error) values($1,$1,'fixture','failed',timestamptz '0001-01-01 00:00:00+00',timestamptz '0001-01-01 00:00:00+00'+make_interval(days=>$2),'keep-log') returning id")
                .bind(name).bind(day).fetch_one(&pool).await.expect("terminal run");
            let step: Uuid = sqlx::query_scalar("insert into run_step(run_id,node_id,phase,name) values($1,'node','execution','fixture') returning id")
                .bind(run).fetch_one(&pool).await.expect("step");
            sqlx::query("insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,detail,inputs,outputs,open_fingerprint) values($1,1,1,'succeeded',now(),'keep-detail','{\"input\":1}','{\"output\":1}',decode('42','hex'))")
                .bind(step).execute(&pool).await.expect("attempt");
            runs.push((run, step));
        }
        let cursor: OffsetDateTime =
            sqlx::query_scalar("select finished_at-interval '1 second' from run where id=$1")
                .bind(runs[0].0)
                .fetch_one(&pool)
                .await
                .expect("cursor");
        sqlx::query("update retention_policy set enabled=true,enabled_by=$1,payload_days=36500,log_days=null,output_days=null,cursor_finished_at=$2,cursor_run_id=$3,next_due_at=clock_timestamp()-interval '1 second' where singleton")
            .bind(actor).bind(cursor).bind(Uuid::nil()).execute(&pool).await.expect("enabled policy");
        EnabledBatch { pool, auth: AuthState::stub(), original, runs, cursor, group, role, suffix }
    }

    /// The failed round of a stale actor, its history row and the untouched runs.
    struct RevokedRound {
        result: Result<(), RetentionError>,
        runs_unmarked: bool,
        status: String,
    }

    /// A stale actor must fail closed before any candidate is changed.
    async fn revoked_authority_fails_closed(
        batch: &EnabledBatch,
        observed: &mut Option<i64>,
    ) -> RevokedRound {
        let pool = batch.pool.clone();
        let auth = &batch.auth;
        let group = batch.group.clone();
        let role = batch.role;
        let runs = &batch.runs;
        let original = &batch.original;
        sqlx::query("delete from group_role_mapping where group_name=$1")
            .bind(&group)
            .execute(&pool)
            .await
            .expect("revoke");
        let result = run_batch(&pool, &auth, OffsetDateTime::now_utc(), observed).await;
        let runs_unmarked: bool = sqlx::query_scalar(
            "select not exists(select 1 from run_payload_cleanup where run_id=any($1))",
        )
        .bind(vec![runs[0].0, runs[1].0])
        .fetch_one(&pool)
        .await
        .expect("fences");
        let status: String = sqlx::query_scalar("select status from retention_application where policy_revision=$1 order by started_at desc,id desc limit 1")
            .bind(original.get::<i64,_>("revision")).fetch_one(&pool).await.expect("revoked history");
        sqlx::query("insert into group_role_mapping(group_name,role_id) values($1,$2)")
            .bind(&group)
            .bind(role)
            .execute(&pool)
            .await
            .expect("restore authority");
        RevokedRound { result, runs_unmarked, status }
    }

    /// The round whose audit insert failed for one run, and what each run kept.
    struct PartialRound {
        result: Result<(), RetentionError>,
        history: PgRow,
        failed_unmarked: bool,
        successful: PgRow,
        failed_payload_intact: bool,
        advanced: bool,
    }

    /// A narrow audit failure rolls that run back while the other run cleans up.
    async fn narrow_audit_failure_is_rolled_back(
        batch: &EnabledBatch,
        observed: &mut Option<i64>,
    ) -> PartialRound {
        let pool = batch.pool.clone();
        let auth = &batch.auth;
        let runs = &batch.runs;
        let original = &batch.original;
        let suffix = batch.suffix;
        let trigger = format!("retention_batch_reject_{}", suffix.simple());
        let rejected = runs[0].0;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("create function {trigger}() returns trigger language plpgsql as $$ begin raise exception 'fixture audit rejected'; end; $$; create trigger {trigger} before insert on audit_event for each row when (new.run_id='{rejected}'::uuid and new.action='run.data.cleaned') execute function {trigger}();")))
            .execute(&pool).await.expect("narrow audit failure fixture");
        sqlx::query("update retention_policy set next_due_at=clock_timestamp()-interval '1 second' where singleton").execute(&pool).await.expect("due");
        let result = run_batch(&pool, &auth, OffsetDateTime::now_utc(), observed).await;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "drop trigger {trigger} on audit_event; drop function {trigger}();"
        )))
        .execute(&pool)
        .await
        .expect("remove failure fixture");
        let history = sqlx::query("select status,selected_runs,cleaned_runs,failed_runs from retention_application where policy_revision=$1 order by started_at desc,id desc limit 1")
            .bind(original.get::<i64,_>("revision")).fetch_one(&pool).await.expect("partial history");
        let failed_unmarked: bool =
            sqlx::query_scalar("select exists(select 1 from run_payload_cleanup where run_id=$1)")
                .bind(runs[0].0)
                .fetch_one(&pool)
                .await
                .expect("failed fence");
        let successful = sqlx::query("select inputs is null as payload_gone,detail is not null as log_kept,outputs is not null as output_kept from run_step_attempt where step_id=$1").bind(runs[1].1).fetch_one(&pool).await.expect("successful attempt");
        let failed_payload_intact: bool = sqlx::query_scalar("select inputs is not null and detail is not null and outputs is not null from run_step_attempt where step_id=$1")
            .bind(runs[0].1).fetch_one(&pool).await.expect("failed payload retained");
        let advanced: bool = sqlx::query_scalar("select cursor_finished_at >= (select finished_at from run where id=$1) from retention_policy where singleton").bind(runs[1].0).fetch_one(&pool).await.expect("cursor progress");
        PartialRound {
            result,
            history,
            failed_unmarked,
            successful,
            failed_payload_intact,
            advanced,
        }
    }

    /// The retry and the later log/output classes after the failed run recovered.
    struct LaterRounds {
        retry: Result<(), RetentionError>,
        counts: Vec<i64>,
        other_classes: Result<(), RetentionError>,
        erased: bool,
        final_counts: Vec<i64>,
    }

    /// A failed run is retried once, and the later classes erase what is left.
    async fn later_rounds(batch: &EnabledBatch, observed: &mut Option<i64>) -> LaterRounds {
        let pool = batch.pool.clone();
        let auth = &batch.auth;
        let runs = &batch.runs;
        let cursor = batch.cursor;
        sqlx::query("update retention_policy set cursor_finished_at=$1,cursor_run_id=$2,next_due_at=clock_timestamp()-interval '1 second' where singleton")
            .bind(cursor).bind(Uuid::nil()).execute(&pool).await.expect("retry due");
        let retry = run_batch(&pool, &auth, OffsetDateTime::now_utc(), observed).await;
        let counts: Vec<i64> = sqlx::query_scalar("select count(*) from audit_event where run_id=any($1) and action='run.data.cleaned' group by run_id order by run_id")
            .bind(vec![runs[0].0,runs[1].0]).fetch_all(&pool).await.expect("audit counts");
        sqlx::query("update retention_policy set payload_days=null,log_days=36500,output_days=36500,cursor_finished_at=$1,cursor_run_id=$2,next_due_at=clock_timestamp()-interval '1 second' where singleton")
            .bind(cursor).bind(Uuid::nil()).execute(&pool).await.expect("log and output policy");
        let other_classes = run_batch(&pool, &auth, OffsetDateTime::now_utc(), observed).await;
        let erased: bool = sqlx::query_scalar("select bool_and(detail is null and inputs is null and outputs is null) from run_step_attempt where step_id=any($1)")
            .bind(vec![runs[0].1,runs[1].1]).fetch_one(&pool).await.expect("all classes erased");
        let final_counts: Vec<i64> = sqlx::query_scalar("select count(*) from audit_event where run_id=any($1) and action='run.data.cleaned' group by run_id order by run_id")
            .bind(vec![runs[0].0,runs[1].0]).fetch_all(&pool).await.expect("class audit counts");
        LaterRounds { retry, counts, other_classes, erased, final_counts }
    }

    /// Restores the singleton policy the test started from.
    async fn restore_policy(batch: &EnabledBatch) {
        let original = &batch.original;
        sqlx::query("update retention_policy set enabled=$1,enabled_by=$2,payload_days=$3,log_days=$4,output_days=$5,cursor_finished_at=$6,cursor_run_id=$7,next_due_at=$8 where singleton")
            .bind(original.get::<bool,_>("enabled")).bind(original.get::<Option<Uuid>,_>("enabled_by"))
            .bind(original.get::<Option<i32>,_>("payload_days")).bind(original.get::<Option<i32>,_>("log_days")).bind(original.get::<Option<i32>,_>("output_days"))
            .bind(original.get::<Option<OffsetDateTime>,_>("cursor_finished_at")).bind(original.get::<Option<Uuid>,_>("cursor_run_id")).bind(original.get::<OffsetDateTime,_>("next_due_at"))
            .execute(&batch.pool).await.expect("restore policy");
    }

    #[test]
    fn thresholds_are_nullable_bounded_and_required_when_enabled() {
        assert!(input().validate().is_ok());
        let mut value = input();
        value.enabled = true;
        assert!(value.validate().is_err());
        for days in [0, -1, 36501] {
            value.payload_days = Some(days);
            assert!(value.validate().is_err());
        }
        for days in [1, 36500] {
            value.payload_days = Some(days);
            assert!(value.validate().is_ok());
        }
    }

    #[test]
    fn policy_input_requires_explicit_thresholds_and_rejects_unknown_fields() {
        let valid = r#"{"expected_revision":1,"enabled":false,"payload_days":null,"log_days":null,"output_days":null}"#;
        assert!(serde_json::from_str::<RetentionPolicyInput>(valid).is_ok());
        let missing =
            r#"{"expected_revision":1,"enabled":false,"payload_days":null,"log_days":null}"#;
        assert!(serde_json::from_str::<RetentionPolicyInput>(missing).is_err());
        let extra = r#"{"expected_revision":1,"enabled":false,"payload_days":null,"log_days":null,"output_days":null,"interval_seconds":1}"#;
        assert!(serde_json::from_str::<RetentionPolicyInput>(extra).is_err());
    }

    #[test]
    fn progress_passes_skipped_and_failed_runs_without_skipping_next_candidate() {
        let at = OffsetDateTime::now_utc();
        let skipped = Uuid::new_v4();
        let failed = Uuid::new_v4();
        let next = Uuid::new_v4();
        let mut progress = ScanProgress::default();
        assert!(progress.examine(at, skipped, false));
        assert_eq!(progress.cursor, Some((at, skipped)));
        assert!(progress.examine(at, failed, true));
        // A failed per-run savepoint is still an attempted key.
        progress.attempted(at, failed);
        assert_eq!(progress.cursor, Some((at, failed)));
        for _ in 1..BATCH_LIMIT {
            progress.attempted(at, Uuid::new_v4());
        }
        let previous = progress.cursor;
        assert!(!progress.examine(at, next, true));
        assert_eq!(progress.cursor, previous);
    }

    #[tokio::test]
    async fn persisted_slot_serializes_instances_restart_and_disabled_no_work() {
        let url = std::env::var("URM_API_DATABASE_URL").expect("isolated product test database");
        let pool = crate::connect(&url).await.expect("migrations");
        let original = sqlx::query(
            "select enabled,revision,updated_at,next_due_at from retention_policy where singleton",
        )
        .fetch_one(&pool)
        .await
        .expect("policy");
        assert!(!original.get::<bool, _>("enabled"), "test requires the default disabled policy");
        let original_due: OffsetDateTime = original.get("next_due_at");
        let revision: i64 = original.get("revision");
        let updated_at: OffsetDateTime = original.get("updated_at");
        sqlx::query("update retention_policy set next_due_at=clock_timestamp()-interval '1 second' where singleton")
            .execute(&pool).await.expect("due slot");
        let (first, second) = tokio::join!(reserve_due(&pool), reserve_due(&pool));
        let first = first.expect("first instance");
        let second = second.expect("second instance");
        let restart = reserve_due(&pool).await.expect("restarted instance");
        let reserved = sqlx::query("select revision,updated_at,next_due_at > clock_timestamp() as future from retention_policy where singleton")
            .fetch_one(&pool).await.expect("reserved slot");
        sqlx::query("update retention_policy set next_due_at=clock_timestamp()-interval '1 second' where singleton")
            .execute(&pool).await.expect("next disabled slot");
        let mut observed = None;
        let no_work =
            run_batch(&pool, &AuthState::stub(), OffsetDateTime::now_utc(), &mut observed).await;
        let disabled_future: bool = sqlx::query_scalar(
            "select next_due_at > clock_timestamp() from retention_policy where singleton",
        )
        .fetch_one(&pool)
        .await
        .expect("disabled slot");
        sqlx::query("update retention_policy set next_due_at=$1 where singleton")
            .bind(original_due)
            .execute(&pool)
            .await
            .expect("restore slot");
        assert_eq!(usize::from(first.is_some()) + usize::from(second.is_some()), 1);
        assert_eq!(first.or(second), Some(revision));
        assert!(restart.is_none());
        assert!(reserved.get::<bool, _>("future"));
        assert_eq!(reserved.get::<i64, _>("revision"), revision);
        assert_eq!(reserved.get::<OffsetDateTime, _>("updated_at"), updated_at);
        assert!(no_work.is_ok());
        assert!(disabled_future);
        assert!(observed.is_none());
    }

    #[tokio::test]
    async fn bounded_page_includes_not_due_rows_for_cursor_progress() {
        let url = std::env::var("URM_API_DATABASE_URL").expect("isolated product test database");
        let pool = crate::connect(&url).await.expect("migrations");
        let mut tx = pool.begin().await.expect("fixture transaction");
        let name = format!("retention-scan-{}", Uuid::new_v4());
        let row = sqlx::query("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,finished_at) values($1,$1,'fixture','succeeded',timestamptz '0001-01-01 00:00:00+00',timestamptz '0001-01-01 00:00:01+00') returning id,finished_at")
            .bind(name).fetch_one(&mut *tx).await.expect("fixture run");
        let id: Uuid = row.get("id");
        let at: OffsetDateTime = row.get("finished_at");
        let page = scan_page(
            &mut tx,
            OffsetDateTime::now_utc(),
            &input(),
            Some(at - time::Duration::seconds(1)),
            Some(Uuid::nil()),
        )
        .await
        .expect("bounded page");
        let scanned = page
            .rows
            .iter()
            .find(|row| row.get::<Uuid, _>("id") == id)
            .expect("not-due key is scanned");
        assert!(!is_candidate(scanned));
        assert!(page.rows.len() <= SCAN_LIMIT);
        let mut progress = ScanProgress::default();
        assert!(progress.examine(at, id, is_candidate(scanned)));
        persist_cursor(&mut tx, &progress).await.expect("persist no-work cursor");
        let cursor: Option<Uuid> =
            sqlx::query_scalar("select cursor_run_id from retention_policy where singleton")
                .fetch_one(&mut *tx)
                .await
                .expect("cursor");
        assert_eq!(cursor, Some(id));
        tx.rollback().await.expect("discard fixture");
    }
}

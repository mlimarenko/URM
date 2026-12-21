//! `/api/templates/{name}/schedules` — cadences for a published template,
//! behind `rbac::Guard<SchedulesManage>` (`schedules.manage` in
//! `migrations/0001_init.sql`).
//!
//! A schedule is stored cadence (`every_seconds`) plus a fixed variable set for
//! one template. It carries no execution state: the worker reconciles the row
//! into a Temporal interval schedule, and the last run is derived from
//! `run.schedule_id` (`order by started_at desc, id desc limit 1`) rather than
//! cached here. The database row is the only source of truth for `enabled`.
//!
//! Creation runs the manual run's own resolution and validation
//! ([`crate::template_runs::prepare_run`]), so a schedule can only be created
//! against the current published template and only with a variable set its
//! frozen form accepts — there is one validation path, not two. It then
//! substitutes schema-declared secret variables through
//! [`crate::template_runs::reference_secret_variables`] exactly as a manual
//! run start does, so `template_schedule.variables` never carries a
//! plaintext secret either (URM-103).
//!
//! Every change writes one `audit_event` row naming the template and schedule
//! (`template.schedule.create`/`update`/`delete`, target `"{name}/{id}"`).

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, patch},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::Row as _;
use tracing::warn;
use utoipa::ToSchema;

use crate::{
    AppState,
    rbac::{Guard, SchedulesManage},
    secrets::insert_audit_event,
    template_runs::{
        RunAuthority, RunIdentity, TemplateRunsError, TemplateSelection, prepare_run,
        reference_secret_variables,
    },
};

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/templates/{name}/schedules",
            get(list_template_schedules).post(create_template_schedule),
        )
        .route(
            "/api/templates/{name}/schedules/{id}",
            patch(update_template_schedule).delete(delete_template_schedule),
        )
}

/// The product cadence floor, one minute. The database only enforces `> 0`
/// (the Temporal interval invariant); the human-meaningful bounds live here.
const MIN_CADENCE_SECONDS: i32 = 60;

/// The product cadence ceiling, one year.
const MAX_CADENCE_SECONDS: i32 = 31_536_000;

/// Every column of one schedule, with the template name, the creator's subject
/// and the latest run joined in. The lateral join is `left` — a schedule that
/// never ran still lists with a null `last_run`. The `to_char` calls render
/// timestamps as RFC 3339 text, the shape the contract fixes for these types.
const SELECT_QUERY: &str = "select s.id, t.name as template_name, s.every_seconds, \
            s.variables::text as variables, s.enabled, p.subject as created_by, \
            to_char(s.created_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as created_at, \
            to_char(s.updated_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as updated_at, \
            lr.id as last_run_id, lr.status as last_run_status, \
            to_char(lr.started_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') \
                as last_run_started_at \
     from template_schedule s \
     join template t on t.id = s.template_id \
      join principal p on p.id = s.created_by_principal_id \
     left join lateral ( \
         select r.id, r.status, r.started_at from run r \
         where r.schedule_id = s.id \
         order by r.started_at desc, r.id desc \
         limit 1 \
     ) lr on true \
     where t.name = $1 \
     order by s.created_at, s.id";

const GET_QUERY: &str = "select s.id, t.name as template_name, s.every_seconds, \
            s.variables::text as variables, s.enabled, p.subject as created_by, \
            to_char(s.created_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as created_at, \
            to_char(s.updated_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') as updated_at, \
            lr.id as last_run_id, lr.status as last_run_status, \
            to_char(lr.started_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') \
                as last_run_started_at \
     from template_schedule s \
     join template t on t.id = s.template_id \
      join principal p on p.id = s.created_by_principal_id \
     left join lateral ( \
         select r.id, r.status, r.started_at from run r \
         where r.schedule_id = s.id \
         order by r.started_at desc, r.id desc \
         limit 1 \
     ) lr on true \
     where t.name = $1 and s.id = $2";

fn default_variables() -> Value {
    Value::Object(Map::new())
}

fn default_enabled() -> bool {
    true
}

/// `POST /api/templates/{name}/schedules` request body.
///
/// `every_seconds` is documented as an integer but deserialised loosely so a
/// non-integer reaches the handler and is refused with the same `400` an
/// out-of-range value gets, instead of the extractor's generic `422`.
#[derive(Debug, Deserialize, ToSchema)]
pub(crate) struct CreateTemplateScheduleInput {
    #[schema(value_type = i32)]
    every_seconds: Value,
    #[serde(default = "default_variables")]
    #[schema(schema_with = crate::form_schema::form_values_schema)]
    variables: Value,
    /// The revision returned by run-form; reject stale input before storing secrets.
    expected_revision: i64,
    #[serde(default = "default_enabled")]
    enabled: bool,
}

/// `PATCH /api/templates/{name}/schedules/{id}` request body. `enabled` is the
/// only mutable field: changing the cadence or variables is a new schedule.
#[derive(Debug, Deserialize, ToSchema)]
pub(crate) struct UpdateTemplateScheduleInput {
    enabled: bool,
}

/// The latest run with this schedule, derived from `run.schedule_id`.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct ScheduleLastRun {
    id: String,
    status: String,
    started_at: String,
}

/// One schedule. Timestamps are RFC 3339 text; `created_by` is the creator
/// principal's subject, retained by the ownership FK; `last_run` is the latest
/// run with this schedule, null when it never ran.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct TemplateSchedule {
    id: String,
    template_name: String,
    every_seconds: i32,
    #[schema(schema_with = crate::form_schema::form_values_schema)]
    variables: Value,
    enabled: bool,
    created_by: String,
    last_run: Option<ScheduleLastRun>,
    created_at: String,
    updated_at: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct TemplateScheduleList {
    items: Vec<TemplateSchedule>,
}

/// Reads the `variables::text` column back as JSON — sqlx's typed JSON decoding
/// is not enabled on this crate, so the cast and the parse live here.
fn variables_from_row(row: &sqlx::postgres::PgRow) -> Result<Value, TemplateSchedulesError> {
    let text: String = row.get("variables");
    serde_json::from_str(&text).map_err(|error| {
        TemplateSchedulesError::Database(format!("stored variables are not JSON: {error}"))
    })
}

fn row_to_schedule(
    row: &sqlx::postgres::PgRow,
) -> Result<TemplateSchedule, TemplateSchedulesError> {
    let last_run_id: Option<sqlx::types::Uuid> = row.get("last_run_id");
    let last_run_status: Option<String> = row.get("last_run_status");
    let last_run_started_at: Option<String> = row.get("last_run_started_at");
    let last_run = match (last_run_id, last_run_status, last_run_started_at) {
        (Some(id), Some(status), Some(started_at)) => {
            Some(ScheduleLastRun { id: id.to_string(), status, started_at })
        }
        _ => None,
    };
    Ok(TemplateSchedule {
        id: row.get::<sqlx::types::Uuid, _>("id").to_string(),
        template_name: row.get("template_name"),
        every_seconds: row.get("every_seconds"),
        variables: variables_from_row(row)?,
        enabled: row.get("enabled"),
        created_by: row.get("created_by"),
        last_run,
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    })
}

/// Parses and bounds-checks the cadence. Anything that is not an integer inside
/// `MIN_CADENCE_SECONDS..=MAX_CADENCE_SECONDS` is a `400`.
fn cadence_seconds(value: &Value) -> Result<i32, TemplateSchedulesError> {
    value
        .as_i64()
        .and_then(|seconds| i32::try_from(seconds).ok())
        .filter(|seconds| (MIN_CADENCE_SECONDS..=MAX_CADENCE_SECONDS).contains(seconds))
        .ok_or_else(|| {
            TemplateSchedulesError::InvalidInput(format!(
                "every_seconds must be an integer between {MIN_CADENCE_SECONDS} and {MAX_CADENCE_SECONDS}"
            ))
        })
}

async fn template_exists(pool: &sqlx::PgPool, name: &str) -> Result<bool, TemplateSchedulesError> {
    sqlx::query_scalar("select exists(select 1 from template where name = $1)")
        .bind(name)
        .fetch_one(pool)
        .await
        .map_err(|error| TemplateSchedulesError::Database(error.to_string()))
}

async fn load_schedule(
    pool: &sqlx::PgPool,
    name: &str,
    id: sqlx::types::Uuid,
) -> Result<Option<TemplateSchedule>, TemplateSchedulesError> {
    let row = sqlx::query(GET_QUERY)
        .bind(name)
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|error| TemplateSchedulesError::Database(error.to_string()))?;
    row.as_ref().map(row_to_schedule).transpose()
}

/// `GET /api/templates/{name}/schedules` — the template's schedules, oldest
/// first. An unknown template is `404`, never an empty list: the SPA must not
/// render "no schedules" for a name that does not exist.
#[utoipa::path(
    get,
    path = "/api/templates/{name}/schedules",
    tag = "templates",
    security(("session" = [])),
    params(("name" = String, Path)),
    responses(
        (status = 200, body = TemplateScheduleList),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn list_template_schedules(
    State(state): State<AppState>,
    _guard: Guard<SchedulesManage>,
    Path(name): Path<String>,
) -> Result<Json<TemplateScheduleList>, TemplateSchedulesError> {
    if !template_exists(&state.pool, &name).await? {
        return Err(TemplateSchedulesError::TemplateNotFound);
    }

    let rows = sqlx::query(SELECT_QUERY)
        .bind(&name)
        .fetch_all(&state.pool)
        .await
        .map_err(|error| TemplateSchedulesError::Database(error.to_string()))?;

    let mut items = Vec::with_capacity(rows.len());
    for row in &rows {
        items.push(row_to_schedule(row)?);
    }
    Ok(Json(TemplateScheduleList { items }))
}

/// `POST /api/templates/{name}/schedules` — creates one schedule. The cadence
/// is bounded and the variables are validated exactly as a manual run validates
/// them ([`prepare_run`]), so a schedule can only be created for a template
/// with a published version that accepts this variable set. The insert and its
/// audit row commit together.
#[utoipa::path(
    post,
    path = "/api/templates/{name}/schedules",
    tag = "templates",
    security(("session" = [])),
    params(("name" = String, Path)),
    request_body = CreateTemplateScheduleInput,
    responses(
        (status = 201, body = TemplateSchedule),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 413, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 415, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 422, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 409, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn create_template_schedule(
    State(state): State<AppState>,
    guard: Guard<SchedulesManage>,
    Path(name): Path<String>,
    Json(input): Json<CreateTemplateScheduleInput>,
) -> Result<(StatusCode, Json<TemplateSchedule>), TemplateSchedulesError> {
    let every_seconds = cadence_seconds(&input.every_seconds)?;
    // The substituted map — not `input.variables` — is what gets stored: a
    // secret-feeding variable in the schedule's fixed set must never sit in
    // `template_schedule.variables` as plaintext either (URM-103), and a
    // caller-supplied `secret://…` value is refused here for the same reason
    // a manual run start refuses it: only `reference_secret_variables` may
    // mint a transport reference. A fired schedule's stored variables are
    // therefore already references by the time
    // `request_scheduled_template_run` uses `prepare_stored_run` against them —
    // that fire path enqueues them unchanged and never calls
    // `reference_secret_variables` again, which is what keeps idempotent
    // re-planning correct.
    let mut tx = state
        .pool
        .begin()
        .await
        .map_err(|error| TemplateSchedulesError::Database(error.to_string()))?;
    let prepared = prepare_run(
        &state.pool,
        &mut tx,
        RunAuthority { context: state.auth.authorization_context(), actor_id: guard.principal_id },
        TemplateSelection { name: &name, id: None, expected_revision: input.expected_revision },
        &input.variables,
    )
    .await?;
    crate::access::process::require_process_authority(
        &mut tx,
        state.auth.authorization_context(),
        guard.principal_id,
        &prepared.body,
    )
    .await
    .map_err(TemplateRunsError::from_access_authority)?;
    let variables = reference_secret_variables(
        &state.pool,
        &mut tx,
        &state.keyring,
        RunIdentity { body: &prepared.body, manifest: &prepared.manifest },
        prepared.variables,
        None,
    )
    .await?;

    let variables_text = serde_json::to_string(&Value::Object(variables))
        .map_err(|error| TemplateSchedulesError::Database(error.to_string()))?;

    let id: sqlx::types::Uuid = sqlx::query(
        "insert into template_schedule \
          (template_id, every_seconds, variables, enabled, created_by_principal_id, template_revision) \
          values ($1, $2, $3::jsonb, $4, $5, $6) returning id",
    )
    .bind(prepared.template_id)
    .bind(every_seconds)
    .bind(&variables_text)
    .bind(input.enabled)
    .bind(guard.principal_id)
    .bind(prepared.revision)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| TemplateSchedulesError::Database(error.to_string()))?
    .get("id");

    insert_audit_event(
        &mut tx,
        guard.principal_id,
        "template.schedule.create",
        &format!("{name}/{id}"),
    )
    .await
    .map_err(|error| TemplateSchedulesError::Database(error.to_string()))?;
    crate::wakeups::notify_dispatch(&mut tx, crate::wakeups::TOPIC_TEMPLATE_SCHEDULES)
        .await
        .map_err(|error| TemplateSchedulesError::Database(error.to_string()))?;
    tx.commit().await.map_err(|error| TemplateSchedulesError::Database(error.to_string()))?;
    state.wakeups.publish_dispatch(crate::wakeups::TOPIC_TEMPLATE_SCHEDULES);

    let schedule = load_schedule(&state.pool, &name, id)
        .await?
        .ok_or(TemplateSchedulesError::TemplateNotFound)?;
    Ok((StatusCode::CREATED, Json(schedule)))
}

/// `PATCH /api/templates/{name}/schedules/{id}` — enables or disables one
/// schedule. A schedule that does not belong to `name` (or does not exist) is a
/// `404`. The update and its audit row commit together.
#[utoipa::path(
    patch,
    path = "/api/templates/{name}/schedules/{id}",
    tag = "templates",
    security(("session" = [])),
    params(("name" = String, Path), ("id" = String, Path)),
    request_body = UpdateTemplateScheduleInput,
    responses(
        (status = 200, body = TemplateSchedule),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 413, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 415, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 422, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn update_template_schedule(
    State(state): State<AppState>,
    guard: Guard<SchedulesManage>,
    Path((name, id)): Path<(String, String)>,
    Json(input): Json<UpdateTemplateScheduleInput>,
) -> Result<Json<TemplateSchedule>, TemplateSchedulesError> {
    let schedule_id: sqlx::types::Uuid =
        id.parse().map_err(|_| TemplateSchedulesError::ScheduleNotFound)?;

    let mut tx = state
        .pool
        .begin()
        .await
        .map_err(|error| TemplateSchedulesError::Database(error.to_string()))?;

    if input.enabled {
        let body: Value = sqlx::query_scalar(
            "select t.body from template_schedule s join template t on t.id=s.template_id \
             where s.id=$1 and t.name=$2 and t.published and t.revision=s.template_revision \
             for share of t for update of s",
        )
        .bind(schedule_id)
        .bind(&name)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| TemplateSchedulesError::Database(error.to_string()))?
        .ok_or(TemplateSchedulesError::ScheduleNotFound)?;
        crate::access::process::require_process_authority(
            &mut tx,
            state.auth.authorization_context(),
            guard.principal_id,
            &body,
        )
        .await
        .map_err(TemplateRunsError::from_access_authority)?;
    }
    let updated = sqlx::query(
        "update template_schedule set enabled = $3, updated_at = now() \
         where id = $1 and template_id = (select id from template where name = $2) \
         returning id",
    )
    .bind(schedule_id)
    .bind(&name)
    .bind(input.enabled)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| TemplateSchedulesError::Database(error.to_string()))?;
    if updated.is_none() {
        tx.rollback().await.map_err(|error| TemplateSchedulesError::Database(error.to_string()))?;
        return Err(TemplateSchedulesError::ScheduleNotFound);
    }

    insert_audit_event(
        &mut tx,
        guard.principal_id,
        "template.schedule.update",
        &format!("{name}/{schedule_id}"),
    )
    .await
    .map_err(|error| TemplateSchedulesError::Database(error.to_string()))?;
    crate::wakeups::notify_dispatch(&mut tx, crate::wakeups::TOPIC_TEMPLATE_SCHEDULES)
        .await
        .map_err(|error| TemplateSchedulesError::Database(error.to_string()))?;
    tx.commit().await.map_err(|error| TemplateSchedulesError::Database(error.to_string()))?;
    state.wakeups.publish_dispatch(crate::wakeups::TOPIC_TEMPLATE_SCHEDULES);

    let schedule = load_schedule(&state.pool, &name, schedule_id)
        .await?
        .ok_or(TemplateSchedulesError::ScheduleNotFound)?;
    Ok(Json(schedule))
}

/// `DELETE /api/templates/{name}/schedules/{id}` — removes one schedule. A
/// schedule that does not belong to `name` (or does not exist) is a `404`. The
/// delete and its audit row commit together; run history keeps its
/// `run.schedule_id` (no foreign key).
#[utoipa::path(
    delete,
    path = "/api/templates/{name}/schedules/{id}",
    tag = "templates",
    security(("session" = [])),
    params(("name" = String, Path), ("id" = String, Path)),
    responses(
        (status = 204, description = "Schedule deleted"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn delete_template_schedule(
    State(state): State<AppState>,
    guard: Guard<SchedulesManage>,
    Path((name, id)): Path<(String, String)>,
) -> Result<StatusCode, TemplateSchedulesError> {
    let schedule_id: sqlx::types::Uuid =
        id.parse().map_err(|_| TemplateSchedulesError::ScheduleNotFound)?;

    let mut tx = state
        .pool
        .begin()
        .await
        .map_err(|error| TemplateSchedulesError::Database(error.to_string()))?;

    let result = sqlx::query(
        "delete from template_schedule \
         where id = $1 and template_id = (select id from template where name = $2)",
    )
    .bind(schedule_id)
    .bind(&name)
    .execute(&mut *tx)
    .await
    .map_err(|error| TemplateSchedulesError::Database(error.to_string()))?;
    if result.rows_affected() == 0 {
        tx.rollback().await.map_err(|error| TemplateSchedulesError::Database(error.to_string()))?;
        return Err(TemplateSchedulesError::ScheduleNotFound);
    }

    insert_audit_event(
        &mut tx,
        guard.principal_id,
        "template.schedule.delete",
        &format!("{name}/{schedule_id}"),
    )
    .await
    .map_err(|error| TemplateSchedulesError::Database(error.to_string()))?;
    crate::wakeups::notify_dispatch(&mut tx, crate::wakeups::TOPIC_TEMPLATE_SCHEDULES)
        .await
        .map_err(|error| TemplateSchedulesError::Database(error.to_string()))?;
    tx.commit().await.map_err(|error| TemplateSchedulesError::Database(error.to_string()))?;
    state.wakeups.publish_dispatch(crate::wakeups::TOPIC_TEMPLATE_SCHEDULES);

    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug)]
pub(crate) enum TemplateSchedulesError {
    Forbidden,
    ResourceContext(StatusCode),
    InvalidInput(String),
    TemplateNotFound,
    ScheduleNotFound,
    NotPublished,
    RevisionMismatch,
    FireKeyConflict,
    /// The stored frozen execution identity failed validation.
    UnknownPublication,
    Database(String),
}

/// Folds the shared run resolution/validation into this module's vocabulary so
/// `prepare_run`'s client-facing mapping stays in one place.
impl From<TemplateRunsError> for TemplateSchedulesError {
    fn from(error: TemplateRunsError) -> Self {
        match error {
            TemplateRunsError::Forbidden => Self::Forbidden,
            TemplateRunsError::ResourceContext(status) => Self::ResourceContext(status),
            TemplateRunsError::ManagedGroupUnavailable { field, detail } => {
                Self::InvalidInput(format!("field '{field}' {detail}"))
            }
            TemplateRunsError::InvalidInput(detail) => Self::InvalidInput(detail),
            TemplateRunsError::NotFound => Self::TemplateNotFound,
            TemplateRunsError::NotPublished => Self::NotPublished,
            TemplateRunsError::RevisionMismatch => Self::RevisionMismatch,
            TemplateRunsError::FireKeyConflict => Self::FireKeyConflict,
            TemplateRunsError::UnknownPublication => Self::UnknownPublication,
            TemplateRunsError::Database(detail) => Self::Database(detail),
        }
    }
}

impl IntoResponse for TemplateSchedulesError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = match self {
            Self::ResourceContext(status) => {
                return TemplateRunsError::ResourceContext(status).into_response();
            }
            Self::Forbidden => (
                StatusCode::FORBIDDEN,
                "process access actions require runs.start and access.manage".to_owned(),
            ),
            Self::InvalidInput(detail) => (StatusCode::BAD_REQUEST, detail),
            Self::TemplateNotFound => {
                (StatusCode::NOT_FOUND, "no template with this name".to_owned())
            }
            Self::ScheduleNotFound => {
                (StatusCode::NOT_FOUND, "no template schedule with this id".to_owned())
            }
            Self::NotPublished => (StatusCode::CONFLICT, "template is not published".to_owned()),
            Self::RevisionMismatch => {
                (StatusCode::CONFLICT, "process changed; reload the launch form".to_owned())
            }
            Self::FireKeyConflict => {
                (StatusCode::CONFLICT, "fire_key already belongs to another schedule".to_owned())
            }
            Self::UnknownPublication => (
                StatusCode::CONFLICT,
                "некорректные данные публикации; опубликуйте процесс снова".to_owned(),
            ),
            Self::Database(detail) => {
                warn!(%detail, "template schedules database operation failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_owned())
            }
        };
        (status, message).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::{TemplateRunsError, TemplateSchedulesError};
    use axum::{body::to_bytes, http::StatusCode, response::IntoResponse as _};

    #[tokio::test]
    async fn resource_context_schedule_error_preserves_owner_response() {
        for status in [StatusCode::FORBIDDEN, StatusCode::NOT_FOUND, StatusCode::CONFLICT] {
            let expected = TemplateRunsError::ResourceContext(status).into_response();
            let actual = TemplateSchedulesError::from(TemplateRunsError::ResourceContext(status))
                .into_response();
            assert_eq!(actual.status(), status);
            assert_eq!(actual.status(), expected.status());
            assert_eq!(actual.headers(), expected.headers());
            assert_eq!(
                to_bytes(actual.into_body(), 1024).await.expect("schedule response"),
                to_bytes(expected.into_body(), 1024).await.expect("resource-context response")
            );
        }
    }
}

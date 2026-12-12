//! `/api/reports` — control plane reports, behind `rbac::Guard<AuditRead>`.
//!
//! F-02 «мёртвые учётки»: active/enabled directory accounts that either have
//! not logged in for `days` days, or have never logged in at all. Sign-in time
//! is the account's own `last_login_at` attribute: the portal principal is a
//! different identity, so it never substitutes a directory sign-in.
//!
//! `/api/reports/access-grants` observes the grant policy, not send-state, and
//! exposes three mutually exclusive states: `approaching` (live and inside any
//! configured positive before-expiry stage), `overdue` (live past expiry) and `expired_revoked` (the lifecycle
//! revoked the window, retained as audit evidence). Manual or unknown revokes
//! and live grants outside their window are excluded.

use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::get,
};
use serde::{Deserialize, Serialize};
use sqlx::{Arguments as _, Postgres, QueryBuilder, Row as _, postgres::PgArguments};
use tracing::warn;
use utoipa::{IntoParams, ToSchema};

use crate::{
    AppState,
    audit::uuid_col,
    rbac::{AuditRead, Guard},
    table_filters::{Field, Filters, Kind},
};

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/reports/dead-accounts", get(list_dead_accounts))
        .route("/api/reports/access-grants", get(list_access_grant_report))
}

const DEFAULT_DAYS_INACTIVE: u32 = 90;
const MAX_PAGE_SIZE: i64 = 100;
const DEFAULT_PAGE_SIZE: i64 = 50;
const MAX_OFFSET: i64 = 10_000;

fn default_days_inactive() -> u32 {
    DEFAULT_DAYS_INACTIVE
}

fn default_never_logged_in() -> bool {
    true
}

#[derive(Debug, Deserialize, IntoParams)]
pub(crate) struct DeadAccountsQuery {
    /// Minimum days since last login to be considered inactive. Defaults to 90.
    #[serde(default = "default_days_inactive")]
    pub(crate) days: u32,
    /// Whether to include accounts that have never logged in. Defaults to true.
    #[serde(default = "default_never_logged_in")]
    pub(crate) never_logged_in: bool,
    /// Optional filter by connected source ID.
    #[serde(default)]
    pub(crate) source_id: Option<String>,
    /// Limit number of items returned (default 50, max 100).
    #[serde(default)]
    pub(crate) limit: Option<i64>,
    /// Pagination offset.
    #[serde(default)]
    pub(crate) offset: Option<i64>,
    /// JSON column filters for the report table.
    #[serde(default)]
    pub(crate) filters: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct DeadAccountItem {
    pub(crate) account_id: String,
    pub(crate) source_id: String,
    pub(crate) source_name: String,
    pub(crate) external_id: String,
    #[schema(required = true)]
    pub(crate) locator_dn: Option<String>,
    #[schema(required = true)]
    pub(crate) login: Option<String>,
    pub(crate) display_name: Option<String>,
    pub(crate) person_id: Option<String>,
    pub(crate) person_name: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    #[schema(value_type = Option<String>)]
    pub(crate) last_login_at: Option<time::OffsetDateTime>,
    pub(crate) days_inactive: Option<i64>,
    pub(crate) never_logged_in: bool,
    /// Canonical directory metrics from `account.attributes`. Each value is
    /// reported only when the source provided it and it parses; otherwise it is
    /// `null`, never a guess and never a portal substitute.
    #[serde(with = "time::serde::rfc3339::option")]
    #[schema(value_type = Option<String>)]
    pub(crate) password_changed_at: Option<time::OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    #[schema(value_type = Option<String>)]
    pub(crate) account_expires_at: Option<time::OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    #[schema(value_type = Option<String>)]
    pub(crate) locked_at: Option<time::OffsetDateTime>,
    pub(crate) bad_password_count: Option<i64>,
    pub(crate) password_must_change: Option<bool>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct DeadAccountList {
    pub(crate) items: Vec<DeadAccountItem>,
    pub(crate) total: i64,
}

// The report's SQL lives in `.sql` files next to this module and is embedded
// with `include_str!`. That keeps one source of truth: the harness contract
// e2e (`apps/worker/tests/contract/test_dead_accounts_contract.py`) loads the
// same files to classify real Samba AD / OpenLDAP accounts, so the endpoint
// and its e2e proof cannot drift apart.
const COUNT_QUERY: &str = include_str!("reports/dead_accounts_count.sql");
const LIST_QUERY: &str = include_str!("reports/dead_accounts_list.sql");

const DEAD_ACCOUNT_FIELDS: &[Field] = &[
    Field {
        name: "account",
        expression: "concat_ws(' ', classified.attributes->>'display_name', \
            coalesce(classified.attributes->>'login', classified.external_id), source.name)",
        kind: Kind::Text,
    },
    Field {
        name: "lastLogin",
        expression: "(classified.last_login_at at time zone 'UTC')::date",
        kind: Kind::Date,
    },
    Field {
        name: "state",
        expression: "array_remove(array[\
            case when classified.password_must_change then 'password_must_change' end, \
            case when classified.person_id is null then 'unlinked' end], null)",
        kind: Kind::Set(&["password_must_change", "unlinked"]),
    },
];

fn dead_accounts_query(
    sql: &'static str,
    arguments: PgArguments,
    filters: &Filters,
) -> QueryBuilder<Postgres> {
    let (before, after) =
        sql.split_once("-- column filters").expect("report query has its column predicate slot");
    let mut builder = QueryBuilder::with_arguments(before, arguments);
    filters.push(&mut builder);
    builder.push(after);
    builder
}

// The access-grant report's SQL is embedded the same way. The module doc above
// pins the three-state policy, and the two files share the
// `classified`/`snapshot` shape so count and list cannot disagree.
const ACCESS_GRANT_REPORT_COUNT_QUERY: &str = include_str!("reports/access_grant_report_count.sql");
const ACCESS_GRANT_REPORT_LIST_QUERY: &str = include_str!("reports/access_grant_report_list.sql");

#[utoipa::path(
    get,
    path = "/api/reports/dead-accounts",
    tag = "audit",
    security(("session" = [])),
    params(
        ("days" = Option<u32>, Query, description = "Minimum inactive days (default 90)"),
        ("never_logged_in" = Option<bool>, Query, description = "Include accounts with no login record (default true)"),
        ("source_id" = Option<String>, Query, description = "Filter by source UUID"),
        ("filters" = Option<String>, Query, description = "JSON column filters: account text, lastLogin date range, state selections; at most 8192 bytes"),
        ("limit" = Option<i64>, Query, minimum = 1, maximum = 100, description = "Defaults to 50; clamped to 1..=100"),
        ("offset" = Option<i64>, Query, minimum = 0, maximum = 10000, description = "Pagination offset"),
    ),
    responses(
        (status = 200, body = DeadAccountList),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn list_dead_accounts(
    State(state): State<AppState>,
    _guard: Guard<AuditRead>,
    Query(query): Query<DeadAccountsQuery>,
) -> Result<Json<DeadAccountList>, ReportsError> {
    let limit = query.limit.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE);
    let offset = query.offset.unwrap_or(0).max(0);
    if offset > MAX_OFFSET {
        return Err(ReportsError::InvalidInput(format!("offset must be at most {MAX_OFFSET}")));
    }

    let source_uuid: Option<sqlx::types::Uuid> = match query.source_id.as_deref() {
        None => None,
        Some(raw) => Some(raw.parse().map_err(|_| {
            ReportsError::InvalidInput("source_id must be a valid UUID".to_owned())
        })?),
    };

    let days_int = i32::try_from(query.days).unwrap_or(i32::MAX);
    let filters = Filters::parse(query.filters.as_deref(), DEAD_ACCOUNT_FIELDS)
        .map_err(ReportsError::InvalidInput)?;
    let mut arguments = PgArguments::default();
    arguments.add(source_uuid).map_err(|error| ReportsError::Database(error.to_string()))?;
    arguments
        .add(query.never_logged_in)
        .map_err(|error| ReportsError::Database(error.to_string()))?;
    arguments.add(days_int).map_err(|error| ReportsError::Database(error.to_string()))?;
    let mut count = dead_accounts_query(COUNT_QUERY, arguments.clone(), &filters);
    arguments.add(limit).map_err(|error| ReportsError::Database(error.to_string()))?;
    arguments.add(offset).map_err(|error| ReportsError::Database(error.to_string()))?;
    let mut page = dead_accounts_query(LIST_QUERY, arguments, &filters);

    let mut tx =
        state.pool.begin().await.map_err(|error| ReportsError::Database(error.to_string()))?;
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *tx)
        .await
        .map_err(|error| ReportsError::Database(error.to_string()))?;

    let total: i64 = count
        .build_query_scalar()
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| ReportsError::Database(error.to_string()))?;

    let rows = page
        .build()
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| ReportsError::Database(error.to_string()))?;

    tx.commit().await.map_err(|error| ReportsError::Database(error.to_string()))?;

    let now = time::OffsetDateTime::now_utc();
    let items = rows
        .iter()
        .map(|row| {
            let last_login_at: Option<time::OffsetDateTime> = row.get("last_login_at");
            let (days_inactive, never_logged_in) = match last_login_at {
                Some(last_login) => {
                    let diff = (now - last_login).whole_days();
                    (Some(diff), false)
                }
                None => (None, true),
            };
            DeadAccountItem {
                account_id: uuid_col(row, "account_id"),
                source_id: uuid_col(row, "source_id"),
                source_name: row.get("source_name"),
                external_id: row.get("external_id"),
                locator_dn: row.get("locator_dn"),
                login: row.get("login"),
                display_name: row.get("display_name"),
                person_id: row
                    .try_get::<sqlx::types::Uuid, _>("person_id")
                    .ok()
                    .map(|u| u.to_string()),
                person_name: row.get("person_name"),
                last_login_at,
                days_inactive,
                never_logged_in,
                password_changed_at: row.get("password_changed_at"),
                account_expires_at: row.get("account_expires_at"),
                locked_at: row.get("locked_at"),
                bad_password_count: row.get("bad_password_count"),
                password_must_change: row.get("password_must_change"),
            }
        })
        .collect();

    Ok(Json(DeadAccountList { items, total }))
}

/// The three states the report exposes. Manual revokes and live grants outside
/// their notify window are deliberately not states: the report observes policy,
/// not send-state, and excludes both.
const ACCESS_GRANT_REPORT_STATES: [&str; 3] = ["approaching", "overdue", "expired_revoked"];

#[derive(Debug, Deserialize, IntoParams)]
pub(crate) struct AccessGrantReportQuery {
    /// Optional filter by grant state: `approaching`, `overdue` or `expired_revoked`.
    #[serde(default)]
    pub(crate) state: Option<String>,
    /// Optional filter by connected source ID.
    #[serde(default)]
    pub(crate) source_id: Option<String>,
    /// Limit number of items returned (default 50, max 100).
    #[serde(default)]
    pub(crate) limit: Option<i64>,
    /// Pagination offset.
    #[serde(default)]
    pub(crate) offset: Option<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct AccessGrantReportItem {
    pub(crate) id: String,
    pub(crate) person_id: String,
    pub(crate) person_name: String,
    pub(crate) account_id: String,
    pub(crate) account_external_id: String,
    #[schema(required = true)]
    pub(crate) account_locator_dn: Option<String>,
    #[schema(required = true)]
    pub(crate) login: Option<String>,
    pub(crate) source_id: String,
    pub(crate) source_name: String,
    pub(crate) group_id: String,
    pub(crate) group_external_id: String,
    #[schema(required = true)]
    pub(crate) group_locator_dn: Option<String>,
    pub(crate) state: String,
    #[serde(with = "time::serde::rfc3339")]
    pub(crate) granted_at: time::OffsetDateTime,
    /// `null` for an indefinite grant. The report classifies by window, so an
    /// indefinite grant is excluded from every state and never appears here;
    /// the nullability keeps the response honest about the schema.
    #[schema(required = true)]
    #[serde(with = "time::serde::rfc3339::option")]
    pub(crate) expires_at: Option<time::OffsetDateTime>,
    /// Historical grants may not have a notice window; no policy is inferred.
    #[schema(value_type = Option<crate::access::notices::GrantNoticePolicy>, required = true)]
    pub(crate) notice_policy: Option<sqlx::types::Json<crate::access::notices::GrantNoticePolicy>>,
    #[schema(required = true)]
    #[serde(with = "time::serde::rfc3339::option")]
    pub(crate) revoked_at: Option<time::OffsetDateTime>,
    #[schema(required = true)]
    pub(crate) revoke_reason: Option<String>,
    pub(crate) apply_state: String,
    #[schema(required = true)]
    #[serde(with = "time::serde::rfc3339::option")]
    pub(crate) applied_at: Option<time::OffsetDateTime>,
    #[schema(required = true)]
    pub(crate) apply_error: Option<String>,
    #[schema(required = true)]
    #[serde(with = "time::serde::rfc3339::option")]
    pub(crate) membership_removed_at: Option<time::OffsetDateTime>,
    #[schema(required = true)]
    pub(crate) remove_error: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct AccessGrantReportList {
    pub(crate) items: Vec<AccessGrantReportItem>,
    pub(crate) total: i64,
}

#[utoipa::path(
    get,
    path = "/api/reports/access-grants",
    tag = "reports",
    security(("session" = [])),
    params(
        ("state" = Option<String>, Query, description = "Filter by state: approaching, overdue or expired_revoked"),
        ("source_id" = Option<String>, Query, description = "Filter by source UUID"),
        ("limit" = Option<i64>, Query, minimum = 1, maximum = 100, description = "Defaults to 50; clamped to 1..=100"),
        ("offset" = Option<i64>, Query, minimum = 0, maximum = 10000, description = "Pagination offset"),
    ),
    responses(
        (status = 200, body = AccessGrantReportList),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn list_access_grant_report(
    State(state): State<AppState>,
    _guard: Guard<AuditRead>,
    Query(query): Query<AccessGrantReportQuery>,
) -> Result<Json<AccessGrantReportList>, ReportsError> {
    let limit = query.limit.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE);
    let offset = query.offset.unwrap_or(0).max(0);
    if offset > MAX_OFFSET {
        return Err(ReportsError::InvalidInput(format!("offset must be at most {MAX_OFFSET}")));
    }

    let source_uuid: Option<sqlx::types::Uuid> = match query.source_id.as_deref() {
        None => None,
        Some(raw) => Some(raw.parse().map_err(|_| {
            ReportsError::InvalidInput("source_id must be a valid UUID".to_owned())
        })?),
    };

    if let Some(state_filter) = query.state.as_deref()
        && !ACCESS_GRANT_REPORT_STATES.contains(&state_filter)
    {
        return Err(ReportsError::InvalidInput(
            "state must be one of approaching, overdue, expired_revoked".to_owned(),
        ));
    }

    let mut tx =
        state.pool.begin().await.map_err(|error| ReportsError::Database(error.to_string()))?;
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *tx)
        .await
        .map_err(|error| ReportsError::Database(error.to_string()))?;

    let total: i64 = sqlx::query_scalar(ACCESS_GRANT_REPORT_COUNT_QUERY)
        .bind(source_uuid)
        .bind(query.state.as_deref())
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| ReportsError::Database(error.to_string()))?;

    let rows = sqlx::query(ACCESS_GRANT_REPORT_LIST_QUERY)
        .bind(source_uuid)
        .bind(query.state.as_deref())
        .bind(limit)
        .bind(offset)
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| ReportsError::Database(error.to_string()))?;

    tx.commit().await.map_err(|error| ReportsError::Database(error.to_string()))?;

    let items = rows
        .iter()
        .map(|row| AccessGrantReportItem {
            id: uuid_col(row, "id"),
            person_id: uuid_col(row, "person_id"),
            person_name: row.get("person_name"),
            account_id: uuid_col(row, "account_id"),
            account_external_id: row.get("account_external_id"),
            account_locator_dn: row.get("account_locator_dn"),
            login: row.get("login"),
            source_id: uuid_col(row, "source_id"),
            source_name: row.get("source_name"),
            group_id: uuid_col(row, "group_id"),
            group_external_id: row.get("group_external_id"),
            group_locator_dn: row.get("group_locator_dn"),
            state: row.get("state"),
            granted_at: row.get("granted_at"),
            expires_at: row.get("expires_at"),
            notice_policy: row.get("notice_policy"),
            revoked_at: row.get("revoked_at"),
            revoke_reason: row.get("revoke_reason"),
            apply_state: row.get("apply_state"),
            applied_at: row.get("applied_at"),
            apply_error: row.get("apply_error"),
            membership_removed_at: row.get("membership_removed_at"),
            remove_error: row.get("remove_error"),
        })
        .collect();

    Ok(Json(AccessGrantReportList { items, total }))
}

#[derive(Debug)]
pub(crate) enum ReportsError {
    InvalidInput(String),
    Database(String),
}

impl IntoResponse for ReportsError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = match self {
            Self::InvalidInput(detail) => (StatusCode::BAD_REQUEST, detail),
            Self::Database(detail) => {
                warn!(%detail, "reports database operation failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_owned())
            }
        };
        (status, message).into_response()
    }
}

//! `/api/people/{id}/grants` — access grants recorded on a person, behind
//! `rbac::Guard<AccessRead>` (`access.read`). Mutations belong to proved process
//! actions in the transaction-bound access domain, not public grant commands.
//!
//! A grant names one `account` of the person and one `directory_group` of
//! that account's source; it is a record URM holds, never a write back to the
//! directory or any external system. This module serves inventory and current eligibility;
//! [`mutations`] owns grant and audit transactions for proved process actions.
//! `person`/`account`/`directory_group` stay `internal::sync_people`'s.
//!
//! A grant is time-limited when it carries `expires_at`, and indefinite when
//! it does not (`migrations/0001_init.sql`); an indefinite
//! grant never expires and lasts until it is revoked. `state` is derived
//! server-side as a pure function of `expires_at`, `revoked_at` and the
//! current time, so every consumer reads one interpretation. List order is
//! `granted_at desc, id desc` — stable across pages even when two grants share
//! a timestamp. Ids are serialized as `String` and times as RFC 3339, the
//! workspace conventions `people.rs` documents (`uuid`/`time` carry no
//! `serde-human-readable` feature).

pub(crate) mod cancellation;
pub(crate) mod eligibility;
pub(crate) mod inventory;
pub(crate) mod mutations;
pub(crate) mod notices;
pub(crate) mod process;
pub(crate) mod retirement;

use notices::GrantNoticePolicy;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use sqlx::{Row as _, postgres::PgRow};
use time::OffsetDateTime;
use tracing::warn;
use utoipa::ToSchema;

use crate::{
    AppState,
    rbac::{AccessRead, Guard},
};

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/access", get(inventory::list_access_inventory))
        .route("/api/access/eligibility", post(eligibility::check))
        .route("/api/people/{id}/grants", get(list_access_grants))
        .route("/api/people/{id}/grants/{grant_id}/notices", get(notices::list_grant_notices))
}

/// Hard upper bound on `limit`, applied regardless of what the caller
/// requests — the "никаких полных выгрузок в SPA" discipline `people.rs`
/// documents.
const MAX_PAGE_SIZE: i64 = 100;
const DEFAULT_PAGE_SIZE: i64 = 50;
/// Upper bound on `offset`. Rejected with 400 rather than clamped, the same
/// honesty `people.rs` documents for its own cap.
const MAX_OFFSET: i64 = 10_000;

// Literal query text follows sqlx 0.9's `SqlSafeStr` requirement. One
// `row_to_item` projects inventory records; command receipts are separate
// immutable execution evidence, not copies of later live inventory.
const COUNT_QUERY: &str = "select count(*) from access_grant where access_grant.person_id = $1";

// `left join principal` — never `join` — so a grant whose granting principal
// was deleted (`on delete set null`) still lists with `granted_by: null`.
// Registry references are retained by restrictive foreign keys, so
// these inner joins cannot silently drop a grant whose target was deleted.
const LIST_QUERY: &str = "select access_grant.id, access_grant.person_id, access_grant.account_id, \
         account.source_id, source.name as source_name, access_grant.group_id, \
         nullif(account.attributes->>'login', '') as account_login, \
         coalesce(nullif(directory_group.attributes->>'name', ''), \
                  nullif(directory_group.attributes->>'display_name', ''), \
                  nullif(directory_group.attributes->>'cn', '')) as group_name, \
         account.locator_dn as account_locator_dn, \
         directory_group.external_id as group_external_id, directory_group.locator_dn as group_locator_dn, \
         access_grant.granted_at, \
         access_grant.expires_at, access_grant.revoked_at, \
         (select policy from grant_notice_window where grant_id = access_grant.id and current) as notice_policy, \
         access_grant.apply_state, access_grant.applied_at, access_grant.apply_error, \
         access_grant.revoke_reason, access_grant.membership_removed_at, \
          access_grant.remove_error, access_grant.ownership, \
          (access_grant.write_operation_id is not null and access_grant.write_finished_at is null) as write_in_flight, \
          source.config as source_config, \
         principal.id as granted_by_id, \
         principal.subject as granted_by_subject, principal.display_name as granted_by_display_name \
     from access_grant \
     join account on account.id = access_grant.account_id \
     join source on source.id = account.source_id \
     join directory_group on directory_group.id = access_grant.group_id \
     left join principal on principal.id = access_grant.granted_by_principal_id \
     where access_grant.person_id = $1 \
     order by access_grant.granted_at desc, access_grant.id desc \
     limit $2 offset $3";

/// The granting principal, joined from `access_grant.granted_by_principal_id`
/// — the same "actor" shape `audit.rs` exposes.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct GrantedBy {
    id: String,
    subject: String,
    display_name: String,
}

/// One grant as the SPA reads it. `state` is derived, never stored: a grant
/// is `revoked` once revoked, otherwise `expired` once its window has passed,
/// otherwise `active`; an indefinite grant has no window and stays `active`
/// until revoked. `expires_at` is `null` for an indefinite grant, and
/// `granted_by` and the other nullable times are always present on the wire
/// (`null` when there is none) — the "required but nullable" shape
/// `people::AccountDetail` uses.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct AccessGrantItem {
    id: String,
    person_id: String,
    account_id: String,
    source_id: String,
    source_name: String,
    group_id: String,
    group_external_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    group_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    account_login: Option<String>,
    #[schema(required = true)]
    account_locator_dn: Option<String>,
    #[schema(required = true)]
    group_locator_dn: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    granted_at: OffsetDateTime,
    #[schema(required = true)]
    #[serde(with = "time::serde::rfc3339::option")]
    expires_at: Option<OffsetDateTime>,
    #[schema(required = true)]
    #[serde(with = "time::serde::rfc3339::option")]
    revoked_at: Option<OffsetDateTime>,
    /// Historical grants can predate notice windows; no policy is inferred.
    #[schema(value_type = Option<GrantNoticePolicy>, required = true)]
    notice_policy: Option<sqlx::types::Json<GrantNoticePolicy>>,
    /// What URM did or owes in the directory: `pending` when the source allows
    /// writes and the membership still has to be added, `applied` once it has
    /// been, `recorded` when the source does not allow writes and the grant
    /// only exists here, `failed` when the write was attempted and failed.
    apply_state: String,
    #[schema(required = true)]
    #[serde(with = "time::serde::rfc3339::option")]
    applied_at: Option<OffsetDateTime>,
    #[schema(required = true)]
    apply_error: Option<String>,
    /// `manual` for an operator's revocation, `expired` when the lifecycle
    /// closed the window; `null` while the grant is live.
    #[schema(required = true)]
    revoke_reason: Option<String>,
    #[schema(required = true)]
    #[serde(with = "time::serde::rfc3339::option")]
    membership_removed_at: Option<OffsetDateTime>,
    #[schema(required = true)]
    remove_error: Option<String>,
    /// Who owns the membership revocation may remove: `urm` (URM's directory
    /// write created it), `adopted` (an operator explicitly adopted an observed
    /// membership), or `unknown` (no proven ownership; revocation never removes
    /// it). Always present on the wire.
    ownership: String,
    /// A claimed external operation has no confirmed successful result. No automatic retry is safe.
    write_in_flight: bool,
    /// Whether the source's config lets URM write back to the directory, read
    /// with a text comparison so a malformed value can never error the read.
    source_allows_writes: bool,
    state: String,
    #[schema(required = true)]
    granted_by: Option<GrantedBy>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct AccessGrantList {
    items: Vec<AccessGrantItem>,
    /// Counts every grant of the person, ignoring `limit`/`offset`.
    total: i64,
    limit: i64,
    offset: i64,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ListAccessGrantsQuery {
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    offset: Option<i64>,
}

/// The only interpretation of a grant's state, shared by every read. An
/// indefinite grant (`expires_at` is `None`) never expires: without a
/// revocation it stays `active`.
fn grant_state(
    expires_at: Option<OffsetDateTime>,
    revoked_at: Option<OffsetDateTime>,
    now: OffsetDateTime,
) -> &'static str {
    if revoked_at.is_some() {
        "revoked"
    } else if expires_at.is_some_and(|expiry| expiry <= now) {
        "expired"
    } else {
        "active"
    }
}

fn uuid_col(row: &PgRow, name: &str) -> String {
    row.get::<sqlx::types::Uuid, _>(name).to_string()
}

fn parse_uuid(value: &str, field: &str) -> Result<sqlx::types::Uuid, AccessError> {
    value.parse().map_err(|_| AccessError::InvalidInput(format!("{field} must be a UUID")))
}

fn row_to_item(row: &PgRow) -> AccessGrantItem {
    let expires_at: Option<OffsetDateTime> = row.get("expires_at");
    let revoked_at: Option<OffsetDateTime> = row.get("revoked_at");
    let granted_by_id: Option<sqlx::types::Uuid> = row.get("granted_by_id");
    let granted_by = granted_by_id.map(|id| GrantedBy {
        id: id.to_string(),
        subject: row.get("granted_by_subject"),
        display_name: row.get("granted_by_display_name"),
    });

    AccessGrantItem {
        id: uuid_col(row, "id"),
        person_id: uuid_col(row, "person_id"),
        account_id: uuid_col(row, "account_id"),
        source_id: uuid_col(row, "source_id"),
        source_name: row.get("source_name"),
        group_id: uuid_col(row, "group_id"),
        group_external_id: row.get("group_external_id"),
        group_name: row.get("group_name"),
        account_login: row.get("account_login"),
        account_locator_dn: row.get("account_locator_dn"),
        group_locator_dn: row.get("group_locator_dn"),
        granted_at: row.get("granted_at"),
        expires_at,
        revoked_at,
        notice_policy: row.get("notice_policy"),
        apply_state: row.get("apply_state"),
        applied_at: row.get("applied_at"),
        apply_error: row.get("apply_error"),
        revoke_reason: row.get("revoke_reason"),
        membership_removed_at: row.get("membership_removed_at"),
        remove_error: row.get("remove_error"),
        ownership: row.get("ownership"),
        write_in_flight: row.get("write_in_flight"),
        source_allows_writes: crate::sources::source_allows_writes(&row.get("source_config")),
        state: grant_state(expires_at, revoked_at, OffsetDateTime::now_utc()).to_owned(),
        granted_by,
    }
}

#[utoipa::path(
    get,
    path = "/api/people/{id}/grants",
    tag = "access",
    security(("session" = [])),
    params(
        ("id" = String, Path),
        ("limit" = Option<i64>, Query, minimum = 1, maximum = 100, description = "Defaults to 50; the server clamps all values to 1..=100"),
        ("offset" = Option<i64>, Query, minimum = 0, maximum = 10000, description = "Defaults to 0; negative values become 0; values above 10000 are rejected with 400"),
    ),
    responses(
        (status = 200, body = AccessGrantList),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn list_access_grants(
    State(state): State<AppState>,
    _guard: Guard<AccessRead>,
    Path(id): Path<String>,
    Query(query): Query<ListAccessGrantsQuery>,
) -> Result<Json<AccessGrantList>, AccessError> {
    let person_id = parse_uuid(&id, "id")?;
    let limit = query.limit.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE);
    let offset = query.offset.unwrap_or(0).max(0);
    if offset > MAX_OFFSET {
        return Err(AccessError::InvalidInput(format!("offset must be at most {MAX_OFFSET}")));
    }

    let person_exists: bool =
        sqlx::query_scalar("select exists(select 1 from person where id = $1)")
            .bind(person_id)
            .fetch_one(&state.pool)
            .await
            .map_err(|error| AccessError::Database(error.to_string()))?;
    if !person_exists {
        return Err(AccessError::NotFound("no person with this id"));
    }

    // COUNT and LIST run on one REPEATABLE READ snapshot, exactly as
    // `people.rs` explains: two autocommit statements could disagree on
    // `total` vs. the page whenever a write committed between them.
    let mut tx =
        state.pool.begin().await.map_err(|error| AccessError::Database(error.to_string()))?;
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *tx)
        .await
        .map_err(|error| AccessError::Database(error.to_string()))?;

    let total: i64 = sqlx::query_scalar(COUNT_QUERY)
        .bind(person_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| AccessError::Database(error.to_string()))?;

    let rows = sqlx::query(LIST_QUERY)
        .bind(person_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| AccessError::Database(error.to_string()))?;

    tx.commit().await.map_err(|error| AccessError::Database(error.to_string()))?;

    let items = rows.iter().map(row_to_item).collect();
    Ok(Json(AccessGrantList { items, total, limit, offset }))
}

impl From<sqlx::Error> for AccessError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error.to_string())
    }
}
#[derive(Debug)]
pub(crate) enum AccessError {
    InvalidInput(String),
    NotFound(&'static str),
    AlreadyRevoked,
    NotRenewable(&'static str),
    Retired,
    /// A write refused because it would duplicate or contradict existing state
    /// (an active grant for the pair, or a grant over an observed membership).
    Conflict(String),
    /// A write refused because a precondition for the requested lifecycle was
    /// not met (adopting a membership that is not observed, or a source that
    /// cannot manage memberships).
    Unprocessable(String),
    Database(String),
}

impl IntoResponse for AccessError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = match self {
            Self::InvalidInput(detail) => (StatusCode::BAD_REQUEST, detail),
            Self::NotFound(detail) => (StatusCode::NOT_FOUND, detail.to_owned()),
            Self::AlreadyRevoked => {
                (StatusCode::CONFLICT, "this grant is already revoked".to_owned())
            }
            Self::NotRenewable(detail) => (StatusCode::CONFLICT, detail.to_owned()),
            Self::Retired => {
                (StatusCode::CONFLICT, "person is retired and cannot receive new grants".to_owned())
            }
            Self::Conflict(detail) => (StatusCode::CONFLICT, detail),
            Self::Unprocessable(detail) => (StatusCode::UNPROCESSABLE_ENTITY, detail),
            Self::Database(detail) => {
                warn!(%detail, "access database operation failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_owned())
            }
        };
        (status, message).into_response()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use time::macros::datetime;

    use super::{AccessGrantItem, grant_state};

    #[test]
    fn state_is_revoked_over_expired_over_active() {
        let now = datetime!(2026-01-01 12:00:00 UTC);
        let future = datetime!(2026-01-01 13:00:00 UTC);
        let past = datetime!(2026-01-01 11:00:00 UTC);

        assert_eq!(grant_state(Some(future), None, now), "active");
        assert_eq!(grant_state(Some(past), None, now), "expired");
        assert_eq!(grant_state(Some(future), Some(now), now), "revoked");
        // A revoked grant whose window also passed is still reported as
        // revoked: the recorded act outranks the derived expiry.
        assert_eq!(grant_state(Some(past), Some(now), now), "revoked");
        // An indefinite grant has no window: without a revocation it never
        // expires.
        assert_eq!(grant_state(None, None, now), "active");
        assert_eq!(grant_state(None, Some(now), now), "revoked");
    }

    /// A grant with a configured notice policy and nullable history fields.
    fn sample_grant_item() -> AccessGrantItem {
        AccessGrantItem {
            id: "id".to_owned(),
            person_id: "person".to_owned(),
            account_id: "account".to_owned(),
            source_id: "source".to_owned(),
            source_name: "ldap".to_owned(),
            group_id: "group".to_owned(),
            group_external_id: "admins".to_owned(),
            group_name: None,
            account_login: None,
            account_locator_dn: None,
            group_locator_dn: None,
            granted_at: datetime!(2026-01-01 12:30:00 UTC),
            expires_at: Some(datetime!(2026-01-02 12:30:00 UTC)),
            revoked_at: None,
            notice_policy: Some(sqlx::types::Json(super::GrantNoticePolicy::default())),
            apply_state: "recorded".to_owned(),
            applied_at: None,
            apply_error: None,
            revoke_reason: None,
            membership_removed_at: None,
            remove_error: None,
            ownership: "unknown".to_owned(),
            write_in_flight: false,
            source_allows_writes: false,
            state: "active".to_owned(),
            granted_by: None,
        }
    }

    #[test]
    fn times_serialize_as_rfc_3339_and_nullable_fields_stay_present() {
        let value = serde_json::to_value(sample_grant_item()).expect("AccessGrantItem serializes");

        let expected = [
            ("granted_at", json!("2026-01-01T12:30:00Z")),
            ("expires_at", json!("2026-01-02T12:30:00Z")),
            ("revoked_at", Value::Null),
            ("applied_at", Value::Null),
            ("apply_error", Value::Null),
            ("revoke_reason", Value::Null),
            ("membership_removed_at", Value::Null),
            ("remove_error", Value::Null),
            ("apply_state", json!("recorded")),
            ("source_allows_writes", json!(false)),
            ("notice_policy", json!({"stages":[]})),
            ("granted_by", Value::Null),
        ];
        for (field, want) in expected {
            assert_eq!(value[field], want, "{field}: {value}");
        }
    }
}

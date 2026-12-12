//! Canonical read-only directory of auth principals for picker UIs.
//!
//! Two guarded entrypoints share this module rather than copying SQL:
//! `GET /api/notifications/recipients` (`templates.publish`, the rule editor)
//! and `GET /api/settings/principals` (`settings.manage`, grant
//! administration). Each endpoint owns its own permission; neither borrows the
//! other's authority.
//!
//! Rows come from `principal` — existing auth identities, never the people or
//! account directory — and the wire carries only `id` and `display_name`.
//! `subject`, tokens, roles and secrets never leave this module.

use std::collections::BTreeSet;

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row as _};
use tracing::warn;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::people::escape_like_pattern;

pub(crate) const DEFAULT_PAGE_SIZE: i64 = 50;
pub(crate) const MAX_PAGE_SIZE: i64 = 100;
const MAX_SEARCH_LENGTH: usize = 160;
/// Explicit principal ids one lookup may hydrate.
const MAX_OPTION_IDS: usize = 100;

/// One selectable principal: the one canonical `id`/`display_name` option the
/// notification rule editor and the settings grant picker both render.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct NotificationRecipient {
    pub(crate) id: String,
    pub(crate) display_name: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct NotificationRecipientList {
    pub(crate) items: Vec<NotificationRecipient>,
    pub(crate) total: i64,
}

/// The shared query shape both entrypoints accept: free-text `search`, exact
/// `ids` hydration, or the first bounded page.
#[derive(Debug, Deserialize, IntoParams)]
pub(crate) struct ListRecipientsQuery {
    /// Case-insensitive substring over the principal's display name or subject.
    #[serde(default)]
    pub(crate) search: Option<String>,
    /// Comma-separated principal UUIDs to hydrate exactly; mutually exclusive
    /// with `search`. Canonical duplicates are collapsed before lookup.
    #[serde(default)]
    pub(crate) ids: Option<String>,
    /// Page size (default 50, max 100).
    #[serde(default)]
    pub(crate) limit: Option<i64>,
}

#[derive(Debug)]
pub(crate) enum PrincipalDirectoryError {
    InvalidInput(String),
    Database(String),
}

/// A database failure reaches the caller as `Database`, never as its row contents.
impl From<sqlx::Error> for PrincipalDirectoryError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error.to_string())
    }
}

impl IntoResponse for PrincipalDirectoryError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::InvalidInput(detail) => (StatusCode::BAD_REQUEST, detail),
            Self::Database(detail) => {
                warn!(%detail, "principal directory lookup failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_owned())
            }
        };
        (status, message).into_response()
    }
}

/// Reads one page of principals with the shared `search`/`ids` rules.
///
/// # Errors
///
/// A malformed or combined query is `InvalidInput` (400); a database failure is
/// `Database` (500) and never includes row contents.
pub(crate) async fn lookup(
    pool: &PgPool,
    query: ListRecipientsQuery,
) -> Result<NotificationRecipientList, PrincipalDirectoryError> {
    let limit = query.limit.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE);

    // An explicit id set hydrates selected names regardless of search or
    // paging. It is an exact-set lookup: combining it with free-text search is
    // refused rather than silently picking one meaning.
    if let Some(raw_ids) = query.ids.as_deref() {
        if query.search.as_deref().map(str::trim).is_some_and(|text| !text.is_empty()) {
            return Err(PrincipalDirectoryError::InvalidInput(
                "search and ids are mutually exclusive".to_owned(),
            ));
        }
        let ids = parse_ids(raw_ids.trim())?;
        let total: i64 = sqlx::query_scalar(IDS_COUNT_QUERY)
            .bind(&ids)
            .fetch_one(pool)
            .await
            .map_err(PrincipalDirectoryError::from)?;
        let rows = sqlx::query(IDS_LIST_QUERY)
            .bind(&ids)
            .bind(limit)
            .fetch_all(pool)
            .await
            .map_err(PrincipalDirectoryError::from)?;
        return Ok(NotificationRecipientList { items: items(&rows), total });
    }

    let pattern = match query.search.as_deref().map(str::trim).filter(|text| !text.is_empty()) {
        None => None,
        Some(text) => {
            if text.chars().count() > MAX_SEARCH_LENGTH {
                return Err(PrincipalDirectoryError::InvalidInput(format!(
                    "search must be at most {MAX_SEARCH_LENGTH} characters"
                )));
            }
            Some(format!("%{}%", escape_like_pattern(text)))
        }
    };

    let total: i64 = sqlx::query_scalar(COUNT_QUERY)
        .bind(pattern.as_deref())
        .fetch_one(pool)
        .await
        .map_err(PrincipalDirectoryError::from)?;
    let rows = sqlx::query(LIST_QUERY)
        .bind(pattern.as_deref())
        .bind(limit)
        .fetch_all(pool)
        .await
        .map_err(PrincipalDirectoryError::from)?;

    Ok(NotificationRecipientList { items: items(&rows), total })
}

/// Maps principal rows to the two-field option shape both pickers show.
fn items(rows: &[sqlx::postgres::PgRow]) -> Vec<NotificationRecipient> {
    rows.iter()
        .map(|row| NotificationRecipient {
            id: crate::audit::uuid_col(row, "id"),
            display_name: row.get("display_name"),
        })
        .collect()
}

/// Parses the `ids` query value into a de-duplicated, canonical UUID list.
/// A blank value names nobody and is refused; a token that is not a UUID is a
/// format error; more than [`MAX_OPTION_IDS`] is refused.
fn parse_ids(raw: &str) -> Result<Vec<Uuid>, PrincipalDirectoryError> {
    if raw.is_empty() {
        return Err(PrincipalDirectoryError::InvalidInput(
            "ids must name at least one principal".to_owned(),
        ));
    }
    let mut unique: Vec<Uuid> = Vec::new();
    let mut seen: BTreeSet<Uuid> = BTreeSet::new();
    for token in raw.split(',') {
        let id = Uuid::parse_str(token.trim()).map_err(|_| {
            PrincipalDirectoryError::InvalidInput(
                "ids must be a comma-separated list of UUIDs".to_owned(),
            )
        })?;
        if seen.insert(id) {
            unique.push(id);
        }
    }
    if unique.len() > MAX_OPTION_IDS {
        return Err(PrincipalDirectoryError::InvalidInput(format!(
            "ids must name at most {MAX_OPTION_IDS} principals"
        )));
    }
    Ok(unique)
}

// `principal` is the auth identity table, not the people directory; only
// existing principals are offered. The trailing `escape '\'` matches
// `people.rs`/`audit.rs`.
const COUNT_QUERY: &str = "select count(*) from principal \
     where ($1::text is null or principal.display_name ilike $1 escape '\\' \
         or principal.subject ilike $1 escape '\\')";
const LIST_QUERY: &str = "select id, display_name from principal \
     where ($1::text is null or principal.display_name ilike $1 escape '\\' \
         or principal.subject ilike $1 escape '\\') \
     order by principal.display_name asc, principal.id asc limit $2";
// Exact-set hydration: `any` matches only the caller's ids, and the count sees
// only principals that still exist, so a stale selected id is simply absent.
const IDS_COUNT_QUERY: &str = "select count(*) from principal where id = any($1)";
const IDS_LIST_QUERY: &str = "select id, display_name from principal \
     where id = any($1) order by principal.display_name asc, principal.id asc limit $2";

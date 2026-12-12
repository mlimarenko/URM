//! `/api/tokens` — session-administrated Bearer API tokens (URM-271).
//!
//! The browser session stays the only way to *create* a token: issuance is
//! guarded by `settings.manage` and can only narrow the caller's own live
//! permissions. The plaintext value is returned exactly once, by
//! [`create_token`]; every later response carries metadata only.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get},
};
use serde::{Deserialize, Serialize};
use sqlx::Row as _;
use time::OffsetDateTime;
use tracing::warn;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    AppState,
    auth::token,
    rbac::{Guard, SettingsManage},
    secrets::insert_audit_event,
};

/// Longest accepted token label, matching `api_token_name_check`.
const MAX_NAME_CHARS: usize = 100;

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/tokens", get(list_tokens).post(create_token))
        .route("/api/tokens/{id}", delete(revoke_token))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateTokenInput {
    /// Human label shown in the token list; never part of authentication.
    name: String,
    /// Non-empty subset of the caller's live permissions.
    permissions: Vec<String>,
    /// Absent means the token does not expire on its own.
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[schema(value_type = Option<String>)]
    expires_at: Option<OffsetDateTime>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct ApiTokenSummary {
    id: Uuid,
    name: String,
    permissions: Vec<String>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    #[schema(value_type = Option<String>)]
    expires_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    #[schema(value_type = Option<String>)]
    revoked_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    #[schema(value_type = Option<String>)]
    last_used_at: Option<OffsetDateTime>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct CreatedApiToken {
    /// The only response that ever carries the plaintext credential.
    token: String,
    id: Uuid,
    name: String,
    permissions: Vec<String>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    #[schema(value_type = Option<String>)]
    expires_at: Option<OffsetDateTime>,
}

#[utoipa::path(
    post,
    path = "/api/tokens",
    tag = "auth",
    security(("session" = [])),
    request_body = CreateTokenInput,
    responses(
        (status = 201, body = CreatedApiToken),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn create_token(
    State(state): State<AppState>,
    guard: Guard<SettingsManage>,
    Json(input): Json<CreateTokenInput>,
) -> Result<(StatusCode, Json<CreatedApiToken>), TokensError> {
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(TokensError::InvalidInput(format!(
            "name must be 1-{MAX_NAME_CHARS} non-blank characters"
        )));
    }
    let mut permissions = Vec::new();
    for permission in input.permissions {
        if !permissions.contains(&permission) {
            permissions.push(permission);
        }
    }
    if permissions.is_empty() {
        return Err(TokensError::InvalidInput("permissions must not be empty".to_owned()));
    }
    if input.expires_at.is_some_and(|expires_at| expires_at <= OffsetDateTime::now_utc()) {
        return Err(TokensError::InvalidInput("expires_at must be in the future".to_owned()));
    }

    let mut tx = state.pool.begin().await.map_err(db)?;
    let catalog: Vec<String> =
        sqlx::query_scalar("select name from permission where name = any($1)")
            .bind(&permissions)
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?;
    for permission in &permissions {
        if !catalog.contains(permission) || !guard.holds_name(permission) {
            return Err(TokensError::InvalidInput(format!(
                "permission `{permission}` is not held by this principal"
            )));
        }
    }

    let (plaintext, digest) = token::issue();
    let row = sqlx::query(
        "insert into api_token (principal_id, name, token_hash, permissions, expires_at) \
         values ($1, $2, $3, $4, $5) \
         returning id, name, permissions, created_at, expires_at",
    )
    .bind(guard.principal_id)
    .bind(name)
    .bind(digest)
    .bind(&permissions)
    .bind(input.expires_at)
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    let id: Uuid = row.get("id");
    insert_audit_event(&mut tx, guard.principal_id, "api_token.create", name)
        .await
        .map_err(|error| TokensError::Database(error.to_string()))?;
    tx.commit().await.map_err(db)?;

    Ok((
        StatusCode::CREATED,
        Json(CreatedApiToken {
            token: plaintext,
            id,
            name: row.get("name"),
            permissions: row.get("permissions"),
            created_at: row.get("created_at"),
            expires_at: row.get("expires_at"),
        }),
    ))
}

#[utoipa::path(
    get,
    path = "/api/tokens",
    tag = "auth",
    security(("session" = [])),
    responses(
        (status = 200, body = [ApiTokenSummary]),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn list_tokens(
    State(state): State<AppState>,
    guard: Guard<SettingsManage>,
) -> Result<Json<Vec<ApiTokenSummary>>, TokensError> {
    let rows = sqlx::query(
        "select id, name, permissions, created_at, expires_at, revoked_at, last_used_at \
         from api_token where principal_id=$1 order by created_at desc, id",
    )
    .bind(guard.principal_id)
    .fetch_all(&state.pool)
    .await
    .map_err(db)?;
    Ok(Json(
        rows.into_iter()
            .map(|row| ApiTokenSummary {
                id: row.get("id"),
                name: row.get("name"),
                permissions: row.get("permissions"),
                created_at: row.get("created_at"),
                expires_at: row.get("expires_at"),
                revoked_at: row.get("revoked_at"),
                last_used_at: row.get("last_used_at"),
            })
            .collect(),
    ))
}

#[utoipa::path(
    delete,
    path = "/api/tokens/{id}",
    tag = "auth",
    security(("session" = [])),
    params(("id" = Uuid, Path, description = "Token identifier")),
    responses(
        (status = 204, description = "Token revoked"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn revoke_token(
    State(state): State<AppState>,
    guard: Guard<SettingsManage>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, TokensError> {
    let mut tx = state.pool.begin().await.map_err(db)?;
    let name: Option<String> = sqlx::query_scalar(
        "update api_token set revoked_at=coalesce(revoked_at, now()) \
         where id=$1 and principal_id=$2 returning name",
    )
    .bind(id)
    .bind(guard.principal_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    let Some(name) = name else {
        return Err(TokensError::NotFound);
    };
    insert_audit_event(&mut tx, guard.principal_id, "api_token.revoke", &name)
        .await
        .map_err(|error| TokensError::Database(error.to_string()))?;
    tx.commit().await.map_err(db)?;
    Ok(StatusCode::NO_CONTENT)
}

fn db(error: impl std::fmt::Display) -> TokensError {
    TokensError::Database(error.to_string())
}

#[derive(Debug)]
pub(crate) enum TokensError {
    InvalidInput(String),
    NotFound,
    Database(String),
}

impl TokensError {
    fn classify(self) -> (StatusCode, String, Option<String>) {
        match self {
            Self::InvalidInput(detail) => (StatusCode::BAD_REQUEST, detail, None),
            Self::NotFound => (StatusCode::NOT_FOUND, "no token with this id".to_owned(), None),
            Self::Database(detail) => {
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_owned(), Some(detail))
            }
        }
    }
}

impl IntoResponse for TokensError {
    fn into_response(self) -> Response {
        let (status, message, failure) = self.classify();
        if let Some(detail) = failure {
            warn!(%detail, "API token administration failed");
        }
        (status, message).into_response()
    }
}

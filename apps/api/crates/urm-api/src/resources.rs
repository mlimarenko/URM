//! API-owned, short-lived resource read tickets. Providers execute only in the worker.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Postgres, Row as _, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    AppState,
    internal::InternalState,
    rbac::{Guard, SourcesManage},
    resource_contract::{
        ResourceErrorCode, ResourceProviderSpec, ResourceReadError, ResourceReadRequest,
        ResourceReadResult,
    },
};

type ReadError = StatusCode;

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/sources/{name}/resources/read", post(submit))
        .route("/api/sources/{name}/resources/reads/{id}", get(get_ticket))
}

pub(crate) fn internal_router() -> Router<InternalState> {
    Router::new()
        .route("/internal/resource-reads/claim", post(claim))
        .route("/internal/resource-reads/{id}/complete", post(complete))
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct ResourceReadTicket {
    pub(crate) id: Uuid,
    pub(crate) status: ResourceReadStatus,
    #[serde(with = "time::serde::rfc3339")]
    expires_at: time::OffsetDateTime,
    #[schema(required = true)]
    pub(crate) result: Option<ResourceReadResult>,
    #[schema(required = true)]
    pub(crate) error: Option<ResourceReadError>,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ResourceReadStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
}

fn database_error(_: impl std::fmt::Display) -> ReadError {
    StatusCode::INTERNAL_SERVER_ERROR
}

fn ticket(row: &sqlx::postgres::PgRow) -> Result<ResourceReadTicket, ReadError> {
    let result: Option<String> = row.get("result");
    let error: Option<String> = row.get("error");
    Ok(ResourceReadTicket {
        id: row.get("id"),
        status: match row.get::<String, _>("status").as_str() {
            "queued" => ResourceReadStatus::Queued,
            "running" => ResourceReadStatus::Running,
            "succeeded" => ResourceReadStatus::Succeeded,
            "failed" => ResourceReadStatus::Failed,
            _ => return Err(StatusCode::INTERNAL_SERVER_ERROR),
        },
        expires_at: row.get("expires_at"),
        result: result.as_deref().map(serde_json::from_str).transpose().map_err(database_error)?,
        error: error.as_deref().map(serde_json::from_str).transpose().map_err(database_error)?,
    })
}

struct Provider {
    source_id: Uuid,
    package: String,
    source_updated_at: time::OffsetDateTime,
    kind: String,
    digest: String,
    config: Value,
    spec: ResourceProviderSpec,
}

// A lock prevents source or manifest replacement while a pin is checked and used.
async fn provider(
    tx: &mut Transaction<'_, Postgres>,
    source_id: Uuid,
) -> Result<Option<Provider>, ReadError> {
    let rows = sqlx::query(
        "select s.id, s.updated_at as source_updated_at, s.kind, s.config::text as config, m.package, m.content_digest, m.resource_spec::text as resource_spec \
         from source s join plugin_manifest m on m.kind = 'provider' and m.name = s.kind \
         where s.id = $1 and m.resource_spec is not null for share of s, m",
    ).bind(source_id).fetch_all(&mut **tx).await.map_err(database_error)?;
    let [row] = rows.as_slice() else {
        return Ok(None);
    };
    Ok(Some(Provider {
        source_id: row.get("id"),
        package: row.get("package"),
        source_updated_at: row.get("source_updated_at"),
        kind: row.get("kind"),
        digest: row.get("content_digest"),
        config: serde_json::from_str(&row.get::<String, _>("config")).map_err(database_error)?,
        spec: serde_json::from_str(&row.get::<String, _>("resource_spec"))
            .map_err(database_error)?,
    }))
}

#[utoipa::path(post, path = "/api/sources/{name}/resources/read", tag = "sources", security(("session" = [])),
    params(("name" = String, Path)), request_body = ResourceReadRequest,
    responses((status = 202, body = ResourceReadTicket), (status = 400), (status = 401), (status = 403), (status = 404), (status = 500)))]
pub(crate) async fn submit(
    State(state): State<AppState>,
    guard: Guard<SourcesManage>,
    Path(name): Path<String>,
    Json(request): Json<ResourceReadRequest>,
) -> Result<(StatusCode, Json<ResourceReadTicket>), ReadError> {
    let mut tx = state.pool.begin().await.map_err(database_error)?;
    let source_id: Option<Uuid> = sqlx::query_scalar("select id from source where name = $1")
        .bind(name)
        .fetch_optional(&mut *tx)
        .await
        .map_err(database_error)?;
    let source_id = source_id.ok_or(StatusCode::NOT_FOUND)?;
    let ticket = submit_owned(&mut tx, guard.principal_id, source_id, &request).await?;
    crate::wakeups::notify_dispatch(&mut tx, crate::wakeups::TOPIC_RESOURCE_READS)
        .await
        .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    state.wakeups.publish_dispatch(crate::wakeups::TOPIC_RESOURCE_READS);
    Ok((StatusCode::ACCEPTED, Json(ticket)))
}

/// Create a read after the caller has proved the current principal's source permission.
/// HTTP and accepted graph intents use the same descriptor and source pin checks.
pub(crate) async fn submit_owned(
    tx: &mut Transaction<'_, Postgres>,
    principal_id: Uuid,
    source_id: Uuid,
    request: &ResourceReadRequest,
) -> Result<ResourceReadTicket, ReadError> {
    let provider = provider(tx, source_id).await?.ok_or(StatusCode::BAD_REQUEST)?;
    provider.spec.validate_read(request, source_id).map_err(|_| StatusCode::BAD_REQUEST)?;
    let request_json = serde_json::to_string(request).map_err(database_error)?;
    let row = sqlx::query("insert into resource_read_request (source_id, requested_by_principal_id, request, provider_kind, content_digest, source_updated_at) \
        values ($1, $2, $3::jsonb, $4, $5, $6) returning id, status, expires_at, result::text as result, error::text as error")
        .bind(source_id).bind(principal_id).bind(request_json).bind(provider.kind).bind(provider.digest).bind(provider.source_updated_at)
        .fetch_one(&mut **tx).await.map_err(database_error)?;
    ticket(&row)
}

/// Read the accepted observation without replacing an expired or failed ticket.
pub(crate) async fn owned_ticket(
    tx: &mut Transaction<'_, Postgres>,
    principal_id: Uuid,
    id: Uuid,
) -> Result<ResourceReadTicket, ReadError> {
    sqlx::query("update resource_read_request set status='failed',error='{\"code\":\"timeout\"}'::jsonb,completed_at=clock_timestamp() where id=$1 and requested_by_principal_id=$2 and status in ('queued','running') and expires_at<=clock_timestamp()")
        .bind(id).bind(principal_id).execute(&mut **tx).await.map_err(database_error)?;
    let row = sqlx::query("select id,status,expires_at,result::text as result,error::text as error from resource_read_request where id=$1 and requested_by_principal_id=$2 for share")
        .bind(id).bind(principal_id).fetch_optional(&mut **tx).await.map_err(database_error)?
        .ok_or(StatusCode::NOT_FOUND)?;
    ticket(&row)
}

#[utoipa::path(get, path = "/api/sources/{name}/resources/reads/{id}", tag = "sources", security(("session" = [])),
    params(("name" = String, Path), ("id" = Uuid, Path)),
    responses((status = 200, body = ResourceReadTicket), (status = 401), (status = 403), (status = 404), (status = 500)))]
pub(crate) async fn get_ticket(
    State(state): State<AppState>,
    guard: Guard<SourcesManage>,
    Path((name, id)): Path<(String, Uuid)>,
) -> Result<Json<ResourceReadTicket>, ReadError> {
    let mut tx = state.pool.begin().await.map_err(database_error)?;
    let matches: bool = sqlx::query_scalar("select exists(select 1 from resource_read_request r join source s on s.id=r.source_id where s.name=$1 and r.id=$2 and r.requested_by_principal_id=$3)")
        .bind(name).bind(id).bind(guard.principal_id).fetch_one(&mut *tx).await.map_err(database_error)?;
    if !matches {
        return Err(StatusCode::NOT_FOUND);
    }
    let ticket = owned_ticket(&mut tx, guard.principal_id, id).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(ticket))
}

#[derive(Serialize)]
struct ClaimedRead {
    id: Uuid,
    lease_id: Uuid,
    source_id: Uuid,
    package: String,
    resource_spec: ResourceProviderSpec,
    kind: String,
    config: Value,
    content_digest: String,
    request: ResourceReadRequest,
}
#[derive(Serialize)]
struct ClaimResponse {
    items: Vec<ClaimedRead>,
}

async fn claim(State(state): State<InternalState>) -> Result<Json<ClaimResponse>, ReadError> {
    let mut tx = state.pool.begin().await.map_err(database_error)?;
    sqlx::query("update resource_read_request set status = 'failed', error = '{\"code\":\"timeout\"}'::jsonb, completed_at = clock_timestamp() \
        where status in ('queued', 'running') and expires_at <= clock_timestamp()")
        .execute(&mut *tx).await.map_err(database_error)?;
    let rows = sqlx::query(
        "select id, source_id, source_updated_at, provider_kind, content_digest, request::text as request \
        from resource_read_request where status = 'queued' and expires_at > clock_timestamp() \
        order by created_at, id for update skip locked limit 5",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(database_error)?;
    let mut items = Vec::new();
    for row in rows {
        let id: Uuid = row.get("id");
        let source_id: Uuid = row.get("source_id");
        let source_updated_at: time::OffsetDateTime = row.get("source_updated_at");
        let kind: String = row.get("provider_kind");
        let digest: String = row.get("content_digest");
        let Some(provider) = provider(&mut tx, source_id).await? else {
            fail_identity(&mut tx, id).await?;
            continue;
        };
        if provider.kind != kind
            || provider.digest != digest
            || provider.source_updated_at != source_updated_at
        {
            fail_identity(&mut tx, id).await?;
            continue;
        }
        let request: ResourceReadRequest =
            serde_json::from_str(&row.get::<String, _>("request")).map_err(database_error)?;
        if provider.spec.validate_read(&request, source_id).is_err() {
            fail_identity(&mut tx, id).await?;
            continue;
        }
        let lease_id = Uuid::new_v4();
        let changed = sqlx::query(
            "update resource_read_request set status = 'running', lease_id = $2 \
            where id = $1 and status = 'queued' and expires_at > clock_timestamp()",
        )
        .bind(id)
        .bind(lease_id)
        .execute(&mut *tx)
        .await
        .map_err(database_error)?;
        if changed.rows_affected() == 1 {
            items.push(ClaimedRead {
                id,
                lease_id,
                source_id: provider.source_id,
                package: provider.package,
                resource_spec: provider.spec,
                kind,
                config: provider.config,
                content_digest: digest,
                request,
            });
        }
    }
    tx.commit().await.map_err(database_error)?;
    Ok(Json(ClaimResponse { items }))
}

async fn fail_identity(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<bool, ReadError> {
    let updated = sqlx::query("update resource_read_request set status = 'failed', error = '{\"code\":\"identity_mismatch\"}'::jsonb, completed_at = clock_timestamp() where id = $1 and expires_at > clock_timestamp()")
        .bind(id).execute(&mut **tx).await.map_err(database_error)?;
    Ok(updated.rows_affected() == 1)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompleteInput {
    lease_id: Uuid,
    result: Option<ResourceReadResult>,
    error: Option<ResourceReadError>,
}

async fn complete(
    State(state): State<InternalState>,
    Path(id): Path<Uuid>,
    Json(input): Json<CompleteInput>,
) -> Result<StatusCode, ReadError> {
    if input.result.is_some() == input.error.is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut tx = state.pool.begin().await.map_err(database_error)?;
    let row = sqlx::query("select source_id, source_updated_at, provider_kind, content_digest, request::text as request from resource_read_request \
        where id = $1 and lease_id = $2 and status = 'running' and expires_at > clock_timestamp() for update")
        .bind(id).bind(input.lease_id).fetch_optional(&mut *tx).await.map_err(database_error)?
        .ok_or(StatusCode::CONFLICT)?;
    let source_id: Uuid = row.get("source_id");
    let source_updated_at: time::OffsetDateTime = row.get("source_updated_at");
    let kind: String = row.get("provider_kind");
    let digest: String = row.get("content_digest");
    let Some(provider) = provider(&mut tx, source_id).await? else {
        if !fail_identity(&mut tx, id).await? {
            return Err(StatusCode::CONFLICT);
        }
        tx.commit().await.map_err(database_error)?;
        return Ok(StatusCode::NO_CONTENT);
    };
    if provider.kind != kind
        || provider.digest != digest
        || provider.source_updated_at != source_updated_at
    {
        if !fail_identity(&mut tx, id).await? {
            return Err(StatusCode::CONFLICT);
        }
        tx.commit().await.map_err(database_error)?;
        return Ok(StatusCode::NO_CONTENT);
    }
    let request: ResourceReadRequest =
        serde_json::from_str(&row.get::<String, _>("request")).map_err(database_error)?;
    let (result, error) = match input.result {
        Some(mut result) => {
            if provider.spec.validate_read(&request, source_id).is_ok()
                && provider.spec.sanitize_read_result(&request, &mut result).is_ok()
            {
                (Some(result), None)
            } else {
                (None, Some(ResourceReadError { code: ResourceErrorCode::InvalidProviderResponse }))
            }
        }
        None => (None, input.error),
    };
    let result_text =
        result.as_ref().map(serde_json::to_string).transpose().map_err(database_error)?;
    let error_text =
        error.as_ref().map(serde_json::to_string).transpose().map_err(database_error)?;
    let status = if result.is_some() { "succeeded" } else { "failed" };
    let changed = sqlx::query("update resource_read_request set status = $3, result = $4::jsonb, error = $5::jsonb, completed_at = clock_timestamp() \
        where id = $1 and lease_id = $2 and status = 'running' and expires_at > clock_timestamp()")
        .bind(id).bind(input.lease_id).bind(status).bind(result_text).bind(error_text)
        .execute(&mut *tx).await.map_err(database_error)?;
    if changed.rows_affected() != 1 {
        return Err(StatusCode::CONFLICT);
    }
    tx.commit().await.map_err(database_error)?;
    Ok(StatusCode::NO_CONTENT)
}

//! Binary attachments share their parent's identity, transaction and cleanup fence.

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, header},
    response::{IntoResponse as _, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use sqlx::{Row as _, types::Uuid};
use utoipa::ToSchema;

use super::{IntoRunTools as _, RunToolsAttemptQuery, RunToolsError};
use crate::{
    AppState,
    rbac::{Guard, RunsRead},
};

const MAX_ARTIFACTS: usize = 4;
const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_ATTEMPT_BYTES: i64 = 16 * 1024 * 1024;
/// Only the internal tool-result route accepts the larger, base64-encoded batch.
pub(crate) const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ArtifactUnavailableReason {
    NotFound,
    NotRegular,
    TooLarge,
    ReadFailed,
    SensitiveContent,
    AttemptLimit,
    NotCaptured,
}

impl ArtifactUnavailableReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::NotRegular => "not_regular",
            Self::TooLarge => "too_large",
            Self::ReadFailed => "read_failed",
            Self::SensitiveContent => "sensitive_content",
            Self::AttemptLimit => "attempt_limit",
            Self::NotCaptured => "not_captured",
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ArtifactInput {
    Captured { name: String, content_base64: String },
    Unavailable { name: String, reason: ArtifactUnavailableReason },
}

impl std::fmt::Debug for ArtifactInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ArtifactInput(<private>)")
    }
}

#[derive(PartialEq, Eq, sqlx::FromRow)]
pub(super) struct Artifact {
    name: String,
    content: Option<Vec<u8>>,
    unavailable_reason: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum RunToolArtifact {
    Captured { ordinal: i32, name: String, bytes: i32, sha256: String },
    Unavailable { ordinal: i32, name: String, reason: ArtifactUnavailableReason },
}

/// Raw attachment body, not a JSON array of byte values.
#[derive(Debug)]
struct ArtifactContent;

impl ToSchema for ArtifactContent {}

impl utoipa::PartialSchema for ArtifactContent {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        utoipa::openapi::ObjectBuilder::new()
            .schema_type(utoipa::openapi::schema::Type::String)
            .format(Some(utoipa::openapi::SchemaFormat::KnownFormat(
                utoipa::openapi::KnownFormat::Binary,
            )))
            .into()
    }
}

pub(super) fn validate(inputs: &[ArtifactInput]) -> Result<Vec<Artifact>, RunToolsError> {
    if inputs.len() > MAX_ARTIFACTS {
        return Err(invalid("at most 4 artifacts per invocation"));
    }
    inputs
        .iter()
        .map(|input| {
            let (name, content, reason) = match input {
                ArtifactInput::Captured { name, content_base64 } => {
                    if content_base64.len() > MAX_FILE_BYTES.div_ceil(3) * 4 {
                        return Err(invalid("artifact exceeds 1 MiB"));
                    }
                    let bytes = STANDARD
                        .decode(content_base64)
                        .map_err(|_| invalid("artifact content must be canonical base64"))?;
                    if bytes.len() > MAX_FILE_BYTES {
                        return Err(invalid("artifact exceeds 1 MiB"));
                    }
                    (name, Some(bytes), None)
                }
                ArtifactInput::Unavailable { name, reason } => {
                    (name, None, Some(reason.as_str().to_owned()))
                }
            };
            if name.trim().is_empty()
                || name.chars().count() > 160
                || name.chars().any(|c| c.is_control() || matches!(c, '/' | '\\'))
                || matches!(name.as_str(), "." | "..")
            {
                return Err(invalid("artifact name must be a display name of 1..160 characters"));
            }
            Ok(Artifact { name: name.clone(), content, unavailable_reason: reason })
        })
        .collect()
}

fn invalid(message: &str) -> RunToolsError {
    RunToolsError::InvalidInput(message.to_owned())
}

pub(super) fn validate_suppression(inputs: &[ArtifactInput]) -> Result<(), RunToolsError> {
    if inputs.iter().any(|input| {
        !matches!(
            input,
            ArtifactInput::Unavailable { name, reason: ArtifactUnavailableReason::SensitiveContent }
                if name == "Артефакт"
        )
    }) {
        return Err(invalid("sensitive suppression requires unavailable generic artifacts"));
    }
    Ok(())
}

pub(super) async fn suppress(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    step: Uuid,
    attempt: i32,
    invocation: i32,
    expected_count: usize,
) -> Result<(), RunToolsError> {
    let count: i64 = sqlx::query_scalar(
        "select count(*) from run_tool_artifact where step_id=$1 and attempt=$2 and invocation=$3",
    )
    .bind(step)
    .bind(attempt)
    .bind(invocation)
    .fetch_one(&mut **tx)
    .await
    .db()?;
    if usize::try_from(count).ok() != Some(expected_count) {
        return Err(RunToolsError::Conflict(
            "suppression cannot change artifact ordinals".to_owned(),
        ));
    }
    sqlx::query(
        "update run_tool_artifact set name='Артефакт',content=null,unavailable_reason='sensitive_content' \
         where step_id=$1 and attempt=$2 and invocation=$3",
    ).bind(step).bind(attempt).bind(invocation).execute(&mut **tx).await.db()?;
    Ok(())
}

pub(super) async fn matches(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    step: Uuid,
    attempt: i32,
    invocation: i32,
    artifacts: &[Artifact],
) -> Result<bool, RunToolsError> {
    let stored = sqlx::query_as::<_, Artifact>(
        "select name, content, unavailable_reason from run_tool_artifact \
         where step_id=$1 and attempt=$2 and invocation=$3 order by ordinal",
    )
    .bind(step)
    .bind(attempt)
    .bind(invocation)
    .fetch_all(&mut **tx)
    .await
    .db()?;
    Ok(stored == artifacts)
}

pub(super) async fn store(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    step: Uuid,
    attempt: i32,
    invocation: i32,
    artifacts: &[Artifact],
) -> Result<(), RunToolsError> {
    if artifacts.is_empty() {
        return Ok(());
    }
    let added: i64 = artifacts
        .iter()
        .filter_map(|a| a.content.as_ref())
        .map(|bytes| i64::try_from(bytes.len()).expect("validated artifact fits i64"))
        .sum();
    let stored: i64 = sqlx::query_scalar(
        "select coalesce(sum(bytes),0)::bigint from run_tool_artifact where step_id=$1 and attempt=$2",
    ).bind(step).bind(attempt).fetch_one(&mut **tx).await.db()?;
    if stored + added > MAX_ATTEMPT_BYTES {
        return Err(invalid("artifacts exceed 16 MiB per attempt"));
    }
    for (index, artifact) in artifacts.iter().enumerate() {
        let ordinal = i32::try_from(index + 1).expect("at most 4 artifacts");
        sqlx::query(
            "insert into run_tool_artifact (step_id,attempt,invocation,ordinal,name,content,unavailable_reason) \
             values ($1,$2,$3,$4,$5,$6,$7)",
        ).bind(step).bind(attempt).bind(invocation).bind(ordinal).bind(&artifact.name)
            .bind(&artifact.content).bind(&artifact.unavailable_reason)
            .execute(&mut **tx).await.db()?;
    }
    Ok(())
}

pub(super) async fn summaries(
    connection: &mut sqlx::PgConnection,
    step: Uuid,
    attempt: i32,
) -> Result<std::collections::BTreeMap<i32, Vec<RunToolArtifact>>, RunToolsError> {
    // Never fetch file bytes for a metadata page.
    let rows = sqlx::query(
        "select invocation,ordinal,name,bytes,sha256,unavailable_reason from run_tool_artifact \
         where step_id=$1 and attempt=$2 order by invocation,ordinal",
    )
    .bind(step)
    .bind(attempt)
    .fetch_all(connection)
    .await
    .db()?;
    let mut results = std::collections::BTreeMap::<i32, Vec<RunToolArtifact>>::new();
    for row in rows {
        let ordinal = row.get("ordinal");
        let name = row.get("name");
        let artifact = match row.get::<Option<String>, _>("unavailable_reason") {
            Some(reason) => RunToolArtifact::Unavailable {
                ordinal,
                name,
                reason: serde_json::from_value(serde_json::Value::String(reason))
                    .map_err(|_| RunToolsError::Database("invalid artifact reason".to_owned()))?,
            },
            None => RunToolArtifact::Captured {
                ordinal,
                name,
                bytes: row.get("bytes"),
                sha256: row.get("sha256"),
            },
        };
        results.entry(row.get("invocation")).or_default().push(artifact);
    }
    Ok(results)
}

#[utoipa::path(
    get, path = "/api/runs/{id}/steps/{step_id}/tools/{invocation}/artifacts/{ordinal}",
    tag = "runs", security(("session" = [])),
    params(
        ("id" = String, Path, description = "Run UUID"),
        ("step_id" = String, Path, description = "Step UUID within the run"),
        ("invocation" = i32, Path, minimum = 1, maximum = 64),
        ("ordinal" = i32, Path, minimum = 1, maximum = 4),
        ("attempt" = i32, Query, minimum = 1, description = "Required attempt"),
    ),
    responses(
        (status = 200, body = inline(ArtifactContent), content_type = "application/octet-stream"),
        (status = 400, body = String), (status = 401, body = String),
        (status = 403, body = String), (status = 404, body = String),
        (status = 409, body = String, description = "Artifact unavailable"),
        (status = 410, body = String), (status = 500, body = String),
    )
)]
pub(crate) async fn download_run_tool_artifact(
    State(state): State<AppState>,
    guard: Guard<RunsRead>,
    Path((id, step, invocation, ordinal)): Path<(String, String, i32, i32)>,
    Query(query): Query<RunToolsAttemptQuery>,
) -> Result<Response, RunToolsError> {
    let run_id = super::parse_uuid(&id)?;
    let step_id = super::parse_uuid(&step)?;
    let attempt = super::required_attempt(query.attempt)?;
    super::validate_invocation(invocation)?;
    if !(1..=4).contains(&ordinal) {
        return Err(invalid("ordinal must be between 1 and 4"));
    }
    let mut tx = state.pool.begin().await.db()?;
    let parent =
        crate::run_journal::lock_step(&mut tx, step_id).await.map_err(super::journal_error)?;
    if parent != run_id {
        return Err(RunToolsError::StepNotFound);
    }
    if super::fence_exists(&mut tx, step_id, attempt).await? {
        return Err(RunToolsError::Cleaned);
    }
    let bytes: Option<Option<Vec<u8>>> = sqlx::query_scalar(
        "select content from run_tool_artifact where step_id=$1 and attempt=$2 and invocation=$3 and ordinal=$4",
    ).bind(step_id).bind(attempt).bind(invocation).bind(ordinal)
        .fetch_optional(&mut *tx).await.db()?;
    let bytes = bytes
        .ok_or(RunToolsError::ResultNotFound)?
        .ok_or_else(|| RunToolsError::Conflict("artifact is unavailable".to_owned()))?;
    let target = format!(
        "run {run_id} step {step_id} attempt {attempt} invocation {invocation} artifact {ordinal}"
    );
    super::insert_tool_audit(&mut tx, guard.principal_id, super::AUDIT_DOWNLOAD, &target, run_id)
        .await?;
    tx.commit().await.db()?;
    let filename = format!("tool-artifact-{run_id}-a{attempt}-i{invocation}-{ordinal}.bin");
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
            .expect("filename contains only canonical identifiers"),
    );
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok((headers, bytes).into_response())
}

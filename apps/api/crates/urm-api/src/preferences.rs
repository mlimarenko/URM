//! Per-principal product preferences.
//!
//! These routes need only an authenticated session: a principal changes their
//! own preference, never somebody else's, and no administrative permission is
//! involved. `telemetry_consent` is the browser analytics choice, so it can
//! follow the account across devices and repeated logins. A missing row (or a
//! NULL value) means the principal has not chosen yet.

use axum::{Json, Router, extract::State, http::StatusCode, response::IntoResponse, routing::get};
use serde::{Deserialize, Serialize};
use tower_sessions::Session;
use tracing::warn;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    AppState,
    auth::{self, principal::PrincipalAuthorization},
};

pub(crate) fn router() -> Router<AppState> {
    Router::new().route(
        "/api/me/preferences/telemetry-consent",
        get(get_telemetry_consent).put(put_telemetry_consent),
    )
}

/// Stored telemetry consent. The wire values are the contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TelemetryConsent {
    Granted,
    Denied,
}

impl TelemetryConsent {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::Denied => "denied",
        }
    }

    fn from_stored(value: &str) -> Result<Self, PreferenceError> {
        match value {
            "granted" => Ok(Self::Granted),
            "denied" => Ok(Self::Denied),
            _ => Err(PreferenceError::Database("invalid stored telemetry consent".to_owned())),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct TelemetryConsentResponse {
    /// `null` until the principal records a choice.
    consent: Option<TelemetryConsent>,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct TelemetryConsentInput {
    consent: TelemetryConsent,
}

#[utoipa::path(
    get,
    path = "/api/me/preferences/telemetry-consent",
    tag = "preferences",
    security(("session" = [])),
    responses(
        (status = 200, body = TelemetryConsentResponse),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn get_telemetry_consent(
    State(state): State<AppState>,
    session: Session,
) -> Result<Json<TelemetryConsentResponse>, PreferenceError> {
    let principal_id = principal_id(&session, &state).await?;
    let stored: Option<Option<String>> = sqlx::query_scalar(
        "select telemetry_consent from principal_preference where principal_id = $1",
    )
    .bind(principal_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| PreferenceError::Database(error.to_string()))?;
    let consent =
        stored.flatten().map(|value| TelemetryConsent::from_stored(&value)).transpose()?;
    Ok(Json(TelemetryConsentResponse { consent }))
}

#[utoipa::path(
    put,
    path = "/api/me/preferences/telemetry-consent",
    tag = "preferences",
    security(("session" = [])),
    request_body = TelemetryConsentInput,
    responses(
        (status = 200, body = TelemetryConsentResponse),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 422, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn put_telemetry_consent(
    State(state): State<AppState>,
    session: Session,
    Json(input): Json<TelemetryConsentInput>,
) -> Result<Json<TelemetryConsentResponse>, PreferenceError> {
    let principal_id = principal_id(&session, &state).await?;
    sqlx::query(
        "insert into principal_preference (principal_id, telemetry_consent) values ($1, $2) \
         on conflict (principal_id) do update \
         set telemetry_consent = excluded.telemetry_consent, updated_at = now()",
    )
    .bind(principal_id)
    .bind(input.consent.as_str())
    .execute(&state.pool)
    .await
    .map_err(|error| PreferenceError::Database(error.to_string()))?;
    Ok(Json(TelemetryConsentResponse { consent: Some(input.consent) }))
}

/// Resolves the caller from the session. The preference row is always keyed by
/// this principal, so one account can never read or change another's choice.
async fn principal_id(session: &Session, state: &AppState) -> Result<Uuid, PreferenceError> {
    let PrincipalAuthorization { principal_id, .. } =
        auth::principal::session_authorization(session, state).await.map_err(
            |error| match error {
                auth::AuthError::Unauthenticated => PreferenceError::Unauthenticated,
                auth::AuthError::Session(detail) => PreferenceError::Session(detail),
                _ => PreferenceError::Database("authorization snapshot failed".to_owned()),
            },
        )?;
    Ok(principal_id)
}

#[derive(Debug)]
pub(crate) enum PreferenceError {
    Unauthenticated,
    Session(String),
    Database(String),
}

impl IntoResponse for PreferenceError {
    fn into_response(self) -> axum::response::Response {
        let (status, message, failure) = match self {
            Self::Unauthenticated => (StatusCode::UNAUTHORIZED, "not authenticated", None),
            Self::Session(detail) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal error",
                Some(("preference session operation failed", detail)),
            ),
            Self::Database(detail) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal error",
                Some(("preference database operation failed", detail)),
            ),
        };
        if let Some((scope, detail)) = failure {
            warn!(%detail, "{}", scope);
        }
        (status, message).into_response()
    }
}

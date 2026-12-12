//! Bearer API-token authentication (URM-271).
//!
//! One credential for non-browser clients: `Authorization: Bearer
//! urm_<64 lowercase hex>`. The database stores only the SHA-256 digest
//! (`migrations/0001_init.sql`), and the token's `permissions` narrow the
//! principal's live RBAC snapshot rather than replacing it — a revoked role, a
//! changed group mapping or a re-verified principal takes effect on the next
//! request, exactly as it does for a browser session.

use axum::{
    extract::FromRequestParts,
    http::{
        HeaderMap, StatusCode,
        header::{AUTHORIZATION, WWW_AUTHENTICATE},
        request::Parts,
    },
    response::{IntoResponse, Response},
};
use sha2::{Digest as _, Sha256};
use sqlx::{PgPool, Row as _};
use tracing::warn;
use uuid::Uuid;

use super::{
    AuthState,
    principal::{self, PrincipalAuthorization},
};

/// Credential prefix of an issued token, before 64 lowercase hex digits.
const TOKEN_PREFIX: &str = "urm_";

/// Exact number of lowercase hex digits after [`TOKEN_PREFIX`].
const TOKEN_HEX_DIGITS: usize = 64;

/// HTTP authentication scheme carried in `Authorization`.
const BEARER_SCHEME: &str = "Bearer";

/// Value sent with every `401` so a client knows which scheme to present.
const WWW_AUTHENTICATE_VALUE: &str = "Bearer";

/// Why a request carried no usable API-token credential.
#[derive(Debug)]
pub(crate) enum TokenError {
    /// Missing, malformed, unknown, revoked or expired credential.
    Unauthorized,
    /// The database could not answer; the caller is not at fault.
    Database(String),
}

/// Issues one new plaintext token and the digest to store for it.
///
/// The plaintext value is returned exactly once, to the session that created
/// it; nothing else in the process stores or logs it.
pub(crate) fn issue() -> (String, Vec<u8>) {
    let token = format!("{TOKEN_PREFIX}{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let digest = token_digest(&token);
    (token, digest)
}

fn token_digest(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// Authenticates one request from its headers.
///
/// Returns the live authorization snapshot with the token's permission subset:
/// the principal's role and evidence stay the database's, and only permissions
/// both the token and the live RBAC catalog grant survive.
///
/// # Errors
///
/// [`TokenError::Unauthorized`] for any missing or unusable credential, and
/// [`TokenError::Database`] when the lookup itself fails.
pub(crate) async fn authenticate(
    pool: &PgPool,
    auth: &AuthState,
    headers: &HeaderMap,
) -> Result<PrincipalAuthorization, TokenError> {
    let token = bearer_token(headers).ok_or(TokenError::Unauthorized)?;
    let digest = token_digest(&token);
    let row = sqlx::query(
        "select id, principal_id, permissions from api_token \
         where token_hash=$1 and revoked_at is null \
           and (expires_at is null or expires_at > now())",
    )
    .bind(digest.as_slice())
    .fetch_optional(pool)
    .await
    .map_err(|error| TokenError::Database(error.to_string()))?
    .ok_or(TokenError::Unauthorized)?;

    let principal_id: Uuid = row.get("principal_id");
    let granted: Vec<String> = row.get("permissions");
    let token_id: Uuid = row.get("id");
    let authority =
        principal::ExecutionAuthority::ApiToken { token_id, permission_ceiling: granted };
    let mut authorization = principal::resolve_execution_authorization(
        pool,
        auth.authorization_context(),
        principal_id,
        &authority,
    )
    .await
    .map_err(|error| TokenError::Database(error.to_string()))?
    .ok_or(TokenError::Unauthorized)?;
    authorization.execution_authority = principal::ExecutionAuthority::ApiToken {
        token_id,
        permission_ceiling: authorization.permissions.clone(),
    };

    // Best-effort: a failed touch must not turn a valid credential into an
    // error response, and the timestamp is diagnostic metadata only.
    let _ = sqlx::query("update api_token set last_used_at=now() where token_hash=$1")
        .bind(digest.as_slice())
        .execute(pool)
        .await;

    Ok(authorization)
}

/// Extracts the one `Authorization: Bearer <token>` value, if the request
/// carries exactly one well-formed credential.
fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    let value = std::str::from_utf8(value.as_bytes()).ok()?;
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case(BEARER_SCHEME) || !is_well_formed(token) {
        return None;
    }
    Some(token.to_owned())
}

/// `urm_` followed by exactly 64 lowercase hex digits, nothing else.
fn is_well_formed(token: &str) -> bool {
    token.strip_prefix(TOKEN_PREFIX).is_some_and(|digits| {
        digits.len() == TOKEN_HEX_DIGITS
            && digits.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// Bearer-authenticated request identity for endpoints that accept no session.
pub(crate) struct BearerCredential(PrincipalAuthorization);

impl BearerCredential {
    pub(crate) fn authorization(&self) -> &PrincipalAuthorization {
        &self.0
    }
}

impl FromRequestParts<crate::AppState> for BearerCredential {
    type Rejection = TokenError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &crate::AppState,
    ) -> Result<Self, Self::Rejection> {
        authenticate(&state.pool, &state.auth, &parts.headers).await.map(Self)
    }
}

impl TokenError {
    fn classify(self) -> (StatusCode, &'static str, Option<String>) {
        match self {
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "not authenticated", None),
            Self::Database(detail) => {
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error", Some(detail))
            }
        }
    }
}

impl IntoResponse for TokenError {
    fn into_response(self) -> Response {
        let (status, message, failure) = self.classify();
        if let Some(detail) = failure {
            warn!(%detail, "API token authentication failed");
        }
        let response = (status, message).into_response();
        if status == StatusCode::UNAUTHORIZED {
            let (mut parts, body) = response.into_parts();
            parts.headers.insert(
                WWW_AUTHENTICATE,
                axum::http::HeaderValue::from_static(WWW_AUTHENTICATE_VALUE),
            );
            return Response::from_parts(parts, body);
        }
        response
    }
}

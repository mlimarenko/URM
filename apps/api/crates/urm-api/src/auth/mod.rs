//! Authentication (docs/en/security.md): OIDC authorization-code + PKCE against the
//! configured issuer, group → role resolution against
//! `group_role_mapping` (`migrations/0001_init.sql`), and a
//! server-side session ([`PgSessionStore`]) so `logout` actually revokes
//! access instead of only asking a browser to forget a cookie.
//!
//! Authorization is resolved live from durable verified principal evidence; browser
//! sessions contain authentication references only.

mod claims;
mod config;
pub(crate) mod local;
pub mod principal;
pub(crate) mod rate_limit;
pub(crate) mod token;

use principal::RoleResolution;
mod session_store;

pub use claims::{
    OidcProviderAdditionalMetadata, UrmAdditionalClaims, UrmClient, UrmDiscoveredClient,
    UrmIdTokenClaims, UrmProviderMetadata,
};
pub use config::{
    AuthConfig, AuthConfigError, LocalAdminConfig, OidcConfig, TRUSTED_PROXY_CIDRS_ENV,
    TrustedProxies,
};
pub use local::provision_local_admin;
pub use session_store::PgSessionStore;

use std::{
    error::Error,
    fmt,
    sync::RwLock,
    time::{Duration, Instant},
};

use axum::{
    Router,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Redirect},
    routing::{get, post},
};
use openidconnect::{
    AuthUrl, AuthorizationCode, ClientId, ClientSecret, CsrfToken, IssuerUrl, JsonWebKeySetUrl,
    Nonce, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, ResponseTypes, Scope, TokenResponse,
    TokenUrl,
    core::{
        CoreAuthenticationFlow, CoreJwsSigningAlgorithm, CoreResponseType,
        CoreSubjectIdentifierType,
    },
};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tower_sessions::Session;
use tracing::warn;
use utoipa::ToSchema;

use crate::AppState;

/// Session key holding the CSRF token issued at [`login`], consumed by
/// [`callback`].
const SESSION_OIDC_CSRF: &str = "oidc_csrf";
/// Session key holding the nonce issued at [`login`], consumed by [`callback`].
const SESSION_OIDC_NONCE: &str = "oidc_nonce";
/// Session key holding the PKCE verifier issued at [`login`], consumed by
/// [`callback`].
const SESSION_OIDC_PKCE_VERIFIER: &str = "oidc_pkce_verifier";

/// Session key holding the authenticated principal's id, set by [`callback`].
/// Read by `rbac::Guard` — shared crate-wide rather than duplicated as a
/// second string literal.
pub(crate) const SESSION_PRINCIPAL_ID: &str = "principal_id";

/// Enabled authentication methods and the discovered OIDC client, when configured.
///
/// Built once at startup via [`AuthState::discover`] (production) so that
/// per-request handlers never perform discovery; kept separate from
/// `AppState` because it carries no [`sqlx::PgPool`] of its own.
pub struct AuthState {
    oidc: Option<OidcState>,
    local_enabled: bool,
}

const OIDC_REFRESH_COOLDOWN: Duration = Duration::from_secs(30);

struct DiscoveredOidc {
    client: UrmDiscoveredClient,
    end_session_endpoint: Option<String>,
    refreshed_at: Instant,
}

struct OidcState {
    config: OidcConfig,
    http_client: openidconnect::reqwest::Client,
    discovered: RwLock<DiscoveredOidc>,
    refresh_lock: Mutex<()>,
}

impl OidcState {
    fn client(&self) -> UrmDiscoveredClient {
        self.discovered.read().expect("oidc discovery lock").client.clone()
    }

    fn end_session_endpoint(&self) -> Option<String> {
        self.discovered.read().expect("oidc discovery lock").end_session_endpoint.clone()
    }

    async fn refresh_if_stale(&self) -> bool {
        let stale = {
            let guard = self.discovered.read().expect("oidc discovery lock");
            guard.refreshed_at.elapsed() >= OIDC_REFRESH_COOLDOWN
        };
        if !stale {
            return false;
        }
        let _refresh_guard = self.refresh_lock.lock().await;
        let still_stale = {
            let guard = self.discovered.read().expect("oidc discovery lock");
            guard.refreshed_at.elapsed() >= OIDC_REFRESH_COOLDOWN
        };
        if !still_stale {
            return true;
        }
        match discover_oidc_bundle(&self.http_client, &self.config).await {
            Ok(bundle) => {
                *self.discovered.write().expect("oidc discovery lock") = bundle;
                true
            }
            Err(error) => {
                warn!(error = %error, "failed to refresh OIDC discovery/JWKS metadata");
                false
            }
        }
    }
}

/// [`AuthState::discover`] failed.
#[derive(Debug)]
pub struct AuthDiscoveryError(String);

impl fmt::Display for AuthDiscoveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl Error for AuthDiscoveryError {}

async fn discover_oidc_bundle(
    http_client: &openidconnect::reqwest::Client,
    config: &OidcConfig,
) -> Result<DiscoveredOidc, AuthDiscoveryError> {
    let issuer = IssuerUrl::new(config.issuer.clone())
        .map_err(|error| AuthDiscoveryError(format!("{} is not a URL: {error}", config.issuer)))?;
    let metadata = UrmProviderMetadata::discover_async(issuer, http_client)
        .await
        .map_err(|error| AuthDiscoveryError(format!("OIDC discovery failed: {error}")))?;
    let end_session_endpoint = metadata.additional_metadata().end_session_endpoint.clone();

    let redirect_uri = RedirectUrl::new(config.redirect_uri.clone()).map_err(|error| {
        AuthDiscoveryError(format!("{} is not a URL: {error}", config.redirect_uri))
    })?;
    let client = UrmClient::from_provider_metadata(
        metadata,
        ClientId::new(config.client_id.clone()),
        config.client_secret.clone().map(ClientSecret::new),
    )
    .set_redirect_uri(redirect_uri);

    Ok(DiscoveredOidc { client, end_session_endpoint, refreshed_at: Instant::now() })
}

impl AuthState {
    /// Non-secret context for durable authorization, including out-of-session API checks.
    #[must_use]
    pub fn authorization_context(&self) -> principal::AuthorizationContext<'_> {
        principal::AuthorizationContext {
            issuer: self.oidc.as_ref().map(|oidc| oidc.config.issuer.as_str()),
            local_enabled: self.local_enabled,
        }
    }

    /// Optional RP-initiated logout endpoint discovered from OIDC metadata.
    #[must_use]
    pub fn end_session_endpoint(&self) -> Option<String> {
        self.oidc.as_ref().and_then(OidcState::end_session_endpoint)
    }
    /// Fetches the issuer's `OpenID` Connect Discovery document and builds the
    /// client used for the whole process lifetime.
    ///
    /// # Errors
    ///
    /// Returns [`AuthDiscoveryError`] when the HTTP client cannot be built,
    /// `config.issuer`/`config.redirect_uri` are not valid URLs, or discovery
    /// against the issuer fails.
    pub async fn discover(config: &AuthConfig) -> Result<Self, AuthDiscoveryError> {
        let Some(oidc_config) = config.oidc.as_ref() else {
            return Ok(Self { oidc: None, local_enabled: config.local_admin.is_some() });
        };
        let oidc = Self::discover_oidc(oidc_config).await?;
        Ok(Self { oidc: Some(oidc), local_enabled: config.local_admin.is_some() })
    }

    async fn discover_oidc(config: &OidcConfig) -> Result<OidcState, AuthDiscoveryError> {
        let http_client = openidconnect::reqwest::ClientBuilder::new()
            // Following redirects on the token/discovery endpoints opens the
            // client up to SSRF; the crate's own documented setup disables it.
            .redirect(openidconnect::reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| {
                AuthDiscoveryError(format!("failed to build the HTTP client: {error}"))
            })?;

        let bundle = discover_oidc_bundle(&http_client, config).await?;
        Ok(OidcState {
            config: config.clone(),
            http_client,
            discovered: RwLock::new(bundle),
            refresh_lock: Mutex::new(()),
        })
    }

    /// Builds an [`AuthState`] whose client is never discovered against a
    /// real issuer — for integration tests (`tests/operational_endpoints.rs`)
    /// that need a router to exist but do not exercise `/api/auth/*`
    /// themselves, so they must not require a live OIDC provider to run.
    #[doc(hidden)]
    #[must_use]
    pub fn stub() -> Self {
        let metadata = UrmProviderMetadata::new(
            IssuerUrl::new("http://oidc.invalid".to_owned()).expect("a static URL literal parses"),
            AuthUrl::new("http://oidc.invalid/authorize".to_owned())
                .expect("a static URL literal parses"),
            JsonWebKeySetUrl::new("http://oidc.invalid/jwks".to_owned())
                .expect("a static URL literal parses"),
            vec![ResponseTypes::new(vec![CoreResponseType::Code])],
            vec![CoreSubjectIdentifierType::Public],
            vec![CoreJwsSigningAlgorithm::RsaSsaPssSha256],
            OidcProviderAdditionalMetadata::default(),
        )
        .set_token_endpoint(Some(
            TokenUrl::new("http://oidc.invalid/token".to_owned())
                .expect("a static URL literal parses"),
        ));

        let client = UrmClient::from_provider_metadata(
            metadata,
            ClientId::new("stub".to_owned()),
            Some(ClientSecret::new("stub".to_owned())),
        )
        .set_redirect_uri(
            RedirectUrl::new("http://oidc.invalid/callback".to_owned())
                .expect("a static URL literal parses"),
        );

        Self {
            oidc: Some(OidcState {
                config: OidcConfig {
                    issuer: "http://oidc.invalid".into(),
                    client_id: "stub".into(),
                    client_secret: Some("stub".into()),
                    redirect_uri: "http://oidc.invalid/callback".into(),
                    scopes: vec!["profile".into(), "email".into()],
                    groups_claim: "groups".into(),
                    display_name_claim: "preferred_username".into(),
                },
                http_client: openidconnect::reqwest::Client::new(),
                discovered: RwLock::new(DiscoveredOidc {
                    client,
                    end_session_endpoint: None,
                    refreshed_at: Instant::now(),
                }),
                refresh_lock: Mutex::new(()),
            }),
            local_enabled: false,
        }
    }
}

/// Mounts the `/api/auth/*` routes onto `router`.
pub(crate) fn router(trusted_proxies: TrustedProxies) -> Router<AppState> {
    let login_limiter = rate_limit::LoginRateLimiter::new(trusted_proxies.clone());
    Router::new()
        .route(
            "/api/auth/login",
            get(login)
                .layer(axum::middleware::from_fn_with_state(login_limiter, rate_limit::enforce)),
        )
        .route("/api/auth/callback", get(callback))
        .route("/api/auth/logout", post(logout).layer(axum::extract::DefaultBodyLimit::max(2048)))
        .route("/api/auth/me", get(me))
        .merge(local::router(trusted_proxies))
}

/// Starts the login flow: generates PKCE/CSRF/nonce, stashes them in the
/// pre-authentication session, and redirects to the provider's authorization
/// endpoint.
#[utoipa::path(
    get,
    path = "/api/auth/login",
    tag = "auth",
    responses(
        (status = 303, description = "Redirect to OIDC provider"),
        (status = 429, description = "Login rate limit exceeded", body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, description = "Internal error", body = String, content_type = "text/plain; charset=utf-8"),
        (status = 503, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn login(
    State(state): State<AppState>,
    session: Session,
) -> Result<Redirect, AuthError> {
    let oidc = state.auth.oidc.as_ref().ok_or(AuthError::MethodUnavailable)?;
    let (pkce_challenge, pkce_verifier) = PkceCodeChallenge::new_random_sha256();

    let client = oidc.client();
    let mut auth_request = client.authorize_url(
        CoreAuthenticationFlow::AuthorizationCode,
        CsrfToken::new_random,
        Nonce::new_random,
    );
    for scope in &oidc.config.scopes {
        auth_request = auth_request.add_scope(Scope::new(scope.clone()));
    }
    let (auth_url, csrf_token, nonce) = auth_request.set_pkce_challenge(pkce_challenge).url();

    session
        .insert(SESSION_OIDC_CSRF, csrf_token.secret())
        .await
        .map_err(|error| AuthError::Session(error.to_string()))?;
    session
        .insert(SESSION_OIDC_NONCE, nonce.secret())
        .await
        .map_err(|error| AuthError::Session(error.to_string()))?;
    session
        .insert(SESSION_OIDC_PKCE_VERIFIER, pkce_verifier.secret())
        .await
        .map_err(|error| AuthError::Session(error.to_string()))?;

    Ok(Redirect::to(auth_url.as_str()))
}

#[derive(Debug, Deserialize)]
pub(crate) struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

/// Completes the login flow: verifies `state`, exchanges `code`, verifies the
/// ID token, resolves a role from the `groups` claim, upserts the principal,
/// records the login in `audit_event`, and starts an authenticated session.
///
/// Redirects to `/?auth=denied` — and starts no authenticated session — when
/// none of the principal's groups have a [`migrations/0001_init.sql`]
/// mapping row.
#[utoipa::path(
    get,
    path = "/api/auth/callback",
    tag = "auth",
    params(
        ("code" = Option<String>, Query),
        ("state" = Option<String>, Query),
        ("error" = Option<String>, Query),
        ("error_description" = Option<String>, Query),
    ),
    responses(
        (status = 303, description = "Redirect to `/` (authenticated) or `/?auth=denied` (no group_role_mapping row matches)"),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 502, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 503, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn callback(
    State(state): State<AppState>,
    session: Session,
    Query(query): Query<CallbackQuery>,
) -> Result<Redirect, AuthError> {
    let oidc = state.auth.oidc.as_ref().ok_or(AuthError::MethodUnavailable)?;
    if let Some(error) = query.error {
        return Err(AuthError::Provider(error, query.error_description));
    }
    let code = query.code.ok_or(AuthError::MissingCode)?;
    let returned_state = query.state.ok_or(AuthError::MissingState)?;

    let expected_csrf: String = session
        .remove(SESSION_OIDC_CSRF)
        .await
        .map_err(|error| AuthError::Session(error.to_string()))?
        .ok_or(AuthError::ExpiredLoginAttempt)?;
    if returned_state != expected_csrf {
        return Err(AuthError::StateMismatch);
    }
    let nonce_secret: String = session
        .remove(SESSION_OIDC_NONCE)
        .await
        .map_err(|error| AuthError::Session(error.to_string()))?
        .ok_or(AuthError::ExpiredLoginAttempt)?;
    let pkce_verifier: String = session
        .remove(SESSION_OIDC_PKCE_VERIFIER)
        .await
        .map_err(|error| AuthError::Session(error.to_string()))?
        .ok_or(AuthError::ExpiredLoginAttempt)?;
    let nonce = Nonce::new(nonce_secret);

    // Persist the removal now, not at the end of the request: tower-sessions'
    // middleware skips its own end-of-request save whenever the response is a
    // 5xx (`Session::flush`'s sibling, `save`, is exactly what runs there —
    // see `tower-sessions-core::ServiceInner::call`), and every failure past
    // this point (token exchange, claims verification, the DB writes below)
    // maps to a 502/500. Without this, an upstream 5xx would leave the CSRF
    // token, nonce and PKCE verifier just removed above readable again from
    // this same session row until it expires.
    session.save().await.map_err(|error| AuthError::Session(error.to_string()))?;

    let client = oidc.client();
    let token_response = client
        .exchange_code(AuthorizationCode::new(code))
        .map_err(|error| AuthError::TokenExchange(error.to_string()))?
        .set_pkce_verifier(PkceCodeVerifier::new(pkce_verifier))
        .request_async(&oidc.http_client)
        .await
        .map_err(|error| AuthError::TokenExchange(error.to_string()))?;

    let id_token = token_response.id_token().ok_or(AuthError::MissingIdToken)?;
    let initial_claims = {
        let verifier = client.id_token_verifier();
        id_token.claims(&verifier, &nonce).cloned()
    };
    let claims = match initial_claims {
        Ok(claims) => claims,
        Err(_) if oidc.refresh_if_stale().await => {
            let refreshed_client = oidc.client();
            let verifier = refreshed_client.id_token_verifier();
            id_token
                .claims(&verifier, &nonce)
                .map_err(|_| AuthError::ClaimsVerification("verified token rejected".into()))?
                .clone()
        }
        Err(_) => return Err(AuthError::ClaimsVerification("verified token rejected".into())),
    };

    let subject = claims.subject().as_str().to_owned();
    let display_name = resolve_display_name(&claims, &oidc.config.display_name_claim, &subject);
    let groups = claims.additional_claims().extract_groups(&oidc.config.groups_claim);

    let principal_id = principal::record_oidc_evidence(
        &state.pool,
        principal::VerifiedOidcEvidence {
            issuer: claims.issuer().as_str(),
            subject: &subject,
            display_name: &display_name,
            groups,
            issued_at: claims.issue_time().timestamp(),
        },
    )
    .await?;
    start_session(&session, principal_id, None).await?;

    Ok(Redirect::to("/"))
}

fn resolve_display_name(claims: &UrmIdTokenClaims, claim_name: &str, subject: &str) -> String {
    let from_claim = |name: &str| -> Option<String> {
        match name {
            "preferred_username" => {
                claims.preferred_username().map(|value| value.as_str().to_owned())
            }
            "name" => claims
                .name()
                .and_then(|localized| localized.get(None))
                .map(|value| value.as_str().to_owned()),
            "email" => claims.email().map(|value| value.as_str().to_owned()),
            _ => claims.additional_claims().extract_string_claim(name),
        }
    };
    from_claim(claim_name)
        .filter(|value| !value.trim().is_empty())
        .or_else(|| claims.preferred_username().map(|value| value.as_str().to_owned()))
        .or_else(|| {
            claims
                .name()
                .and_then(|localized| localized.get(None))
                .map(|value| value.as_str().to_owned())
        })
        .unwrap_or_else(|| subject.to_owned())
}

async fn start_session(
    session: &Session,
    principal_id: uuid::Uuid,
    local_version: Option<uuid::Uuid>,
) -> Result<(), AuthError> {
    session.clear().await;
    session.cycle_id().await.map_err(|error| AuthError::Session(error.to_string()))?;
    session
        .insert(SESSION_PRINCIPAL_ID, principal_id.to_string())
        .await
        .map_err(|error| AuthError::Session(error.to_string()))?;
    session
        .insert(local::SESSION_AUTH_CSRF, uuid::Uuid::new_v4().to_string())
        .await
        .map_err(|error| AuthError::Session(error.to_string()))?;
    if let Some(version) = local_version {
        session
            .insert(local::SESSION_LOCAL_CREDENTIAL_VERSION, version.to_string())
            .await
            .map_err(|error| AuthError::Session(error.to_string()))?;
    }
    Ok(())
}

fn role_for_login(resolution: RoleResolution) -> Result<String, AuthError> {
    match resolution {
        RoleResolution::Granted(role) => Ok(role),
        RoleResolution::Unmapped => Err(AuthError::NoRoleMapped),
        RoleResolution::Ambiguous => Err(AuthError::AmbiguousRoleMapping),
    }
}

/// Maximum length of an attacker-controlled value after sanitization, in
/// characters.
const MAX_LOG_VALUE_CHARS: usize = 200;

/// Prepares an attacker-controlled value for a log line: strips
/// control characters — newlines above all, since `tracing` does not escape
/// them and `?error=a%0ANEW%20FAKE%20LINE` would otherwise forge a second
/// log line — and truncates to [`MAX_LOG_VALUE_CHARS`] so a single query
/// parameter cannot flood the log.
fn sanitize_log_value(value: &str) -> String {
    value.chars().filter(|character| !character.is_control()).take(MAX_LOG_VALUE_CHARS).collect()
}

/// The authenticated principal's identity and role from the session, plus the
/// current role's effective permissions from the same catalog used by `Guard`.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct Profile {
    subject: String,
    display_name: String,
    role: Option<String>,
    permissions: Vec<String>,
}

#[utoipa::path(
    get,
    path = "/api/auth/me",
    tag = "auth",
    security(("session" = [])),
    responses(
        (status = 200, body = Profile),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn me(
    State(state): State<AppState>,
    session: Session,
) -> Result<axum::Json<Profile>, AuthError> {
    let authorization = principal::session_authorization(&session, &state).await?;
    Ok(axum::Json(Profile {
        subject: authorization.subject,
        display_name: authorization.display_name,
        role: authorization.role,
        permissions: authorization.permissions,
    }))
}

/// Ends the session server-side ([`Session::flush`]) so the credential is
/// actually revoked, not merely asked to be forgotten by the client.
#[utoipa::path(
    post,
    path = "/api/auth/logout",
    tag = "auth",
    security(("session" = [])),
    request_body = local::CsrfChallenge,
    responses(
        (status = 204, description = "Session deleted"),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 413, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 415, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 422, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn logout(
    session: Session,
    axum::Json(challenge): axum::Json<local::CsrfChallenge>,
) -> Result<StatusCode, AuthError> {
    local::check_csrf(&session, &challenge.csrf_token).await?;
    session.flush().await.map_err(|error| AuthError::Session(error.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug)]
pub(crate) enum AuthError {
    Provider(String, Option<String>),
    MissingCode,
    MissingState,
    ExpiredLoginAttempt,
    StateMismatch,
    TokenExchange(String),
    MissingIdToken,
    ClaimsVerification(String),
    NoRoleMapped,
    AmbiguousRoleMapping,
    Unauthenticated,
    Database(String),
    Session(String),
    MethodUnavailable,
    InvalidCredentials,
    InvalidCsrf,
    TooManyAttempts,
}

enum AuthFailure {
    Provider { error: String, description: Option<String> },
    Detail { scope: &'static str, detail: String },
}

fn log_auth_failure(failure: AuthFailure) {
    match failure {
        AuthFailure::Provider { error, description } => {
            log_provider_decline(&error, description.as_deref());
        }
        AuthFailure::Detail { scope, detail } => {
            log_auth_detail(scope, &detail);
        }
    }
}

fn log_provider_decline(error: &str, description: Option<&str>) {
    warn!(%error, description = ?description, "OIDC provider declined authorization");
}

fn log_auth_detail(scope: &str, detail: &str) {
    warn!(%detail, "{}", scope);
}

impl AuthError {
    /// Separate response classification from logging so the provider's two
    /// sanitized fields retain their names in the emitted event.
    fn classify(self) -> (StatusCode, String, Option<AuthFailure>) {
        match self {
            Self::MethodUnavailable => {
                (StatusCode::SERVICE_UNAVAILABLE, "authentication method unavailable".into(), None)
            }
            Self::InvalidCredentials => {
                (StatusCode::UNAUTHORIZED, "invalid credentials".into(), None)
            }
            Self::InvalidCsrf => (StatusCode::FORBIDDEN, "invalid CSRF token".into(), None),
            Self::TooManyAttempts => {
                (StatusCode::TOO_MANY_REQUESTS, "too many login attempts".into(), None)
            }
            Self::Provider(error, description) => {
                // `error`/`error_description` are attacker-controlled query
                // parameters — the callback has not yet checked `code`/
                // `state` at this point, so any caller can supply them.
                // Logged, not reflected, like every other branch here; both
                // values are sanitized first: `tracing` does not
                // escape newlines, so a raw value would forge extra log
                // lines, and an unbounded value would flood the log.
                let error = sanitize_log_value(&error);
                (
                    StatusCode::BAD_REQUEST,
                    "provider declined authorization".to_owned(),
                    Some(AuthFailure::Provider {
                        error,
                        description: description.as_deref().map(sanitize_log_value),
                    }),
                )
            }
            Self::MissingCode | Self::MissingState => {
                (StatusCode::BAD_REQUEST, "callback is missing code or state".to_owned(), None)
            }
            Self::ExpiredLoginAttempt => (
                StatusCode::BAD_REQUEST,
                "login attempt expired or was already completed".to_owned(),
                None,
            ),
            Self::StateMismatch => (
                StatusCode::BAD_REQUEST,
                "state does not match the issued login attempt".to_owned(),
                None,
            ),
            Self::TokenExchange(detail) => (
                StatusCode::BAD_GATEWAY,
                "token exchange with the identity provider failed".to_owned(),
                Some(AuthFailure::Detail { scope: "OIDC token exchange failed", detail }),
            ),
            Self::MissingIdToken => (
                StatusCode::BAD_GATEWAY,
                "identity provider did not return an ID token".to_owned(),
                None,
            ),
            Self::ClaimsVerification(detail) => (
                StatusCode::BAD_GATEWAY,
                "ID token verification failed".to_owned(),
                Some(AuthFailure::Detail {
                    scope: "OIDC ID token claims verification failed",
                    detail,
                }),
            ),
            // Handled by the early return in `into_response`; the client never
            // sees this arm.
            Self::NoRoleMapped | Self::AmbiguousRoleMapping => {
                (StatusCode::FORBIDDEN, "login denied".to_owned(), None)
            }
            Self::Unauthenticated => {
                (StatusCode::UNAUTHORIZED, "not authenticated".to_owned(), None)
            }
            Self::Database(detail) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal error".to_owned(),
                Some(AuthFailure::Detail {
                    scope: "auth callback database operation failed",
                    detail,
                }),
            ),
            Self::Session(detail) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal error".to_owned(),
                Some(AuthFailure::Detail { scope: "session store operation failed", detail }),
            ),
        }
    }
}

impl IntoResponse for AuthError {
    fn into_response(self) -> axum::response::Response {
        // A bare-text 403 here used to land a browser on a blank page with
        // an English sentence and no way back — indistinguishable, from the
        // user's side, from "the sign-in button did nothing". The
        // refusal itself is unchanged: no *authenticated* session is
        // created before this point — `login` has already persisted an
        // anonymous pre-auth session (CSRF/nonce/PKCE) and this early
        // return runs before any `principal`/role is written into it — so
        // sending the browser back to the SPA changes nothing about who
        // gets in — only where a human lands to be told why they did not.
        // `/` renders the `?auth=denied` banner explaining the fix (map the
        // group to a role in Настройки) without leaking the refused subject
        // or its groups.
        if matches!(&self, Self::NoRoleMapped | Self::AmbiguousRoleMapping) {
            return Redirect::to("/?auth=denied").into_response();
        }
        let (status, message, failure) = self.classify();
        if let Some(failure) = failure {
            log_auth_failure(failure);
        }
        (status, message).into_response()
    }
}

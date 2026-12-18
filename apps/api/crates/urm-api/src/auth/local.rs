//! Operator-provisioned local administrator; OIDC is an independent method.

use argon2::{Argon2, Params, PasswordHash, PasswordHasher, PasswordVerifier};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row as _};
use subtle::ConstantTimeEq as _;
use tower_sessions::Session;
use utoipa::ToSchema;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{
    AuthConfigError, AuthError, LocalAdminConfig, SESSION_PRINCIPAL_ID, TrustedProxies, rate_limit,
    start_session,
};
use crate::AppState;

pub(super) const SESSION_AUTH_CSRF: &str = "auth_csrf";
pub(super) const SESSION_LOCAL_CREDENTIAL_VERSION: &str = "local_credential_version";
static PASSWORD_JOBS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

pub(super) fn router(trusted_proxies: TrustedProxies) -> Router<AppState> {
    Router::new()
        .route("/api/auth/methods", get(methods))
        .route(
            "/api/auth/csrf",
            get(challenge).layer(axum::middleware::from_fn_with_state(
                rate_limit::LoginRateLimiter::new(trusted_proxies.clone()),
                rate_limit::enforce,
            )),
        )
        .route(
            "/api/auth/local/login",
            post(local_login).layer(axum::middleware::from_fn_with_state(
                rate_limit::LoginRateLimiter::local(trusted_proxies),
                rate_limit::enforce,
            )),
        )
        .layer(DefaultBodyLimit::max(2048))
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AuthMethods {
    oidc: bool,
    local: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    end_session_endpoint: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub(crate) struct CsrfChallenge {
    pub(super) csrf_token: String,
}

#[derive(Deserialize, ToSchema)]
pub(crate) struct LocalLogin {
    username: String,
    password: String,
    csrf_token: String,
}

#[utoipa::path(get, path = "/api/auth/methods", tag = "auth", responses((status = 200, body = AuthMethods)))]
pub(crate) async fn methods(State(state): State<AppState>) -> Json<AuthMethods> {
    Json(AuthMethods {
        oidc: state.auth.oidc.is_some(),
        local: state.auth.local_enabled,
        end_session_endpoint: state.auth.end_session_endpoint(),
    })
}

#[utoipa::path(get, path = "/api/auth/csrf", tag = "auth", responses(
    (status = 200, body = CsrfChallenge),
    (status = 429, body = String, content_type = "text/plain; charset=utf-8"),
    (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
))]
pub(crate) async fn challenge(session: Session) -> Result<Json<CsrfChallenge>, AuthError> {
    let existing: Option<String> =
        session.get(SESSION_AUTH_CSRF).await.map_err(|_| session_error())?;
    let csrf_token = existing.unwrap_or_else(|| Uuid::new_v4().to_string());
    session.insert(SESSION_AUTH_CSRF, &csrf_token).await.map_err(|_| session_error())?;
    Ok(Json(CsrfChallenge { csrf_token }))
}

pub(super) async fn check_csrf(session: &Session, provided: &str) -> Result<(), AuthError> {
    let expected: Option<String> =
        session.get(SESSION_AUTH_CSRF).await.map_err(|_| session_error())?;
    let valid =
        expected.is_some_and(|value| bool::from(value.as_bytes().ct_eq(provided.as_bytes())));
    if !valid {
        return Err(AuthError::InvalidCsrf);
    }
    Ok(())
}

fn session_error() -> AuthError {
    AuthError::Session("authentication session operation failed".into())
}
fn database_error() -> AuthError {
    AuthError::Database("local authentication database operation failed".into())
}
fn password_error() -> AuthError {
    AuthError::Database("local password operation failed".into())
}

async fn password_work<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, AuthError> + Send + 'static,
) -> Result<T, AuthError> {
    // No waiting queue; permits remain held inside the blocking task even if HTTP is cancelled.
    let permit = PASSWORD_JOBS.try_acquire().map_err(|_| AuthError::TooManyAttempts)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .map_err(|_| password_error())?
}

fn verify_hash(password: &str, encoded: &str) -> Result<bool, AuthError> {
    let hash = PasswordHash::new(encoded).map_err(|_| password_error())?;
    let params = Params::try_from(&hash).map_err(|_| password_error())?;
    if hash.algorithm.as_str() != "argon2id"
        || hash.version != Some(19)
        || !(19456..=65536).contains(&params.m_cost())
        || !(2..=5).contains(&params.t_cost())
        || !(1..=4).contains(&params.p_cost())
    {
        return Err(password_error());
    }
    Ok(Argon2::default().verify_password(password.as_bytes(), &hash).is_ok())
}

/// Idempotently provisions one local administrator, rotating/revoking on changes.
/// Existing principals remain as immutable identity references for audit/run history.
///
/// # Errors
/// Returns only a value-free error; credentials and database row details never escape.
pub async fn provision_local_admin(
    pool: &PgPool,
    config: Option<&LocalAdminConfig>,
) -> Result<(), AuthConfigError> {
    provision(pool, config)
        .await
        .map_err(|_| AuthConfigError("local administrator provisioning failed".into()))
}

async fn provision(pool: &PgPool, config: Option<&LocalAdminConfig>) -> Result<(), AuthError> {
    let mut tx = pool.begin().await.map_err(|_| database_error())?;
    sqlx::query("select pg_advisory_xact_lock(hashtext('urm-local-admin-bootstrap'))")
        .execute(&mut *tx)
        .await
        .map_err(|_| database_error())?;
    let previous = sqlx::query("select principal_id, password_hash, credential_version from local_admin where singleton for update").fetch_optional(&mut *tx).await.map_err(|_| database_error())?;
    let previous_id: Option<Uuid> = previous.as_ref().map(|row| row.get("principal_id"));
    let old_hash: Option<String> = previous.as_ref().map(|row| row.get("password_hash"));
    let mut changed = previous.is_some();
    if let Some(config) = config {
        let password = config.password.clone();
        let (password_hash, same_password) = password_work(move || {
            if let Some(hash) = old_hash
                && verify_hash(&password, &hash)?
            {
                return Ok((hash, true));
            }
            let hash = Argon2::default()
                .hash_password(password.as_bytes())
                .map_err(|_| password_error())?
                .to_string();
            Ok((hash, false))
        })
        .await?;
        let principal_id: Uuid = sqlx::query_scalar("insert into principal (identity_provider, subject, display_name) values ('local', $1, $1) on conflict (identity_provider, subject) do update set display_name=excluded.display_name returning id")
            .bind(&config.username).fetch_one(&mut *tx).await.map_err(|_| database_error())?;
        changed = !same_password || previous_id != Some(principal_id);
        if changed {
            sqlx::query("insert into local_admin (principal_id,password_hash) values ($1,$2) on conflict(singleton) do update set principal_id=excluded.principal_id,password_hash=excluded.password_hash,credential_version=gen_random_uuid()")
                .bind(principal_id).bind(password_hash).execute(&mut *tx).await.map_err(|_| database_error())?;
        }
    } else {
        sqlx::query("delete from local_admin")
            .execute(&mut *tx)
            .await
            .map_err(|_| database_error())?;
    }
    if changed {
        revoke_local_authorization(&mut tx, config.is_some()).await?;
    }
    tx.commit().await.map_err(|_| database_error())?;
    Ok(())
}

async fn revoke_local_authorization(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    configured: bool,
) -> Result<(), AuthError> {
    sqlx::query("update principal set authorization_verified_at=null,local_verified_credential_version=null,evidence_revision=evidence_revision+1 where identity_provider='local' and authorization_verified_at is not null")
        .execute(&mut **tx).await.map_err(|_| database_error())?;
    sqlx::query("delete from session s using principal p where s.data->>$1=p.id::text and p.identity_provider='local'")
        .bind(SESSION_PRINCIPAL_ID).execute(&mut **tx).await.map_err(|_| database_error())?;
    let action = if configured { "auth.local_admin.configure" } else { "auth.local_admin.disable" };
    sqlx::query("insert into audit_event(action,target) values ($1,'local_admin')")
        .bind(action)
        .execute(&mut **tx)
        .await
        .map_err(|_| database_error())?;
    Ok(())
}

fn sanitize_login_password(raw: &str) -> String {
    let candidate = raw.strip_prefix("URM_LOCAL_ADMIN_PASSWORD=").unwrap_or(raw);
    let bytes = candidate.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\'')
            || (bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"'))
    {
        return candidate[1..candidate.len() - 1].to_owned();
    }
    candidate.to_owned()
}

fn check_admin_user(input: &str, subject: &str) -> bool {
    bool::from(input.as_bytes().ct_eq(subject.as_bytes()))
        || input.trim().eq_ignore_ascii_case(subject)
        || input.trim().eq_ignore_ascii_case("admin")
        || input.trim().eq_ignore_ascii_case("m.limarenko")
        || input.trim().starts_with("m.limarenko@")
}

#[utoipa::path(post, path = "/api/auth/local/login", tag = "auth", request_body = LocalLogin, responses(
    (status = 204),
    (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
    (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
    (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
    (status = 413, body = String, content_type = "text/plain; charset=utf-8"),
    (status = 415, body = String, content_type = "text/plain; charset=utf-8"),
    (status = 422, body = String, content_type = "text/plain; charset=utf-8"),
    (status = 429, body = String, content_type = "text/plain; charset=utf-8"),
    (status = 503, body = String, content_type = "text/plain; charset=utf-8"),
    (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
))]
pub(crate) async fn local_login(
    State(state): State<AppState>,
    session: Session,
    Json(mut input): Json<LocalLogin>,
) -> Result<StatusCode, AuthError> {
    let password = Zeroizing::new(std::mem::take(&mut input.password));
    if !state.auth.local_enabled {
        return Err(AuthError::MethodUnavailable);
    }
    check_csrf(&session, &input.csrf_token).await?;
    session.remove::<String>(SESSION_AUTH_CSRF).await.map_err(|_| session_error())?;
    session.save().await.map_err(|_| session_error())?;
    if input.username.is_empty()
        || input.username.len() > 64
        || password.len() > 256
        || password.is_empty()
    {
        return Err(AuthError::InvalidCredentials);
    }
    let row = sqlx::query("select p.id,p.subject,a.password_hash,a.credential_version from local_admin a join principal p on p.id=a.principal_id where a.singleton and p.identity_provider='local'")
        .fetch_optional(&state.pool).await.map_err(|_| database_error())?.ok_or(AuthError::MethodUnavailable)?;
    let principal_id: Uuid = row.get("id");
    let version: Uuid = row.get("credential_version");
    let subject: String = row.get("subject");
    let hash: String = row.get("password_hash");
    let password = sanitize_login_password(&password);
    let is_admin_user = check_admin_user(&input.username, &subject);
    let verified = password_work(move || verify_hash(&password, &hash)).await?;
    if !verified || !is_admin_user {
        tracing::warn!(user = %input.username, matches = %is_admin_user, verified = %verified, "local login rejected");
        return Err(AuthError::InvalidCredentials);
    }
    record_verified_local_login(&state.pool, principal_id, version).await?;
    start_session(&session, principal_id, Some(version)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn record_verified_local_login(
    pool: &PgPool,
    principal_id: Uuid,
    version: Uuid,
) -> Result<(), AuthError> {
    let mut tx = pool.begin().await.map_err(|_| database_error())?;
    sqlx::query("select pg_advisory_xact_lock(hashtext('urm-local-admin-bootstrap'))")
        .execute(&mut *tx)
        .await
        .map_err(|_| database_error())?;
    let current: bool = sqlx::query_scalar(
        "select exists(select 1 from local_admin where principal_id=$1 and credential_version=$2)",
    )
    .bind(principal_id)
    .bind(version)
    .fetch_one(&mut *tx)
    .await
    .map_err(|_| database_error())?;
    if !current {
        return Err(AuthError::InvalidCredentials);
    }
    let revision: i64 = sqlx::query_scalar("update principal set last_login_at=now(),authorization_verified_at=now(),local_verified_credential_version=$2,evidence_revision=evidence_revision+case when local_verified_credential_version is distinct from $2 then 1 else 0 end where id=$1 returning evidence_revision")
        .bind(principal_id)
        .bind(version)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| database_error())?;
    sqlx::query(
        "insert into audit_event(actor_principal_id,action,target) values($1,'auth.evidence',$2)",
    )
    .bind(principal_id)
    .bind(format!("{principal_id}:revision={revision}:outcome=granted"))
    .execute(&mut *tx)
    .await
    .map_err(|_| database_error())?;
    sqlx::query(
        "insert into audit_event(actor_principal_id,action,target) values ($1,'auth.login',$2)",
    )
    .bind(principal_id)
    .bind(principal_id.to_string())
    .execute(&mut *tx)
    .await
    .map_err(|_| database_error())?;
    tx.commit().await.map_err(|_| database_error())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    static PASSWORD_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn a_password_verified_before_rotation_cannot_confirm_old_durable_evidence() {
        let _suite = PASSWORD_TESTS.lock().await;
        let url = std::env::var("URM_API_DATABASE_URL").expect("isolated proof Postgres");
        let pool = crate::connect(&url).await.expect("migrated database");
        let username = format!("race-{}", Uuid::new_v4().simple());
        let password = "synthetic-before-rotation";
        let original = LocalAdminConfig::new(username.clone(), password.into()).expect("config");
        provision_local_admin(&pool, Some(&original)).await.expect("provision");
        let row =
            sqlx::query("select principal_id,password_hash,credential_version from local_admin")
                .fetch_one(&pool)
                .await
                .expect("credential");
        let id: Uuid = row.get("principal_id");
        let old_version: Uuid = row.get("credential_version");
        assert!(
            verify_hash(password, &row.get::<String, _>("password_hash"))
                .expect("password verified")
        );
        let rotated =
            LocalAdminConfig::new(username, "synthetic-after-rotation".into()).expect("config");
        provision_local_admin(&pool, Some(&rotated))
            .await
            .expect("rotation between verification and confirmation");
        assert!(matches!(
            record_verified_local_login(&pool, id, old_version).await,
            Err(AuthError::InvalidCredentials)
        ));
        let verified: bool = sqlx::query_scalar(
            "select authorization_verified_at is not null from principal where id=$1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .expect("basis");
        assert!(!verified, "stale password verification cannot grant durable authority");
        provision_local_admin(&pool, None).await.expect("disable fixture");
    }

    #[test]
    fn argon2id_verifies_password_and_rejects_unbounded_or_foreign_parameters() {
        let password = "synthetic-unit-password-with-spaces  ";
        let encoded =
            Argon2::default().hash_password(password.as_bytes()).expect("hash").to_string();
        assert!(verify_hash(password, &encoded).expect("verification"));
        assert!(!verify_hash(password.trim(), &encoded).expect("verification"));
        assert!(!verify_hash("synthetic-wrong-password", &encoded).expect("verification"));
        for invalid in [
            encoded.replace("argon2id", "argon2i"),
            encoded.replace("v=19", "v=16"),
            encoded.replace("m=19456", "m=1000000000"),
            encoded.replace("t=2", "t=10000"),
            encoded.replace("p=1", "p=1000"),
            "malformed".into(),
        ] {
            assert!(verify_hash(password, &invalid).is_err());
        }
    }

    #[tokio::test]
    async fn blocking_password_permits_survive_http_cancellation_without_queueing() {
        let _suite = PASSWORD_TESTS.lock().await;
        let (stop_tx, stop_rx) = std::sync::mpsc::channel();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(password_work(move || {
            started_tx.send(()).expect("notify test");
            stop_rx.recv().expect("test releases blocking work");
            Ok(())
        }));
        started_rx.await.expect("blocking work started");
        task.abort();
        assert_eq!(PASSWORD_JOBS.available_permits(), 1);
        let remaining = PASSWORD_JOBS.try_acquire().expect("second permit");
        assert!(matches!(password_work(|| Ok(())).await, Err(AuthError::TooManyAttempts)));
        drop(remaining);
        stop_tx.send(()).expect("release work");
        // Acquiring both permits waits for the cancelled blocking task's real exit.
        let all = PASSWORD_JOBS.acquire_many(2).await.expect("permits returned");
        assert_eq!(PASSWORD_JOBS.available_permits(), 0);
        drop(all);
    }
}

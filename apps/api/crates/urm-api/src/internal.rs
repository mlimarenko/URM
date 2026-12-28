//! `/internal/*` — worker-only API: `POST /internal/sync/people` (batch
//! account/group/membership sync with `person` linking), `POST
//! /internal/sync/mailboxes` (batch mailbox sync), `POST
//! /internal/plugins/manifest`, `GET /internal/sources`,
//! `GET /internal/secrets/{name}`, request-scoped output sealing (the worker's own
//! upsert, URM-103), and the person-create pair `GET
//! /internal/people/pending-create` / `POST
//! /internal/people/{request_id}/create-result`, and `POST
//! /internal/catalog/sync` (the worker's trigger for the canonical
//! `templates/` catalog — see `crate::catalog`).
//!
//! [`router`] returns a wholly separate [`Router`] from [`crate::router`]'s,
//! meant to be served on its own [`tokio::net::TcpListener`]
//! ([`crate::internal_listen_addr`]) rather than merged into the
//! browser-facing one. `deploy/compose/docker-compose.yml` publishes only the
//! public listener's port (`API_HOST_PORT`) to the host — this one is never
//! published, so `/internal/*` reaches the same isolation level as
//! `postgres`/`temporal`: reachable only from other containers on the
//! compose network, e.g. `apps/worker` calling `http://api:8090`. Do not
//! `.merge()` this into [`crate::router`] — doing so would put a
//! plaintext-secret-returning, worker-only endpoint on the same
//! publicly-mapped port as the SPA.
//!
//! Authentication is a single shared bearer token
//! ([`INTERNAL_WORKER_TOKEN_ENV`], checked by `InternalGuard`) compared in
//! constant time — deliberately unrelated to `rbac::Guard<P>`, since the
//! worker has neither a browser session nor an RBAC role. This router also
//! carries no `tower-sessions` layer at all, for the same reason.

use std::{
    collections::{HashMap, HashSet},
    convert::Infallible,
    env,
    error::Error,
    fmt,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{FromRequestParts, Path, State, rejection::JsonRejection},
    http::{StatusCode, header::AUTHORIZATION, request::Parts},
    middleware,
    response::{
        IntoResponse,
        sse::{Event, KeepAlive, KeepAliveStream, Sse},
    },
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgPool, Row as _, postgres::PgRow};
use subtle::ConstantTimeEq as _;
use tokio::sync::{broadcast::error::RecvError, mpsc};
use tokio_stream::wrappers::ReceiverStream;
use tracing::warn;

use crate::{
    catalog,
    crypto::{CryptoError, MasterKeyring},
    people::{lock_person_manager_graph, manager_cycle_exists},
    resource_contract::ResourceProviderSpec,
    secrets::{self, insert_system_audit_event},
    template_runs::{
        EnqueueRun, RunAuthority, TemplateRunsError, TemplateSelection, enqueue_run,
        prepare_stored_run,
    },
};

mod dry_runs;

/// Environment variable carrying the bearer token `apps/worker` authenticates
/// `/internal/*` requests with. No default: a deployment that forgets to set
/// it must refuse to start, exactly like `URM_MASTER_KEY_V1`
/// ([`crate::crypto::MasterKeyring::from_env`]).
pub const INTERNAL_WORKER_TOKEN_ENV: &str = "URM_INTERNAL_WORKER_TOKEN";

mod access_actions;
mod access_resolution;
mod grant_notices;
mod grant_writes;
mod notification_delivery;
mod person_create;
pub(crate) mod source_snapshot;

/// Minimum byte length required of [`INTERNAL_WORKER_TOKEN_ENV`] — same
/// reasoning as `auth::config`'s `MIN_SESSION_SECRET_LEN`: a short shared
/// secret is easier to guess or brute-force than a long random one.
const MIN_TOKEN_LEN: usize = 32;

/// The conventional attribute the sync's directory plugins now send a
/// human-readable display name under, when a source has no
/// `person_display_name_key` configured. Falling back to it before
/// `account.external_id` matters because `external_id` is an LDAP DN
/// (`uid=…,ou=People,dc=…`) or an equivalent directory-specific identifier —
/// exactly the raw value that used to leak into the catalogue as a person's
/// name before every directory plugin was made to send this attribute.
const DISPLAY_NAME_ATTRIBUTE: &str = "display_name";

/// The configured bearer token. Hand-written [`fmt::Debug`] so a stray
/// `{:?}` never prints it — same precaution as
/// [`crate::crypto::MasterKeyring`]'s and `AuthConfig`'s redacted impls.
pub struct InternalToken(String);

impl fmt::Debug for InternalToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("InternalToken").field(&"[redacted]").finish()
    }
}

/// [`INTERNAL_WORKER_TOKEN_ENV`] is unset, blank, or shorter than
/// `MIN_TOKEN_LEN` bytes.
#[derive(Debug)]
pub struct InternalTokenConfigError(String);

impl fmt::Display for InternalTokenConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl Error for InternalTokenConfigError {}

impl InternalToken {
    /// Resolves the bearer token from `value`.
    ///
    /// # Errors
    ///
    /// Returns [`InternalTokenConfigError`] when `value` is absent, blank, or
    /// shorter than `MIN_TOKEN_LEN` bytes.
    pub fn from_value(value: Option<&str>) -> Result<Self, InternalTokenConfigError> {
        let token =
            value.map(str::trim).filter(|candidate| !candidate.is_empty()).ok_or_else(|| {
                InternalTokenConfigError(format!(
                    "{INTERNAL_WORKER_TOKEN_ENV} must be set to a non-empty value"
                ))
            })?;
        if token.len() < MIN_TOKEN_LEN {
            return Err(InternalTokenConfigError(format!(
                "{INTERNAL_WORKER_TOKEN_ENV} must be at least {MIN_TOKEN_LEN} bytes, got {}",
                token.len()
            )));
        }
        Ok(Self(token.to_owned()))
    }

    /// Resolves the bearer token from the process environment.
    ///
    /// # Errors
    ///
    /// Returns [`InternalTokenConfigError`] when [`INTERNAL_WORKER_TOKEN_ENV`]
    /// is unset, blank, or too short.
    pub fn from_env() -> Result<Self, InternalTokenConfigError> {
        Self::from_value(env::var(INTERNAL_WORKER_TOKEN_ENV).ok().as_deref())
    }
}

/// State available to `/internal/*` handlers — deliberately narrower than
/// [`crate::AppState`]: no `auth::AuthState`, since this router never touches
/// a browser session.
#[derive(Clone)]
pub(crate) struct InternalState {
    pub(crate) pool: PgPool,
    pub(crate) auth: Arc<crate::auth::AuthState>,
    pub(crate) wakeups: Arc<crate::wakeups::WakeupHub>,
    keyring: Arc<MasterKeyring>,
    token: Arc<InternalToken>,
    catalog_dir: PathBuf,
}

/// Builds the `/internal/*` router with an isolated in-process [`crate::wakeups::WakeupHub`].
pub fn router(
    pool: PgPool,
    keyring: Arc<MasterKeyring>,
    token: InternalToken,
    auth: Arc<crate::auth::AuthState>,
) -> Router {
    router_with_wakeups(pool, keyring, token, auth, Arc::new(crate::wakeups::WakeupHub::new()))
}

/// Builds the `/internal/*` router sharing the caller's [`crate::wakeups::WakeupHub`].
pub fn router_with_wakeups(
    pool: PgPool,
    keyring: Arc<MasterKeyring>,
    token: InternalToken,
    auth: Arc<crate::auth::AuthState>,
    wakeups: Arc<crate::wakeups::WakeupHub>,
) -> Router {
    router_with_catalog_and_wakeups(pool, keyring, token, crate::catalog_dir(), auth, wakeups)
}

/// Like [`router`], but with the canonical template catalog directory supplied
/// by the caller instead of resolved from [`crate::CATALOG_DIR_ENV`].
pub fn router_with_catalog(
    pool: PgPool,
    keyring: Arc<MasterKeyring>,
    token: InternalToken,
    catalog_dir: PathBuf,
    auth: Arc<crate::auth::AuthState>,
) -> Router {
    router_with_catalog_and_wakeups(
        pool,
        keyring,
        token,
        catalog_dir,
        auth,
        Arc::new(crate::wakeups::WakeupHub::new()),
    )
}

/// Like [`router_with_catalog`], sharing the caller's [`crate::wakeups::WakeupHub`].
pub fn router_with_catalog_and_wakeups(
    pool: PgPool,
    keyring: Arc<MasterKeyring>,
    token: InternalToken,
    catalog_dir: PathBuf,
    auth: Arc<crate::auth::AuthState>,
    wakeups: Arc<crate::wakeups::WakeupHub>,
) -> Router {
    let state = InternalState { pool, keyring, token: Arc::new(token), catalog_dir, auth, wakeups };
    Router::new()
        .route("/internal/events/wakeups", get(stream_wakeups))
        .route("/internal/secrets/{name}", get(get_secret))
        .route("/internal/journal/steps/{step_id}/secrets", post(upsert_step_secret))
        .route("/internal/sources", get(list_sources))
        .route("/internal/sources/pending-sync", get(list_pending_sync))
        .route("/internal/sources/{id}/sync-started", post(mark_sync_started))
        .route("/internal/sync/people", post(sync_people))
        .route("/internal/sync/mailboxes", post(sync_mailboxes))
        .route("/internal/plugins/manifest", post(register_plugin_manifest))
        .merge(crate::resources::internal_router())
        .merge(crate::resource_operations::internal_router())
        .route("/internal/catalog/sync", post(sync_catalog))
        .route("/internal/runs", post(report_run))
        .route("/internal/grants/notices/prepare", post(grant_notices::prepare))
        .route("/internal/grants/pending-apply", get(list_pending_apply))
        .route("/internal/grants/pending-remove", get(list_pending_remove))
        .route("/internal/grants/{id}/write-claim", post(grant_writes::claim))
        .route("/internal/grants/{id}/apply-result", post(report_grant_apply_result))
        .route("/internal/grants/{id}/remove-result", post(report_grant_remove_result))
        .route("/internal/runs/{temporal_run_id}/access-actions", post(access_actions::post))
        .route(
            "/internal/runs/{temporal_run_id}/access-account-resolution",
            post(access_resolution::resolve_account),
        )
        .route(
            "/internal/runs/{temporal_run_id}/access-actions/{command_id}",
            get(access_actions::get),
        )
        .route("/internal/grants/{id}/revoke-expired", post(revoke_expired_grant))
        .route("/internal/grants/expired-unrevoked", get(list_expired_unrevoked))
        .route("/internal/runs/{temporal_run_id}/journal/open", post(crate::run_journal::open))
        .route("/internal/runs/{temporal_run_id}/forms/open", post(crate::run_forms::open))
        .route("/internal/run-forms/due", get(crate::run_forms::due))
        .route("/internal/run-forms/{wait_id}", get(crate::run_forms::fetch))
        .route("/internal/run-forms/{wait_id}/ack", post(crate::run_forms::ack))
        .route("/internal/run-forms/{wait_id}/complete", post(crate::run_forms::complete))
        .route("/internal/runs/{temporal_run_id}/decisions/open", post(crate::run_decisions::open))
        .route("/internal/run-decisions/due", get(crate::run_decisions::due))
        .route("/internal/run-decisions/{wait_id}", get(crate::run_decisions::fetch))
        .route("/internal/run-decisions/{wait_id}/complete", post(crate::run_decisions::complete))
        .route("/internal/journal/steps/{step_id}/logs", post(report_run_step_logs))
        .route(
            "/internal/journal/steps/{step_id}/attempts/{attempt}/close",
            post(crate::run_journal::close),
        )
        .route(
            "/internal/journal/steps/{step_id}/tools",
            post(crate::run_tools::report_run_tool_results).layer(
                axum::extract::DefaultBodyLimit::max(crate::run_tools::artifacts::MAX_BODY_BYTES),
            ),
        )
        .route("/internal/runs/cancel-requested", get(list_cancel_requested_runs))
        .route("/internal/runs/{temporal_run_id}/canceled", post(report_run_canceled))
        .route("/internal/template-runs/pending", get(list_pending_template_runs))
        .route("/internal/template-runs/{id}/started", post(mark_template_run_started))
        .route("/internal/template-runs/{id}/finished", post(finish_template_run))
        .route("/internal/template-runs/{id}/dry-result", post(dry_runs::freeze))
        .route(
            "/internal/template-runs/{id}/children",
            post(crate::run_subflows::materialize_child),
        )
        .route("/internal/template-schedules", get(list_template_schedules))
        .route("/internal/template-schedules/{id}/request", post(request_scheduled_template_run))
        .route("/internal/notification-deliveries/claim", post(notification_delivery::claim))
        .route("/internal/notification-deliveries/{id}/ack", post(notification_delivery::ack))
        .route("/internal/people/pending-create", get(person_create::pending))
        .route("/internal/people/{request_id}/resource-operation", post(person_create::admit))
        .route("/internal/people/{request_id}/create-result", post(person_create::settle))
        .route("/internal/offboarding/pending", get(list_pending_offboarding))
        .route("/internal/offboarding/{request_id}/started", post(mark_offboarding_started))
        .route("/internal/offboarding/{request_id}/access-closure", get(offboarding_access_closure))
        .route("/internal/offboarding/{request_id}/mailboxes", get(list_offboarding_mailboxes))
        .route("/internal/offboarding/{request_id}/result", post(report_offboarding_result))
        .route_layer(middleware::from_extractor_with_state::<InternalGuard, InternalState>(
            state.clone(),
        ))
        // A panicking `/internal/*` handler answers a generic 500 that the
        // `http.request` middleware logs, instead of the connection dropping
        // without a record.
        .layer(tower_http::catch_panic::CatchPanicLayer::new())
        .layer(middleware::from_fn(crate::telemetry::http_request))
        .layer(middleware::from_fn_with_state(
            crate::metrics::installed(),
            crate::metrics::http_request,
        ))
        .with_state(state)
}

async fn stream_wakeups(
    State(state): State<InternalState>,
) -> Sse<KeepAliveStream<ReceiverStream<Result<Event, Infallible>>>> {
    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(64);
    let mut sub = state.wakeups.subscribe_dispatch();
    tokio::spawn(async move {
        let init = serde_json::json!({ "topic": crate::wakeups::TOPIC_ALL }).to_string();
        if tx.send(Ok(Event::default().event("wakeup").data(init))).await.is_err() {
            return;
        }
        loop {
            match sub.recv().await {
                Ok(topic) => {
                    let payload = serde_json::json!({ "topic": topic }).to_string();
                    if tx.send(Ok(Event::default().event("wakeup").data(payload))).await.is_err() {
                        return;
                    }
                }
                Err(RecvError::Lagged(_)) => {
                    let payload =
                        serde_json::json!({ "topic": crate::wakeups::TOPIC_ALL }).to_string();
                    if tx.send(Ok(Event::default().event("wakeup").data(payload))).await.is_err() {
                        return;
                    }
                }
                Err(RecvError::Closed) => return,
            }
        }
    });
    Sse::new(ReceiverStream::new(rx)).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

/// `POST /internal/catalog/sync` — synchronises the canonical `templates/`
/// catalog ([`crate::catalog_dir`]) into the current `template`. The
/// worker only triggers it; the API owns every write. See `crate::catalog` for
/// the append-only and fail-closed rules.
async fn sync_catalog(
    State(state): State<InternalState>,
) -> Result<Json<catalog::CatalogReport>, catalog::CatalogError> {
    catalog::sync(&state.pool, &state.catalog_dir).await.map(Json)
}

/// Rejects a request before any handler body runs unless `Authorization:
/// Bearer <token>` matches the configured [`InternalToken`], compared in
/// constant time (`subtle::ConstantTimeEq`) — a length-revealing early-exit
/// `==` on the raw strings would let a network attacker recover the token
/// byte-by-byte from response timing.
///
/// Every failure mode (header absent, not valid UTF-8, no `Bearer ` prefix,
/// wrong token) maps to the same rejection: distinguishing them in the
/// response would itself leak information to a caller probing the token.
struct InternalGuard;

impl FromRequestParts<InternalState> for InternalGuard {
    type Rejection = InternalGuardError;

    // The check never awaits, so the future is already resolved.
    fn from_request_parts(
        parts: &mut Parts,
        state: &InternalState,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        std::future::ready(Self::check(parts, state))
    }
}

impl InternalGuard {
    fn check(parts: &Parts, state: &InternalState) -> Result<Self, InternalGuardError> {
        let presented = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .ok_or(InternalGuardError)?;

        let equal: bool = state.token.0.as_bytes().ct_eq(presented.as_bytes()).into();
        if !equal {
            return Err(InternalGuardError);
        }

        Ok(Self)
    }
}

#[derive(Debug)]
struct InternalGuardError;

impl IntoResponse for InternalGuardError {
    fn into_response(self) -> axum::response::Response {
        // Count only — never the presented header/token, which would just
        // move the leak from the response to the log.
        warn!("internal: rejected a request with a missing or invalid bearer token");
        (StatusCode::UNAUTHORIZED, "missing or invalid bearer token").into_response()
    }
}

/// A decrypted secret value, ready to hand to the worker. Hand-written
/// [`fmt::Debug`] for the same reason as `secrets::CreateSecretInput` — a
/// stray `{:?}` must never print `value`.
#[derive(Serialize)]
struct SecretValue {
    name: String,
    value: String,
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretValue")
            .field("name", &self.name)
            .field("value", &"[redacted]")
            .finish()
    }
}

pub(crate) async fn resolve_operation_scoped_secret(
    state: &InternalState,
    operation_id: sqlx::types::Uuid,
    lease_id: sqlx::types::Uuid,
    temporal_run_id: &str,
    name: &str,
) -> Result<String, StatusCode> {
    crate::secrets::resolve_operation_scoped_secret(
        &state.pool,
        &state.keyring,
        operation_id,
        lease_id,
        temporal_run_id,
        name,
    )
    .await
    .map_err(|_| StatusCode::NOT_FOUND)
}

/// `GET /internal/secrets/{name}` — decrypts and returns `secret.name`'s
/// current value. [`router`]'s `route_layer` runs `InternalGuard` before this
/// handler body at all, so a wrong token gets `401` regardless of whether
/// `name` exists (never `404`, which would let a caller probe which names
/// exist without the token).
async fn get_secret(
    State(state): State<InternalState>,
    Path(name): Path<String>,
) -> Result<Json<SecretValue>, InternalError> {
    let started = Instant::now();
    let mut connection =
        state.pool.acquire().await.map_err(|error| InternalError::Database(error.to_string()))?;
    let acquired = Instant::now();
    let row = sqlx::query("select ciphertext, nonce, key_version from secret where name = $1 and person_create_owner_request_id is null")
        .bind(&name)
        .fetch_optional(&mut *connection)
        .await
        .map_err(|error| InternalError::Database(error.to_string()))?;
    let fetched = Instant::now();
    drop(connection);
    let Some(row) = row else {
        return Err(InternalError::NotFound);
    };

    let ciphertext: Option<Vec<u8>> = row.get("ciphertext");
    let ciphertext = ciphertext.ok_or(InternalError::PayloadRemoved)?;
    let nonce: Vec<u8> = row.get("nonce");
    let key_version: i32 = row.get("key_version");

    let decrypt_started = Instant::now();
    let plaintext =
        state.keyring.decrypt(&ciphertext, &nonce, key_version).map_err(InternalError::Crypto)?;
    let decrypt_ms = decrypt_started.elapsed().as_secs_f64() * 1000.0;
    let value = String::from_utf8(plaintext).map_err(|_| InternalError::InvalidPlaintext)?;

    // Names the secret served, never its value — this crate has no
    // access-log middleware and no middleware that logs response bodies, so
    // this is the only trace of an `/internal/*` read left behind at all.
    tracing::info!(
        %name,
        pool_wait_ms = acquired.duration_since(started).as_secs_f64() * 1000.0,
        query_ms = fetched.duration_since(acquired).as_secs_f64() * 1000.0,
        decrypt_ms,
        "internal: served a secret to the worker"
    );

    Ok(Json(SecretValue { name, value }))
}

/// Request-scoped output sealing. The worker must open the attempt first.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InternalSecretInput {
    attempt: i32,
    name: String,
    value: String,
}

async fn upsert_step_secret(
    State(state): State<InternalState>,
    Path(step): Path<String>,
    payload: Result<Json<InternalSecretInput>, axum::extract::rejection::JsonRejection>,
) -> Result<StatusCode, InternalError> {
    let step_id = crate::run_journal::parse_step(&step)?;
    let Json(input) =
        payload.map_err(|_| InternalError::InvalidInput("invalid secret payload".to_owned()))?;
    if input.attempt < 1
        || input.name.is_empty()
        || input.name.chars().any(|ch| ch.is_whitespace() || matches!(ch, '/' | '?' | '#'))
        || input.value.is_empty()
    {
        return Err(InternalError::InvalidInput("invalid secret identity or value".to_owned()));
    }
    let mut tx = state.pool.begin().await.map_err(InternalError::from)?;
    let request_id: Option<sqlx::types::Uuid> = sqlx::query_scalar(
        "select r.template_run_request_id from run_step s join run r on r.id=s.run_id where s.id=$1",
    ).bind(step_id).fetch_optional(&mut *tx).await.map_err(InternalError::from)?
        .ok_or(InternalError::UnknownStep)?;
    let request_id = request_id.ok_or_else(|| {
        InternalError::Conflict("step has no recorded request provenance".to_owned())
    })?;
    let request = sqlx::query(
        "select temporal_run_id,status from template_run_request where id=$1 for update",
    )
    .bind(request_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(InternalError::from)?
    .ok_or(InternalError::UnknownRun)?;
    let run_id = crate::run_journal::lock_step(&mut tx, step_id).await?;
    crate::run_payloads::ensure_retained(&mut tx, run_id).await?;
    let run =
        sqlx::query("select template_run_request_id,status,temporal_run_id from run where id=$1")
            .bind(run_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(InternalError::from)?;
    if run.get::<Option<sqlx::types::Uuid>, _>("template_run_request_id") != Some(request_id)
        || run.get::<String, _>("status") != "running"
        || request.get::<Option<String>, _>("temporal_run_id").as_deref()
            != Some(run.get::<String, _>("temporal_run_id").as_str())
        || !matches!(request.get::<String, _>("status").as_str(), "pending" | "started")
    {
        return Err(InternalError::Conflict("run is not the active recorded request".to_owned()));
    }
    let attempt = crate::run_journal::lock_attempt(&mut tx, step_id, input.attempt).await?;
    if attempt.get::<String, _>("status") != "running" {
        return Err(InternalError::Conflict("attempt is not running".to_owned()));
    }
    secrets::store_secret(&mut tx, &state.keyring, &input.name, &input.value, Some(request_id))
        .await?;
    tx.commit().await.map_err(InternalError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

/// One row of `GET /internal/sources` — what the worker needs to
/// schedule and run a sync: the `id` `POST /internal/sync/people` keys its
/// batches by, the `kind` that selects a provider, and `config`/
/// `sync_schedule` exactly as stored. `config` carries only secret *names*
/// (`sources.rs`'s `*_ref` convention), never values — the worker resolves
/// those separately through [`get_secret`].
#[derive(Debug, Serialize)]
struct SourceRecord {
    id: String,
    name: String,
    kind: String,
    config: Value,
    sync_schedule: Option<Value>,
}

/// `GET /internal/sources` — every configured source, for the worker to
/// reconcile its Temporal schedules against. Not paginated: the
/// number of sources is the number of directories an organisation runs,
/// not a people-sized list.
async fn list_sources(
    State(state): State<InternalState>,
) -> Result<Json<Vec<SourceRecord>>, InternalError> {
    let rows = sqlx::query(
        "select id, name, kind, config::text as config, sync_schedule::text as sync_schedule \
         from source order by name",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|error| InternalError::Database(error.to_string()))?;

    let mut sources = Vec::with_capacity(rows.len());
    for row in &rows {
        let config_text: String = row.get("config");
        let config = serde_json::from_str(&config_text).map_err(|error| {
            InternalError::Database(format!("stored config is not valid JSON: {error}"))
        })?;
        let schedule_text: Option<String> = row.get("sync_schedule");
        let sync_schedule =
            schedule_text.map(|text| serde_json::from_str(&text)).transpose().map_err(|error| {
                InternalError::Database(format!("stored sync_schedule is not valid JSON: {error}"))
            })?;
        sources.push(SourceRecord {
            id: row.get::<sqlx::types::Uuid, _>("id").to_string(),
            name: row.get("name"),
            kind: row.get("kind"),
            config,
            sync_schedule,
        });
    }

    // Count only — `config` names secrets and hosts; neither belongs in a log.
    tracing::info!(count = sources.len(), "internal: listed sources for the worker");

    Ok(Json(sources))
}

/// One row of `GET /internal/sources/pending-sync` — a source whose operator
/// asked for an out-of-band sync and which the worker has not drained yet.
/// `sync_requested_at` is RFC 3339 text, the same wire convention the grant
/// lifecycle endpoints use.
#[derive(Debug, Serialize)]
struct PendingSyncRecord {
    id: String,
    name: String,
    kind: String,
    sync_requested_at: String,
}

/// `GET /internal/sources/pending-sync` — sources with a non-null
/// `sync_requested_at`, oldest request first. Not paginated: the pending set is
/// bounded by how many operators ask at once, not by the number of sources.
async fn list_pending_sync(
    State(state): State<InternalState>,
) -> Result<Json<Vec<PendingSyncRecord>>, InternalError> {
    let rows = sqlx::query(
        "select id, name, kind, \
           to_char(sync_requested_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') \
               as sync_requested_at \
         from source where sync_requested_at is not null \
         order by sync_requested_at, id",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|error| InternalError::Database(error.to_string()))?;

    let pending: Vec<PendingSyncRecord> = rows
        .iter()
        .map(|row| PendingSyncRecord {
            id: row.get::<sqlx::types::Uuid, _>("id").to_string(),
            name: row.get("name"),
            kind: row.get("kind"),
            sync_requested_at: row.get("sync_requested_at"),
        })
        .collect();

    // Count only — a source name and kind are configuration, not log content.
    tracing::info!(count = pending.len(), "internal: listed sources pending a sync request");

    Ok(Json(pending))
}

/// `POST /internal/sources/{id}/sync-started` — clears the pending flag once
/// the worker has triggered the source's schedule. Idempotent: clearing an
/// already-clear flag still succeeds, because the worker may retry the call
/// after a network failure. Only a non-existent source is a `404`.
async fn mark_sync_started(
    State(state): State<InternalState>,
    Path(id): Path<String>,
) -> Result<StatusCode, InternalError> {
    let source_id: sqlx::types::Uuid = id.parse().map_err(|_| InternalError::UnknownSource)?;

    let result = sqlx::query("update source set sync_requested_at = null where id = $1")
        .bind(source_id)
        .execute(&state.pool)
        .await
        .map_err(|error| InternalError::Database(error.to_string()))?;
    if result.rows_affected() == 0 {
        return Err(InternalError::UnknownSource);
    }

    tracing::info!(%source_id, "internal: cleared a source sync request");
    Ok(StatusCode::NO_CONTENT)
}

/// One synced account or group and its attributes, exactly as the source
/// sent them (docs/en/architecture.md — no invented fields).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectoryObjectInput {
    external_id: String,
    locator_dn: String,
    attributes: Value,
    #[serde(deserialize_with = "deserialize_manager_id")]
    manager_external_id: Option<String>,
}

fn deserialize_manager_id<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectoryGroupInput {
    external_id: String,
    locator_dn: String,
    attributes: Value,
}

/// A membership fact, referencing both sides by `external_id` rather than
/// the internal `id` — the worker only ever sees a source's own object ids.
#[derive(Debug, Deserialize)]
struct MembershipInput {
    account_external_id: String,
    group_external_id: String,
}

/// `POST /internal/sync/people` request body — the canonical wire contract
/// between a `directory.*` provider and URM's own `person`/`account`/
/// `directory_group`/`group_membership` tables (`migrations/0001_init.sql`).
/// This struct **is** the spec: a provider must produce exactly this
/// shape, not a shape inferred from this leaf's own test fixtures.
#[derive(Debug, Deserialize)]
struct SyncBatch {
    source_id: String,
    accounts: Vec<DirectoryObjectInput>,
    groups: Vec<DirectoryGroupInput>,
    memberships: Vec<MembershipInput>,
}

fn validate_sync_batch(batch: &SyncBatch) -> Result<(), SyncError> {
    use std::collections::HashSet;
    for objects in [
        batch
            .accounts
            .iter()
            .map(|o| (&o.external_id, &o.locator_dn, &o.attributes))
            .collect::<Vec<_>>(),
        batch
            .groups
            .iter()
            .map(|o| (&o.external_id, &o.locator_dn, &o.attributes))
            .collect::<Vec<_>>(),
    ] {
        let mut ids = HashSet::new();
        let mut locators = HashSet::new();
        for (external_id, locator_dn, attributes) in objects {
            if !crate::directory_identity::canonical_directory_id(external_id)
                || locator_dn.trim().is_empty()
                || locator_dn != locator_dn.trim()
                || !attributes.is_object()
                || !ids.insert(external_id)
                || !locators.insert(locator_dn.to_lowercase())
            {
                return Err(SyncError::InvalidInput(
                    "invalid or duplicate directory identity".to_owned(),
                ));
            }
        }
    }
    if batch.accounts.iter().any(|account| {
        account
            .manager_external_id
            .as_deref()
            .is_some_and(|id| !crate::directory_identity::canonical_directory_id(id))
    }) {
        return Err(SyncError::InvalidInput("invalid manager identity".to_owned()));
    }
    let account_ids: HashSet<&str> =
        batch.accounts.iter().map(|item| item.external_id.as_str()).collect();
    let group_ids: HashSet<&str> =
        batch.groups.iter().map(|item| item.external_id.as_str()).collect();
    let mut memberships = HashSet::new();
    for membership in &batch.memberships {
        if !crate::directory_identity::canonical_directory_id(&membership.account_external_id)
            || !crate::directory_identity::canonical_directory_id(&membership.group_external_id)
            || !memberships.insert((&membership.account_external_id, &membership.group_external_id))
        {
            return Err(SyncError::InvalidInput(
                "invalid or duplicate membership identity".to_owned(),
            ));
        }
        if !account_ids.contains(membership.account_external_id.as_str()) {
            return Err(SyncError::UnknownReference(
                "account",
                membership.account_external_id.clone(),
            ));
        }
        if !group_ids.contains(membership.group_external_id.as_str()) {
            return Err(SyncError::UnknownReference("group", membership.group_external_id.clone()));
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
struct SyncSummary {
    accounts: usize,
    groups: usize,
    memberships: usize,
}

/// Parses a sync batch's `source_id` into a UUID with the `SyncError` mapping
/// every `/internal/sync/*` handler uses.
fn parse_source_id(raw: &str) -> Result<sqlx::types::Uuid, SyncError> {
    raw.parse().map_err(|_| SyncError::InvalidInput("source_id must be a UUID".to_owned()))
}

/// Begins the sync transaction and serializes batches of one source on a
/// per-source advisory lock keyed by the source id: without it a stale batch
/// could commit after a newer one and clobber its absence marks, memberships
/// or resurrected mailboxes — the measured defect. Transaction-scoped
/// (`xact`), so it releases on commit/rollback no matter how the batch ends;
/// batches of different sources still run concurrently. The per-person value
/// lock inside `resolve_person_id` guards the one cross-source write they
/// share, and a (pathological) deadlock between the two lock classes is
/// resolved by Postgres aborting one batch, which the worker retries.
/// Locking inventory readers take the shared form of this barrier before their
/// source/account row locks. Writers do not introduce a source-before-person row
/// lock: access commands retain their person-before-notice-source order.
async fn begin_sync(
    pool: &sqlx::PgPool,
    source_id: sqlx::types::Uuid,
) -> Result<sqlx::Transaction<'_, sqlx::Postgres>, SyncError> {
    let mut tx = pool.begin().await.map_err(|error| SyncError::Database(error.to_string()))?;
    source_snapshot::lock(&mut tx, source_id, source_snapshot::Access::Write)
        .await
        .map_err(|error| SyncError::Database(error.to_string()))?;
    Ok(tx)
}

/// `POST /internal/sync/people` — upserts a batch of accounts, groups and
/// memberships for one `source_id`, keyed by `(source_id, external_id)`
/// (`migrations/0001_init.sql`'s unique constraint). Re-sending the
/// same batch is a no-op beyond refreshing `updated_at`: `on conflict do
/// update`/`do nothing` make this safe to retry after a network failure,
/// which matters because the worker has no other way to know whether a
/// batch that timed out actually landed.
///
/// A membership must name an account and group present in this snapshot's own
/// `accounts` and `groups`. Earlier registry rows do not establish current
/// presence; a missing reference is rejected before any snapshot mutation.
///
/// **Absence.** A batch is a snapshot of what exists in the source
/// right now, not a diff — an `account`/`directory_group` row of this
/// `source_id` whose `external_id` this batch does not mention has
/// disappeared from the directory. [`mark_absent`] stamps `absent_since` on
/// every such row after the upsert loops below have run, and the upsert
/// itself clears `absent_since` back to `null` for anything the batch still
/// names (an account/group can flap between present and absent across
/// syncs). [`replace_memberships`] applies the same "batch is the whole
/// truth" reading to `group_membership`, but by deletion rather than
/// marking — see its own doc for why. All of it runs inside this one
/// transaction. Invalid membership references are rejected before it begins;
/// a later database error rolls back every absence mark.
///
/// **Person linking.** Every account with no `person_id` yet is
/// resolved to a `person` in the same pass, via [`resolve_person_id`]:
/// `source.config.person_match_key` names the `attributes` key that carries
/// this source's identity value for a person; a value already seen (by
/// value, not by key name — a different source may name its own key
/// differently, e.g. `mail` vs `address`, `docs/en/architecture.md`) attaches to
/// that existing `person`, otherwise a new `person` is created naming this
/// batch's `source_id` as `primary_source_id`. An account that already has a
/// `person_id` is left alone: re-linking on every resync would let identity
/// flap as attributes drift.
///
/// **Manager linking.** Accounts carrying a `manager_external_id` are linked
/// through `person_manager` by [`link_directory_managers`] in this same
/// transaction: the directory is the only writer of that graph, and the link
/// it stores never forms a cycle.
async fn sync_people(
    State(state): State<InternalState>,
    Json(batch): Json<SyncBatch>,
) -> Result<Json<SyncSummary>, SyncError> {
    let source_id = parse_source_id(&batch.source_id)?;
    validate_sync_batch(&batch)?;
    let mut tx = begin_sync(&state.pool, source_id).await?;
    let source_row: (String, String) =
        sqlx::query_as("select kind, config::text from source where id = $1")
            .bind(source_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| SyncError::Database(error.to_string()))?
            .ok_or(SyncError::UnknownSource)?;
    let (source_kind, config_text) = source_row;

    let source_config: Value = serde_json::from_str(&config_text)
        .map_err(|error| SyncError::Database(error.to_string()))?;
    if source_kind == "idp.keycloak"
        && source_config.get("sync_memberships").and_then(Value::as_bool) != Some(true)
    {
        return Err(SyncError::InvalidInput(
            "an idp.keycloak source must opt in to membership synchronization".to_owned(),
        ));
    }
    // Keycloak accounts never auto-link into persons from another source: an
    // external IdP identity is not proof of same-person identity across URM's
    // directory sources. Explicit registry operations remain the only merge path.
    let match_key = (source_kind != "idp.keycloak")
        .then(|| source_config.get("person_match_key").and_then(Value::as_str))
        .flatten();
    let display_name_key = source_config.get("person_display_name_key").and_then(Value::as_str);

    let mut present_account_ids: Vec<&str> = Vec::with_capacity(batch.accounts.len());
    for account in &batch.accounts {
        upsert_and_link_account(&mut tx, source_id, match_key, display_name_key, account).await?;
        present_account_ids.push(account.external_id.as_str());
    }
    mark_absent_accounts(&mut tx, source_id, &present_account_ids).await?;
    link_directory_managers(&mut tx, source_id, &batch.accounts).await?;

    let mut present_group_ids: Vec<&str> = Vec::with_capacity(batch.groups.len());
    for group in &batch.groups {
        let attributes_text = serde_json::to_string(&group.attributes)
            .map_err(|error| SyncError::Database(error.to_string()))?;
        sqlx::query(
            "insert into directory_group (source_id, external_id, locator_dn, attributes) \
             values ($1, $2, $3, $4::jsonb) \
             on conflict (source_id, external_id) \
             do update set locator_dn = excluded.locator_dn, attributes = excluded.attributes, updated_at = now(), \
                 absent_since = null \
             where directory_group.directory_retired_at is null",
        )
        .bind(source_id)
        .bind(&group.external_id)
        .bind(&group.locator_dn)
        .bind(&attributes_text)
        .execute(&mut *tx)
        .await
        .map_err(|error| sync_write_error(&error, "source_id"))?;
        present_group_ids.push(group.external_id.as_str());
    }
    mark_absent_groups(&mut tx, source_id, &present_group_ids).await?;

    replace_memberships(&mut tx, source_id, &batch.memberships).await?;

    tx.commit().await.map_err(|error| SyncError::Database(error.to_string()))?;

    // Counts only, never an object's attributes — the same "no plaintext,
    // no payload" discipline `get_secret` follows below.
    log_synced_batch(source_id, batch.accounts.len(), batch.groups.len(), batch.memberships.len());

    Ok(Json(SyncSummary {
        accounts: batch.accounts.len(),
        groups: batch.groups.len(),
        memberships: batch.memberships.len(),
    }))
}

/// One batch-summary log line, split out of [`sync_people`] because a logging
/// macro's expansion adds enough `if` expressions on its own to trip
/// `clippy::cognitive_complexity` in a function that also carries `?` and
/// control flow.
fn log_synced_batch(
    source_id: sqlx::types::Uuid,
    accounts: usize,
    groups: usize,
    memberships: usize,
) {
    tracing::info!(
        %source_id,
        accounts,
        groups,
        memberships,
        "internal: synced a batch of accounts/groups/memberships"
    );
}

/// Upserts one `account` row and, when it has no `person_id` yet, links it
/// to a `person` via [`resolve_person_id`] — the per-account body `sync_people`
/// loops over, split out so that loop stays a plain call and `sync_people`
/// itself stays under `clippy::too_many_lines`.
async fn upsert_and_link_account(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    source_id: sqlx::types::Uuid,
    match_key: Option<&str>,
    display_name_key: Option<&str>,
    account: &DirectoryObjectInput,
) -> Result<(), SyncError> {
    let attributes_text = serde_json::to_string(&account.attributes)
        .map_err(|error| SyncError::Database(error.to_string()))?;
    let row = sqlx::query(
        "insert into account (source_id, external_id, locator_dn, attributes) \
         values ($1, $2, $3, $4::jsonb) \
         on conflict (source_id, external_id) \
         do update set locator_dn = excluded.locator_dn, attributes = excluded.attributes, updated_at = now(), \
             absent_since = null \
         where account.directory_retired_at is null \
         returning id, person_id",
    )
    .bind(source_id)
    .bind(&account.external_id)
    .bind(&account.locator_dn)
    .bind(&attributes_text)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| sync_write_error(&error, "source_id"))?;
    // A proven deletion leaves a terminal registry row whose UUID, person link
    // and history must survive every later snapshot. The upsert above does not
    // touch it, so no stale batch can resurrect the identity or abort the sync.
    let Some(row) = row else { return Ok(()) };

    let account_id: sqlx::types::Uuid = row.get("id");
    let person_id: Option<sqlx::types::Uuid> = row.get("person_id");
    // Имя берётся из каталога на каждой синхронизации, а не только при первом
    // появлении учётки: человек, заведённый до того, как источник научился
    // присылать имя, иначе навсегда остался бы показывать свой идентификатор.
    let directory_name = directory_display_name(display_name_key, account);
    if let Some(person_id) = person_id {
        if let Some(name) = directory_name {
            refresh_person_display_name(tx, person_id, source_id, name).await?;
        }
    } else {
        let person_id =
            resolve_person_id(tx, source_id, match_key, directory_name, account).await?;
        sqlx::query("update account set person_id = $1 where id = $2")
            .bind(person_id)
            .bind(account_id)
            .execute(&mut **tx)
            .await
            .map_err(|error| SyncError::Database(error.to_string()))?;
    }
    Ok(())
}

/// Counts of what one sync pass did to `person_manager`. Logged as a whole —
/// never a DN, a name or an external id. `dangling` counts attributes that
/// name no account in the source; `cleared` counts directory rows actually
/// deleted, so a dangling value that removed a stale row bumps both.
#[derive(Default)]
struct ManagerLinkSummary {
    linked: usize,
    cleared: usize,
    dangling: usize,
    skipped_cycles: usize,
    skipped_retired: usize,
}

/// Applies the directory's immutable `manager_external_id` after account upserts.
///
/// A value that resolves to no account (a dangling DN or a manager outside
/// the synced scope) clears the person's link and is counted as `dangling` —
/// a person is never invented for it, and a stale link never survives the
/// directory dropping the manager. A link that would close a cycle (the
/// candidate manager is the person themselves, or already manages them
/// transitively) is refused, so the graph this transaction commits is always
/// acyclic; its stale row, if any, is cleared for the same reason — the
/// directory names no storable manager for that person any more. An account
/// without the attribute has its link removed: a person with no resolvable
/// manager has no `person_manager` row.
async fn link_directory_managers(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    source_id: sqlx::types::Uuid,
    accounts: &[DirectoryObjectInput],
) -> Result<(), SyncError> {
    // Before the loop's first `manager_cycle_exists`: the read-then-write the
    // loop performs for every edge needs the same lock a second concurrent
    // sync would take. `begin_sync` already took the per-source lock in this
    // transaction; this one is always taken after it, never before, so the
    // two lock classes cannot invert.
    lock_person_manager_graph(tx).await.map_err(|error| SyncError::Database(error.to_string()))?;
    let mut summary = ManagerLinkSummary::default();
    for account in accounts {
        let Some(person_id) = account_person_id(tx, source_id, &account.external_id).await? else {
            continue;
        };
        match account_manager_dn(account) {
            Some(manager_dn) => {
                link_one_directory_manager(tx, source_id, person_id, manager_dn, &mut summary)
                    .await?;
            }
            None => clear_directory_manager(tx, person_id, &mut summary).await?,
        }
    }
    tracing::info!(
        %source_id,
        linked = summary.linked,
        cleared = summary.cleared,
        dangling = summary.dangling,
        skipped_cycles = summary.skipped_cycles,
        skipped_retired = summary.skipped_retired,
        "internal: applied directory manager links"
    );
    Ok(())
}

/// Returns the validated manager identity, if the directory supplied one.
fn account_manager_dn(account: &DirectoryObjectInput) -> Option<&str> {
    account.manager_external_id.as_deref()
}

/// The `person` an already-upserted account of `source_id` belongs to, or
/// `None` while it has no link yet.
async fn account_person_id(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    source_id: sqlx::types::Uuid,
    external_id: &str,
) -> Result<Option<sqlx::types::Uuid>, SyncError> {
    let row = sqlx::query(
        "select person_id from account \
         where source_id = $1 and external_id = $2 and directory_retired_at is null",
    )
    .bind(source_id)
    .bind(external_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| SyncError::Database(error.to_string()))?;
    Ok(row.and_then(|row| row.get::<Option<sqlx::types::Uuid>, _>("person_id")))
}

/// Links one person to the directory-declared manager, or counts why not and
/// clears a stale row. A value that resolves to no account clears the person's
/// row, as does one that resolves to the person themselves or would close a
/// cycle: in every case the directory no longer names a storable manager, and
/// the old edge must not keep notifying a dropped manager.
async fn link_one_directory_manager(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    source_id: sqlx::types::Uuid,
    person_id: sqlx::types::Uuid,
    manager_dn: &str,
    summary: &mut ManagerLinkSummary,
) -> Result<(), SyncError> {
    let manager_person_id = sqlx::query_scalar(
        "select person_id from account \
         where source_id = $1 and external_id = $2 and absent_since is null and person_id is not null \
           and directory_retired_at is null",
    )
    .bind(source_id)
    .bind(manager_dn)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| SyncError::Database(error.to_string()))?;
    let Some(manager_person_id) = manager_person_id else {
        // A present-but-unresolvable value is the same outcome as an absent
        // one: the directory no longer names a manager we can act on, so a
        // previously stored link must not survive and keep notifying someone
        // the source has dropped.
        clear_directory_manager(tx, person_id, summary).await?;
        summary.dangling += 1;
        return Ok(());
    };

    // A retired person is not a storable manager: a stale row is cleared so a
    // retired manager stops being notified.
    let retired: bool =
        sqlx::query_scalar("select retired_at is not null from person where id = $1")
            .bind(manager_person_id)
            .fetch_one(&mut **tx)
            .await
            .map_err(|error| SyncError::Database(error.to_string()))?;
    if retired {
        clear_directory_manager(tx, person_id, summary).await?;
        summary.skipped_retired += 1;
        return Ok(());
    }

    if manager_person_id == person_id
        || manager_cycle_exists(tx, manager_person_id, person_id)
            .await
            .map_err(|error| SyncError::Database(error.to_string()))?
    {
        // A cycle or self-reference is not storable, but the directory no
        // longer names a usable manager for this person either: a previously
        // stored row must not survive and keep notifying someone the source
        // has dropped.
        clear_directory_manager(tx, person_id, summary).await?;
        summary.skipped_cycles += 1;
        return Ok(());
    }

    // The directory is the only writer of this graph, so the upsert both fills
    // a missing link and refreshes one the directory moved to another manager.
    let linked = sqlx::query(
        "insert into person_manager (person_id, manager_person_id) \
         values ($1, $2) \
         on conflict (person_id) do update set \
             manager_person_id = excluded.manager_person_id, \
             updated_at = now()",
    )
    .bind(person_id)
    .bind(manager_person_id)
    .execute(&mut **tx)
    .await
    .map_err(|error| SyncError::Database(error.to_string()))?
    .rows_affected();
    summary.linked += usize::try_from(linked).unwrap_or(usize::MAX);
    Ok(())
}

/// Removes a person's manager link and counts how many rows actually went
/// away. The one place a row is deleted: `link_directory_managers` calls it
/// for an absent or blank `manager` attribute, and
/// [`link_one_directory_manager`] for a value that resolves to no account or
/// would close a cycle.
async fn clear_directory_manager(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    person_id: sqlx::types::Uuid,
    summary: &mut ManagerLinkSummary,
) -> Result<(), SyncError> {
    let cleared = sqlx::query("delete from person_manager where person_id = $1")
        .bind(person_id)
        .execute(&mut **tx)
        .await
        .map_err(|error| SyncError::Database(error.to_string()))?
        .rows_affected();
    summary.cleared += usize::try_from(cleared).unwrap_or(usize::MAX);
    Ok(())
}

/// Marks every `account` of `source_id` absent (`absent_since = now()`)
/// unless its `external_id` is in `present_external_ids` — see
/// [`sync_people`]'s "Absence" doc section. `and absent_since is null`
/// leaves an already-absent row's original timestamp untouched: a resync
/// that still finds the account gone must not keep pushing "since" forward
/// every time it reconfirms the obvious. A retired identity is already
/// terminal and keeps its tombstone untouched.
async fn mark_absent_accounts(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    source_id: sqlx::types::Uuid,
    present_external_ids: &[&str],
) -> Result<(), SyncError> {
    sqlx::query(
        "update account set absent_since = now() \
         where source_id = $1 and external_id <> all($2::text[]) and absent_since is null \
           and directory_retired_at is null",
    )
    .bind(source_id)
    .bind(present_external_ids)
    .execute(&mut **tx)
    .await
    .map_err(|error| SyncError::Database(error.to_string()))?;
    Ok(())
}

/// Like [`mark_absent_accounts`], for `directory_group` — a separate
/// function rather than one parametrized by table name, so the query stays
/// a literal `'static str` (sqlx's `SqlSafeStr` requirement, the same reason
/// `people.rs`'s module doc gives for not `format!()`-building its own
/// queries) instead of a runtime table-name match arm.
async fn mark_absent_groups(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    source_id: sqlx::types::Uuid,
    present_external_ids: &[&str],
) -> Result<(), SyncError> {
    sqlx::query(
        "update directory_group set absent_since = now() \
         where source_id = $1 and external_id <> all($2::text[]) and absent_since is null \
           and directory_retired_at is null",
    )
    .bind(source_id)
    .bind(present_external_ids)
    .execute(&mut **tx)
    .await
    .map_err(|error| SyncError::Database(error.to_string()))?;
    Ok(())
}

/// Like [`mark_absent_accounts`], for `mailbox` — see
/// [`sync_mailboxes`]'s "Absence" doc section. `and absent_since is null`
/// leaves an already-absent row's original timestamp untouched: a resync that
/// still does not see the mailbox must not keep pushing "since" forward.
async fn mark_absent_mailboxes(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    source_id: sqlx::types::Uuid,
    present_external_ids: &[&str],
) -> Result<(), SyncError> {
    sqlx::query(
        "update mailbox set absent_since = now() \
         where source_id = $1 and external_id <> all($2::text[]) and absent_since is null",
    )
    .bind(source_id)
    .bind(present_external_ids)
    .execute(&mut **tx)
    .await
    .map_err(|error| SyncError::Database(error.to_string()))?;
    Ok(())
}

/// Replaces every `group_membership` row belonging to `source_id` with
/// exactly the pairs `memberships` names — full replacement, not the
/// absent-marking [`mark_absent_accounts`]/[`mark_absent_groups`] use.
///
/// Unlike `account`/`directory_group`, a `group_membership` row carries no
/// identity of its own worth tombstoning — it is a plain `account * group`
/// fact — and a sync batch already arrives as the complete membership set
/// for its source ([`SyncBatch`]'s own doc). A missing pair is removed only
/// from this current observation projection; it is not evidence of external
/// deletion or of the historical identities. Both `account_id` and `group_id` belong to
/// `source_id` (the lookups above resolve each by `source_id`), so scoping
/// the delete through `account.source_id` covers every membership row this
/// source could ever have written.
///
/// Every reference is resolved and validated *before* either database write
/// runs: a batch naming an unknown account/group must reject with
/// [`SyncError::UnknownReference`] and change nothing, exactly as it did
/// before this replaced the old insert-only loop. A pair that names a retired
/// identity is dropped: a stale snapshot must not recreate a membership of a
/// deleted object.
async fn replace_memberships(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    source_id: sqlx::types::Uuid,
    memberships: &[MembershipInput],
) -> Result<(), SyncError> {
    let mut unique_accounts: Vec<String> = Vec::new();
    let mut seen_accounts: HashSet<&str> = HashSet::new();
    let mut unique_groups: Vec<String> = Vec::new();
    let mut seen_groups: HashSet<&str> = HashSet::new();
    for membership in memberships {
        if seen_accounts.insert(membership.account_external_id.as_str()) {
            unique_accounts.push(membership.account_external_id.clone());
        }
        if seen_groups.insert(membership.group_external_id.as_str()) {
            unique_groups.push(membership.group_external_id.clone());
        }
    }

    let account_rows: Vec<(String, sqlx::types::Uuid, bool)> = if unique_accounts.is_empty() {
        Vec::new()
    } else {
        sqlx::query_as(
            "select external_id, id, directory_retired_at is not null from account \
             where source_id = $1 and external_id = any($2::text[])",
        )
        .bind(source_id)
        .bind(&unique_accounts)
        .fetch_all(&mut **tx)
        .await
        .map_err(|error| SyncError::Database(error.to_string()))?
    };
    let account_map: HashMap<String, (sqlx::types::Uuid, bool)> =
        account_rows.into_iter().map(|(ext, id, retired)| (ext, (id, retired))).collect();

    let group_rows: Vec<(String, sqlx::types::Uuid, bool)> = if unique_groups.is_empty() {
        Vec::new()
    } else {
        sqlx::query_as(
            "select external_id, id, directory_retired_at is not null from directory_group \
             where source_id = $1 and external_id = any($2::text[])",
        )
        .bind(source_id)
        .bind(&unique_groups)
        .fetch_all(&mut **tx)
        .await
        .map_err(|error| SyncError::Database(error.to_string()))?
    };
    let group_map: HashMap<String, (sqlx::types::Uuid, bool)> =
        group_rows.into_iter().map(|(ext, id, retired)| (ext, (id, retired))).collect();

    let mut account_ids = Vec::with_capacity(memberships.len());
    let mut group_ids = Vec::with_capacity(memberships.len());
    for membership in memberships {
        let Some(&(account_id, account_retired)) =
            account_map.get(membership.account_external_id.as_str())
        else {
            return Err(SyncError::UnknownReference(
                "account",
                membership.account_external_id.clone(),
            ));
        };
        let Some(&(group_id, group_retired)) = group_map.get(membership.group_external_id.as_str())
        else {
            return Err(SyncError::UnknownReference("group", membership.group_external_id.clone()));
        };
        // A tombstoned identity keeps its UUID, person link and history; a
        // stale snapshot must not recreate a membership that names it.
        if account_retired || group_retired {
            continue;
        }
        account_ids.push(account_id);
        group_ids.push(group_id);
    }

    sqlx::query(
        "delete from group_membership gm using account a \
         where gm.account_id = a.id and a.source_id = $1 \
           and not exists ( \
             select 1 from unnest($2::uuid[], $3::uuid[]) as keep(account_id, group_id) \
             where keep.account_id = gm.account_id and keep.group_id = gm.group_id \
           )",
    )
    .bind(source_id)
    .bind(&account_ids)
    .bind(&group_ids)
    .execute(&mut **tx)
    .await
    .map_err(|error| SyncError::Database(error.to_string()))?;

    sqlx::query(
        "insert into group_membership (account_id, group_id) \
         select * from unnest($1::uuid[], $2::uuid[]) \
         on conflict do nothing",
    )
    .bind(&account_ids)
    .bind(&group_ids)
    .execute(&mut **tx)
    .await
    .map_err(|error| SyncError::Database(error.to_string()))?;

    sqlx::query("update source set memberships_observed_at = now() where id = $1")
        .bind(source_id)
        .execute(&mut **tx)
        .await
        .map_err(|error| SyncError::Database(error.to_string()))?;

    Ok(())
}

/// Имя человека, каким его прислал каталог: настроенный ключ источника, иначе
/// общепринятый атрибут `display_name`. Возвращает `None`, когда каталог имени
/// не дал — тогда внешний идентификатор годится для новой записи, но не для
/// перезаписи имени, уже полученного из другого источника.
fn directory_display_name<'a>(
    display_name_key: Option<&str>,
    account: &'a DirectoryObjectInput,
) -> Option<&'a str> {
    display_name_key
        .and_then(|key| account.attributes.get(key))
        .and_then(Value::as_str)
        .or_else(|| account.attributes.get(DISPLAY_NAME_ATTRIBUTE).and_then(Value::as_str))
        .filter(|value| !value.is_empty())
}

/// Resolves the `person` an unlinked `account` belongs to: a match
/// on `match_key`'s value wins over creating a new person, so two sources
/// configured with the same identity value link into one `person` on the
/// second sync, not just the first.
async fn resolve_person_id(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    source_id: sqlx::types::Uuid,
    match_key: Option<&str>,
    directory_name: Option<&str>,
    account: &DirectoryObjectInput,
) -> Result<sqlx::types::Uuid, SyncError> {
    let identity_value = match_key
        .and_then(|key| account.attributes.get(key))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());

    let Some(value) = identity_value else {
        return create_person(
            tx,
            source_id,
            directory_name.unwrap_or(account.external_id.as_str()),
        )
        .await;
    };

    // TOCTOU guard: two sources syncing the same identity value
    // concurrently both read "no linked person" and both create one — no
    // unique constraint can catch it, because the value lives inside
    // `account.attributes` jsonb. Serialize every reader of the same value
    // on one advisory lock keyed by the value itself, taken before the
    // read-then-create below. `hashtextextended` is implementation-defined
    // across server versions but stable within one database, which is all
    // the lock contract needs: both lockers run on the same database.
    let lock_key: i64 = sqlx::query_scalar("select hashtextextended($1, 0)")
        .bind(value)
        .fetch_one(&mut **tx)
        .await
        .map_err(|error| SyncError::Database(error.to_string()))?;
    sqlx::query("select pg_advisory_xact_lock($1)")
        .bind(lock_key)
        .execute(&mut **tx)
        .await
        .map_err(|error| SyncError::Database(error.to_string()))?;

    if let Some(person_id) = find_linked_person(tx, source_id, value).await? {
        if let Some(name) = directory_name {
            refresh_person_display_name(tx, person_id, source_id, name).await?;
        }
        return Ok(person_id);
    }

    create_person(tx, source_id, directory_name.unwrap_or(account.external_id.as_str())).await
}

/// Приводит имя человека к текущему состоянию каталога — но только от
/// источника, являющегося первичным для этого человека; вторичный источник
/// может лишь заполнить пустое имя. Раньше синхронизация любого
/// источника, связанного с человеком, перезаписывала имя, и вторичный
/// источник со слабыми атрибутами мог переименовать человека, имя которому
/// задал первичный. Условие на различие оставляет строку нетронутой, когда
/// имя не менялось: обычная синхронизация не должна порождать записи об
/// изменении там, где ничего не изменилось.
async fn refresh_person_display_name(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    person_id: sqlx::types::Uuid,
    source_id: sqlx::types::Uuid,
    display_name: &str,
) -> Result<(), SyncError> {
    sqlx::query(
        "update person set display_name = $3 \
         where id = $1 \
           and display_name is distinct from $3 \
           and (primary_source_id = $2 or display_name = '')",
    )
    .bind(person_id)
    .bind(source_id)
    .bind(display_name)
    .execute(&mut **tx)
    .await
    .map_err(|error| SyncError::Database(error.to_string()))?;
    Ok(())
}

/// Finds a `person` already linked to some account (any source, including
/// `source_id` itself) whose own `source.config.person_match_key` maps
/// `attributes` to `value`. `s.config ->> 'person_match_key'` picks the *key
/// name* to read from `attributes`, so this matches by value across sources
/// that name their identity attribute differently. Ties (more than one
/// existing `person` matches `value`) break on the oldest `person` —
/// deterministic, not an error. An LDAP source cannot link a new account to
/// a person already associated with another account from that source, even
/// when another source also matches: a reused login is not identity evidence.
async fn find_linked_person(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    source_id: sqlx::types::Uuid,
    value: &str,
) -> Result<Option<sqlx::types::Uuid>, SyncError> {
    let person_id: Option<sqlx::types::Uuid> = sqlx::query_scalar(
        "select p.id from account a \
         join source s on s.id = a.source_id \
         join person p on p.id = a.person_id \
         where a.person_id is not null \
           and s.config ? 'person_match_key' \
           and a.attributes ->> (s.config ->> 'person_match_key') = $1 \
           and not exists (select 1 from account prior \
               join source incoming on incoming.id = prior.source_id \
               where prior.person_id = p.id and prior.source_id = $2 \
                 and incoming.kind = 'directory.ldap') \
         order by p.created_at asc \
         limit 1",
    )
    .bind(value)
    .bind(source_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| SyncError::Database(error.to_string()))?;
    Ok(person_id)
}

/// Creates a new `person` naming `source_id` as its `primary_source_id`
/// (docs/en/architecture.md: a person originates from a primary source).
async fn create_person(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    source_id: sqlx::types::Uuid,
    display_name: &str,
) -> Result<sqlx::types::Uuid, SyncError> {
    let person_id: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into person (primary_source_id, display_name) values ($1, $2) returning id",
    )
    .bind(source_id)
    .bind(display_name)
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| SyncError::Database(error.to_string()))?;
    Ok(person_id)
}

/// Maps a failed account/group upsert to [`SyncError::UnknownSource`] when
/// the failure is `source_id`'s foreign key into `source` (a batch for a
/// source that does not exist), or [`SyncError::Database`] otherwise.
/// `constraint_hint` is unused today (`source` is the only foreign key on
/// either table) but keeps the call site naming which reference it expects,
/// rather than assuming any foreign-key violation on these tables must be
/// `source_id`.
fn sync_write_error(error: &sqlx::Error, _constraint_hint: &str) -> SyncError {
    let is_fk_violation =
        error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref()
            == Some("23503");
    if is_fk_violation { SyncError::UnknownSource } else { SyncError::Database(error.to_string()) }
}

/// One mailbox in a `POST /internal/sync/mailboxes` request. `external_id` is
/// the source's own mailbox identifier and, with `source_id`, the natural
/// upsert key. `quota_bytes`/`used_bytes` are optional because not every
/// provider reports a quota; absent means `null`, never an invented `0`.
#[derive(Debug, Deserialize)]
struct MailboxInput {
    external_id: String,
    address: String,
    enabled: bool,
    #[serde(default)]
    quota_bytes: Option<i64>,
    #[serde(default)]
    used_bytes: Option<i64>,
}

/// `POST /internal/sync/mailboxes` request body — the canonical wire contract
/// between a `mail.*` provider and URM's `mailbox` table
/// (`migrations/0001_init.sql`). Like [`SyncBatch`], this struct **is** the
/// spec.
#[derive(Debug, Deserialize)]
struct MailboxSyncBatch {
    source_id: String,
    #[serde(default)]
    mailboxes: Vec<MailboxInput>,
}

#[derive(Debug, Serialize)]
struct MailboxSyncSummary {
    mailboxes: usize,
}

/// `POST /internal/sync/mailboxes` — upserts a batch of mailboxes for one
/// `source_id`, keyed by `(source_id, external_id)`
/// (`migrations/0001_init.sql`'s unique constraint). Re-sending the same
/// batch is a no-op beyond refreshing `updated_at`, so the worker can retry
/// after a dropped response exactly as `sync_people` allows.
///
/// **Absence.** A batch is the source's complete mailbox listing, not a diff,
/// so the reading [`sync_people`] applies to accounts applies here too: a
/// `mailbox` row of this `source_id` whose `external_id` the batch does not
/// name has disappeared from the source. [`mark_absent_mailboxes`] stamps
/// `absent_since` on it after the upsert loop, and the upsert clears
/// `absent_since` back to `null` for anything the batch names again. This is
/// not deletion — the plugin has no delete action and the row stays for
/// history — it is the mirror's honesty about what the source last reported;
/// the read API excludes `absent_since is not null`. All of it runs inside
/// this one transaction, so a failed batch leaves every mark exactly where the
/// previous successful one left it.
///
/// A `source_id` that is not a UUID or names no source is rejected with the
/// same [`SyncError`] mapping `sync_people` uses — the existence check runs
/// inside the transaction, so a batch naming no mailbox at all is still
/// rejected against an unknown source.
async fn sync_mailboxes(
    State(state): State<InternalState>,
    Json(batch): Json<MailboxSyncBatch>,
) -> Result<Json<MailboxSyncSummary>, SyncError> {
    let source_id = parse_source_id(&batch.source_id)?;
    let mut tx = begin_sync(&state.pool, source_id).await?;

    let source_exists: bool =
        sqlx::query_scalar("select exists(select 1 from source where id = $1)")
            .bind(source_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|error| SyncError::Database(error.to_string()))?;
    if !source_exists {
        return Err(SyncError::UnknownSource);
    }

    let mut present_external_ids: Vec<&str> = Vec::with_capacity(batch.mailboxes.len());
    for mailbox in &batch.mailboxes {
        sqlx::query(
            "insert into mailbox \
             (source_id, external_id, address, enabled, quota_bytes, used_bytes) \
             values ($1, $2, $3, $4, $5, $6) \
             on conflict (source_id, external_id) do update set \
                 address = excluded.address, \
                 enabled = excluded.enabled, \
                 quota_bytes = excluded.quota_bytes, \
                 used_bytes = excluded.used_bytes, \
                 updated_at = now(), \
                 absent_since = null",
        )
        .bind(source_id)
        .bind(&mailbox.external_id)
        .bind(&mailbox.address)
        .bind(mailbox.enabled)
        .bind(mailbox.quota_bytes)
        .bind(mailbox.used_bytes)
        .execute(&mut *tx)
        .await
        .map_err(|error| sync_write_error(&error, "source_id"))?;
        present_external_ids.push(mailbox.external_id.as_str());
    }
    mark_absent_mailboxes(&mut tx, source_id, &present_external_ids).await?;

    tx.commit().await.map_err(|error| SyncError::Database(error.to_string()))?;

    // Counts only, never an address — the same "no payload" discipline
    // `sync_people` follows.
    tracing::info!(
        %source_id,
        mailboxes = batch.mailboxes.len(),
        "internal: synced a batch of mailboxes"
    );

    Ok(Json(MailboxSyncSummary { mailboxes: batch.mailboxes.len() }))
}

/// One `providers` entry of a `POST /internal/plugins/manifest` request —
/// `kind` is `Provider.kind` (`apps/worker/src/urm_worker/plugins/capabilities.py`),
/// `config_schema` its `config_schema.model_json_schema()`. No `capabilities`
/// field: see `migrations/0001_init.sql`'s module doc for why the
/// manifest cannot carry one.
#[derive(Debug, Deserialize)]
struct ManifestProviderInput {
    kind: String,
    config_schema: Value,
    #[serde(default)]
    resources: Option<ResourceProviderSpec>,
}

/// One `actions` entry — `name`/`inputs_schema`/`outputs_schema`/`undo`/
/// `example_output` mirror `ActionSpec` (`apps/worker/src/urm_worker/plugins/actions.py`)
/// field for field.
#[derive(Debug, Deserialize)]
struct ManifestActionInput {
    name: String,
    description: Option<String>,
    inputs_schema: Value,
    outputs_schema: Value,
    undo: Option<String>,
    example_output: Option<Value>,
    form_check: bool,
}

/// One `plugins` entry — `package` is `PluginManifest.package`
/// (`apps/worker/src/urm_worker/plugins/manifest.py`), the entry point name
/// `load_manifest()` discovered it under. `content_digest` is required and
/// canonical (`sha256:` + 64 lowercase hex digits); `distribution_version`
/// is optional display metadata. Every provider/action row of this plugin
/// carries these same owning-package values.
#[derive(Debug, Deserialize)]
struct ManifestPluginInput {
    package: String,
    content_digest: String,
    #[serde(default)]
    distribution_version: Option<String>,
    providers: Vec<ManifestProviderInput>,
    actions: Vec<ManifestActionInput>,
}

/// `POST /internal/plugins/manifest` request body — the wire shape a worker's
/// `register_manifest()` serializes `load_manifest()`'s `Manifest`
/// into. Unlike [`SyncBatch`], this is not scoped to one `source_id`: a
/// worker registers every plugin its image has installed in one call, every
/// startup.
#[derive(Debug, Deserialize)]
struct RegisterManifestInput {
    plugins: Vec<ManifestPluginInput>,
}

#[derive(Debug, Serialize)]
struct RegisterManifestSummary {
    providers: usize,
    actions: usize,
}

/// The three parallel arrays form the exact full keys to retain in SQL.
#[derive(Debug)]
struct ManifestKeys<'a> {
    packages: Vec<&'a str>,
    kinds: Vec<&'a str>,
    names: Vec<&'a str>,
}

/// After serde rejects missing fields, reject blank names, duplicate keys and
/// invalid schema root types before acquiring a connection or deleting rows.
/// Full JSON Schema validation belongs to schema consumers, not this boundary.
/// Each plugin's package is checked before its providers, and its providers
/// before its actions, and plugins are walked in request order — the first
/// rule violated in that order is the one reported.
fn manifest_keys(input: &RegisterManifestInput) -> Result<ManifestKeys<'_>, InternalError> {
    let all_actions: HashSet<&str> = input
        .plugins
        .iter()
        .flat_map(|plugin| {
            plugin
                .actions
                .iter()
                .filter(|action| !action.form_check)
                .map(|action| action.name.as_str())
        })
        .collect();
    let mut packages = HashSet::new();
    let mut keys = HashSet::new();
    let mut package_names = Vec::new();
    let mut kinds = Vec::new();
    let mut names = Vec::new();
    for plugin in &input.plugins {
        let own_actions: HashSet<&str> = plugin
            .actions
            .iter()
            .filter(|action| !action.form_check)
            .map(|action| action.name.as_str())
            .collect();
        validate_manifest_package(&mut packages, plugin.package.as_str())?;
        validate_manifest_identity(plugin)?;
        for provider in &plugin.providers {
            validate_manifest_provider_key(&mut keys, provider)?;
            if let Some(resources) = &provider.resources {
                resources
                    .validate(&own_actions, &all_actions)
                    .map_err(|message| InternalError::InvalidInput(message.into()))?;
            }
            package_names.push(plugin.package.as_str());
            kinds.push("provider");
            names.push(provider.kind.as_str());
        }
        for action in &plugin.actions {
            validate_manifest_action_key(&mut keys, action)?;
            package_names.push(plugin.package.as_str());
            kinds.push("action");
            names.push(action.name.as_str());
        }
    }
    Ok(ManifestKeys { packages: package_names, kinds, names })
}

/// Rejects a blank `package`, or one already seen earlier in the same
/// request — `packages` accumulates across the whole [`manifest_keys`] call.
fn validate_manifest_package<'a>(
    packages: &mut HashSet<&'a str>,
    package: &'a str,
) -> Result<(), InternalError> {
    if package.trim().is_empty() || !packages.insert(package) {
        return Err(InternalError::InvalidInput("package must be nonblank and unique".into()));
    }
    Ok(())
}

/// Rejects a plugin whose `content_digest` is not exactly `sha256:` plus 64
/// lowercase hex digits, or whose `distribution_version` is present but not a
/// nonblank printable string of at most 128 characters. Both are validated
/// before any row is written, so a malformed batch changes nothing.
fn validate_manifest_identity(plugin: &ManifestPluginInput) -> Result<(), InternalError> {
    if !valid_content_digest(&plugin.content_digest)
        || !valid_distribution_version(plugin.distribution_version.as_deref())
    {
        return Err(InternalError::InvalidInput(
            "content_digest must be sha256: followed by 64 lowercase hex digits; \
             distribution_version must be null or a nonblank printable string of at most 128 characters"
                .into(),
        ));
    }
    Ok(())
}

/// The one canonical executable identity: `sha256:` followed by exactly 64
/// lowercase hexadecimal digits. Never inferred from a path or version.
fn valid_content_digest(value: &str) -> bool {
    value.len() == 71
        && value.as_bytes()[..7] == *b"sha256:"
        && value.as_bytes()[7..]
            .iter()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
}

/// `EntryPoint.dist.version` as display metadata: absent for mounted packages,
/// otherwise nonblank, printable (no control characters) and at most 128
/// characters long.
fn valid_distribution_version(value: Option<&str>) -> bool {
    value.is_none_or(|version| {
        (1..=128).contains(&version.chars().count())
            && version.chars().any(|character| !character.is_whitespace())
            && !version.chars().any(char::is_control)
    })
}

/// Rejects a blank `kind`, a `config_schema` whose root is not an object or
/// boolean, or a `("provider", kind)` pair already seen earlier in the same
/// request. `keys` accumulates across the whole [`manifest_keys`] call and is
/// shared with [`validate_manifest_action_key`]; the `"provider"`/`"action"`
/// discriminator keeps a provider and an action from colliding. A provider
/// kind (or action name) registered by more than one package is rejected
/// rather than allowed to shadow another package's row.
fn validate_manifest_provider_key<'a>(
    keys: &mut HashSet<(&'a str, &'a str)>,
    provider: &'a ManifestProviderInput,
) -> Result<(), InternalError> {
    if !valid_log_source(Some(&provider.kind))
        || !is_json_schema(&provider.config_schema)
        || !keys.insert(("provider", provider.kind.as_str()))
    {
        return Err(InternalError::InvalidInput(
            "provider kind must be unique and nonblank; config_schema root must be an object or boolean".into(),
        ));
    }
    Ok(())
}

/// Rejects a blank `name`, an `inputs_schema`/`outputs_schema` whose root is
/// not an object or boolean, or a `("action", name)` pair already seen earlier
/// in the same request. See [`validate_manifest_provider_key`] for why sharing
/// `keys` with it is safe and why cross-package duplicates are rejected.
fn validate_manifest_action_key<'a>(
    keys: &mut HashSet<(&'a str, &'a str)>,
    action: &'a ManifestActionInput,
) -> Result<(), InternalError> {
    if action.name.trim().is_empty()
        || action.description.as_ref().is_some_and(|description| description.chars().count() > 4000)
        || !is_json_schema(&action.inputs_schema)
        || !is_json_schema(&action.outputs_schema)
        || (action.form_check && action.undo.is_some())
        || !keys.insert(("action", action.name.as_str()))
    {
        return Err(InternalError::InvalidInput(
            "action name must be unique and nonblank; schema roots must be objects or booleans"
                .into(),
        ));
    }
    Ok(())
}

fn is_json_schema(value: &Value) -> bool {
    value.is_object() || value.is_boolean()
}

/// Upserts one provider row, keyed by `(package, 'provider', kind)`, carrying
/// its owning plugin's identity values.
async fn upsert_manifest_provider(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    package: &str,
    content_digest: &str,
    distribution_version: Option<&str>,
    provider: &ManifestProviderInput,
) -> Result<(), InternalError> {
    let config_schema_text = serde_json::to_string(&provider.config_schema)
        .map_err(|error| InternalError::Database(error.to_string()))?;
    let resource_spec_text = provider
        .resources
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|error| InternalError::Database(error.to_string()))?;
    sqlx::query(
        "insert into plugin_manifest \
          (package, kind, name, config_schema, content_digest, distribution_version, resource_spec) \
          values ($1, 'provider', $2, $3::jsonb, $4, $5, $6::jsonb) \
         on conflict (package, kind, name) \
         do update set config_schema = excluded.config_schema, \
             content_digest = excluded.content_digest, \
              distribution_version = excluded.distribution_version, \
              resource_spec = excluded.resource_spec, \
              updated_at = now()",
    )
    .bind(package)
    .bind(&provider.kind)
    .bind(&config_schema_text)
    .bind(content_digest)
    .bind(distribution_version)
    .bind(resource_spec_text)
    .execute(&mut **tx)
    .await
    .map_err(|error| InternalError::Database(error.to_string()))?;
    Ok(())
}

/// Upserts one action row, keyed by `(package, 'action', name)`, carrying its
/// owning plugin's identity values.
async fn upsert_manifest_action(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    package: &str,
    content_digest: &str,
    distribution_version: Option<&str>,
    action: &ManifestActionInput,
) -> Result<(), InternalError> {
    let inputs_schema_text = serde_json::to_string(&action.inputs_schema)
        .map_err(|error| InternalError::Database(error.to_string()))?;
    let outputs_schema_text = serde_json::to_string(&action.outputs_schema)
        .map_err(|error| InternalError::Database(error.to_string()))?;
    let example_output_text = action
        .example_output
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|error| InternalError::Database(error.to_string()))?;
    sqlx::query(
        "insert into plugin_manifest \
          (package, kind, name, inputs_schema, outputs_schema, undo, example_output, description, \
            content_digest, distribution_version, form_check) \
           values ($1, 'action', $2, $3::jsonb, $4::jsonb, $5, $6::jsonb, $7, $8, $9, $10) \
         on conflict (package, kind, name) \
         do update set inputs_schema = excluded.inputs_schema, \
             outputs_schema = excluded.outputs_schema, \
             undo = excluded.undo, \
              example_output = excluded.example_output, \
              description = excluded.description, \
             content_digest = excluded.content_digest, \
              distribution_version = excluded.distribution_version, \
              form_check = excluded.form_check, \
              updated_at = now()",
    )
    .bind(package)
    .bind(&action.name)
    .bind(&inputs_schema_text)
    .bind(&outputs_schema_text)
    .bind(&action.undo)
    .bind(&example_output_text)
    .bind(&action.description)
    .bind(content_digest)
    .bind(distribution_version)
    .bind(action.form_check)
    .execute(&mut **tx)
    .await
    .map_err(|error| InternalError::Database(error.to_string()))?;
    Ok(())
}

/// `POST /internal/plugins/manifest` — replaces the whole catalog with the
/// worker's installed plugin snapshot. An empty `plugins` list clears it.
/// The transaction-scoped lock serializes complete snapshots across API
/// instances, including the empty one; the last successful request wins.
/// It cannot establish which image should be authoritative during a mixed-
/// version rollout or rollback: a later old worker can replace a newer catalog.
///
/// Never logs schema content, only counts — the same discipline as
/// `sync_people`'s own log line. Schemas cannot carry a resolved secret value
/// (`SecretRef.__get_pydantic_json_schema__` marks such fields
/// `format: "urm-secret-ref"` instead), but the restraint is kept
/// unconditional rather than made to depend on that being airtight.
async fn register_plugin_manifest(
    State(state): State<InternalState>,
    payload: Result<Json<RegisterManifestInput>, JsonRejection>,
) -> Result<Json<RegisterManifestSummary>, InternalError> {
    // Deserialization errors are 400, but keep Axum's distinct 413/415 for
    // oversized bodies and unsupported media types; none may clear the catalog.
    let Json(input) = payload.map_err(|rejection| match rejection {
        JsonRejection::JsonDataError(_) | JsonRejection::JsonSyntaxError(_) => {
            InternalError::InvalidInput("invalid plugin manifest snapshot".into())
        }
        other => InternalError::ManifestJsonRejection(other),
    })?;
    let keys = manifest_keys(&input)?;
    let mut tx =
        state.pool.begin().await.map_err(|error| InternalError::Database(error.to_string()))?;

    sqlx::query(
        "select pg_advisory_xact_lock(hashtextextended('urm.plugin_manifest.full_snapshot', 0))",
    )
    .execute(&mut *tx)
    .await
    .map_err(|error| InternalError::Database(error.to_string()))?;

    let mut providers = 0usize;
    let mut actions = 0usize;
    for plugin in &input.plugins {
        let distribution_version = plugin.distribution_version.as_deref();
        for provider in &plugin.providers {
            upsert_manifest_provider(
                &mut tx,
                &plugin.package,
                &plugin.content_digest,
                distribution_version,
                provider,
            )
            .await?;
            providers += 1;
        }
        for action in &plugin.actions {
            upsert_manifest_action(
                &mut tx,
                &plugin.package,
                &plugin.content_digest,
                distribution_version,
                action,
            )
            .await?;
            actions += 1;
        }
    }

    sqlx::query(
        "delete from plugin_manifest m where not exists ( \
         select 1 from unnest($1::text[], $2::text[], $3::text[]) as keep(package, kind, name) \
         where keep.package = m.package and keep.kind = m.kind and keep.name = m.name)",
    )
    .bind(&keys.packages)
    .bind(&keys.kinds)
    .bind(&keys.names)
    .execute(&mut *tx)
    .await
    .map_err(|error| InternalError::Database(error.to_string()))?;

    tx.commit().await.map_err(|error| InternalError::Database(error.to_string()))?;

    log_registered_manifest(input.plugins.len(), providers, actions);

    Ok(Json(RegisterManifestSummary { providers, actions }))
}

/// Keep the snapshot summary's field names without expanding a logging macro
/// inside the transaction-heavy handler.
fn log_registered_manifest(plugins: usize, providers: usize, actions: usize) {
    tracing::info!(plugins, providers, actions, "internal: registered a worker's plugin manifest");
}

/// The `status` values `migrations/0001_init.sql`'s check constraint permits,
/// mirrored here so an unknown value is a 400 at the boundary instead of a
/// database error surfacing as a 500.
const RUN_STATUSES: [&str; 4] = ["running", "succeeded", "failed", "canceled"];

/// `POST /internal/runs` request body — one workflow run's state, reported by
/// the worker. Mirrors the worker's run-report contract field for field.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RunReportInput {
    temporal_workflow_id: String,
    temporal_run_id: String,
    workflow_type: String,
    /// Request-owned provenance, never a worker-supplied actor.
    #[serde(default)]
    template_run_request_id: Option<sqlx::types::Uuid>,
    #[serde(default)]
    source_id: Option<String>,
    status: String,
    // Without the workspace's opt-in `serde-human-readable` feature (not
    // enabled — see `Cargo.toml`), `time::OffsetDateTime`'s own `Deserialize`
    // expects the crate's internal component encoding, not the RFC 3339 text
    // the worker sends. The explicit codec accepts the same wire shape
    // `runs.rs` serves.
    #[serde(with = "time::serde::rfc3339")]
    started_at: time::OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    finished_at: Option<time::OffsetDateTime>,
    #[serde(default)]
    error: Option<String>,
    /// `true` for a dry run the API planned. The worker reports only real
    /// executions, so this defaults to `false`; it exists so the field is
    /// round-tripped rather than dropped.
    #[serde(default)]
    is_dry_run: bool,
    /// The template this run executed, `null` for a non-template run.
    #[serde(default)]
    template_name: Option<String>,
    /// The accepted template revision this run executed.
    #[serde(default)]
    template_revision: Option<i64>,
    /// The schedule that fired this run, `null` for a run started by hand or a
    /// non-template run.
    #[serde(default)]
    schedule_id: Option<String>,
}

#[derive(Debug, Serialize)]
struct RunReportSummary {
    id: String,
    status: String,
}

fn report_uuid(
    field: &str,
    value: Option<&str>,
) -> Result<Option<sqlx::types::Uuid>, InternalError> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::parse)
        .transpose()
        .map_err(|_| InternalError::InvalidInput(format!("{field} must be a UUID")))
}

struct RunReportIdentity {
    source: Option<sqlx::types::Uuid>,
    schedule: Option<sqlx::types::Uuid>,
}

fn parse_report_identity(input: &RunReportInput) -> Result<RunReportIdentity, InternalError> {
    validate_run_report_input(input)?;
    Ok(RunReportIdentity {
        source: report_uuid("source_id", input.source_id.as_deref())?,
        schedule: report_uuid("schedule_id", input.schedule_id.as_deref())?,
    })
}

/// `POST /internal/runs` — upserts one workflow run by `temporal_run_id`
/// (`migrations/0001_init.sql`'s unique constraint), so the worker can report
/// `running` at the start and a terminal state at the end without creating a
/// second row. Like `sync_people`, the upsert makes re-sending a report after
/// a network failure safe; unlike a browser mutation it writes no
/// `audit_event` row — it is machine telemetry, not an actor's action, the
/// same reasoning `sync_people` follows.
///
/// `temporal_workflow_id`, `workflow_type`, `source_id` and `started_at` are
/// immutable after the first report. Template provenance must match the accepted
/// request from the first report. Blank identifiers and unknown states are rejected here;
/// database fences serialize conflicting identity/outcome writes.
async fn report_run(
    State(state): State<InternalState>,
    Json(mut input): Json<RunReportInput>,
) -> Result<Json<RunReportSummary>, InternalError> {
    dry_runs::normalize_report(&mut input);
    let identity = parse_report_identity(&input)?;

    let mut tx = state.pool.begin().await.map_err(InternalError::from)?;
    let row = persist_admitted_report(&mut tx, &input, &identity).await?;
    // The upsert itself decided whether this report inserted the row and what
    // the status was before it: idempotent Temporal retries must not look like
    // a second start or a second finish.
    let previous_status: Option<String> = row.get("previous_status");
    let transition = crate::metrics::RunTransition {
        workflow_type: &input.workflow_type,
        is_dry_run: input.is_dry_run,
        inserted: row.get("inserted"),
        previous_status: previous_status.as_deref(),
        status: &input.status,
    };
    let run_id: sqlx::types::Uuid = row.get("id");
    crate::wakeups::notify_run(&mut tx, run_id).await.map_err(InternalError::from)?;
    tx.commit().await?;
    state.wakeups.publish_run(run_id);
    crate::metrics::record_run(transition);
    // Identifiers only; foreign error text is retained data, not diagnostics.
    tracing::info!(temporal_run_id=%input.temporal_run_id,status=%input.status,"internal: reported a workflow run");
    Ok(Json(RunReportSummary {
        id: row.get::<sqlx::types::Uuid, _>("id").to_string(),
        status: row.get("status"),
    }))
}

/// Admit one report against the retained run row and persist its outcome in the
/// caller's transaction. The fences are ordered: template provenance and the
/// resource binding before retention, retention before the report itself.
async fn persist_admitted_report(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    input: &RunReportInput,
    identity: &RunReportIdentity,
) -> Result<PgRow, InternalError> {
    bind_template_run_identity(tx, input, identity.schedule).await?;
    if input.workflow_type == "urm.resource-operation" {
        crate::run_payloads::lock_resource_binding(tx, &input.temporal_run_id).await?;
    }
    crate::run_payloads::ensure_temporal_retained(tx, &input.temporal_run_id).await?;
    dry_runs::require_report(tx, input).await?;
    persist_run_report(tx, input, identity).await
}

/// Persist the reported outcome and its request/outbox effects in the caller's
/// already parent-locked transaction; never expose a partially reported state.
///
/// The returned row carries `inserted` — `true` only for the statement that
/// created the row — and `previous_status`, the status before this report, so
/// `metrics::runs` can count a start once and a finish only on a real
/// transition without a second writer of `run`.
async fn persist_run_report(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    input: &RunReportInput,
    identity: &RunReportIdentity,
) -> Result<PgRow, InternalError> {
    let row = sqlx::query(
        "with previous as ( \
             select status from run where temporal_run_id = $2 \
         ), upserted as ( \
             insert into run \
             (temporal_workflow_id, temporal_run_id, workflow_type, source_id, status, \
              started_at, finished_at, error, is_dry_run, template_name, template_revision, \
               schedule_id, template_run_request_id) \
              values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13) \
              on conflict (temporal_run_id) do update set \
                  temporal_workflow_id = excluded.temporal_workflow_id, \
                  workflow_type = excluded.workflow_type, \
                 status = excluded.status, \
                 finished_at = excluded.finished_at, \
                 error = excluded.error, \
                 is_dry_run = excluded.is_dry_run, \
                 template_name = excluded.template_name, \
                 template_revision = excluded.template_revision, \
                  schedule_id = excluded.schedule_id, \
                  template_run_request_id = run.template_run_request_id, \
                 updated_at = now() \
             returning id, status, workflow_type, is_dry_run, (xmax = 0) as inserted \
         ) \
         select upserted.*, previous.status as previous_status \
           from upserted left join previous on true",
    )
    .bind(&input.temporal_workflow_id)
    .bind(&input.temporal_run_id)
    .bind(&input.workflow_type)
    .bind(identity.source)
    .bind(&input.status)
    .bind(input.started_at)
    .bind(input.finished_at)
    .bind(input.error.as_deref())
    .bind(input.is_dry_run)
    .bind(input.template_name.as_deref())
    .bind(input.template_revision)
    .bind(identity.schedule)
    .bind(input.template_run_request_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(InternalError::from)?;
    record_template_request_outcome(tx, input).await?;
    if input.status == "canceled" {
        crate::access::cancellation::close_created_grants(tx, row.get("id"), None)
            .await
            .map_err(|error| InternalError::Database(format!("{error:?}")))?;
    }
    crate::notifications::enqueue_for_terminal_run(tx, row.get("id"))
        .await
        .map_err(InternalError::from)?;
    Ok(row)
}

async fn record_template_request_outcome(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    input: &RunReportInput,
) -> Result<(), InternalError> {
    if let Some(request_id) = input.template_run_request_id
        && input.status != "running"
        && !input.is_dry_run
    {
        // The request lock was acquired before the run upsert. A delayed start
        // must observe the same terminal outcome even if finish delivery races.
        // Dry runs retain pending intake until their separately saved journal
        // succeeds and the worker explicitly finishes the request.
        sqlx::query(
            "update template_run_request set status=$2,error=$3,updated_at=now() where id=$1",
        )
        .bind(request_id)
        .bind(&input.status)
        .bind(input.error.as_deref())
        .execute(&mut **tx)
        .await
        .map_err(InternalError::from)?;
    }
    Ok(())
}

fn validate_run_report_input(input: &RunReportInput) -> Result<(), InternalError> {
    for (field, value) in [
        ("temporal_workflow_id", &input.temporal_workflow_id),
        ("temporal_run_id", &input.temporal_run_id),
        ("workflow_type", &input.workflow_type),
    ] {
        if value.trim().is_empty() {
            return Err(InternalError::InvalidInput(format!("{field} must not be blank")));
        }
    }
    if !RUN_STATUSES.contains(&input.status.as_str()) {
        return Err(InternalError::InvalidInput(format!(
            "status must be one of {}",
            RUN_STATUSES.join(", ")
        )));
    }
    Ok(())
}

impl From<sqlx::Error> for InternalError {
    fn from(error: sqlx::Error) -> Self {
        if error.as_database_error().is_some_and(|error| error.code().as_deref() == Some("UR121")) {
            return Self::PayloadRemoved;
        }
        if error.as_database_error().is_some_and(|error| {
            error.code().as_deref() == Some("UR160")
                || error.constraint() == Some("run_template_run_request_id_key")
        }) {
            Self::Conflict("execution identity or terminal outcome conflicts".to_owned())
        } else {
            Self::Database(error.to_string())
        }
    }
}

/// Cross-row writers take Request -> Run. Journal writers only take
/// Run -> Step -> Attempt and never acquire a request lock afterward.
async fn bind_template_run_identity(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    input: &RunReportInput,
    schedule_id: Option<sqlx::types::Uuid>,
) -> Result<(), InternalError> {
    if input.workflow_type != crate::template_runs::WORKFLOW_TYPE {
        if input.template_run_request_id.is_some()
            || input.template_name.is_some()
            || input.template_revision.is_some()
            || schedule_id.is_some()
            || input.is_dry_run
        {
            return Err(InternalError::InvalidInput(
                "non-template run has template identity".to_owned(),
            ));
        }
        return Ok(());
    }
    let id = input.template_run_request_id.ok_or_else(|| {
        InternalError::InvalidInput("template_run_request_id is required".to_owned())
    })?;
    let request = sqlx::query("select template_name, template_revision, template_id, dry_run, schedule_id, temporal_run_id, status from template_run_request where id=$1 for update")
        .bind(id).fetch_optional(&mut **tx).await.map_err(InternalError::from)?
        .ok_or(InternalError::TemplateRunRequestNotFound)?;
    crate::run_payloads::ensure_request_retained(tx, id).await?;
    validate_template_run_identity(input, &request, schedule_id)?;
    let existing_owner: Option<Option<sqlx::types::Uuid>> = sqlx::query_scalar(
        "select template_run_request_id from run where temporal_run_id=$1 for update",
    )
    .bind(&input.temporal_run_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(InternalError::from)?;
    if existing_owner.is_some_and(|owner| owner != Some(id)) {
        return Err(InternalError::Conflict(
            "execution belongs to another template request".to_owned(),
        ));
    }
    let status: String = request.get("status");
    if matches!(status.as_str(), "succeeded" | "failed" | "canceled") && status != input.status {
        return Err(InternalError::Conflict("request outcome is terminal".to_owned()));
    }
    if request.get::<Option<String>, _>("temporal_run_id").is_none() {
        if request.get::<String, _>("status") != "pending" {
            return Err(InternalError::Conflict(
                "terminal request cannot bind an execution".to_owned(),
            ));
        }
        sqlx::query("update template_run_request set temporal_run_id=$2 where id=$1")
            .bind(id)
            .bind(&input.temporal_run_id)
            .execute(&mut **tx)
            .await
            .map_err(InternalError::from)?;
    }
    Ok(())
}

fn validate_template_run_identity(
    input: &RunReportInput,
    request: &sqlx::postgres::PgRow,
    schedule_id: Option<sqlx::types::Uuid>,
) -> Result<(), InternalError> {
    let dry: bool = request.get("dry_run");
    let expected_workflow = if dry {
        format!("dry-run/{}", input.temporal_run_id)
    } else {
        format!("template-run-{}", input.template_run_request_id.expect("validated request id"))
    };
    let bound_run: Option<String> = request.get("temporal_run_id");
    let template_matches = input.template_name.as_deref()
        == Some(request.get::<String, _>("template_name").as_str())
        && input.template_revision == Some(request.get::<i64, _>("template_revision"));
    if input.temporal_workflow_id != expected_workflow
        || input.is_dry_run != dry
        || input.source_id.is_some()
        || !template_matches
        || schedule_id != request.get::<Option<sqlx::types::Uuid>, _>("schedule_id")
        || bound_run.as_deref().is_some_and(|bound| bound != input.temporal_run_id)
    {
        return Err(InternalError::Conflict(
            "report does not match its template request".to_owned(),
        ));
    }
    Ok(())
}

/// One run whose cancellation was asked and not yet recorded. `id` is the
/// internal run id the outcome endpoint (`POST /internal/runs/{id}/canceled`)
/// addresses; `temporal_workflow_id`/`temporal_run_id` are what the worker
/// needs to address the workflow in Temporal.
#[derive(Debug, Serialize)]
struct CancelRequestedRunRecord {
    id: String,
    temporal_workflow_id: String,
    temporal_run_id: String,
}

// `status = 'running'` is what makes the scan one-shot per run: a run that
// already reached `canceled` keeps a non-null `cancel_requested_at` (the
// history of who asked stays readable) but must not be handed to the worker
// again, or every tick would re-cancel the same dead workflow. The partial
// index `run_cancel_requested_idx` serves exactly this predicate.
const CANCEL_REQUESTED_QUERY: &str = "select id, temporal_workflow_id, temporal_run_id \
     from run \
     where cancel_requested_at is not null and status = 'running' \
     order by cancel_requested_at, id";

/// `GET /internal/runs/cancel-requested` — runs the portal asked to cancel
/// (`migrations/0001_init.sql`) and which are still `running`. Not
/// paginated: the set is bounded by how many executions an operator can ask to
/// stop between two ticks, not by the size of the run history.
async fn list_cancel_requested_runs(
    State(state): State<InternalState>,
) -> Result<Json<Vec<CancelRequestedRunRecord>>, InternalError> {
    let rows = sqlx::query(CANCEL_REQUESTED_QUERY)
        .fetch_all(&state.pool)
        .await
        .map_err(|error| InternalError::Database(error.to_string()))?;

    let runs: Vec<CancelRequestedRunRecord> = rows
        .iter()
        .map(|row| CancelRequestedRunRecord {
            id: row.get::<sqlx::types::Uuid, _>("id").to_string(),
            temporal_workflow_id: row.get("temporal_workflow_id"),
            temporal_run_id: row.get("temporal_run_id"),
        })
        .collect();

    // Count only — a cancellation request carries the requester's identity in
    // another table, and no identifier here belongs in a log line.
    tracing::info!(count = runs.len(), "internal: listed runs with a requested cancellation");

    Ok(Json(runs))
}

#[derive(Debug, Serialize)]
struct RunCanceledAck {
    id: String,
    status: String,
}

/// `POST /internal/runs/{id}/canceled` — records that Temporal confirmed a
/// cancellation: `status = 'canceled'` and `finished_at` set. The worker calls
/// this only after the workflow handle's `cancel()` returned, which is why the
/// update does not second-guess the answer — the run's own history is only as
/// honest as this single path.
///
/// Idempotent: a repeated call matches the same row and writes the same state,
/// so a retry after a dropped HTTP response is safe. `coalesce(finished_at,
/// now())` leaves an already-recorded finish where it was. An id that names no
/// run is a `404` — a run can be deleted only by deleting its history, which
/// this API never does, so a miss is a real miss.
const MARK_RUN_CANCELED_QUERY: &str = "update run \
     set status = 'canceled', finished_at = coalesce(finished_at, now()), updated_at = now() \
     where id = $1 \
     returning id, status, workflow_type, is_dry_run, \
         (select status from run where id = $1) as previous_status";

async fn report_run_canceled(
    State(state): State<InternalState>,
    Path(id): Path<String>,
) -> Result<Json<RunCanceledAck>, InternalError> {
    let run_id: sqlx::types::Uuid = id.parse().map_err(|_| InternalError::RunNotFound)?;

    let mut tx = state.pool.begin().await.map_err(InternalError::from)?;
    let request_id = crate::run_payloads::lock_run(&mut tx, run_id).await?;
    crate::run_payloads::ensure_retained(&mut tx, run_id).await?;
    let row = record_canceled_run(&mut tx, run_id, request_id).await?;
    // The cancellation path is the only writer of a terminal status besides a
    // run report, so it records the same `finished` transition. A repeated ack
    // sees an already terminal status and counts nothing.
    let workflow_type: String = row.get("workflow_type");
    let previous_status: Option<String> = row.get("previous_status");
    let transition = crate::metrics::RunTransition {
        workflow_type: &workflow_type,
        is_dry_run: row.get("is_dry_run"),
        inserted: false,
        previous_status: previous_status.as_deref(),
        status: "canceled",
    };
    crate::wakeups::notify_run(&mut tx, run_id).await.map_err(InternalError::from)?;
    tx.commit().await?;
    state.wakeups.publish_run(run_id);
    crate::metrics::record_run(transition);
    tracing::info!(%run_id, "internal: recorded a canceled run");
    Ok(Json(RunCanceledAck {
        id: row.get::<sqlx::types::Uuid, _>("id").to_string(),
        status: row.get("status"),
    }))
}

/// The request, run outcome and notification outbox share one locked commit.
async fn record_canceled_run(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run_id: sqlx::types::Uuid,
    request_id: Option<sqlx::types::Uuid>,
) -> Result<PgRow, InternalError> {
    if let Some(request_id) = request_id {
        sqlx::query(
            "update template_run_request set status='canceled',updated_at=now() where id=$1",
        )
        .bind(request_id)
        .execute(&mut **tx)
        .await
        .map_err(InternalError::from)?;
    }
    let row = sqlx::query(MARK_RUN_CANCELED_QUERY)
        .bind(run_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(InternalError::from)?;
    crate::access::cancellation::close_created_grants(tx, run_id, None)
        .await
        .map_err(|error| InternalError::Database(format!("{error:?}")))?;
    crate::notifications::enqueue_for_terminal_run(tx, run_id)
        .await
        .map_err(InternalError::from)?;
    Ok(row)
}

/// One pending template-run request the worker must drain. `body` and
/// `variables` are the snapshots the API took when the operator asked, parsed
/// back from `jsonb` — the worker needs them exactly as stored.
#[derive(Debug, Serialize)]
struct PendingTemplateRunRecord {
    id: String,
    template_name: String,
    template_revision: i64,
    body: Value,
    variables: Value,
    /// Nonsecret installation values frozen when this request was accepted.
    install_vars: Value,
    /// The schedule that enqueued this request, `null` for a hand-made request.
    schedule_id: Option<String>,
    /// `true` for a dry run: the worker executes it with the interpreter core
    /// in-process, never starting a workflow or calling an action handler.
    dry_run: bool,
    /// The run row the dry run writes its trace into, set when the API enqueued
    /// the dry run; `null` for a real request, whose run id Temporal assigns.
    temporal_run_id: Option<String>,
    /// The stored, immutable execution manifest this request carries — the pins
    /// the worker must execute, never a freshly computed set.
    execution_manifest: Value,
    /// The sole durable result for delivery retries; never re-execute if set.
    dry_result: Option<Value>,
    /// W3C `traceparent` of the request that accepted this row, so the worker's
    /// execution joins the API's trace; `null` when it was accepted untraced.
    traceparent: Option<String>,
}

#[derive(Debug, Serialize)]
struct PendingTemplateRunList {
    requests: Vec<PendingTemplateRunRecord>,
}

// Both request kinds drain here: a real request starts a workflow, a dry run is
// executed in-process by the interpreter core with no handler called. The
// `dry_run` flag travels on the record so the worker picks the path. `status =
// 'pending'` keeps the scan one-shot per request. `order by created_at, id` is
// a stable drain order; `limit 50` bounds one tick's work.
const PENDING_TEMPLATE_RUNS_QUERY: &str = "select id, template_name, template_revision, \
         body::text as body, variables::text as variables, install_vars::text as install_vars, \
         schedule_id, \
         dry_run, temporal_run_id, execution_manifest::text as execution_manifest, dry_result, \
         traceparent \
     from template_run_request \
      where status = 'pending' and not exists \
          (select 1 from template_run_child child \
           where child.child_request_id = template_run_request.id) \
     order by created_at, id \
     limit 50";

/// `GET /internal/template-runs/pending` — template-run requests waiting for the
/// worker, real and dry alike. The `dry_run` flag tells the worker which path to
/// take: a real request becomes a workflow, a dry run is interpreted in-process
/// without ever calling an action handler.
async fn list_pending_template_runs(
    State(state): State<InternalState>,
) -> Result<Json<PendingTemplateRunList>, InternalError> {
    let rows = sqlx::query(PENDING_TEMPLATE_RUNS_QUERY)
        .fetch_all(&state.pool)
        .await
        .map_err(|error| InternalError::Database(error.to_string()))?;

    let mut requests = Vec::with_capacity(rows.len());
    for row in &rows {
        let body_text: String = row.get("body");
        let body = serde_json::from_str(&body_text).map_err(|error| {
            InternalError::Database(format!("stored template body is not valid JSON: {error}"))
        })?;
        let variables_text: String = row.get("variables");
        let variables = serde_json::from_str(&variables_text).map_err(|error| {
            InternalError::Database(format!("stored variables are not valid JSON: {error}"))
        })?;
        let install_vars_text: String = row.get("install_vars");
        let install_vars = serde_json::from_str(&install_vars_text).map_err(|error| {
            InternalError::Database(format!("stored install_vars is not valid JSON: {error}"))
        })?;
        let manifest_text: String = row.get("execution_manifest");
        let execution_manifest = serde_json::from_str(&manifest_text).map_err(|error| {
            InternalError::Database(format!("stored execution_manifest is not valid JSON: {error}"))
        })?;
        requests.push(PendingTemplateRunRecord {
            id: row.get::<sqlx::types::Uuid, _>("id").to_string(),
            template_name: row.get("template_name"),
            template_revision: row.get("template_revision"),
            body,
            variables,
            install_vars,
            schedule_id: row
                .get::<Option<sqlx::types::Uuid>, _>("schedule_id")
                .map(|id| id.to_string()),
            dry_run: row.get("dry_run"),
            temporal_run_id: row.get("temporal_run_id"),
            execution_manifest,
            dry_result: row.get("dry_result"),
            traceparent: row.get("traceparent"),
        });
    }

    // Count only — a body may name sources and a request carries a requester.
    tracing::info!(count = requests.len(), "internal: listed pending template runs");

    Ok(Json(PendingTemplateRunList { requests }))
}

/// Acknowledges a template-run request transition. `temporal_run_id` is the
/// workflow handle the worker started, `null` until it reports one.
#[derive(Debug, Serialize)]
struct TemplateRunRequestAck {
    id: String,
    status: String,
    temporal_run_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TemplateRunStartedInput {
    temporal_run_id: String,
}

#[derive(Debug, Deserialize)]
struct TemplateRunFinishedInput {
    status: String,
    #[serde(default)]
    error: Option<String>,
}

/// A start retry for the same concrete execution is harmless. No start can
/// resurrect a terminal request or replace an execution bound by first report.
async fn mark_template_run_started(
    State(state): State<InternalState>,
    Path(id): Path<String>,
    Json(input): Json<TemplateRunStartedInput>,
) -> Result<Json<TemplateRunRequestAck>, InternalError> {
    if input.temporal_run_id.trim().is_empty() {
        return Err(InternalError::InvalidInput("temporal_run_id must not be blank".to_owned()));
    }
    let request_id: sqlx::types::Uuid =
        id.parse().map_err(|_| InternalError::TemplateRunRequestNotFound)?;
    let mut tx = state.pool.begin().await.map_err(InternalError::from)?;
    let current = sqlx::query(
        "select status, temporal_run_id from template_run_request where id=$1 for update",
    )
    .bind(request_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(InternalError::from)?
    .ok_or(InternalError::TemplateRunRequestNotFound)?;
    let status: String = current.get("status");
    crate::run_payloads::ensure_request_retained(&mut tx, request_id).await?;
    let run: Option<String> = current.get("temporal_run_id");
    if !matches!(status.as_str(), "pending" | "started")
        || run.as_deref().is_some_and(|run| run != input.temporal_run_id)
    {
        return Err(InternalError::Conflict("request cannot start this execution".to_owned()));
    }
    let row = sqlx::query("update template_run_request set status='started',temporal_run_id=$2,updated_at=now() where id=$1 returning status,temporal_run_id")
        .bind(request_id).bind(&input.temporal_run_id).fetch_one(&mut *tx).await.map_err(InternalError::from)?;
    tx.commit().await.map_err(InternalError::from)?;
    Ok(Json(TemplateRunRequestAck {
        id: request_id.to_string(),
        status: row.get("status"),
        temporal_run_id: row.get("temporal_run_id"),
    }))
}

/// `POST /internal/template-runs/{id}/finished` — records a request's terminal
/// outcome. An unknown id is a `404`; re-reporting an already-terminal request
/// is harmless only for the same outcome; the first error is retained.
async fn finish_template_run(
    State(state): State<InternalState>,
    Path(id): Path<String>,
    Json(input): Json<TemplateRunFinishedInput>,
) -> Result<Json<TemplateRunRequestAck>, InternalError> {
    if !matches!(input.status.as_str(), "succeeded" | "failed" | "canceled") {
        return Err(InternalError::InvalidInput(
            "status must be one of succeeded, failed, canceled".to_owned(),
        ));
    }
    let request_id: sqlx::types::Uuid =
        id.parse().map_err(|_| InternalError::TemplateRunRequestNotFound)?;

    let mut tx =
        state.pool.begin().await.map_err(|error| InternalError::Database(error.to_string()))?;

    let row = finish_request_transaction(&mut tx, request_id, &input).await?;

    tx.commit().await.map_err(|error| InternalError::Database(error.to_string()))?;

    tracing::info!(%request_id, status = %input.status, "internal: recorded a template run request outcome");

    Ok(Json(TemplateRunRequestAck {
        id: request_id.to_string(),
        status: row.get("status"),
        temporal_run_id: row.get("temporal_run_id"),
    }))
}

/// The caller holds Request → Run → Step → Attempt locks. Form failures and
/// worker terminal reports share this transaction writer and notifications.
pub(crate) async fn fail_template_run(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    request_id: sqlx::types::Uuid,
    reason: &str,
) -> Result<(), InternalError> {
    let input =
        TemplateRunFinishedInput { status: "failed".to_owned(), error: Some(reason.to_owned()) };
    finish_request_transaction(tx, request_id, &input).await?;
    Ok(())
}

async fn finish_request_transaction(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    request_id: sqlx::types::Uuid,
    input: &TemplateRunFinishedInput,
) -> Result<PgRow, InternalError> {
    sqlx::query("select id from template_run_request where id=$1 for update")
        .bind(request_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(InternalError::TemplateRunRequestNotFound)?;
    crate::run_payloads::ensure_request_retained(tx, request_id).await?;
    dry_runs::require_finish(tx, request_id, input).await?;
    let row = sqlx::query(
        "update template_run_request \
         set status = $2, error = $3, updated_at = now() \
         where id = $1 \
         returning status, temporal_run_id",
    )
    .bind(request_id)
    .bind(&input.status)
    .bind(input.error.as_deref())
    .fetch_optional(&mut **tx)
    .await
    .map_err(InternalError::from)?
    .ok_or(InternalError::TemplateRunRequestNotFound)?;

    finish_materialized_run(tx, request_id, input).await?;
    Ok(row)
}

/// The request lock precedes the run lock. Only the immutable provenance link
/// owns this write; a failed request without an execution invents no run or
/// notification. Notification failures roll back both outcomes with this tx.
async fn finish_materialized_run(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    request_id: sqlx::types::Uuid,
    input: &TemplateRunFinishedInput,
) -> Result<(), InternalError> {
    let run_id = sqlx::query_scalar::<_, sqlx::types::Uuid>(
        "update run set status=$2,finished_at=coalesce(finished_at,now()),error=$3,updated_at=now() \
         where template_run_request_id=$1 returning id",
    )
    .bind(request_id)
    .bind(&input.status)
    .bind(input.error.as_deref())
    .fetch_optional(&mut **tx)
    .await
    .map_err(InternalError::from)?;
    if let Some(run_id) = run_id {
        if input.status == "canceled" {
            crate::access::cancellation::close_created_grants(tx, run_id, None)
                .await
                .map_err(|error| InternalError::Database(format!("{error:?}")))?;
        }
        crate::notifications::enqueue_for_terminal_run(tx, run_id)
            .await
            .map_err(InternalError::from)?;
    }
    Ok(())
}

/// One schedule definition the worker reconciles into a Temporal schedule.
#[derive(Debug, Serialize)]
struct TemplateScheduleRecord {
    id: String,
    template_name: String,
    every_seconds: i32,
    enabled: bool,
}

/// The reconcile input. Ordered `t.name, s.created_at, s.id` so a caller that
/// processes it in order sees a stable sequence across ticks.
const TEMPLATE_SCHEDULES_QUERY: &str = "select s.id, t.name as template_name, s.every_seconds, \
            s.enabled \
     from template_schedule s \
     join template t on t.id = s.template_id \
     order by t.name, s.created_at, s.id";

/// `GET /internal/template-schedules` — every schedule definition, as a plain
/// JSON array. Not paginated: the set is bounded by how many schedules an
/// operator creates, not by run volume.
async fn list_template_schedules(
    State(state): State<InternalState>,
) -> Result<Json<Vec<TemplateScheduleRecord>>, InternalError> {
    let rows = sqlx::query(TEMPLATE_SCHEDULES_QUERY)
        .fetch_all(&state.pool)
        .await
        .map_err(|error| InternalError::Database(error.to_string()))?;

    let schedules: Vec<TemplateScheduleRecord> = rows
        .iter()
        .map(|row| TemplateScheduleRecord {
            id: row.get::<sqlx::types::Uuid, _>("id").to_string(),
            template_name: row.get("template_name"),
            every_seconds: row.get("every_seconds"),
            enabled: row.get("enabled"),
        })
        .collect();

    tracing::info!(count = schedules.len(), "internal: listed template schedules");

    Ok(Json(schedules))
}

#[derive(Debug, Deserialize)]
struct ScheduleRunRequestInput {
    fire_key: String,
}

/// `POST /internal/template-schedules/{id}/request` response — the enqueued (or
/// already existing) request plus the identity the worker needs.
#[derive(Debug, Serialize)]
struct ScheduledRunRequestRecord {
    id: String,
    template_name: String,
    template_revision: i64,
    schedule_id: String,
}

/// `POST /internal/template-schedules/{id}/request` — enqueues one real
/// template-run request for a fired schedule. A blank `fire_key` is a `400`, an
/// unknown schedule a `404`; a disabled schedule or unpublished template is a
/// `409`. The insert is idempotent on `fire_key`, so a
/// retried activity gets the first request back instead of enqueuing twice. The
/// schedule's creator becomes the request's requester, and the schedule's
/// variables use the shared planner's stored-reference policy.
async fn request_scheduled_template_run(
    State(state): State<InternalState>,
    Path(id): Path<String>,
    Json(input): Json<ScheduleRunRequestInput>,
) -> Result<Json<ScheduledRunRequestRecord>, InternalError> {
    let fire_key = input.fire_key.trim();
    if fire_key.is_empty() {
        return Err(InternalError::InvalidInput("fire_key must not be blank".to_owned()));
    }
    let schedule_id: sqlx::types::Uuid =
        id.parse().map_err(|_| InternalError::TemplateScheduleNotFound)?;

    let mut tx = state.pool.begin().await.map_err(InternalError::from)?;
    let receipt = accept_scheduled_fire(&mut tx, &state, schedule_id, fire_key).await?;
    crate::wakeups::notify_dispatch(&mut tx, crate::wakeups::TOPIC_TEMPLATE_RUNS)
        .await
        .map_err(InternalError::from)?;
    tx.commit().await.map_err(InternalError::from)?;
    state.wakeups.publish_dispatch(crate::wakeups::TOPIC_TEMPLATE_RUNS);
    tracing::info!(%schedule_id, "internal: resolved a scheduled template run");
    Ok(Json(receipt))
}

async fn accept_scheduled_fire(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    state: &InternalState,
    schedule_id: sqlx::types::Uuid,
    fire_key: &str,
) -> Result<ScheduledRunRequestRecord, InternalError> {
    if let Some(receipt) = lock_schedule_fire_receipt(tx, schedule_id, fire_key).await? {
        return Ok(receipt);
    }

    let ScheduleFireBasis {
        template_name,
        variables,
        created_by,
        template_id,
        template_revision,
        ..
    } = load_schedule_fire_basis(tx, schedule_id).await?;

    // Validation only: `prepared.variables` here is the schedule's own stored
    // map, already substituted into `secret://…` references at schedule
    // creation. `reference_secret_variables` must never run again on a fire —
    // it would refuse the very reference the earlier substitution wrote — so
    // this enqueues that stored map unchanged, which is what keeps idempotent
    // re-planning correct across a retried worker activity (URM-103).
    let prepared = prepare_stored_run(
        &state.pool,
        tx,
        RunAuthority { context: state.auth.authorization_context(), actor_id: created_by },
        TemplateSelection {
            name: &template_name,
            id: Some(template_id),
            expected_revision: template_revision,
        },
        &variables,
    )
    .await
    .map_err(InternalError::from)?;
    authorize_schedule_fire(tx, state, schedule_id, template_id, created_by, &prepared.body)
        .await?;
    let enqueued = enqueue_run(
        tx,
        sqlx::types::Uuid::new_v4(),
        EnqueueRun {
            template_id,
            template_name: &template_name,
            template_revision: prepared.revision,
            body: &prepared.body,
            variables: &prepared.variables,
            manifest: &prepared.manifest,
            install_vars: &prepared.install_vars,
            requested_by_principal_id: created_by,
            authority: &crate::auth::principal::ExecutionAuthority::Principal,
            schedule_id: Some(schedule_id),
            fire_key: Some(fire_key),
        },
    )
    .await
    .map_err(InternalError::from)?;

    Ok(ScheduledRunRequestRecord {
        id: enqueued.id.to_string(),
        template_name: enqueued.template_name,
        template_revision: enqueued.template_revision,
        schedule_id: schedule_id.to_string(),
    })
}

#[derive(sqlx::FromRow)]
struct ScheduleFireBasis {
    template_name: String,
    variables: Value,
    enabled: bool,
    created_by: sqlx::types::Uuid,
    template_id: sqlx::types::Uuid,
    template_revision: i64,
}

async fn load_schedule_fire_basis(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    schedule_id: sqlx::types::Uuid,
) -> Result<ScheduleFireBasis, InternalError> {
    let basis: ScheduleFireBasis = sqlx::query_as(
        "select t.name as template_name, s.variables, s.enabled, \
                s.created_by_principal_id as created_by, s.template_id, s.template_revision \
         from template_schedule s join template t on t.id=s.template_id where s.id=$1",
    )
    .bind(schedule_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(InternalError::TemplateScheduleNotFound)?;
    if !basis.enabled {
        return Err(InternalError::Conflict("template schedule is disabled".to_owned()));
    }
    Ok(basis)
}

/// Serializes the global fire identity before any mutable resource validation.
async fn lock_schedule_fire_receipt(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    schedule_id: sqlx::types::Uuid,
    fire_key: &str,
) -> Result<Option<ScheduledRunRequestRecord>, InternalError> {
    sqlx::query(
        "select pg_advisory_xact_lock(\
         hashtextextended('urm.template_schedule.fire:' || $1::text, 0))",
    )
    .bind(fire_key)
    .execute(&mut **tx)
    .await?;
    let Some(existing) = sqlx::query(
        "select id, template_name, template_revision, schedule_id \
         from template_run_request where fire_key = $1",
    )
    .bind(fire_key)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(None);
    };
    if existing.get::<Option<sqlx::types::Uuid>, _>("schedule_id") != Some(schedule_id) {
        return Err(InternalError::Conflict(
            "fire_key already belongs to another schedule".to_owned(),
        ));
    }
    Ok(Some(ScheduledRunRequestRecord {
        id: existing.get::<sqlx::types::Uuid, _>("id").to_string(),
        template_name: existing.get("template_name"),
        template_revision: existing.get("template_revision"),
        schedule_id: schedule_id.to_string(),
    }))
}

/// Locks the mutable schedule basis and authorizes a fresh enqueue against the
/// creator's current rights. Existing fire receipts never repeat this mutation.
async fn authorize_schedule_fire(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    state: &InternalState,
    schedule_id: sqlx::types::Uuid,
    template_id: sqlx::types::Uuid,
    created_by: sqlx::types::Uuid,
    body: &Value,
) -> Result<(), InternalError> {
    let schedule = sqlx::query("select enabled,template_id,created_by_principal_id from template_schedule where id=$1 for update")
        .bind(schedule_id).fetch_optional(&mut **tx).await?
        .ok_or(InternalError::TemplateScheduleNotFound)?;
    if !schedule.get::<bool, _>("enabled")
        || schedule.get::<sqlx::types::Uuid, _>("template_id") != template_id
        || schedule.get::<sqlx::types::Uuid, _>("created_by_principal_id") != created_by
    {
        return Err(InternalError::Conflict("schedule execution basis changed".to_owned()));
    }
    if crate::access::process::contains_access_actions(body) {
        crate::access::process::require_process_authority(
            tx,
            state.auth.authorization_context(),
            created_by,
            body,
        )
        .await?;
    }
    Ok(())
}

/// Immutable resource references and source configuration for a directory effect.
#[derive(Debug, Serialize)]
struct GrantDirectoryWriteRecord {
    grant_id: String,
    member_ref: crate::resource_contract::ResourceRef,
    group_ref: crate::resource_contract::ResourceRef,
    source_kind: String,
    source_config: Value,
}

/// The accepted provider binding is required only after acquiring the write.
#[derive(Debug, Serialize)]
struct AcquiredGrantDirectoryWriteRecord {
    #[serde(flatten)]
    record: GrantDirectoryWriteRecord,
    package: String,
    content_digest: String,
    resource_spec: crate::resource_contract::ResourceProviderSpec,
}

/// Parses the `source_config` text of one [`GrantDirectoryWriteRecord`] row,
/// the same "stored JSON is malformed" refusal `list_sources` makes.
fn directory_write_records(
    rows: &[PgRow],
) -> Result<Vec<GrantDirectoryWriteRecord>, InternalError> {
    rows.iter()
        .map(|row| {
            let config_text: String = row.get("source_config");
            let source_config = serde_json::from_str(&config_text).map_err(|error| {
                InternalError::Database(format!("stored config is not valid JSON: {error}"))
            })?;
            Ok(GrantDirectoryWriteRecord {
                grant_id: row.get::<sqlx::types::Uuid, _>("grant_id").to_string(),
                member_ref: crate::resource_contract::ResourceRef {
                    source_id: row.get("source_id"),
                    resource_type: "user".to_owned(),
                    external_id: row.get("member_external_id"),
                },
                group_ref: crate::resource_contract::ResourceRef {
                    source_id: row.get("source_id"),
                    resource_type: "group".to_owned(),
                    external_id: row.get("group_external_id"),
                },
                source_kind: row.get("source_kind"),
                source_config,
            })
        })
        .collect()
}

// Live grants of sources that allow writes, whose membership still has to be
// added. A live grant is one that has no window left or is indefinite: the
// predicate explicitly admits a null `expires_at`, because a range comparison
// alone would hide every indefinite grant from the directory write. The
// partial index `access_grant_apply_idx` serves the state predicate; a revoked
// or recorded grant never enters it.
const PENDING_APPLY_QUERY: &str = "select access_grant.id as grant_id, \
         account.source_id, account.external_id as member_external_id, \
         directory_group.external_id as group_external_id, \
         source.kind as source_kind, source.config::text as source_config \
     from access_grant \
     join account on account.id = access_grant.account_id \
     join directory_group on directory_group.id = access_grant.group_id \
     join source on source.id = account.source_id \
       where access_grant.apply_state = 'pending' \
        and account.source_id = directory_group.source_id \
        and account.absent_since is null and directory_group.absent_since is null \
        and (case when source.kind = 'idp.keycloak' then \
            directory_group.attributes->>'membership_support' = 'keycloak_direct' \
            and source.config->'sync_memberships' = 'true'::jsonb \
            and source.config->'allow_writes' = 'true'::jsonb \
            and exists (select 1 from jsonb_array_elements_text( \
                case when jsonb_typeof(source.config->'managed_group_ids') = 'array' \
                    then source.config->'managed_group_ids' else '[]'::jsonb end \
            ) managed(id) \
                where managed.id = directory_group.external_id) \
         else directory_group.attributes->>'membership_support' = 'member_dn' end) \
        and access_grant.write_operation_id is null \
       and access_grant.revoked_at is null \
       and (access_grant.expires_at is null or access_grant.expires_at > now()) \
     order by access_grant.granted_at, access_grant.id";

// Grants that were actually written and have since been revoked: the
// memberships the worker must remove. Served by `access_grant_remove_idx`.
// Ownership is required as well: a membership whose creation URM never proved
// (`ownership = 'unknown'`) is not removal's to delete.
const PENDING_REMOVE_QUERY: &str = "select access_grant.id as grant_id, \
         account.source_id, account.external_id as member_external_id, \
         directory_group.external_id as group_external_id, \
         source.kind as source_kind, source.config::text as source_config \
     from access_grant \
     join account on account.id = access_grant.account_id \
     join directory_group on directory_group.id = access_grant.group_id \
     join source on source.id = account.source_id \
      where access_grant.revoked_at is not null \
        and account.source_id = directory_group.source_id \
        and account.absent_since is null and directory_group.absent_since is null \
        and (case when source.kind = 'idp.keycloak' then \
            directory_group.attributes->>'membership_support' = 'keycloak_direct' \
            and source.config->'sync_memberships' = 'true'::jsonb \
            and source.config->'allow_writes' = 'true'::jsonb \
            and exists (select 1 from jsonb_array_elements_text( \
                case when jsonb_typeof(source.config->'managed_group_ids') = 'array' \
                    then source.config->'managed_group_ids' else '[]'::jsonb end \
            ) managed(id) \
                where managed.id = directory_group.external_id) \
         else directory_group.attributes->>'membership_support' = 'member_dn' end) \
       and access_grant.apply_state = 'applied' \
        and access_grant.ownership in ('urm', 'adopted') \
         and access_grant.membership_removed_at is null \
         and (access_grant.write_operation_id is null or \
              (access_grant.write_kind = 'apply' and access_grant.write_finished_at is not null)) \
        and not exists (select 1 from access_grant other \
            where other.account_id = access_grant.account_id \
              and other.group_id = access_grant.group_id \
              and other.id <> access_grant.id and other.revoked_at is null) \
      order by access_grant.expires_at, access_grant.id";

/// `GET /internal/grants/pending-apply` — the memberships to add, oldest
/// grant first. Not paginated: the pending set is bounded by how many grants
/// change between worker ticks, not by the number of people.
async fn list_pending_apply(
    State(state): State<InternalState>,
) -> Result<Json<Vec<GrantDirectoryWriteRecord>>, InternalError> {
    list_directory_writes(&state, PENDING_APPLY_QUERY, "pending-apply").await
}

/// `GET /internal/grants/pending-remove` — the memberships to remove, oldest
/// window first.
async fn list_pending_remove(
    State(state): State<InternalState>,
) -> Result<Json<Vec<GrantDirectoryWriteRecord>>, InternalError> {
    list_directory_writes(&state, PENDING_REMOVE_QUERY, "pending-remove").await
}

async fn list_directory_writes(
    state: &InternalState,
    query: &'static str,
    scan: &'static str,
) -> Result<Json<Vec<GrantDirectoryWriteRecord>>, InternalError> {
    let rows = sqlx::query(query)
        .fetch_all(&state.pool)
        .await
        .map_err(|error| InternalError::Database(error.to_string()))?;

    let mut records = directory_write_records(&rows)?;
    let mut connection = state.pool.acquire().await?;
    let catalog = crate::sources::CapabilityCatalog::load(&mut connection).await?;
    records.retain(|record| {
        catalog.membership_unavailable_reason(&record.source_kind, &record.source_config).is_none()
    });

    // Count only — an external id or a config value belongs in neither a log
    // nor this response summary.
    tracing::info!(
        count = records.len(),
        scan,
        "internal: listed grants awaiting a directory write"
    );

    Ok(Json(records))
}

/// Parses a grant-id path segment. A malformed id is a boundary error (400),
/// distinct from a well-formed id that names no grant (404).
fn grant_id_from_path(id: &str) -> Result<sqlx::types::Uuid, InternalError> {
    id.parse().map_err(|_| InternalError::InvalidInput("id must be a UUID".to_owned()))
}

/// `POST /internal/grants/{id}/apply-result` request body.
#[derive(Debug, Deserialize)]
struct GrantApplyResultInput {
    operation_id: sqlx::types::Uuid,
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    /// Whether URM's write actually created the membership (the directory
    /// action reported a change). An absent flag is unproven effect and is
    /// treated as not owned: a failed or unknown external write must never be
    /// called `applied` and later removed.
    #[serde(default)]
    owned: bool,
}

#[derive(Debug, Serialize)]
struct GrantApplyResultAck {
    grant_id: String,
    apply_state: String,
}

// Успех с доказательством владения: только этот переход закрепляет `urm` и
// делает членство доступным сканированию удаления. `or` в предикате делает
// повтор пустой операцией, но позволяет дописать владение, если строка уже
// была `applied` без доказательства.
const REPORT_APPLY_OK_QUERY: &str = "update access_grant \
         set apply_state = 'applied', ownership = 'urm', applied_at = now(), apply_error = null, write_finished_at = now() \
      where id = $1 and ownership <> 'adopted' and write_finished_at is null \
        and (apply_state is distinct from 'applied' or ownership is distinct from 'urm') \
     returning apply_state";

// Успех без доказательства владения: членство уже было в каталоге, URM его не
// создавал. Грант остаётся записанным (`recorded`) и `unknown`, поэтому удаление
// его никогда не тронет; `ownership <> 'adopted'` защищает явное владение
// оператора от понижения.
const REPORT_APPLY_PREEXISTING_QUERY: &str = "update access_grant \
         set apply_state = 'recorded', ownership = 'unknown', applied_at = null, apply_error = null, write_finished_at = now() \
      where id = $1 and ownership = 'unknown' and write_finished_at is null \
     returning apply_state";

// Неудача двигает только всё ещё `pending` грант: поздняя неудача не должна ни
// откатывать уже приземлившееся участие, ни вновь открывать `recorded`.
const REPORT_APPLY_FAILED_QUERY: &str = "update access_grant \
         set apply_state = 'failed', applied_at = now(), apply_error = $2 \
     where id = $1 and ownership = 'unknown' and write_finished_at is null \
       and (apply_state <> 'failed' or apply_error is distinct from $2) \
     returning apply_state";

/// `POST /internal/grants/{id}/apply-result` — фиксирует, удалась ли запись
/// участия воркером. Успех записывает приземлившуюся запись для известного
/// гранта безоговорочно; неудача двигает только всё ещё `pending` грант. В обоих
/// случаях возвращается текущий `apply_state`, и только несуществующий грант
/// даёт 404.
async fn report_grant_apply_result(
    State(state): State<InternalState>,
    Path(id): Path<String>,
    Json(input): Json<GrantApplyResultInput>,
) -> Result<Json<GrantApplyResultAck>, InternalError> {
    let grant_id = grant_id_from_path(&id)?;

    let mut tx =
        state.pool.begin().await.map_err(|error| InternalError::Database(error.to_string()))?;
    grant_writes::validate_result(&mut tx, grant_id, input.operation_id, "apply", input.ok).await?;

    let updated = if input.ok {
        let query =
            if input.owned { REPORT_APPLY_OK_QUERY } else { REPORT_APPLY_PREEXISTING_QUERY };
        sqlx::query(query).bind(grant_id).fetch_optional(&mut *tx).await
    } else {
        sqlx::query(REPORT_APPLY_FAILED_QUERY)
            .bind(grant_id)
            .bind(input.error.as_deref())
            .fetch_optional(&mut *tx)
            .await
    }
    .map_err(|error| InternalError::Database(error.to_string()))?;

    let apply_state: String = if let Some(row) = updated {
        let action = if input.ok {
            if input.owned { "access.grant.applied" } else { "access.grant.apply_preexisting" }
        } else {
            "access.grant.apply_failed"
        };
        insert_system_audit_event(&mut tx, action, &grant_id.to_string())
            .await
            .map_err(|error| InternalError::Database(error.to_string()))?;
        row.get("apply_state")
    } else {
        // Повторный успех, неудача по уже решённому гранту или неизвестный id:
        // читаем текущее состояние, чтобы повтор отвечал честно, и только
        // настоящий промах даёт 404.
        let current: Option<String> =
            sqlx::query_scalar("select apply_state from access_grant where id = $1")
                .bind(grant_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|error| InternalError::Database(error.to_string()))?;
        current.ok_or(InternalError::GrantNotFound)?
    };

    access_actions::finish_effect(&mut tx, grant_id, input.operation_id, "apply").await?;
    tx.commit().await.map_err(|error| InternalError::Database(error.to_string()))?;

    log_grant_apply_result(grant_id, &apply_state);

    Ok(Json(GrantApplyResultAck { grant_id: grant_id.to_string(), apply_state }))
}

/// One apply-result log line, split out of [`report_grant_apply_result`]
/// because a logging macro's expansion adds enough `if` expressions on its own
/// to trip `clippy::cognitive_complexity` in a function that also carries `?`
/// and control flow.
fn log_grant_apply_result(grant_id: sqlx::types::Uuid, apply_state: &str) {
    tracing::info!(%grant_id, %apply_state, "internal: recorded a directory apply result");
}

/// `POST /internal/grants/{id}/remove-result` request body.
#[derive(Debug, Deserialize)]
struct GrantRemoveResultInput {
    operation_id: sqlx::types::Uuid,
    ok: bool,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Debug, Serialize)]
struct GrantRemoveResultAck {
    grant_id: String,
    #[serde(with = "time::serde::rfc3339::option")]
    membership_removed_at: Option<time::OffsetDateTime>,
}

// `coalesce` is the idempotency: a second success leaves the first removal
// stamp in place. A failure records only the error and leaves the stamp alone.
const REPORT_REMOVE_OK_QUERY: &str = "update access_grant \
         set membership_removed_at = coalesce(membership_removed_at, now()), \
             remove_error = null, write_finished_at = now() \
     where id = $1 and write_finished_at is null \
     returning membership_removed_at";

const REPORT_REMOVE_FAILED_QUERY: &str = "update access_grant \
         set remove_error = $2 \
     where id = $1 and write_finished_at is null and remove_error is distinct from $2 \
     returning membership_removed_at";

/// `POST /internal/grants/{id}/remove-result` — records the outcome of the
/// worker's membership removal. An id that names no grant is a 404.
async fn report_grant_remove_result(
    State(state): State<InternalState>,
    Path(id): Path<String>,
    Json(input): Json<GrantRemoveResultInput>,
) -> Result<Json<GrantRemoveResultAck>, InternalError> {
    let grant_id = grant_id_from_path(&id)?;

    let mut tx =
        state.pool.begin().await.map_err(|error| InternalError::Database(error.to_string()))?;
    grant_writes::validate_result(&mut tx, grant_id, input.operation_id, "remove", input.ok)
        .await?;

    let row = if input.ok {
        sqlx::query(REPORT_REMOVE_OK_QUERY).bind(grant_id).fetch_optional(&mut *tx).await
    } else {
        sqlx::query(REPORT_REMOVE_FAILED_QUERY)
            .bind(grant_id)
            .bind(input.error.as_deref())
            .fetch_optional(&mut *tx)
            .await
    }
    .map_err(|error| InternalError::Database(error.to_string()))?;

    if row.is_some() {
        let action = if input.ok {
            "access.grant.membership_removed"
        } else {
            "access.grant.membership_remove_failed"
        };
        insert_system_audit_event(&mut tx, action, &grant_id.to_string()).await?;
    }
    let membership_removed_at: Option<time::OffsetDateTime> =
        sqlx::query_scalar("select membership_removed_at from access_grant where id = $1")
            .bind(grant_id)
            .fetch_one(&mut *tx)
            .await?;

    access_actions::finish_effect(&mut tx, grant_id, input.operation_id, "remove").await?;
    tx.commit().await.map_err(|error| InternalError::Database(error.to_string()))?;

    log_grant_remove_result(grant_id, input.ok);

    Ok(Json(GrantRemoveResultAck { grant_id: grant_id.to_string(), membership_removed_at }))
}

// Match the apply-result logger: tracing's expansion is not state-machine branching.
fn log_grant_remove_result(grant_id: sqlx::types::Uuid, ok: bool) {
    tracing::info!(%grant_id, ok, "internal: recorded a directory removal result");
}

#[derive(Debug, Serialize)]
struct GrantRevokeExpiredAck {
    grant_id: String,
    #[serde(with = "time::serde::rfc3339")]
    revoked_at: time::OffsetDateTime,
}

// A grant whose window has closed and which no one revoked yet. An unknown id
// and a still-live grant are the same 404: neither is an expired grant to
// revoke. A never-applied `pending` grant is downgraded to `recorded` here —
// nothing was ever written to the directory, so there is nothing to remove.
const REVOKE_EXPIRED_GRANT_QUERY: &str = "update access_grant \
         set revoked_at = coalesce(revoked_at, now()), revoke_reason = 'expired', \
             apply_state = case when apply_state = 'pending' then 'recorded' else apply_state end \
     where id = $1 and expires_at <= now() and revoked_at is null \
     returning revoked_at";

/// `POST /internal/grants/{id}/revoke-expired` — closes a grant whose window
/// passed, recording the lifecycle (not a human) as the reason.
async fn revoke_expired_grant(
    State(state): State<InternalState>,
    Path(id): Path<String>,
) -> Result<Json<GrantRevokeExpiredAck>, InternalError> {
    let grant_id = grant_id_from_path(&id)?;

    let mut tx =
        state.pool.begin().await.map_err(|error| InternalError::Database(error.to_string()))?;

    let row = sqlx::query(REVOKE_EXPIRED_GRANT_QUERY)
        .bind(grant_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| InternalError::Database(error.to_string()))?
        .ok_or(InternalError::GrantNotFound)?;

    crate::notifications::invalidate_grant_notices(&mut tx, grant_id).await?;
    insert_system_audit_event(&mut tx, "access.grant.expired", &grant_id.to_string())
        .await
        .map_err(|error| InternalError::Database(error.to_string()))?;

    let revoked_at: time::OffsetDateTime = row.get("revoked_at");

    tx.commit().await.map_err(|error| InternalError::Database(error.to_string()))?;

    tracing::info!(%grant_id, "internal: revoked an expired grant");

    Ok(Json(GrantRevokeExpiredAck { grant_id: grant_id.to_string(), revoked_at }))
}

// Grants whose window closed but which are still live: what the worker closes
// through `revoke-expired` on each tick. `expires_at is not null` states what
// the range comparison already implies — an indefinite grant has no window and
// is never auto-revoked. The existing partial index on `expires_at`
// (`access_grant_due_idx`) serves the scan.
const EXPIRED_UNREVOKED_QUERY: &str = "select id as grant_id from access_grant \
     where expires_at is not null and expires_at <= now() and revoked_at is null \
     order by expires_at, id";

/// One expired grant the worker still has to close. Only the identifier is
/// returned: closing it needs no directory coordinates, and a grant that was
/// never written must not look like one that has a membership to remove.
#[derive(Debug, Serialize)]
struct ExpiredGrantRecord {
    grant_id: String,
}

/// `GET /internal/grants/expired-unrevoked` — identifiers of grants whose
/// window passed and which no one revoked yet. Not paginated: the set is
/// bounded by the lifecycle interval, not by the number of people. Each id is
/// handed to `revoke-expired`, which records the lifecycle as the reason and
/// lets a written membership enter the removal scan.
async fn list_expired_unrevoked(
    State(state): State<InternalState>,
) -> Result<Json<Vec<ExpiredGrantRecord>>, InternalError> {
    let rows = sqlx::query(EXPIRED_UNREVOKED_QUERY)
        .fetch_all(&state.pool)
        .await
        .map_err(|error| InternalError::Database(error.to_string()))?;

    let records: Vec<ExpiredGrantRecord> = rows
        .iter()
        .map(|row| ExpiredGrantRecord {
            grant_id: row.get::<sqlx::types::Uuid, _>("grant_id").to_string(),
        })
        .collect();

    tracing::info!(count = records.len(), "internal: listed expired grants not yet revoked");

    Ok(Json(records))
}

/// The `level` values a step log line may carry
/// (`migrations/0001_init.sql`), mirrored here so an
/// unknown value is a 400 at the boundary instead of a check-constraint 500.
const RUN_STEP_LOG_LEVELS: [&str; 4] = ["debug", "info", "warning", "error"];

/// Upper bound on the lines one `POST .../steps/{step_id}/logs` request may carry.
/// The worker flushes its buffer per batch; a larger body is a caller bug, not
/// a bigger log.
const MAX_STEP_LOG_LINES: usize = 200;

/// Upper bound on one log line, in characters. The worker already caps what it
/// sends, but the boundary is owned here: a message longer than this is
/// truncated, never rejected — a long line must not cost the whole batch.
const MAX_STEP_LOG_MESSAGE_CHARS: usize = 2048;

/// One log line in a `POST /internal/journal/steps/{step_id}/logs`
/// request. `seq` is the worker's own monotonically increasing number within
/// one `(run, step, attempt)` — the natural key the ingest deduplicates on;
/// `at` is the `workflow.now()` the line was written at; `level` mirrors the
/// constraint in `migrations/0001_init.sql`.
#[derive(Debug, Deserialize)]
struct RunStepLogLineInput {
    seq: i32,
    #[serde(with = "time::serde::rfc3339")]
    at: time::OffsetDateTime,
    level: String,
    message: String,
    #[serde(default = "log_stream")]
    stream: String,
    tool: Option<String>,
    provider: Option<String>,
    #[serde(default)]
    suppress_sensitive: bool,
}

fn log_stream() -> String {
    "log".to_owned()
}

fn valid_log_source(value: Option<&str>) -> bool {
    value.is_none_or(|value| {
        !value.trim().is_empty()
            && value.chars().count() <= 128
            && !value.chars().any(char::is_control)
    })
}

impl RunStepLogLineInput {
    fn validate(&self) -> Result<(), InternalError> {
        if self.suppress_sensitive && self.message != "[redacted]" {
            return Err(InternalError::InvalidInput(
                "suppressed log message must be [redacted]".to_owned(),
            ));
        }
        if !matches!(self.stream.as_str(), "log" | "stdout" | "stderr") {
            return Err(InternalError::InvalidInput("unknown log stream".to_owned()));
        }
        if !valid_log_source(self.tool.as_deref()) || !valid_log_source(self.provider.as_deref()) {
            return Err(InternalError::InvalidInput(
                "log source must be a nonblank identifier of at most 128 characters".to_owned(),
            ));
        }
        if self.stream != "log" && self.tool.is_none() {
            return Err(InternalError::InvalidInput(
                "captured output requires a tool identifier".to_owned(),
            ));
        }
        if self.seq < 1 {
            return Err(InternalError::InvalidInput("line seq must be at least 1".to_owned()));
        }
        if !RUN_STEP_LOG_LEVELS.contains(&self.level.as_str()) {
            return Err(InternalError::InvalidInput(format!(
                "line level must be one of {}",
                RUN_STEP_LOG_LEVELS.join(", ")
            )));
        }
        Ok(())
    }
}

/// The body of one step-log report: the attempt whose lines these are, and the
/// lines themselves.
#[derive(Debug, Deserialize)]
struct RunStepLogsInput {
    attempt: i32,
    #[serde(default)]
    lines: Vec<RunStepLogLineInput>,
}

/// The answer to a step-log report: how many lines were actually stored (a
/// resent line is not) and the greatest `seq` now known for that
/// `(run, step, attempt)`, so the worker can resume numbering without a second
/// read.
#[derive(Debug, Serialize)]
struct RunStepLogsSummary {
    accepted: u64,
    last_seq: i32,
}

/// UUID-addressed atomic ingestion. Exact retries do not duplicate rows;
/// unequal content conflicts. Suppression only removes message content with
/// matching metadata. Equal text on distinct ordinals stays distinct.
async fn report_run_step_logs(
    State(state): State<InternalState>,
    Path(step): Path<String>,
    Json(input): Json<RunStepLogsInput>,
) -> Result<Json<RunStepLogsSummary>, InternalError> {
    let step_id = crate::run_journal::parse_step(&step)?;
    if input.attempt < 1 || input.lines.len() > MAX_STEP_LOG_LINES {
        return Err(InternalError::InvalidInput("invalid attempt or log batch size".to_owned()));
    }
    for line in &input.lines {
        line.validate()?;
        if line.seq > 200 {
            return Err(InternalError::InvalidInput("seq must be at most 200".to_owned()));
        }
    }
    let mut tx = state.pool.begin().await.map_err(InternalError::from)?;
    let run = crate::run_journal::lock_step(&mut tx, step_id).await?;
    crate::run_payloads::ensure_retained(&mut tx, run).await?;
    crate::run_journal::lock_attempt(&mut tx, step_id, input.attempt).await?;
    let accepted = apply_step_log_batch(&mut tx, step_id, input.attempt, input.lines).await?;
    let last_seq = sqlx::query_scalar(
        "select coalesce(max(seq),0) from run_step_log where step_id=$1 and attempt=$2",
    )
    .bind(step_id)
    .bind(input.attempt)
    .fetch_one(&mut *tx)
    .await
    .map_err(InternalError::from)?;
    tx.commit().await.map_err(InternalError::from)?;
    Ok(Json(RunStepLogsSummary { accepted, last_seq }))
}

struct StoredStepLog {
    at: time::OffsetDateTime,
    level: String,
    message: String,
    stream: String,
    tool: Option<String>,
    provider: Option<String>,
}

async fn load_existing_step_logs(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    step_id: sqlx::types::Uuid,
    attempt: i32,
    seqs: &[i32],
) -> Result<HashMap<i32, StoredStepLog>, InternalError> {
    let rows = sqlx::query(
        "select seq, at, level, message, stream, tool, provider \
         from run_step_log where step_id = $1 and attempt = $2 and seq = any($3::int4[])",
    )
    .bind(step_id)
    .bind(attempt)
    .bind(seqs)
    .fetch_all(&mut **tx)
    .await
    .map_err(InternalError::from)?;
    Ok(rows
        .into_iter()
        .map(|row| {
            (
                row.get::<i32, _>("seq"),
                StoredStepLog {
                    at: row.get("at"),
                    level: row.get("level"),
                    message: row.get("message"),
                    stream: row.get("stream"),
                    tool: row.get("tool"),
                    provider: row.get("provider"),
                },
            )
        })
        .collect())
}

async fn apply_step_log_batch(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    step_id: sqlx::types::Uuid,
    attempt: i32,
    lines: Vec<RunStepLogLineInput>,
) -> Result<u64, InternalError> {
    if lines.is_empty() {
        return Ok(0);
    }
    let seqs: Vec<i32> = lines.iter().map(|line| line.seq).collect();
    let mut existing = load_existing_step_logs(tx, step_id, attempt, &seqs).await?;
    let mut update_seqs = Vec::new();
    let mut update_messages = Vec::new();
    let mut insert_seqs = Vec::new();
    let mut insert_ats = Vec::new();
    let mut insert_levels = Vec::new();
    let mut insert_messages = Vec::new();
    let mut insert_streams = Vec::new();
    let mut insert_tools: Vec<Option<String>> = Vec::new();
    let mut insert_providers: Vec<Option<String>> = Vec::new();

    for line in lines {
        let message: String = line.message.chars().take(MAX_STEP_LOG_MESSAGE_CHARS).collect();
        let at = crate::run_journal::micros(line.at);
        if let Some(prev) = existing.get_mut(&line.seq) {
            let matches = prev.at == at
                && prev.level == line.level
                && (line.suppress_sensitive || prev.message == message)
                && prev.stream == line.stream
                && prev.tool == line.tool
                && prev.provider == line.provider;
            if !matches {
                return Err(InternalError::Conflict("log ordinal payload differs".to_owned()));
            }
            if line.suppress_sensitive {
                prev.message.clone_from(&message);
                update_seqs.push(line.seq);
                update_messages.push(message);
            }
        } else {
            existing.insert(
                line.seq,
                StoredStepLog {
                    at,
                    level: line.level.clone(),
                    message: message.clone(),
                    stream: line.stream.clone(),
                    tool: line.tool.clone(),
                    provider: line.provider.clone(),
                },
            );
            insert_seqs.push(line.seq);
            insert_ats.push(at);
            insert_levels.push(line.level);
            insert_messages.push(message);
            insert_streams.push(line.stream);
            insert_tools.push(line.tool);
            insert_providers.push(line.provider);
        }
    }

    if !update_seqs.is_empty() {
        sqlx::query(
            "update run_step_log as l set message = u.message \
             from unnest($3::int4[], $4::text[]) as u(seq, message) \
             where l.step_id = $1 and l.attempt = $2 and l.seq = u.seq",
        )
        .bind(step_id)
        .bind(attempt)
        .bind(&update_seqs)
        .bind(&update_messages)
        .execute(&mut **tx)
        .await
        .map_err(InternalError::from)?;
    }

    let accepted = insert_seqs.len() as u64;
    if !insert_seqs.is_empty() {
        sqlx::query(
            "insert into run_step_log (step_id, attempt, seq, at, level, message, stream, tool, provider) \
             select $1, $2, * from unnest($3::int4[], $4::timestamptz[], $5::text[], $6::text[], $7::text[], $8::text[], $9::text[])",
        )
        .bind(step_id)
        .bind(attempt)
        .bind(&insert_seqs)
        .bind(&insert_ats)
        .bind(&insert_levels)
        .bind(&insert_messages)
        .bind(&insert_streams)
        .bind(&insert_tools)
        .bind(&insert_providers)
        .execute(&mut **tx)
        .await
        .map_err(InternalError::from)?;
    }
    Ok(accepted)
}

/// Parses the `{request_id}` path segment the offboarding endpoints share.
fn parse_offboarding_request_id(raw: &str) -> Result<sqlx::types::Uuid, InternalError> {
    raw.parse().map_err(|_| InternalError::InvalidInput("request_id must be a UUID".to_owned()))
}

/// One request the worker has not started yet. `display_name` lets the drain
/// workflow name the person in a run report; `source_id` is the person's
/// primary source, the source the run is reported against.
#[derive(Debug, Serialize)]
struct PendingOffboardingRecord {
    request_id: String,
    person_id: String,
    display_name: String,
    source_id: String,
    reason: Option<String>,
}

#[derive(Debug, Serialize)]
struct PendingOffboardingList {
    items: Vec<PendingOffboardingRecord>,
}

/// How many pending offboarding requests one drain tick sees. Bounded like the
/// other internal scans: the set is what administrators queued between ticks.
const OFFBOARDING_PENDING_LIMIT: i64 = 50;

const PENDING_OFFBOARDING_QUERY: &str = "select r.id as request_id, p.id as person_id, \
         p.display_name, p.primary_source_id, r.reason \
     from person_offboarding_request r \
     join person p on p.id = r.person_id \
     where r.state = 'pending' \
     order by r.created_at, r.id \
     limit $1";

/// `GET /internal/offboarding/pending` — the requests the drain workflow has
/// not started, oldest first. The partial index
/// `person_offboarding_request_pending_idx` serves the scan.
async fn list_pending_offboarding(
    State(state): State<InternalState>,
) -> Result<Json<PendingOffboardingList>, InternalError> {
    let rows = sqlx::query(PENDING_OFFBOARDING_QUERY)
        .bind(OFFBOARDING_PENDING_LIMIT)
        .fetch_all(&state.pool)
        .await
        .map_err(|error| InternalError::Database(error.to_string()))?;

    let items = rows
        .iter()
        .map(|row| PendingOffboardingRecord {
            request_id: row.get::<sqlx::types::Uuid, _>("request_id").to_string(),
            person_id: row.get::<sqlx::types::Uuid, _>("person_id").to_string(),
            display_name: row.get("display_name"),
            source_id: row.get::<sqlx::types::Uuid, _>("primary_source_id").to_string(),
            reason: row.get("reason"),
        })
        .collect::<Vec<_>>();

    tracing::info!(count = items.len(), "internal: listed pending offboarding requests");

    Ok(Json(PendingOffboardingList { items }))
}

#[derive(Debug, Deserialize)]
struct OffboardingStartedInput {
    temporal_run_id: String,
}

/// `POST /internal/offboarding/{request_id}/started` — records that the worker
/// started the request's workflow, so a second drain does not start it again.
/// A retry after a dropped response is a no-op: a `running` request is left
/// where it is and `temporal_run_id` is only written when it is still absent.
/// A terminal request is a `409`; an unknown id is a `404`.
async fn mark_offboarding_started(
    State(state): State<InternalState>,
    Path(request_id): Path<String>,
    Json(input): Json<OffboardingStartedInput>,
) -> Result<StatusCode, InternalError> {
    let request_id = parse_offboarding_request_id(&request_id)?;
    if input.temporal_run_id.trim().is_empty() {
        return Err(InternalError::InvalidInput("temporal_run_id must not be blank".to_owned()));
    }

    let mut tx =
        state.pool.begin().await.map_err(|error| InternalError::Database(error.to_string()))?;
    let current: Option<String> =
        sqlx::query_scalar("select state from person_offboarding_request where id = $1 for update")
            .bind(request_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| InternalError::Database(error.to_string()))?;
    let Some(current) = current else {
        return Err(InternalError::OffboardingNotFound);
    };
    if current == "completed" || current == "failed" {
        return Err(InternalError::Conflict("offboarding request is already finished".to_owned()));
    }

    sqlx::query(
        "update person_offboarding_request set state = 'running', \
             temporal_run_id = coalesce(temporal_run_id, $2), updated_at = now() \
         where id = $1",
    )
    .bind(request_id)
    .bind(input.temporal_run_id.trim())
    .execute(&mut *tx)
    .await
    .map_err(|error| InternalError::Database(error.to_string()))?;
    tx.commit().await.map_err(|error| InternalError::Database(error.to_string()))?;

    tracing::info!(%request_id, "internal: marked an offboarding request running");

    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Serialize)]
struct OffboardingAccessClosure {
    closed: bool,
}

/// Read-only precondition for retained mailbox offboarding requests. Access is
/// closed only through a proved process command and its ownership-fenced writer.
async fn offboarding_access_closure(
    State(state): State<InternalState>,
    Path(request_id): Path<String>,
) -> Result<Json<OffboardingAccessClosure>, InternalError> {
    let request_id = parse_offboarding_request_id(&request_id)?;

    let mut tx =
        state.pool.begin().await.map_err(|error| InternalError::Database(error.to_string()))?;
    let row = sqlx::query("select person_id from person_offboarding_request where id = $1")
        .bind(request_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| InternalError::Database(error.to_string()))?
        .ok_or(InternalError::OffboardingNotFound)?;
    let person_id: sqlx::types::Uuid = row.get("person_id");
    let closed = crate::access::retirement::access_closed(&mut *tx, person_id).await?;
    tx.commit().await.map_err(|error| InternalError::Database(error.to_string()))?;

    Ok(Json(OffboardingAccessClosure { closed }))
}

/// One live mailbox of the offboarding person: enough for the worker to call
/// the mail plugin's `set_enabled` action. `source_config` is the mailbox
/// source's config exactly as stored (secret *names*, never values).
#[derive(Debug, Serialize)]
struct OffboardingMailboxRecord {
    address: String,
    enabled: bool,
    source_id: String,
    source_kind: String,
    source_config: Value,
}

#[derive(Debug, Serialize)]
struct OffboardingMailboxList {
    items: Vec<OffboardingMailboxRecord>,
}

// The person↔mailbox link rule `people.rs` owns, keyed here by the offboarding
// request instead of the person id: a mailbox matches when its address equals
// one of the person's non-absent accounts' `mail` attribute, or when its
// local-part matches `mail`'s or the account's `login`, case-insensitively.
// Both sides are filtered on absence, and `distinct` keeps a mailbox found
// through several accounts to one row.
const OFFBOARDING_MAILBOXES_QUERY: &str = "select distinct mailbox.address, mailbox.enabled, \
         mailbox.source_id, source.kind as source_kind, source.config::text as source_config \
     from person_offboarding_request r \
     join account on account.person_id = r.person_id and account.absent_since is null \
     join mailbox on ( \
         lower(mailbox.address) = lower(account.attributes->>'mail') \
         or ( \
             position('@' in mailbox.address) > 1 \
             and ( \
                 ( \
                     position('@' in coalesce(account.attributes->>'mail', '')) > 1 \
                     and lower(split_part(mailbox.address, '@', 1)) = \
                         lower(split_part(account.attributes->>'mail', '@', 1)) \
                 ) \
                 or ( \
                     coalesce(account.attributes->>'login', '') <> '' \
                     and lower(split_part(mailbox.address, '@', 1)) = \
                         lower(account.attributes->>'login') \
                 ) \
             ) \
         ) \
     ) \
     join source on source.id = mailbox.source_id \
     where r.id = $1 and mailbox.absent_since is null \
     order by mailbox.address";

/// `GET /internal/offboarding/{request_id}/mailboxes` — the person's live,
/// linked mailboxes, so the workflow can disable each one. An unknown request
/// is a `404`.
async fn list_offboarding_mailboxes(
    State(state): State<InternalState>,
    Path(request_id): Path<String>,
) -> Result<Json<OffboardingMailboxList>, InternalError> {
    let request_id = parse_offboarding_request_id(&request_id)?;

    let exists: bool =
        sqlx::query_scalar("select exists(select 1 from person_offboarding_request where id = $1)")
            .bind(request_id)
            .fetch_one(&state.pool)
            .await
            .map_err(|error| InternalError::Database(error.to_string()))?;
    if !exists {
        return Err(InternalError::OffboardingNotFound);
    }

    let rows = sqlx::query(OFFBOARDING_MAILBOXES_QUERY)
        .bind(request_id)
        .fetch_all(&state.pool)
        .await
        .map_err(|error| InternalError::Database(error.to_string()))?;

    let mut items = Vec::with_capacity(rows.len());
    for row in &rows {
        let config_text: String = row.get("source_config");
        let source_config = serde_json::from_str(&config_text).map_err(|error| {
            InternalError::Database(format!("stored source config is not valid JSON: {error}"))
        })?;
        items.push(OffboardingMailboxRecord {
            address: row.get("address"),
            enabled: row.get("enabled"),
            source_id: row.get::<sqlx::types::Uuid, _>("source_id").to_string(),
            source_kind: row.get("source_kind"),
            source_config,
        });
    }

    tracing::info!(%request_id, count = items.len(), "internal: listed offboarding mailboxes");

    Ok(Json(OffboardingMailboxList { items }))
}

#[derive(Debug, Deserialize)]
struct OffboardingResultInput {
    ok: bool,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Debug, Serialize)]
struct OffboardingResultAck {
    request_id: String,
    state: String,
}

/// `POST /internal/offboarding/{request_id}/result` — settles the request as
/// `completed` on success or `failed` with the worker's text on failure. The
/// outcome follows `ok`: `ok=true` forbids an `error`, `ok=false` requires one,
/// so a failure can never be silently dropped. A request already terminal is
/// an idempotent no-op returning its state; only an unknown id is a `404`.
async fn report_offboarding_result(
    State(state): State<InternalState>,
    Path(request_id): Path<String>,
    Json(input): Json<OffboardingResultInput>,
) -> Result<Json<OffboardingResultAck>, InternalError> {
    let request_id = parse_offboarding_request_id(&request_id)?;
    let error_text = input.error.as_deref().map(str::trim).filter(|value| !value.is_empty());
    if input.ok && error_text.is_some() {
        return Err(InternalError::InvalidInput("error must be empty when ok is true".to_owned()));
    }
    if !input.ok && error_text.is_none() {
        return Err(InternalError::InvalidInput(
            "error must not be empty when ok is false".to_owned(),
        ));
    }

    let mut tx =
        state.pool.begin().await.map_err(|error| InternalError::Database(error.to_string()))?;
    let current: Option<String> =
        sqlx::query_scalar("select state from person_offboarding_request where id = $1 for update")
            .bind(request_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| InternalError::Database(error.to_string()))?;
    let Some(current) = current else {
        return Err(InternalError::OffboardingNotFound);
    };

    let next_state = if input.ok { "completed" } else { "failed" };
    if current == "completed" || current == "failed" {
        tx.commit().await.map_err(|error| InternalError::Database(error.to_string()))?;
        return Ok(Json(OffboardingResultAck {
            request_id: request_id.to_string(),
            state: current,
        }));
    }

    sqlx::query(
        "update person_offboarding_request set state = $2, error = $3, updated_at = now() \
         where id = $1",
    )
    .bind(request_id)
    .bind(next_state)
    .bind(error_text)
    .execute(&mut *tx)
    .await
    .map_err(|error| InternalError::Database(error.to_string()))?;
    tx.commit().await.map_err(|error| InternalError::Database(error.to_string()))?;

    tracing::info!(%request_id, %next_state, "internal: recorded an offboarding result");

    Ok(Json(OffboardingResultAck {
        request_id: request_id.to_string(),
        state: next_state.to_owned(),
    }))
}

#[derive(Debug)]
enum SyncError {
    InvalidInput(String),
    UnknownSource,
    UnknownReference(&'static str, String),
    Database(String),
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(detail) => write!(f, "{detail}"),
            Self::UnknownSource => write!(f, "source_id does not name an existing source"),
            Self::UnknownReference(kind, external_id) => {
                write!(f, "membership references an unknown {kind} external_id {external_id:?}")
            }
            Self::Database(detail) => write!(f, "database operation failed: {detail}"),
        }
    }
}

enum SyncFailure {
    UnknownReference(&'static str, String),
    Database(String),
}

fn log_sync_failure(failure: SyncFailure) {
    match failure {
        SyncFailure::UnknownReference(kind, external_id) => {
            log_unknown_reference(kind, &external_id);
        }
        SyncFailure::Database(detail) => {
            log_sync_database(&detail);
        }
    }
}

fn log_unknown_reference(kind: &str, external_id: &str) {
    warn!(%kind, %external_id, "sync batch membership referenced an unknown external_id");
}

fn log_sync_database(detail: &str) {
    warn!(%detail, "internal sync database operation failed");
}

impl SyncError {
    /// Keep the reference's kind and identifier as separate log fields.
    fn classify(self) -> (StatusCode, String, Option<SyncFailure>) {
        match self {
            Self::InvalidInput(detail) => (StatusCode::BAD_REQUEST, detail, None),
            Self::UnknownSource => (
                StatusCode::BAD_REQUEST,
                "source_id does not name an existing source".to_owned(),
                None,
            ),
            Self::UnknownReference(kind, external_id) => (
                StatusCode::BAD_REQUEST,
                format!("membership references an unknown {kind} external_id"),
                Some(SyncFailure::UnknownReference(kind, external_id)),
            ),
            Self::Database(detail) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal error".to_owned(),
                Some(SyncFailure::Database(detail)),
            ),
        }
    }
}

impl IntoResponse for SyncError {
    fn into_response(self) -> axum::response::Response {
        let (status, message, failure) = self.classify();
        if let Some(failure) = failure {
            log_sync_failure(failure);
        }
        (status, message).into_response()
    }
}

#[derive(Debug)]
pub(crate) enum InternalError {
    PayloadRemoved,
    NotFound,
    UnknownRun,
    UnknownSource,
    UnknownStep,
    RunNotFound,
    GrantNotFound,
    TemplateRunRequestNotFound,
    TemplateScheduleNotFound,
    OffboardingNotFound,
    DecisionWaitNotFound,
    InvalidInput(String),
    ManifestJsonRejection(JsonRejection),
    Conflict(String),
    AccessAdmissionRefused,
    Unprocessable(String),
    Crypto(CryptoError),
    InvalidPlaintext,
    Database(String),
}

impl fmt::Display for InternalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => write!(f, "no secret with this name"),
            Self::PayloadRemoved => write!(f, "run payload was removed"),
            Self::UnknownRun => write!(f, "no run with this temporal_run_id"),
            Self::UnknownSource => write!(f, "no source with this id"),
            Self::UnknownStep => write!(f, "no step with this name for this run"),
            Self::RunNotFound => write!(f, "no run with this id"),
            Self::GrantNotFound => write!(f, "no grant with this id"),
            Self::TemplateRunRequestNotFound => write!(f, "no template run request with this id"),
            Self::TemplateScheduleNotFound => write!(f, "no template schedule with this id"),
            Self::OffboardingNotFound => write!(f, "no offboarding request with this id"),
            Self::DecisionWaitNotFound => write!(f, "no decision wait with this id"),
            Self::InvalidInput(detail) | Self::Conflict(detail) | Self::Unprocessable(detail) => {
                write!(f, "{detail}")
            }
            Self::AccessAdmissionRefused => write!(f, "managed access admission refused"),
            Self::ManifestJsonRejection(rejection) => write!(f, "{rejection}"),
            Self::Crypto(detail) => write!(f, "decryption failed: {detail}"),
            Self::InvalidPlaintext => write!(f, "decrypted value is not valid UTF-8"),
            Self::Database(detail) => write!(f, "database operation failed: {detail}"),
        }
    }
}

/// Maps the shared run resolution/validation onto the internal vocabulary. A
/// stored schedule whose template no longer publishes a valid version is
/// terminal for the worker (`409`), never a retryable `500`.
impl From<TemplateRunsError> for InternalError {
    fn from(error: TemplateRunsError) -> Self {
        match error {
            TemplateRunsError::Forbidden => {
                Self::Unprocessable("process permissions are unavailable".to_owned())
            }
            error @ TemplateRunsError::ResourceContext(_) => Self::Conflict(error.to_string()),
            TemplateRunsError::ManagedGroupUnavailable { field, detail } => {
                Self::Conflict(format!("field '{field}' {detail}"))
            }
            TemplateRunsError::InvalidInput(detail) => Self::Conflict(detail),
            // `NotFound` cannot happen here — `template_schedule.template_id`
            // cascades from `template` — so it shares the terminal conflict.
            TemplateRunsError::NotPublished
            | TemplateRunsError::NotFound
            | TemplateRunsError::RevisionMismatch => {
                Self::Conflict("schedule template changed or is not published".to_owned())
            }
            TemplateRunsError::FireKeyConflict => {
                Self::Conflict("fire_key already belongs to another schedule".to_owned())
            }
            TemplateRunsError::UnknownPublication => Self::Conflict(
                "некорректные данные публикации; опубликуйте процесс снова".to_owned(),
            ),
            TemplateRunsError::Database(detail) => Self::Database(detail),
        }
    }
}

/// Maps sealing failures, including ownership conflicts, to the internal API.
impl From<secrets::SecretsError> for InternalError {
    fn from(error: secrets::SecretsError) -> Self {
        match error {
            secrets::SecretsError::PayloadRemoved => Self::PayloadRemoved,
            secrets::SecretsError::InvalidInput(detail) => Self::InvalidInput(detail),
            secrets::SecretsError::AlreadyExists => {
                Self::Conflict("a secret with this name already exists".to_owned())
            }
            secrets::SecretsError::NotFound => Self::NotFound,
            secrets::SecretsError::Crypto(detail) => Self::Crypto(detail),
            secrets::SecretsError::Database(detail) => Self::Database(detail),
        }
    }
}

enum InternalFailure {
    Crypto(String),
    InvalidPlaintext,
    Database(String),
}

fn log_internal_failure(failure: InternalFailure) {
    match failure {
        InternalFailure::Crypto(detail) => log_internal_crypto(&detail),
        InternalFailure::InvalidPlaintext => log_invalid_plaintext(),
        InternalFailure::Database(detail) => log_internal_database(&detail),
    }
}

fn log_internal_crypto(detail: &str) {
    warn!(%detail, "internal secret decryption failed");
}

fn log_invalid_plaintext() {
    warn!("internal secret decrypted to non-UTF-8 bytes");
}

fn log_internal_database(detail: &str) {
    warn!(%detail, "internal secrets database operation failed");
}

impl InternalError {
    /// Keep warning variants distinct so the plaintext warning has no
    /// synthetic detail field.
    fn classify(self) -> (StatusCode, String, Option<InternalFailure>) {
        match self {
            Self::AccessAdmissionRefused => {
                (StatusCode::CONFLICT, "managed access admission refused".to_owned(), None)
            }
            Self::NotFound => (StatusCode::NOT_FOUND, "no secret with this name".to_owned(), None),
            Self::PayloadRemoved => (StatusCode::GONE, "run payload was removed".to_owned(), None),
            Self::UnknownRun => {
                (StatusCode::NOT_FOUND, "no run with this temporal_run_id".to_owned(), None)
            }
            Self::UnknownSource => {
                (StatusCode::NOT_FOUND, "no source with this id".to_owned(), None)
            }
            Self::UnknownStep => {
                (StatusCode::NOT_FOUND, "no step with this name for this run".to_owned(), None)
            }
            Self::RunNotFound => (StatusCode::NOT_FOUND, "no run with this id".to_owned(), None),
            Self::GrantNotFound => {
                (StatusCode::NOT_FOUND, "no grant with this id".to_owned(), None)
            }
            Self::TemplateRunRequestNotFound => {
                (StatusCode::NOT_FOUND, "no template run request with this id".to_owned(), None)
            }
            Self::TemplateScheduleNotFound => {
                (StatusCode::NOT_FOUND, "no template schedule with this id".to_owned(), None)
            }
            Self::OffboardingNotFound => {
                (StatusCode::NOT_FOUND, "no offboarding request with this id".to_owned(), None)
            }
            Self::DecisionWaitNotFound => {
                (StatusCode::NOT_FOUND, "no decision wait with this id".to_owned(), None)
            }
            Self::InvalidInput(detail) => (StatusCode::BAD_REQUEST, detail, None),
            Self::ManifestJsonRejection(_) => unreachable!("handled before classification"),
            Self::Conflict(detail) => (StatusCode::CONFLICT, detail, None),
            Self::Unprocessable(detail) => (StatusCode::UNPROCESSABLE_ENTITY, detail, None),
            Self::Crypto(detail) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal error".to_owned(),
                Some(InternalFailure::Crypto(detail.to_string())),
            ),
            Self::InvalidPlaintext => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal error".to_owned(),
                Some(InternalFailure::InvalidPlaintext),
            ),
            Self::Database(detail) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal error".to_owned(),
                Some(InternalFailure::Database(detail)),
            ),
        }
    }
}

impl IntoResponse for InternalError {
    fn into_response(self) -> axum::response::Response {
        if let Self::ManifestJsonRejection(rejection) = self {
            return rejection.into_response();
        }
        let (status, message, failure) = self.classify();
        if let Some(failure) = failure {
            log_internal_failure(failure);
        }
        (status, message).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        InternalError, InternalToken, MIN_TOKEN_LEN, ManifestActionInput, ManifestPluginInput,
        ManifestProviderInput, RegisterManifestInput, SyncError, manifest_keys,
        valid_content_digest, valid_distribution_version,
    };
    use axum::response::IntoResponse as _;
    use std::{
        io::Write,
        sync::{Arc, Mutex},
    };

    struct LogWriter(Arc<Mutex<Vec<u8>>>);

    #[test]
    fn resource_context_schedule_fire_is_terminal_conflict() {
        use crate::template_runs::TemplateRunsError;
        use axum::http::StatusCode;

        for status in [StatusCode::FORBIDDEN, StatusCode::NOT_FOUND, StatusCode::CONFLICT] {
            let denial = TemplateRunsError::ResourceContext(status);
            let safe_message = denial.to_string();
            let (actual_status, message, failure) = InternalError::from(denial).classify();
            assert_eq!(actual_status, StatusCode::CONFLICT);
            assert_eq!(message, safe_message);
            assert!(failure.is_none());
        }
    }

    impl Write for LogWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("log lock").write(bytes)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn sync_and_internal_failures_keep_structured_log_fields() {
        let output = Arc::new(Mutex::new(Vec::new()));
        let writer_output = Arc::clone(&output);
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || LogWriter(Arc::clone(&writer_output)))
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let _ =
            SyncError::UnknownReference("account", "missing-account".to_owned()).into_response();
        let _ = InternalError::InvalidPlaintext.into_response();
        let logs = String::from_utf8(output.lock().expect("log lock").clone()).expect("UTF-8 logs");
        assert!(logs.contains("kind=account"), "missing kind field: {logs}");
        assert!(logs.contains("external_id=missing-account"), "missing external_id field: {logs}");
        assert!(
            logs.contains("internal secret decrypted to non-UTF-8 bytes"),
            "missing warning: {logs}"
        );
        assert!(!logs.contains("detail=\"\""), "unexpected synthetic detail field: {logs}");
    }

    #[test]
    fn from_value_rejects_an_absent_token() {
        let error = InternalToken::from_value(None).expect_err("no value was given");
        assert!(error.to_string().contains("INTERNAL_WORKER_TOKEN"), "{error}");
    }

    #[test]
    fn from_value_rejects_a_blank_token() {
        assert!(InternalToken::from_value(Some("   ")).is_err());
    }

    #[test]
    fn from_value_rejects_a_token_shorter_than_the_minimum() {
        let short = "a".repeat(MIN_TOKEN_LEN - 1);
        let error = InternalToken::from_value(Some(&short)).expect_err("too short");
        assert!(error.to_string().contains(&MIN_TOKEN_LEN.to_string()), "{error}");
    }

    #[test]
    fn from_value_accepts_a_token_at_the_minimum_length() {
        let token = "a".repeat(MIN_TOKEN_LEN);
        assert!(InternalToken::from_value(Some(&token)).is_ok());
    }

    #[test]
    fn from_value_trims_surrounding_whitespace() {
        let token = "a".repeat(MIN_TOKEN_LEN);
        let padded = format!("  {token}  ");
        let resolved = InternalToken::from_value(Some(&padded)).expect("padded token is valid");
        assert_eq!(resolved.0, token);
    }

    fn manifest_schema_object() -> serde_json::Value {
        serde_json::json!({"type": "object"})
    }

    /// A syntactically valid digest for unit fixtures; never a real package
    /// identity.
    const MANIFEST_TEST_DIGEST: &str =
        "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn manifest_provider(kind: &str) -> ManifestProviderInput {
        ManifestProviderInput {
            kind: kind.to_owned(),
            config_schema: manifest_schema_object(),
            resources: None,
        }
    }

    fn manifest_action(name: &str) -> ManifestActionInput {
        ManifestActionInput {
            description: None,
            name: name.to_owned(),
            inputs_schema: manifest_schema_object(),
            outputs_schema: manifest_schema_object(),
            undo: None,
            example_output: None,
            form_check: false,
        }
    }

    fn manifest_plugin(
        package: &str,
        providers: Vec<ManifestProviderInput>,
        actions: Vec<ManifestActionInput>,
    ) -> ManifestPluginInput {
        ManifestPluginInput {
            package: package.to_owned(),
            content_digest: MANIFEST_TEST_DIGEST.to_owned(),
            distribution_version: None,
            providers,
            actions,
        }
    }

    #[test]
    fn valid_content_digest_requires_the_exact_canonical_shape() {
        assert!(valid_content_digest(MANIFEST_TEST_DIGEST));
        assert!(!valid_content_digest(
            "sha256:0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF"
        ));
        assert!(!valid_content_digest("sha256:abc"));
        assert!(!valid_content_digest(
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        ));
        assert!(!valid_content_digest(
            "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdeg"
        ));
        assert!(!valid_content_digest(""));
    }

    #[test]
    fn valid_distribution_version_bounds_printable_metadata() {
        assert!(valid_distribution_version(None));
        assert!(valid_distribution_version(Some("2024.10.1")));
        assert!(!valid_distribution_version(Some("")));
        assert!(!valid_distribution_version(Some("   ")));
        assert!(!valid_distribution_version(Some("1.0\u{7}")));
        let too_long = "9".repeat(129);
        assert!(!valid_distribution_version(Some(too_long.as_str())));
    }

    #[test]
    fn manifest_keys_rejects_a_digest_that_is_not_canonical() {
        let mut plugin = manifest_plugin("acme", vec![], vec![]);
        plugin.content_digest = "sha256:NOTLOWER".to_owned();
        let input = RegisterManifestInput { plugins: vec![plugin] };

        let error = manifest_keys(&input).expect_err("a non-canonical digest must be rejected");

        assert!(error.to_string().contains("content_digest"), "{error}");
    }

    #[test]
    fn manifest_keys_rejects_a_name_repeated_across_two_packages() {
        let input = RegisterManifestInput {
            plugins: vec![
                manifest_plugin("acme", vec![], vec![manifest_action("run")]),
                manifest_plugin("other", vec![], vec![manifest_action("run")]),
            ],
        };

        let error = manifest_keys(&input)
            .expect_err("the same action name in two packages must be rejected");

        assert!(error.to_string().contains("action name"), "{error}");
    }

    #[test]
    fn manifest_keys_rejects_a_blank_package_before_validating_its_providers() {
        let input = RegisterManifestInput {
            plugins: vec![manifest_plugin("  ", vec![manifest_provider("  ")], vec![])],
        };

        let error = manifest_keys(&input).expect_err("a blank package must be rejected");

        assert_eq!(error.to_string(), "package must be nonblank and unique");
    }

    #[test]
    fn manifest_keys_rejects_a_package_repeated_across_plugins() {
        let input = RegisterManifestInput {
            plugins: vec![
                manifest_plugin("acme", vec![manifest_provider("ldap")], vec![]),
                manifest_plugin("acme", vec![], vec![]),
            ],
        };

        let error = manifest_keys(&input).expect_err("a duplicate package must be rejected");

        assert_eq!(error.to_string(), "package must be nonblank and unique");
    }

    #[test]
    fn manifest_keys_rejects_a_blank_provider_kind() {
        let input = RegisterManifestInput {
            plugins: vec![manifest_plugin("acme", vec![manifest_provider("  ")], vec![])],
        };

        let error = manifest_keys(&input).expect_err("a blank provider kind must be rejected");

        assert!(error.to_string().contains("provider kind"), "{error}");
    }

    #[test]
    fn manifest_keys_rejects_a_provider_schema_that_is_not_an_object_or_boolean() {
        let mut bad_provider = manifest_provider("ldap");
        bad_provider.config_schema = serde_json::json!(["not", "a", "schema"]);
        let input = RegisterManifestInput {
            plugins: vec![manifest_plugin("acme", vec![bad_provider], vec![])],
        };

        let error = manifest_keys(&input).expect_err("an array schema root must be rejected");

        assert!(error.to_string().contains("config_schema"), "{error}");
    }

    #[test]
    fn manifest_keys_rejects_a_provider_kind_repeated_within_one_package() {
        let input = RegisterManifestInput {
            plugins: vec![manifest_plugin(
                "acme",
                vec![manifest_provider("ldap"), manifest_provider("ldap")],
                vec![],
            )],
        };

        let error = manifest_keys(&input).expect_err("a duplicate provider kind must be rejected");

        assert!(error.to_string().contains("provider kind"), "{error}");
    }

    #[test]
    fn manifest_keys_allows_the_same_name_shared_between_a_provider_and_an_action() {
        // The `(package, kind, name)` key is scoped by the row `kind`
        // (`"provider"` vs `"action"`), so the same string does not collide
        // across the two — `validate_manifest_provider_key` and
        // `validate_manifest_action_key` share one `keys` set.
        let input = RegisterManifestInput {
            plugins: vec![manifest_plugin(
                "acme",
                vec![manifest_provider("sync")],
                vec![manifest_action("sync")],
            )],
        };

        let keys = manifest_keys(&input).expect("a provider and an action must not collide");

        assert_eq!(keys.kinds, vec!["provider", "action"]);
        assert_eq!(keys.names, vec!["sync", "sync"]);
    }

    #[test]
    fn manifest_keys_rejects_a_blank_action_name() {
        let input = RegisterManifestInput {
            plugins: vec![manifest_plugin("acme", vec![], vec![manifest_action("  ")])],
        };

        let error = manifest_keys(&input).expect_err("a blank action name must be rejected");

        assert!(error.to_string().contains("action name"), "{error}");
    }

    #[test]
    fn manifest_keys_rejects_an_action_inputs_schema_that_is_not_an_object_or_boolean() {
        let mut bad_action = manifest_action("run");
        bad_action.inputs_schema = serde_json::json!("not-a-schema");
        let input = RegisterManifestInput {
            plugins: vec![manifest_plugin("acme", vec![], vec![bad_action])],
        };

        let error =
            manifest_keys(&input).expect_err("a string inputs_schema root must be rejected");

        assert!(error.to_string().contains("schema roots"), "{error}");
    }

    #[test]
    fn manifest_keys_rejects_an_action_outputs_schema_that_is_not_an_object_or_boolean() {
        let mut bad_action = manifest_action("run");
        bad_action.outputs_schema = serde_json::json!(42);
        let input = RegisterManifestInput {
            plugins: vec![manifest_plugin("acme", vec![], vec![bad_action])],
        };

        let error =
            manifest_keys(&input).expect_err("a number outputs_schema root must be rejected");

        assert!(error.to_string().contains("schema roots"), "{error}");
    }

    #[test]
    fn manifest_keys_rejects_an_action_name_repeated_within_one_package() {
        let input = RegisterManifestInput {
            plugins: vec![manifest_plugin(
                "acme",
                vec![],
                vec![manifest_action("run"), manifest_action("run")],
            )],
        };

        let error = manifest_keys(&input).expect_err("a duplicate action name must be rejected");

        assert!(error.to_string().contains("action name"), "{error}");
    }

    #[test]
    fn manifest_keys_validates_providers_before_actions_within_one_plugin() {
        let input = RegisterManifestInput {
            plugins: vec![manifest_plugin(
                "acme",
                vec![manifest_provider("  ")],
                vec![manifest_action("  ")],
            )],
        };

        let error = manifest_keys(&input).expect_err("the provider error must surface first");

        assert!(error.to_string().contains("provider kind"), "{error}");
    }

    #[test]
    fn manifest_keys_validates_plugins_in_request_order() {
        // The two plugins fail for distinguishable reasons, so the message
        // pins which one a correct (in-order) walk reports first.
        let input = RegisterManifestInput {
            plugins: vec![
                manifest_plugin("first", vec![manifest_provider("  ")], vec![]),
                manifest_plugin("second", vec![], vec![manifest_action("  ")]),
            ],
        };

        let error = manifest_keys(&input).expect_err("the first plugin's error must surface first");

        assert!(error.to_string().contains("provider kind"), "{error}");
    }

    #[test]
    fn manifest_keys_happy_path_preserves_plugin_provider_action_order() {
        let input = RegisterManifestInput {
            plugins: vec![
                manifest_plugin(
                    "acme",
                    vec![manifest_provider("ldap"), manifest_provider("scim")],
                    vec![manifest_action("sync")],
                ),
                manifest_plugin(
                    "beta",
                    vec![],
                    vec![manifest_action("run"), manifest_action("undo")],
                ),
            ],
        };

        let keys = manifest_keys(&input).expect("a valid manifest must be accepted");

        assert_eq!(keys.packages, vec!["acme", "acme", "acme", "beta", "beta"]);
        assert_eq!(keys.kinds, vec!["provider", "provider", "action", "action", "action"]);
        assert_eq!(keys.names, vec!["ldap", "scim", "sync", "run", "undo"]);
    }
}

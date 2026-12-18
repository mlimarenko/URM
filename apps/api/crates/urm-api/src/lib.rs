//! HTTP skeleton of the URM account lifecycle portal API.
//!
//! The crate exposes the operational surface — a liveness probe, a
//! database-backed readiness probe and a build identity endpoint — plus the
//! Postgres connection/migration bootstrap and the static-file service that
//! serves the built SPA (the API container serves the SPA
//! itself, no separate web server). Domain, RBAC and `OpenAPI` layers are
//! added on top of [`router`] later.

use std::{
    collections::BTreeMap,
    env,
    error::Error,
    fmt::{self, Display, Formatter},
    net::{AddrParseError, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header::CACHE_CONTROL, header::STRICT_TRANSPORT_SECURITY},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use serde::Serialize;
use sqlx::postgres::{PgPool, PgPoolOptions};
use tower::ServiceBuilder;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::services::{ServeDir, ServeFile};
use tower_sessions::cookie::{Key, SameSite};

mod access;
mod audit;
pub mod auth;
pub mod bootstrap;
mod catalog;
pub mod crypto;
mod directory_identity;
mod error_reporting;
mod execution_manifest;
mod form_schema;
mod forms;
mod graph;
pub mod internal;
mod mcp;
mod metrics;
pub(crate) mod notifications;
pub mod openapi;
mod people;
mod preferences;
mod principal_directory;
mod rbac;
mod reports;
mod resource_batches;
mod resource_contract;
mod resource_operations;
mod resources;
mod rum;
mod run_decisions;
mod run_forms;
mod run_journal;
mod run_payloads;
mod run_subflows;
mod run_tools;
mod runs;
mod secrets;
mod settings;
mod slug;
mod sources;
mod table_filters;
mod telemetry;
mod template_runs;
mod template_schedules;
mod templates;
#[cfg(test)]
mod tls_fixture;
mod tokens;
pub mod wakeups;

/// Runs the bounded API-owned retention scheduler until its task is cancelled.
pub async fn run_retention_scheduler(pool: PgPool, auth: Arc<auth::AuthState>) {
    settings::retention::scheduler(pool, auth).await;
}

/// How long a session may sit idle before it expires (sessions are
/// server-side and revocable, but still time out on their own).
const SESSION_IDLE_TIMEOUT: time::Duration = time::Duration::hours(12);

/// Environment variable that carries the socket address the API binds to.
pub const LISTEN_ENV: &str = "URM_API_LISTEN";

/// Socket address used when [`LISTEN_ENV`] is unset or empty.
pub const DEFAULT_LISTEN: &str = "0.0.0.0:8080";

/// Environment variable that carries the socket address `/internal/*`
/// ([`internal::router`]) binds to.
///
/// This is deliberately a *second* listener, never merged into
/// [`router`]'s: `deploy/compose/docker-compose.yml` publishes
/// [`LISTEN_ENV`]'s port to the host (`API_HOST_PORT`) but never this one, so
/// `/internal/*` reaches the same isolation level as `postgres`/`temporal` —
/// reachable only from other containers on the compose network. See
/// `internal`'s module doc.
pub const INTERNAL_LISTEN_ENV: &str = "URM_API_INTERNAL_LISTEN";

/// Socket address used when [`INTERNAL_LISTEN_ENV`] is unset or empty.
pub const DEFAULT_INTERNAL_LISTEN: &str = "0.0.0.0:8090";

/// Environment variable that carries the `tracing-subscriber` filter directive.
pub const LOG_ENV: &str = "RUST_LOG";

/// Filter directive used when [`LOG_ENV`] is unset.
pub const DEFAULT_LOG: &str = "info";

/// Environment variable that carries the Postgres connection string.
///
/// There is no default: the API refuses to start without it.
pub const DATABASE_URL_ENV: &str = "URM_API_DATABASE_URL";

/// Environment variable that carries the directory the built SPA is served from.
pub const STATIC_DIR_ENV: &str = "URM_API_STATIC_DIR";

/// Static directory used when [`STATIC_DIR_ENV`] is unset or empty.
pub const DEFAULT_STATIC_DIR: &str = "./web";

/// Environment variable that carries the directory the canonical template
/// catalog is synchronised from. The image bakes the repository's
/// `templates/` directory there; the API never keeps a second copy.
pub const CATALOG_DIR_ENV: &str = "URM_API_CATALOG_DIR";

/// Catalog directory used when [`CATALOG_DIR_ENV`] is unset or empty.
pub const DEFAULT_CATALOG_DIR: &str = "/app/catalog";

/// Environment variable that opts the session cookie out of the `Secure`
/// flag. Only the local compose stack (plain `http://localhost`, no
/// TLS termination in front of it — `deploy/compose/docker-compose.yml`) sets
/// this to `false`; every other deployment gets `Secure` by default, since a
/// browser silently drops a `Secure` cookie set over plain HTTP.
pub const SESSION_COOKIE_SECURE_ENV: &str = "URM_SESSION_COOKIE_SECURE";
/// Optional Postgres connection pool size override (`1..=200`, default `10`).
pub const API_DB_MAX_CONNECTIONS_ENV: &str = "URM_API_DB_MAX_CONNECTIONS";

/// Default maximum number of pooled Postgres connections.
const DEFAULT_MAX_POOL_CONNECTIONS: u32 = 10;
/// Maximum allowed operator-configured Postgres pool size.
const MAX_CONFIGURABLE_POOL_CONNECTIONS: u32 = 200;

/// Resolves the Postgres pool size from [`API_DB_MAX_CONNECTIONS_ENV`].
///
/// # Errors
/// Returns an error if the variable is non-empty and not an integer in `1..=200`.
pub fn db_max_connections() -> Result<u32, Box<dyn Error>> {
    match env::var(API_DB_MAX_CONNECTIONS_ENV) {
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(DEFAULT_MAX_POOL_CONNECTIONS);
            }
            let parsed: u32 = trimmed.parse().map_err(|_| {
                format!("{API_DB_MAX_CONNECTIONS_ENV} must be an integer between 1 and {MAX_CONFIGURABLE_POOL_CONNECTIONS}")
            })?;
            if !(1..=MAX_CONFIGURABLE_POOL_CONNECTIONS).contains(&parsed) {
                return Err(format!(
                    "{API_DB_MAX_CONNECTIONS_ENV} must be between 1 and {MAX_CONFIGURABLE_POOL_CONNECTIONS}"
                )
                .into());
            }
            Ok(parsed)
        }
        Err(env::VarError::NotPresent) => Ok(DEFAULT_MAX_POOL_CONNECTIONS),
        Err(error) => Err(error.into()),
    }
}

/// Timeout applied to the readiness probe's database check.
const READYZ_TIMEOUT: Duration = Duration::from_secs(2);

/// The embedded migrator, bundled at compile time from `./migrations`.
static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!();

/// A value of [`LISTEN_ENV`] or [`INTERNAL_LISTEN_ENV`] that is not a socket
/// address.
#[derive(Debug)]
pub struct ListenAddrError {
    env_name: &'static str,
    default: &'static str,
    value: String,
    source: AddrParseError,
}

impl Display for ListenAddrError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} must be a socket address such as `{}`, got `{}`: {}",
            self.env_name, self.default, self.value, self.source
        )
    }
}

impl Error for ListenAddrError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.source)
    }
}

/// Shared parser behind [`listen_addr_from`] and [`internal_listen_addr_from`]
/// — the two env vars differ only in name and default.
fn parse_listen_addr(
    value: Option<&str>,
    env_name: &'static str,
    default: &'static str,
) -> Result<SocketAddr, ListenAddrError> {
    let raw = value.map(str::trim).filter(|candidate| !candidate.is_empty()).unwrap_or(default);
    raw.parse().map_err(|source| ListenAddrError {
        env_name,
        default,
        value: raw.to_owned(),
        source,
    })
}

/// Resolves the listen address from `value`, falling back to [`DEFAULT_LISTEN`]
/// when it is absent or blank.
///
/// # Errors
///
/// Returns [`ListenAddrError`] when `value` is present but is not a socket
/// address.
pub fn listen_addr_from(value: Option<&str>) -> Result<SocketAddr, ListenAddrError> {
    parse_listen_addr(value, LISTEN_ENV, DEFAULT_LISTEN)
}

/// Resolves the listen address from the process environment.
///
/// # Errors
///
/// Returns [`ListenAddrError`] when [`LISTEN_ENV`] holds a value that is not a
/// socket address.
pub fn listen_addr() -> Result<SocketAddr, ListenAddrError> {
    listen_addr_from(env::var(LISTEN_ENV).ok().as_deref())
}

/// Resolves `/internal/*`'s listen address from `value`, falling back to
/// [`DEFAULT_INTERNAL_LISTEN`] when it is absent or blank.
///
/// # Errors
///
/// Returns [`ListenAddrError`] when `value` is present but is not a socket
/// address.
pub fn internal_listen_addr_from(value: Option<&str>) -> Result<SocketAddr, ListenAddrError> {
    parse_listen_addr(value, INTERNAL_LISTEN_ENV, DEFAULT_INTERNAL_LISTEN)
}

/// Resolves `/internal/*`'s listen address from the process environment.
///
/// # Errors
///
/// Returns [`ListenAddrError`] when [`INTERNAL_LISTEN_ENV`] holds a value
/// that is not a socket address.
pub fn internal_listen_addr() -> Result<SocketAddr, ListenAddrError> {
    internal_listen_addr_from(env::var(INTERNAL_LISTEN_ENV).ok().as_deref())
}

/// [`DATABASE_URL_ENV`] is unset or blank.
#[derive(Debug)]
pub struct DatabaseUrlError;

impl Display for DatabaseUrlError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{DATABASE_URL_ENV} must be set to a non-empty Postgres connection string")
    }
}

impl Error for DatabaseUrlError {}

/// Resolves the Postgres connection string from `value`.
///
/// # Errors
///
/// Returns [`DatabaseUrlError`] when `value` is absent or blank.
pub fn database_url_from(value: Option<&str>) -> Result<String, DatabaseUrlError> {
    value
        .map(str::trim)
        .filter(|candidate| !candidate.is_empty())
        .map(str::to_owned)
        .ok_or(DatabaseUrlError)
}

/// Resolves the Postgres connection string from the process environment.
///
/// # Errors
///
/// Returns [`DatabaseUrlError`] when [`DATABASE_URL_ENV`] is unset or blank.
pub fn database_url() -> Result<String, DatabaseUrlError> {
    database_url_from(env::var(DATABASE_URL_ENV).ok().as_deref())
}

/// Resolves the SPA static directory from `value`, falling back to
/// [`DEFAULT_STATIC_DIR`] when it is absent or blank.
#[must_use]
pub fn static_dir_from(value: Option<&str>) -> PathBuf {
    let raw = value
        .map(str::trim)
        .filter(|candidate| !candidate.is_empty())
        .unwrap_or(DEFAULT_STATIC_DIR);
    PathBuf::from(raw)
}

/// Resolves the SPA static directory from the process environment.
#[must_use]
pub fn static_dir() -> PathBuf {
    static_dir_from(env::var(STATIC_DIR_ENV).ok().as_deref())
}

/// Resolves the canonical template catalog directory from `value`, falling
/// back to [`DEFAULT_CATALOG_DIR`] when it is absent or blank.
#[must_use]
pub fn catalog_dir_from(value: Option<&str>) -> PathBuf {
    let raw = value
        .map(str::trim)
        .filter(|candidate| !candidate.is_empty())
        .unwrap_or(DEFAULT_CATALOG_DIR);
    PathBuf::from(raw)
}

/// Resolves the canonical template catalog directory from the process
/// environment.
#[must_use]
pub fn catalog_dir() -> PathBuf {
    catalog_dir_from(env::var(CATALOG_DIR_ENV).ok().as_deref())
}

/// Resolves whether the session cookie should carry the `Secure` flag from
/// `value`, defaulting to `true` when absent, blank, or not `true`/`false`.
#[must_use]
pub fn session_cookie_secure_from(value: Option<&str>) -> bool {
    value.map(str::trim).filter(|candidate| !candidate.is_empty()) != Some("false")
}

/// Resolves whether the session cookie should carry the `Secure` flag from
/// the process environment.
#[must_use]
pub fn session_cookie_secure() -> bool {
    session_cookie_secure_from(env::var(SESSION_COOKIE_SECURE_ENV).ok().as_deref())
}

/// Installs the process-wide `rustls` crypto provider.
///
/// `reqwest` is built with `rustls-no-provider`, so the provider is chosen here
/// instead of by a Cargo feature: the ring backend, the same one `SQLx` and the
/// OIDC client already link. Every HTTPS consumer — the error reporter, the
/// OTLP trace exporter and the OTLP metric exporter — builds its client through
/// `reqwest` and needs this installed first; without it `reqwest` panics when
/// it constructs a TLS configuration. Repeat calls are inert, and a provider
/// another component installed first is left in place.
pub(crate) fn install_tls_provider() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Installs the process-wide `tracing` subscriber driven by [`LOG_ENV`].
///
/// Logs are JSON with the current span and its span list, and every request
/// runs under an OpenTelemetry `http.request` span — the `telemetry` module
/// owns the endpoint, sampling and propagation configuration. Calling this
/// more than once in a process leaves the first subscriber in place.
pub fn init_tracing() {
    install_tls_provider();
    telemetry::init();
}

/// Flushes buffered spans and stops the trace exporter. A no-op when
/// [`init_tracing`] never ran or export was disabled.
pub fn shutdown_tracing() {
    telemetry::shutdown();
}

/// Installs the process-wide metric instruments and, when an OTLP endpoint is
/// configured, the periodic metric exporter — the `metrics` module owns the
/// endpoint and the inventory in `docs/en/operations.md`. Without an endpoint every
/// instrument is a no-op. Must run before [`router`] is built: the `OTel` API
/// binds a meter to the provider that existed when it was created.
pub fn init_metrics() {
    install_tls_provider();
    metrics::init();
}

/// Flushes buffered measurements and stops the metric exporter. A no-op when
/// [`init_metrics`] never ran or export was disabled.
pub fn shutdown_metrics() {
    metrics::shutdown();
}

/// Starts the read-only task that refreshes the administrative gauges once a
/// minute. `None` when metric export is disabled: a stand without a collector
/// runs no extra queries.
#[must_use]
pub fn spawn_metrics_observer(pool: &PgPool) -> Option<tokio::task::JoinHandle<()>> {
    metrics::spawn_observer(pool)
}

/// Connects to Postgres and applies pending migrations.
///
/// Migrations run to completion before this returns; the caller is expected
/// to abort startup on error rather than begin serving traffic against an
/// unmigrated schema.
///
/// # Errors
///
/// Returns the connection error or migration error, whichever occurs first.
pub async fn connect(database_url: &str) -> Result<PgPool, Box<dyn Error>> {
    connect_with_pool_size(database_url, db_max_connections()?).await
}

/// Connects to Postgres with an explicit pool size and applies embedded migrations.
///
/// # Errors
/// Returns an error if Postgres cannot be reached or migrations fail.
pub async fn connect_with_pool_size(
    database_url: &str,
    max_connections: u32,
) -> Result<PgPool, Box<dyn Error>> {
    let pool = PgPoolOptions::new().max_connections(max_connections).connect(database_url).await?;
    MIGRATOR.run(&pool).await?;
    Ok(pool)
}

/// A delete or update the database refused because another row still references
/// the target row.
///
/// Postgres reports a plain foreign-key violation as SQLSTATE `23503`, but a
/// foreign key declared `ON DELETE RESTRICT` is refused before that check runs
/// and reported as `23001`. At a delete site both mean the same thing: a row
/// outside this statement still points at the target.
pub(crate) fn is_reference_violation(error: &sqlx::Error) -> bool {
    matches!(
        error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some("23503" | "23001")
    )
}

/// Shared state available to request handlers.
#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) pool: PgPool,
    pub(crate) auth: Arc<auth::AuthState>,
    pub(crate) keyring: Arc<crypto::MasterKeyring>,
    pub(crate) wakeups: Arc<wakeups::WakeupHub>,
}

/// Dependencies shared across the public API router.
pub struct RouterServices {
    pub static_dir: std::path::PathBuf,
    pub auth: Arc<auth::AuthState>,
    pub session_key: Key,
    pub session_cookie_secure: bool,
    pub trusted_proxies: auth::TrustedProxies,
    pub keyring: Arc<crypto::MasterKeyring>,
    pub wakeups: Arc<wakeups::WakeupHub>,
}

/// Builds the API router with an isolated in-process [`wakeups::WakeupHub`].
pub fn router(
    pool: PgPool,
    static_dir: impl AsRef<Path>,
    auth: impl Into<Arc<auth::AuthState>>,
    session_key: Key,
    session_cookie_secure: bool,
    keyring: Arc<crypto::MasterKeyring>,
) -> Router {
    router_with_wakeups(
        pool,
        RouterServices {
            static_dir: static_dir.as_ref().to_path_buf(),
            auth: auth.into(),
            session_key,
            session_cookie_secure,
            trusted_proxies: auth::TrustedProxies::default(),
            keyring,
            wakeups: Arc::new(wakeups::WakeupHub::new()),
        },
    )
}

/// Builds the API router sharing the caller's [`wakeups::WakeupHub`].
pub fn router_with_wakeups(pool: PgPool, services: RouterServices) -> Router {
    let RouterServices {
        static_dir,
        auth,
        session_key,
        session_cookie_secure,
        trusted_proxies,
        keyring,
        wakeups,
    } = services;
    let index = static_dir.join("index.html");
    // The SPA fallback needs its own `Cache-Control`, distinct from the rest
    // of `router()`, so this middleware wraps only `ServeDir`/`ServeFile`
    // rather than sitting as a blanket `.layer()` over the whole router
    // (which would also touch `/healthz`, `/readyz` and every `/api/*`
    // response — none of those are static, versioned build output).
    let spa = ServiceBuilder::new()
        .layer(middleware::from_fn_with_state(static_dir.clone(), spa_cache_control))
        .service(ServeDir::new(static_dir).fallback(ServeFile::new(index)));

    let session_store = auth::PgSessionStore::new(pool.clone());
    let session_layer = tower_sessions::SessionManagerLayer::new(session_store)
        .with_signed(session_key)
        .with_http_only(true)
        .with_secure(session_cookie_secure)
        .with_same_site(SameSite::Lax)
        .with_expiry(tower_sessions::Expiry::OnInactivity(SESSION_IDLE_TIMEOUT));

    // `/healthz`, `/readyz`, `/version` and unversioned `/api/*` routes sit under
    // this layer, applied here — before `fallback_service(spa)` joins the
    // SPA in below — so it never reaches the SPA fallback, which owns its
    // own `Cache-Control` policy via `spa_cache_control`. The two policies
    // must stay separate: a browser that caches an API response can serve a
    // stale `401` from before sign-in after a successful login (the actual
    // defect this closes), while the SPA shell has its own,
    // unrelated caching story (`spa_cache_control`'s doc comment). Neither
    // concern is the other's default.
    let api_routes = Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/version", get(version))
        .merge(auth::router(trusted_proxies.clone()))
        .merge(preferences::router())
        .merge(tokens::router())
        .merge(mcp::router())
        .merge(settings::router())
        .merge(secrets::router())
        .merge(sources::router())
        .merge(resources::router())
        .merge(resource_operations::router())
        .merge(resource_batches::router())
        .merge(people::router())
        .merge(access::router())
        .merge(audit::router())
        .merge(forms::router())
        .merge(reports::router())
        .merge(templates::router())
        .merge(template_runs::router())
        .merge(template_schedules::router())
        .merge(runs::router())
        .merge(run_forms::router())
        .merge(run_decisions::router())
        .merge(run_payloads::router())
        .merge(run_tools::router())
        .merge(notifications::router())
        .merge(rum::router())
        .route("/api", any(reserved_api_prefix))
        .route("/api/{*rest}", any(reserved_api_prefix))
        // Inside `api_cache_control` and `http_request`: a panicking handler
        // answers a generic 500 that the cache-control layer marks `no-store`
        // and the `http.request` middleware logs as one error line, instead of
        // the connection being dropped without a record.
        .layer(CatchPanicLayer::new())
        .layer(middleware::from_fn(api_cache_control))
        // Outermost: the `http.request` span covers the cache-control
        // middleware's own work and every route above it.
        .layer(middleware::from_fn(telemetry::http_request))
        // Outside the span: the request duration a caller sees includes the
        // tracing work, and the metric layer never depends on a span being
        // sampled.
        .layer(middleware::from_fn_with_state(metrics::installed(), metrics::http_request));

    Router::new()
        .merge(api_routes)
        // Public versioned branding images own their immutable-success policy;
        // metadata, writes and every image failure remain no-store.
        .merge(settings::branding::asset_router())
        .fallback_service(spa)
        .layer(session_layer)
        .layer(middleware::from_fn_with_state((session_cookie_secure, trusted_proxies), hsts))
        .with_state(AppState { pool, auth, keyring, wakeups })
}

/// Returns the public `/api` contract without creating a database connection.
#[must_use]
pub fn openapi() -> utoipa::openapi::OpenApi {
    use utoipa::OpenApi as _;

    openapi::ApiDoc::openapi()
}

async fn healthz() -> Json<Liveness> {
    Json(Liveness::current())
}

async fn reserved_api_prefix() -> StatusCode {
    StatusCode::NOT_FOUND
}

/// `strict-transport-security` value sent on every response — the same
/// `max-age=63072000; includeSubDomains` the sibling deployments
/// already send, so a browser that has seen any of them upgrades all
/// hostnames to HTTPS for the same window.
const HSTS_VALUE: &str = "max-age=63072000; includeSubDomains";

/// Vite content-hashes every file under `/assets/` (`index-<hash>.js`,
/// `index-<hash>.css`): a given URL either always serves the same bytes or
/// never exists at all, so a browser may cache it forever — but only when
/// the response really is that file. A missing `/assets/*` path falls back
/// to the SPA shell (`index.html`, status 200), which names no hash and
/// must never be cached for a year: a cross-origin `<img>` pointed at a
/// nonexistent `/assets/nope.js` would otherwise populate the victim's
/// cache with the app shell. `index.html` (and any other path
/// this fallback answers, since the SPA's client-side router owns
/// everything not under `/assets/`) is the one document a fresh deploy
/// must actually replace in every open tab, so it must never be served
/// from a cache without revalidation. Without this, browsers
/// heuristically cache `index.html` on `Last-Modified`/`ETag` alone and
/// keep running a stale build indefinitely after a deploy.
async fn spa_cache_control(
    State(static_dir): State<PathBuf>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    let is_hashed_asset = path.starts_with("/assets/") && is_real_static_file(&static_dir, path);
    let mut response = next.run(request).await;
    let cache_control = if is_hashed_asset && response.status().is_success() {
        "public, max-age=31536000, immutable"
    } else {
        "no-store"
    };
    response.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static(cache_control));
    response
}

/// `true` when `requested_path` resolves to a real file inside `static_dir`
/// under exactly the rules `ServeDir` resolves paths itself
/// (`build_and_validate_path` in tower-http): leading slashes trimmed, only
/// plain `Normal` components — no `..`, no absolute segments — and nothing
/// percent-encoded, because a `%` would make the decoded name differ from
/// the raw name this probe checks, letting a request name one file while
/// the check probes another. The middleware must answer the same question
/// the file service answers, or the `immutable` decision can disagree with
/// what is actually served.
fn is_real_static_file(static_dir: &Path, requested_path: &str) -> bool {
    let relative = requested_path.trim_start_matches('/');
    if relative.is_empty() || relative.contains('%') {
        return false;
    }
    let path = Path::new(relative);
    let components_are_plain =
        path.components().all(|component| matches!(component, std::path::Component::Normal(_)));
    components_are_plain && std::fs::metadata(static_dir.join(path)).is_ok_and(|m| m.is_file())
}

/// Sets `strict-transport-security` on every response — axum 0.8's
/// `Router::layer` wraps the fallback router as well, so the SPA fallback
/// is covered, not just the `/api/*` surface.
async fn hsts(
    axum::extract::State((session_cookie_secure, trusted_proxies)): axum::extract::State<(
        bool,
        auth::TrustedProxies,
    )>,
    request: Request,
    next: Next,
) -> Response {
    let forwarded_https = request
        .headers()
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
        .is_some_and(|proto| proto.trim().eq_ignore_ascii_case("https"));
    let emit_hsts = session_cookie_secure
        || (forwarded_https && trusted_proxies.contains(auth::rate_limit::peer_ip(&request)));
    let mut response = next.run(request).await;
    if emit_hsts {
        response
            .headers_mut()
            .insert(STRICT_TRANSPORT_SECURITY, HeaderValue::from_static(HSTS_VALUE));
    }
    response
}

/// Unversioned `/api/*` responses — and `/healthz`, `/readyz`, `/version` —
/// are not immutable artefacts the way `/assets/*` is (see
/// [`spa_cache_control`]): the same request can legitimately answer
/// differently a moment later (a session that did not exist yet now does),
/// so none of them may ever be served from a browser's cache without a
/// fresh round trip. Concretely: the OIDC callback sets the session cookie
/// and the SPA re-reads `/api/auth/me`, but a browser that had cached the
/// pre-login `401` (Firefox does this by default; `no-store` on the
/// callback's own response does not help, since it is a *different* URL) is
/// free to answer that re-read from cache instead of asking the server —
/// the login silently "succeeds" and the app still renders signed out.
/// Versioned public branding images use a separately mounted router.
async fn api_cache_control(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn readyz(State(state): State<AppState>) -> impl IntoResponse {
    let check =
        tokio::time::timeout(READYZ_TIMEOUT, sqlx::query("select 1").execute(&state.pool)).await;
    match check {
        Ok(Ok(_)) => (StatusCode::OK, Json(Readiness::ok())),
        Ok(Err(_)) | Err(_) => (StatusCode::SERVICE_UNAVAILABLE, Json(Readiness::error())),
    }
}

async fn version() -> Json<BuildInfo> {
    Json(BuildInfo::current())
}

#[derive(Debug, Serialize)]
struct Liveness {
    status: &'static str,
}

impl Liveness {
    fn current() -> Self {
        Self { status: "ok" }
    }
}

#[derive(Debug, Serialize)]
struct Readiness {
    status: &'static str,
    checks: BTreeMap<&'static str, &'static str>,
}

impl Readiness {
    fn ok() -> Self {
        Self { status: "ok", checks: BTreeMap::from([("database", "ok")]) }
    }

    fn error() -> Self {
        Self { status: "error", checks: BTreeMap::from([("database", "error")]) }
    }
}

/// `GET /version` payload. The struct keeps its wire keys: `name`,
/// `version`, `revision`, `built_at`. The name is internal, so it does not
/// repeat the `version` field (`clippy::struct_field_names`).
#[derive(Debug, Serialize)]
struct BuildInfo {
    name: &'static str,
    version: &'static str,
    /// Git revision the binary was compiled from. `None` when the build was
    /// not given `URM_GIT_REVISION` — the runtime never guesses a revision.
    revision: Option<&'static str>,
    /// Build timestamp the binary was compiled with. `None` when the build
    /// was not given `URM_BUILT_AT`.
    built_at: Option<&'static str>,
}

impl BuildInfo {
    fn current() -> Self {
        Self {
            name: env!("CARGO_PKG_NAME"),
            version: env!("CARGO_PKG_VERSION"),
            // `option_env!` sees the variable only when the Dockerfile build
            // passes it through. An unset variable stays `None`; an empty one
            // (a build-arg passed as the empty string) is filtered out too, so
            // the runtime never reports a blank revision or timestamp.
            revision: option_env!("URM_GIT_REVISION").filter(|value| !value.is_empty()),
            built_at: option_env!("URM_BUILT_AT").filter(|value| !value.is_empty()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DEFAULT_CATALOG_DIR, DEFAULT_LISTEN, DEFAULT_STATIC_DIR, LISTEN_ENV, catalog_dir_from,
        database_url_from, listen_addr_from, static_dir_from,
    };

    #[tokio::test]
    async fn embedded_migrations_match_source_versions_and_checksums() {
        let source = sqlx::migrate::Migrator::new(std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/migrations"
        )))
        .await
        .expect("canonical migration source");
        let embedded: Vec<_> = super::MIGRATOR
            .iter()
            .map(|migration| (migration.version, migration.checksum.as_ref()))
            .collect();
        let expected: Vec<_> = source
            .iter()
            .map(|migration| (migration.version, migration.checksum.as_ref()))
            .collect();
        assert_eq!(embedded, expected, "compiled migrations must match their canonical source");
    }

    #[test]
    fn falls_back_to_the_default_address_when_unset() {
        let addr = listen_addr_from(None).expect("default address parses");

        assert_eq!(addr.to_string(), DEFAULT_LISTEN);
    }

    #[test]
    fn falls_back_to_the_default_address_when_blank() {
        let addr = listen_addr_from(Some("   ")).expect("default address parses");

        assert_eq!(addr.to_string(), DEFAULT_LISTEN);
    }

    #[test]
    fn accepts_an_explicit_address() {
        let addr = listen_addr_from(Some(" 127.0.0.1:9443 ")).expect("explicit address parses");

        assert_eq!(addr.to_string(), "127.0.0.1:9443");
    }

    #[test]
    fn accepts_a_bracketed_ipv6_address() {
        let addr = listen_addr_from(Some("[::1]:8081")).expect("ipv6 address parses");

        assert_eq!(addr.to_string(), "[::1]:8081");
    }

    #[test]
    fn reports_the_offending_value_and_variable() {
        let error =
            listen_addr_from(Some("8080")).expect_err("a bare port is not a socket address");

        let message = error.to_string();
        assert!(message.contains(LISTEN_ENV), "{message}");
        assert!(message.contains("`8080`"), "{message}");
        assert!(message.contains(DEFAULT_LISTEN), "{message}");
    }

    #[test]
    fn database_url_is_required() {
        assert!(database_url_from(None).is_err());
        assert!(database_url_from(Some("   ")).is_err());
    }

    #[test]
    fn database_url_is_trimmed() {
        let url = database_url_from(Some(" postgres://u:p@host/db "))
            .expect("a non-empty value is accepted");

        assert_eq!(url, "postgres://u:p@host/db");
    }

    #[test]
    fn static_dir_falls_back_to_the_default_when_unset() {
        assert_eq!(static_dir_from(None), std::path::PathBuf::from(DEFAULT_STATIC_DIR));
    }

    #[test]
    fn static_dir_accepts_an_explicit_value() {
        assert_eq!(static_dir_from(Some(" /srv/web ")), std::path::PathBuf::from("/srv/web"));
    }

    #[test]
    fn catalog_dir_falls_back_to_the_default_when_unset() {
        assert_eq!(catalog_dir_from(None), std::path::PathBuf::from(DEFAULT_CATALOG_DIR));
    }

    #[test]
    fn catalog_dir_accepts_an_explicit_value() {
        assert_eq!(
            catalog_dir_from(Some(" /srv/catalog ")),
            std::path::PathBuf::from("/srv/catalog")
        );
    }
}

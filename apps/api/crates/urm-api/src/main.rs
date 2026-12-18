//! Entry point of the URM API service.

use std::{error::Error, process::ExitCode, sync::Arc};

use tokio::net::TcpListener;
use tracing::{error, info};

#[tokio::main]
async fn main() -> ExitCode {
    urm_api::init_tracing();
    urm_api::init_metrics();

    let result = run().await;
    // Both listeners are done — or startup failed before they existed. Either
    // way nothing more will be traced, so buffered spans can leave the process.
    urm_api::shutdown_tracing();
    urm_api::shutdown_metrics();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            error!(%error, "urm-api failed to start");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), Box<dyn Error>> {
    let addr = urm_api::listen_addr()?;
    let internal_addr = urm_api::internal_listen_addr()?;
    let database_url = urm_api::database_url()?;
    let static_dir = urm_api::static_dir();
    let auth_config = urm_api::auth::AuthConfig::from_env()?;
    let session_cookie_secure = urm_api::session_cookie_secure();
    let trusted_proxies = urm_api::auth::TrustedProxies::from_env()?;
    let keyring = Arc::new(urm_api::crypto::MasterKeyring::from_env()?);
    let internal_token = urm_api::internal::InternalToken::from_env()?;
    let bootstrap_group = urm_api::bootstrap::admin_group();

    let pool = connect_and_migrate(&database_url).await?;
    verify_keyring(&pool, &keyring).await?;

    // Opens a freshly deployed installation exactly once; inert on every
    // start after that. See `bootstrap`'s module doc for why this exists at
    // all and why it cannot become a way in.
    ensure_first_admin(&pool, bootstrap_group.as_deref()).await?;
    urm_api::auth::provision_local_admin(&pool, auth_config.local_admin.as_ref()).await?;

    let auth = Arc::new(discover_auth(&auth_config).await?);

    let listener = TcpListener::bind(addr).await?;
    log_listening(&listener, &static_dir)?;
    // Deliberately a second listener, not merged into `listener`'s router —
    // see `internal`'s module doc for why `/internal/*` must stay off the
    // publicly-mapped port.
    let internal_listener = TcpListener::bind(internal_addr).await?;
    log_internal_listening(&internal_listener)?;

    let session_key = auth_config.session_key.clone();
    drop(auth_config);
    let wakeups = Arc::new(urm_api::wakeups::WakeupHub::new());
    let wakeup_listener = urm_api::wakeups::spawn_pg_listener(database_url, Arc::clone(&wakeups));
    let public = urm_api::router_with_wakeups(
        pool.clone(),
        urm_api::RouterServices {
            static_dir,
            auth: Arc::clone(&auth),
            session_key,
            session_cookie_secure,
            trusted_proxies,
            keyring: Arc::clone(&keyring),
            wakeups: Arc::clone(&wakeups),
        },
    );
    let retention = tokio::spawn(urm_api::run_retention_scheduler(pool.clone(), Arc::clone(&auth)));
    let metrics_observer = urm_api::spawn_metrics_observer(&pool);
    let internal = urm_api::internal::router_with_wakeups(
        pool,
        keyring,
        internal_token,
        auth,
        Arc::clone(&wakeups),
    );

    let serve_public = async {
        axum::serve(listener, public.into_make_service_with_connect_info::<std::net::SocketAddr>())
            .with_graceful_shutdown(shutdown_signal())
            .await
    };
    let serve_internal = async {
        axum::serve(internal_listener, internal).with_graceful_shutdown(shutdown_signal()).await
    };
    let result = tokio::try_join!(serve_public, serve_internal);
    wakeup_listener.abort();
    retention.abort();
    if let Some(observer) = metrics_observer.as_ref() {
        observer.abort();
    }
    result?;
    log_phase("urm-api stopped");

    Ok(())
}

/// Connects to the database and applies migrations, logging the two phase
/// markers. Split out of [`run`] because each logging macro expands to enough
/// `if` expressions on its own to trip `clippy::cognitive_complexity`.
async fn connect_and_migrate(database_url: &str) -> Result<sqlx::PgPool, Box<dyn Error>> {
    log_phase("applying database migrations");
    let pool = urm_api::connect(database_url).await?;
    log_phase("database migrations applied");
    Ok(pool)
}

/// Fails fast when the master keyring cannot decrypt every `key_version` the
/// `secret` table holds.
async fn verify_keyring(
    pool: &sqlx::PgPool,
    keyring: &urm_api::crypto::MasterKeyring,
) -> Result<(), Box<dyn Error>> {
    keyring.verify_covers(pool).await?;
    log_phase("master keyring covers every key_version present in secret");
    Ok(())
}

/// Opens a freshly deployed installation exactly once by granting the
/// bootstrap group `settings.manage`; inert afterwards.
async fn ensure_first_admin(
    pool: &sqlx::PgPool,
    bootstrap_group: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    match urm_api::bootstrap::ensure_admin_group(pool, bootstrap_group).await? {
        urm_api::bootstrap::Outcome::NotRequested => {}
        urm_api::bootstrap::Outcome::AlreadyAdministered => {
            log_phase("a group already grants settings.manage; first-admin bootstrap is inert");
        }
        urm_api::bootstrap::Outcome::Granted { group } => log_bootstrap_applied(&group),
    }
    Ok(())
}

/// Discovers the OIDC provider metadata the public router validates against.
async fn discover_auth(
    auth_config: &urm_api::auth::AuthConfig,
) -> Result<urm_api::auth::AuthState, Box<dyn Error>> {
    if let Some(oidc) = auth_config.oidc.as_ref() {
        log_discovering_oidc(&oidc.issuer);
    }
    let auth = urm_api::auth::AuthState::discover(auth_config).await?;
    log_phase("authentication methods initialized");
    Ok(auth)
}

/// Logs a runtime phase marker; the message stays a plain field so callers can
/// hand it over without re-expanding a logging macro in their own body.
fn log_phase(message: &str) {
    info!("{}", message);
}

fn log_bootstrap_applied(group: &str) {
    info!(
        %group,
        role = urm_api::bootstrap::ADMIN_ROLE,
        "no group granted settings.manage: first-admin bootstrap applied"
    );
}

fn log_discovering_oidc(issuer: &str) {
    info!(issuer = %issuer, "discovering OIDC provider metadata");
}

fn log_listening(
    listener: &TcpListener,
    static_dir: &std::path::Path,
) -> Result<(), Box<dyn Error>> {
    let address = listener.local_addr()?;
    info!(address = %address, static_dir = %static_dir.display(), "urm-api listening");
    Ok(())
}

fn log_internal_listening(listener: &TcpListener) -> Result<(), Box<dyn Error>> {
    let address = listener.local_addr()?;
    info!(address = %address, "urm-api /internal/* listening (worker-only)");
    Ok(())
}

fn log_shutdown(signal: &str) {
    info!("received {}, shutting down", signal);
}

/// Resolves once the process is asked to terminate.
async fn shutdown_signal() {
    let interrupt = async {
        tokio::signal::ctrl_c().await.expect("the Ctrl-C handler can be installed");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("the SIGTERM handler can be installed")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = interrupt => log_shutdown("Ctrl-C"),
        () = terminate => log_shutdown("SIGTERM"),
    }
}

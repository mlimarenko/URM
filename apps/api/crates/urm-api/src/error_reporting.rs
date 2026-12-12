//! Delivery of explicitly projected error events to a Sentry-compatible receiver.
//!
//! Two DSN routes are accepted: the verified in-cluster HTTP Service DSN of the
//! dev receiver, and the canonical public `GlitchTip` TLS endpoint a client
//! installation configures. No other host, scheme or port is reachable.

use std::{env, net::SocketAddr, sync::Arc, time::Duration};

use governor::{DefaultDirectRateLimiter, Quota, RateLimiter};
use hickory_resolver::TokioResolver;
use opentelemetry::trace::TraceId;
use reqwest::{
    Client,
    dns::{Addrs, Name, Resolve, Resolving},
    header::HeaderValue,
};
use sentry::{
    Envelope,
    protocol::{Event, Exception, Frame, Stacktrace},
    types::{Dsn, Scheme},
};
use tokio::sync::mpsc;

use crate::{
    metrics::{self, ErrorReportOutcome, ErrorReportingMetrics},
    telemetry,
};

const DSN_ENV: &str = "URM_ERROR_REPORTING_DSN";
/// The dev receiver event is marked `dev` regardless of `URM_OTEL_ENVIRONMENT`.
const PRIVATE_ENVIRONMENT: &str = "dev";
/// The only public host a client DSN may address.
const PUBLIC_HOST: &str = "glitchtip.piping.space";
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(2);
const QUEUE_CAPACITY: usize = 16;
const REPORT_INTERVAL: Duration = Duration::from_secs(6);

#[derive(Clone)]
pub(crate) struct ErrorReporting(Arc<Delivery>);

struct Delivery {
    release: &'static str,
    environment: String,
    queue: mpsc::Sender<Envelope>,
    limit: DefaultDirectRateLimiter,
    metrics: ErrorReportingMetrics,
}

/// Which validated DSN route delivery uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    /// The owner-designated dev receiver: in-cluster HTTP `*.svc`.
    Private,
    /// The public client `GlitchTip` endpoint over TLS.
    Public,
}

/// A DSN that passed the route-specific allowlist.
struct Ingest {
    route: Route,
    dsn: Dsn,
}

impl Ingest {
    /// The event environment: fixed `dev` for the private receiver, the
    /// deployment environment for the public client endpoint.
    fn environment(&self) -> String {
        match self.route {
            Route::Private => PRIVATE_ENVIRONMENT.to_owned(),
            Route::Public => telemetry::environment(),
        }
    }
}

impl ErrorReporting {
    pub(crate) fn from_env() -> Option<Self> {
        let metrics = metrics::error_reporting();
        let raw_dsn = env::var(DSN_ENV).ok();
        let reporting =
            Self::from_raw(raw_dsn.as_deref(), telemetry::service_version(), metrics.clone());
        metrics.record(if reporting.is_some() {
            ErrorReportOutcome::Enabled
        } else {
            ErrorReportOutcome::Disabled
        });
        reporting
    }

    fn from_raw(
        raw_dsn: Option<&str>,
        release: &'static str,
        metrics: ErrorReportingMetrics,
    ) -> Option<Self> {
        let Some(ingest) = pilot_dsn(raw_dsn?, release) else {
            tracing::warn!(
                "error reporting disabled: DSN must be the in-cluster HTTP Service DSN or \
                 https://{PUBLIC_HOST}, with a full build revision"
            );
            return None;
        };
        let resolver = TokioResolver::builder_tokio().ok()?.build().ok()?;
        let client = client(Arc::new(SystemResolver(resolver)))?;
        Self::new(release, ingest.environment(), &ingest.dsn, client, metrics)
    }

    fn new(
        release: &'static str,
        environment: String,
        dsn: &Dsn,
        client: Client,
        metrics: ErrorReportingMetrics,
    ) -> Option<Self> {
        let url = dsn.envelope_api_url();
        let mut auth = HeaderValue::from_str(&dsn.to_auth(None).to_string()).ok()?;
        auth.set_sensitive(true);
        let (queue, mut receiver) = mpsc::channel::<Envelope>(QUEUE_CAPACITY);
        let delivery_metrics = metrics.clone();
        tokio::spawn(async move {
            while let Some(envelope) = receiver.recv().await {
                let mut body = Vec::new();
                if envelope.to_writer(&mut body).is_err() {
                    delivery_metrics.record(ErrorReportOutcome::Dropped);
                    continue;
                }
                // Delivery is best-effort; receiver errors must not affect the API.
                let outcome = match client
                    .post(url.clone())
                    .header("x-sentry-auth", auth.clone())
                    .header("content-type", "application/x-sentry-envelope")
                    .body(body)
                    .send()
                    .await
                {
                    Ok(response) if response.status().is_success() => ErrorReportOutcome::Delivered,
                    Ok(_) | Err(_) => ErrorReportOutcome::Failed,
                };
                delivery_metrics.record(outcome);
            }
        });
        let limit =
            RateLimiter::direct(Quota::with_period(REPORT_INTERVAL).expect("nonzero period"));
        Some(Self(Arc::new(Delivery { release, environment, queue, limit, metrics })))
    }

    pub(crate) fn run_read_failed(&self, line: u32, column: u32) {
        if self.0.limit.check().is_err() {
            self.0.metrics.record(ErrorReportOutcome::Dropped);
            return;
        }
        // A full or closed queue drops this best-effort report, never the API request.
        let event = run_read_event(
            self.0.release,
            &self.0.environment,
            line,
            column,
            telemetry::current_trace_id(),
        );
        if self.0.queue.try_send(event).is_err() {
            self.0.metrics.record(ErrorReportOutcome::Dropped);
        }
    }
}

fn run_read_event(
    release: &'static str,
    environment: &str,
    line: u32,
    column: u32,
    trace_id: Option<TraceId>,
) -> Envelope {
    let mut event = Event {
        platform: "rust".into(),
        release: Some(release.into()),
        environment: Some(environment.to_owned().into()),
        ..Event::default()
    };
    event.tags.insert("service".into(), telemetry::SERVICE_NAME.into());
    if let Some(trace_id) = trace_id {
        event.tags.insert("trace_id".into(), trace_id.to_string());
    }
    event.exception.values.push(Exception {
        ty: "UrmRunReadDatabaseError".into(),
        value: Some("Run detail database read failed".into()),
        stacktrace: Some(Stacktrace {
            frames: vec![Frame {
                filename: Some("crates/urm-api/src/runs.rs".into()),
                lineno: Some(line.into()),
                colno: Some(column.into()),
                ..Frame::default()
            }],
            ..Stacktrace::default()
        }),
        ..Exception::default()
    });
    // Bypass the SDK client/scope so it cannot enrich this event.
    let mut envelope = Envelope::new();
    envelope.add_item(event);
    envelope
}

/// Validates the raw DSN against the only two allowlisted routes. Everything
/// route-independent is checked once: a full build revision, no query,
/// fragment, backslash, percent-escape or control/space, exactly one `@`, a
/// public-key-only userinfo and a numeric project at the root path. The parsed
/// host must equal the literal raw host so userinfo cannot smuggle another
/// origin past the allowlist.
fn pilot_dsn(raw: &str, release: &str) -> Option<Ingest> {
    if !full_revision(release)
        || raw
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '?' | '#' | '\\' | '%'))
    {
        return None;
    }
    let (scheme, rest) = raw.split_once("://")?;
    let (authority, project) = rest.split_once('/')?;
    let (key, host_port) = authority.split_once('@')?;
    if key.is_empty()
        || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        || project.is_empty()
        || !project.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let raw_host = host_port.split(':').next()?;
    let dsn: Dsn = raw.parse().ok()?;
    if raw_host != dsn.host() || dsn.secret_key().is_some() || dsn.path() != "/" || dsn.port() == 0
    {
        return None;
    }
    let route = match (scheme, dsn.scheme()) {
        ("http", Scheme::Http) => private_route(&dsn)?,
        ("https", Scheme::Https) => public_route(&dsn)?,
        _ => return None,
    };
    Some(Ingest { route, dsn })
}

fn full_revision(release: &str) -> bool {
    release.len() == 40
        && release.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The owner-designated dev receiver: exactly `service.namespace.svc`, three
/// lowercase DNS labels, over plain HTTP inside the Istio mutual-TLS mesh.
fn private_route(dsn: &Dsn) -> Option<Route> {
    let labels: Vec<_> = dsn.host().split('.').collect();
    let valid_label = |label: &&str| {
        !label.is_empty()
            && label.len() <= 63
            && label.as_bytes()[0].is_ascii_alphanumeric()
            && label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
            && label.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    };
    (labels.len() == 3 && labels[2] == "svc" && labels.iter().all(valid_label))
        .then_some(Route::Private)
}

/// The public client endpoint: the one canonical `GlitchTip` host on the default
/// TLS port. A different host, an explicit non-default port or a subdomain is
/// not reachable.
fn public_route(dsn: &Dsn) -> Option<Route> {
    (dsn.host() == PUBLIC_HOST && dsn.port() == Scheme::Https.default_port())
        .then_some(Route::Public)
}

struct SystemResolver(TokioResolver);

impl Resolve for SystemResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let resolver = self.0.clone();
        Box::pin(async move {
            let lookup = resolver.lookup_ip(name.as_str()).await?;
            let addresses: Addrs = Box::new(
                lookup.iter().map(|ip| SocketAddr::new(ip, 0)).collect::<Vec<_>>().into_iter(),
            );
            Ok(addresses)
        })
    }
}

/// The hardened builder every delivery client starts from: the process TLS
/// provider, the caller's resolver, no proxy, no redirect and no retry. Tests
/// add their fixture root certificate on top of exactly this builder.
fn client_builder(resolver: Arc<dyn Resolve>) -> reqwest::ClientBuilder {
    crate::install_tls_provider();
    Client::builder()
        .dns_resolver(resolver)
        .timeout(DELIVERY_TIMEOUT)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connection_verbose(false)
}

fn client(resolver: Arc<dyn Resolve>) -> Option<Client> {
    client_builder(resolver).build().ok()
}

#[cfg(test)]
mod tests;

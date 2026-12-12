//! Process-wide metrics: OTLP/HTTP export, the HTTP server instruments and the
//! administrative gauges of `docs/en/operations.md`.
//!
//! Export is optional and off unless an endpoint is configured: without one the
//! global meter provider stays unset, every instrument below is a no-op handle
//! and the process behaves exactly as it did before metrics existed (tests and
//! a stand without a collector included). [`init`] must therefore run before
//! [`installed`] is first called — the `OTel` API binds a meter to the provider
//! that existed when the meter was created.
//!
//! Cardinality is bounded on purpose. Every attribute value comes from a closed
//! set — the matched route template, the HTTP method, the run's workflow type,
//! its status, `ok`/`error` — and never from identifiers, e-mails, template
//! names, resources, DSNs or raw paths. A request that matched no route is
//! labelled `unmatched` rather than with its path. The per-metric series budget
//! lives in `docs/en/operations.md`.

use std::{
    env,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicI64, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{
    extract::{MatchedPath, Request, State},
    http::StatusCode,
    middleware::Next,
    response::Response,
};
use opentelemetry::{
    KeyValue, global,
    metrics::{Counter, Histogram, Meter, UpDownCounter},
};
use opentelemetry_otlp::{MetricExporter, Protocol, WithExportConfig as _};
use opentelemetry_sdk::{
    Resource,
    metrics::{PeriodicReader, SdkMeterProvider},
};
use sqlx::PgPool;
use tokio::task::JoinHandle;
use tracing::warn;

use crate::telemetry::{
    ENDPOINT_ENV, ENVIRONMENT_ENV, SERVICE_NAME, environment_from, service_version,
};

/// OTLP endpoint for metrics. Taken verbatim, without an appended path — the
/// signal-specific variable carries the complete signal endpoint.
pub(crate) const SIGNAL_ENDPOINT_ENV: &str = "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT";

/// Path appended to the generic [`ENDPOINT_ENV`] for the metrics signal.
const METRICS_PATH: &str = "/v1/metrics";

/// How often the periodic reader collects and exports.
const EXPORT_INTERVAL: Duration = Duration::from_secs(15);

/// How often the background observer refreshes the read-only gauges.
const OBSERVE_INTERVAL: Duration = Duration::from_secs(60);

/// Bucket boundaries of both duration histograms, in seconds.
const DURATION_BOUNDARIES: [f64; 11] =
    [0.1, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0, 600.0];

const HTTP_DURATION: &str = "urm.api.http.server.request.duration";
const HTTP_ERRORS: &str = "urm.api.http.server.errors";
const HTTP_ACTIVE: &str = "urm.api.http.server.active_requests";
const DB_CONNECTIONS: &str = "urm.api.db.connections";
const RUNS: &str = "urm.api.runs";
const RUNS_ACTIVE: &str = "urm.api.runs.active";
const GRANTS_ACTIVE: &str = "urm.api.access.grants.active";
const APPROVALS_PENDING: &str = "urm.api.approvals.pending";
const ERROR_REPORTING_EVENTS: &str = "urm.api.error_reporting.events";

/// `http.route` of a request the router matched to no template. Never a path:
/// paths carry identifiers and would make the series unbounded.
const UNMATCHED_ROUTE: &str = "unmatched";

/// The exporter is process-wide: one periodic pipeline per process, shut down
/// once by [`shutdown`].
static PROVIDER: OnceLock<SdkMeterProvider> = OnceLock::new();

static HTTP: OnceLock<HttpMetrics> = OnceLock::new();
static BUSINESS: OnceLock<BusinessMetrics> = OnceLock::new();
static ERROR_REPORTING: OnceLock<ErrorReportingMetrics> = OnceLock::new();
static OBSERVED: OnceLock<Arc<Observed>> = OnceLock::new();

/// Resolved metric configuration. `endpoint` is `None` when export is disabled.
#[derive(Debug, Clone, PartialEq)]
struct ExportConfig {
    endpoint: Option<String>,
    environment: String,
}

impl ExportConfig {
    fn from_env() -> Self {
        Self {
            endpoint: endpoint_from(
                env::var(SIGNAL_ENDPOINT_ENV).ok().as_deref(),
                env::var(ENDPOINT_ENV).ok().as_deref(),
            ),
            environment: environment_from(env::var(ENVIRONMENT_ENV).ok().as_deref()),
        }
    }
}

fn non_blank(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|candidate| !candidate.is_empty())
}

/// Resolves the metrics endpoint: the signal-specific variable wins and is
/// taken verbatim, the generic one gets [`METRICS_PATH`] appended — the same
/// rule the traces endpoint follows. `None` — both absent or blank — disables
/// export.
#[must_use]
fn endpoint_from(metrics: Option<&str>, generic: Option<&str>) -> Option<String> {
    if let Some(endpoint) = non_blank(metrics) {
        return Some(endpoint.to_owned());
    }
    let base = non_blank(generic)?.trim_end_matches('/');
    Some(format!("{base}{METRICS_PATH}"))
}

/// Builds the `service.name`/`service.version`/`deployment.environment`
/// resource. Empty rather than default so the identity cannot be inherited from
/// the ambient `OTEL_RESOURCE_ATTRIBUTES`.
fn resource(config: &ExportConfig) -> Resource {
    Resource::builder_empty()
        .with_service_name(SERVICE_NAME)
        .with_attribute(KeyValue::new("service.version", service_version()))
        .with_attribute(KeyValue::new("deployment.environment", config.environment.clone()))
        .build()
}

fn exporter(endpoint: &str) -> Result<MetricExporter, opentelemetry_otlp::ExporterBuildError> {
    MetricExporter::builder()
        .with_http()
        .with_protocol(Protocol::HttpBinary)
        .with_endpoint(endpoint)
        .build()
}

fn build_provider(
    config: &ExportConfig,
    endpoint: &str,
) -> Result<SdkMeterProvider, opentelemetry_otlp::ExporterBuildError> {
    let reader =
        PeriodicReader::builder(exporter(endpoint)?).with_interval(EXPORT_INTERVAL).build();
    Ok(SdkMeterProvider::builder().with_reader(reader).with_resource(resource(config)).build())
}

/// Installs the process-wide meter provider and creates the instruments.
/// Repeat calls are inert. Without an endpoint the provider is not installed
/// and every instrument stays a no-op.
pub(crate) fn init() {
    if PROVIDER.get().is_some() {
        return;
    }
    let config = ExportConfig::from_env();
    if let Some(endpoint) = config.endpoint.as_deref() {
        match build_provider(&config, endpoint) {
            Ok(provider) => {
                global::set_meter_provider(provider.clone());
                let _ = PROVIDER.set(provider);
            }
            Err(error) => {
                warn!(%error, endpoint, "metrics: OTLP exporter could not be built; export is off");
            }
        }
    }
    // Created after the provider so the instruments bind to it; with no
    // provider the global meter is the no-op one and every record below is free.
    let meter = global::meter(SERVICE_NAME);
    let _ = HTTP.set(HttpMetrics::new(&meter));
    let _ = BUSINESS.set(BusinessMetrics::new(&meter, &observed()));
}

/// Flushes buffered measurements and stops the exporter. Safe to call when
/// export was never enabled.
pub(crate) fn shutdown() {
    let Some(provider) = PROVIDER.get() else {
        return;
    };
    if let Err(error) = provider.shutdown() {
        warn!(%error, "metrics: meter provider shutdown failed");
    }
}

/// `true` when an exporter was installed, i.e. when the gauge observer has
/// anything to feed.
#[must_use]
fn enabled() -> bool {
    PROVIDER.get().is_some()
}

/// The last observed gauge values. Observable callbacks run at collection time
/// (every [`EXPORT_INTERVAL`]) and only read these atomics, so a collection
/// never waits for Postgres: the [`OBSERVE_INTERVAL`] observer is the single
/// reader of the tables.
#[derive(Debug, Default)]
struct Observed {
    runs_active: AtomicI64,
    grants_active: AtomicI64,
    approvals_pending: AtomicI64,
    db_used: AtomicI64,
    db_idle: AtomicI64,
    db_max: AtomicI64,
}

#[must_use]
fn observed() -> Arc<Observed> {
    Arc::clone(OBSERVED.get_or_init(|| Arc::new(Observed::default())))
}

/// Starts the read-only gauge observer, `None` when metrics export is off — a
/// stand without a collector runs exactly the queries it ran before.
#[must_use]
pub(crate) fn spawn_observer(pool: &PgPool) -> Option<JoinHandle<()>> {
    if !enabled() {
        return None;
    }
    let pool = pool.clone();
    let observed = observed();
    Some(tokio::spawn(async move { observe(&pool, &observed).await }))
}

async fn observe(pool: &PgPool, observed: &Observed) {
    let mut ticker = tokio::time::interval(OBSERVE_INTERVAL);
    loop {
        ticker.tick().await;
        if let Err(error) = refresh(pool, observed).await {
            warn!(%error, "metrics: gauge refresh failed");
        }
    }
}

/// Re-reads the four counts and the pool's own numbers under one statement.
/// One query, no joins over the gauge tables beyond the counted rows.
async fn refresh(pool: &PgPool, observed: &Observed) -> Result<(), sqlx::Error> {
    let counts: (i64, i64, i64) = sqlx::query_as(
        "select (select count(*) from run where status = 'running') as runs_active, \
                (select count(*) from access_grant where revoked_at is null) as grants_active, \
                (select count(*) from run_decision_wait where status = 'waiting') \
                    as approvals_pending",
    )
    .fetch_one(pool)
    .await?;
    observed.runs_active.store(counts.0, Ordering::Relaxed);
    observed.grants_active.store(counts.1, Ordering::Relaxed);
    observed.approvals_pending.store(counts.2, Ordering::Relaxed);
    observed.db_used.store(busy_connections(pool.size(), pool.num_idle()), Ordering::Relaxed);
    observed.db_idle.store(i64::try_from(pool.num_idle()).unwrap_or(i64::MAX), Ordering::Relaxed);
    observed.db_max.store(i64::from(pool.options().get_max_connections()), Ordering::Relaxed);
    Ok(())
}

fn busy_connections(total: u32, idle: usize) -> i64 {
    // The two pool counters can change between reads; never publish a negative
    // count when a connection is released concurrently.
    (i64::from(total) - i64::try_from(idle).unwrap_or(i64::MAX)).max(0)
}

/// The instruments of the two server processes' HTTP traffic: one histogram of
/// request duration, one counter of the answers a caller should page on and one
/// up/down counter of requests in flight.
#[derive(Clone)]
pub(crate) struct HttpMetrics {
    duration: Histogram<f64>,
    errors: Counter<u64>,
    active: UpDownCounter<i64>,
}

impl HttpMetrics {
    fn new(meter: &Meter) -> Self {
        Self {
            duration: meter
                .f64_histogram(HTTP_DURATION)
                .with_description("HTTP server request duration")
                .with_unit("s")
                .with_boundaries(DURATION_BOUNDARIES.to_vec())
                .build(),
            errors: meter
                .u64_counter(HTTP_ERRORS)
                .with_description("HTTP server responses a caller should page on (5xx and 429)")
                .build(),
            active: meter
                .i64_up_down_counter(HTTP_ACTIVE)
                .with_description("HTTP server requests currently in flight")
                .build(),
        }
    }

    fn request_started(&self) {
        self.active.add(1, &[]);
    }

    fn request_finished(&self, method: &str, route: &str, status: StatusCode, elapsed: Duration) {
        self.active.add(-1, &[]);
        self.duration.record(
            elapsed.as_secs_f64(),
            &[
                KeyValue::new("http.request.method", method.to_owned()),
                KeyValue::new("http.route", route.to_owned()),
            ],
        );
        if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
            self.errors.add(
                1,
                &[
                    KeyValue::new("http.route", route.to_owned()),
                    KeyValue::new("http.response.status_code", i64::from(status.as_u16())),
                ],
            );
        }
    }
}

/// The process instruments. Must be called after [`init`]: the meter binds to
/// the provider that existed when it was created.
#[must_use]
pub(crate) fn installed() -> HttpMetrics {
    HTTP.get_or_init(|| HttpMetrics::new(&global::meter(SERVICE_NAME))).clone()
}

/// One measurement per public and `/internal/*` request: duration always,
/// errors for 5xx/429, plus the in-flight count. Added next to
/// [`crate::telemetry::http_request`] as its own layer, so a trace and a metric
/// describe the same request without one owning the other.
pub(crate) async fn http_request(
    State(metrics): State<HttpMetrics>,
    request: Request,
    next: Next,
) -> Response {
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map_or(UNMATCHED_ROUTE, MatchedPath::as_str)
        .to_owned();
    let method = request.method().as_str().to_owned();
    metrics.request_started();
    let started = Instant::now();
    let response = next.run(request).await;
    metrics.request_finished(&method, &route, response.status(), started.elapsed());
    response
}

/// The administrative instruments: runs, active grants, pending approvals and
/// the pool's own accounting.
struct BusinessMetrics {
    runs: Counter<u64>,
}

impl BusinessMetrics {
    fn new(meter: &Meter, observed: &Arc<Observed>) -> Self {
        gauge(meter, RUNS_ACTIVE, "Workflow runs in status running", {
            let observed = Arc::clone(observed);
            move || observed.runs_active.load(Ordering::Relaxed)
        });
        gauge(meter, GRANTS_ACTIVE, "Access grants that are not revoked", {
            let observed = Arc::clone(observed);
            move || observed.grants_active.load(Ordering::Relaxed)
        });
        gauge(meter, APPROVALS_PENDING, "Run decisions waiting for an answer", {
            let observed = Arc::clone(observed);
            move || observed.approvals_pending.load(Ordering::Relaxed)
        });
        connections_gauge(meter, observed);
        Self {
            runs: meter
                .u64_counter(RUNS)
                .with_description("Workflow runs started and finished")
                .build(),
        }
    }
}

fn gauge(
    meter: &Meter,
    name: &'static str,
    description: &'static str,
    value: impl Fn() -> i64 + Send + Sync + 'static,
) {
    meter
        .i64_observable_gauge(name)
        .with_description(description)
        .with_callback(move |observer| observer.observe(value(), &[]))
        .build();
}

fn connections_gauge(meter: &Meter, observed: &Arc<Observed>) {
    let (used, idle, max) = (Arc::clone(observed), Arc::clone(observed), Arc::clone(observed));
    meter
        .i64_observable_gauge(DB_CONNECTIONS)
        .with_description("Postgres pool connections")
        .with_callback(move |observer| {
            observer
                .observe(used.db_used.load(Ordering::Relaxed), &[KeyValue::new("state", "used")]);
            observer
                .observe(idle.db_idle.load(Ordering::Relaxed), &[KeyValue::new("state", "idle")]);
            observer.observe(max.db_max.load(Ordering::Relaxed), &[KeyValue::new("state", "max")]);
        })
        .build();
}

/// What one `POST /internal/runs` report did to the `run` table, as decided by
/// the upsert itself: `inserted` is the row's first insert, `previous_status`
/// the status before this report (`None` on insert).
#[derive(Debug, Clone, Copy)]
pub(crate) struct RunTransition<'a> {
    pub(crate) workflow_type: &'a str,
    pub(crate) is_dry_run: bool,
    pub(crate) inserted: bool,
    pub(crate) previous_status: Option<&'a str>,
    pub(crate) status: &'a str,
}

/// Records the run transition on the process instruments.
pub(crate) fn record_run(transition: RunTransition<'_>) {
    record_run_on(business(), &transition);
}

#[must_use]
fn business() -> &'static BusinessMetrics {
    BUSINESS.get_or_init(|| BusinessMetrics::new(&global::meter(SERVICE_NAME), &observed()))
}

fn record_run_on(metrics: &BusinessMetrics, transition: &RunTransition<'_>) {
    let mode = if transition.is_dry_run { "dry" } else { "live" };
    if transition.inserted {
        metrics.runs.add(1, &run_attributes(transition, "started", "none", mode));
    }
    // Only a real transition counts: a Temporal retry re-sends the same
    // terminal status, and that report is not a second finished run.
    let entered_terminal = terminal_outcome(transition.status).is_some()
        && (transition.inserted
            || transition
                .previous_status
                .is_some_and(|previous| terminal_outcome(previous).is_none()));
    if entered_terminal {
        let outcome = terminal_outcome(transition.status).unwrap_or("none");
        metrics.runs.add(1, &run_attributes(transition, "finished", outcome, mode));
    }
}

fn run_attributes<'a>(
    transition: &RunTransition<'_>,
    event: &'a str,
    outcome: &'a str,
    mode: &'a str,
) -> [KeyValue; 4] {
    [
        KeyValue::new("event", event.to_owned()),
        KeyValue::new("workflow_type", transition.workflow_type.to_owned()),
        KeyValue::new("outcome", outcome.to_owned()),
        KeyValue::new("mode", mode.to_owned()),
    ]
}

/// The closed set of terminal statuses, mapped to the `outcome` attribute;
/// `None` for `running` and for anything the API does not know.
fn terminal_outcome(status: &str) -> Option<&'static str> {
    match status {
        "succeeded" => Some("succeeded"),
        "failed" => Some("failed"),
        "canceled" => Some("canceled"),
        _ => None,
    }
}

/// One outcome of the error reporter: whether it is configured, whether a
/// queued event reached the receiver and whether a report was dropped. No
/// error text or DSN ever becomes an attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ErrorReportOutcome {
    Enabled,
    Disabled,
    Delivered,
    Failed,
    Dropped,
}

impl ErrorReportOutcome {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Enabled => "enabled",
            Self::Disabled => "disabled",
            Self::Delivered => "delivered",
            Self::Failed => "failed",
            Self::Dropped => "dropped",
        }
    }
}

/// The error reporter's own counter. Cheap to clone and safe to share with the
/// delivery task; without a provider it is the no-op instrument.
#[derive(Clone)]
pub(crate) struct ErrorReportingMetrics {
    events: Counter<u64>,
}

impl ErrorReportingMetrics {
    pub(crate) fn new(meter: &Meter) -> Self {
        Self {
            events: meter
                .u64_counter(ERROR_REPORTING_EVENTS)
                .with_description("Error reporting events by closed outcome")
                .build(),
        }
    }

    pub(crate) fn record(&self, outcome: ErrorReportOutcome) {
        self.events.add(1, &[KeyValue::new("outcome", outcome.as_str())]);
    }
}

/// The process-wide error reporting counter. Must run after [`init`] for the
/// instrument to bind to the installed provider.
#[must_use]
pub(crate) fn error_reporting() -> ErrorReportingMetrics {
    ERROR_REPORTING.get_or_init(|| ErrorReportingMetrics::new(&global::meter(SERVICE_NAME))).clone()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::{
        Router,
        body::Body,
        http::{Request as HttpRequest, StatusCode},
        middleware,
        routing::get,
    };
    use opentelemetry::metrics::MeterProvider as _;
    use opentelemetry_sdk::metrics::{
        InMemoryMetricExporter, InMemoryMetricExporterBuilder, PeriodicReader, SdkMeterProvider,
        Temporality,
        data::{AggregatedMetrics, Metric, MetricData, ResourceMetrics, ScopeMetrics},
    };
    use tower::ServiceExt as _;

    use super::{
        BusinessMetrics, EXPORT_INTERVAL, ExportConfig, HttpMetrics, Observed, RunTransition,
        endpoint_from, http_request, record_run_on, resource, terminal_outcome,
    };

    #[test]
    fn idle_connections_do_not_count_as_pool_saturation() {
        assert_eq!(super::busy_connections(10, 10), 0);
        assert_eq!(super::busy_connections(10, 3), 7);
        assert_eq!(super::busy_connections(10, 0), 10);
        assert_eq!(super::busy_connections(9, 10), 0);
    }

    fn configured(environment: &str) -> ExportConfig {
        ExportConfig { endpoint: None, environment: environment.to_owned() }
    }

    /// A provider over an in-memory exporter and its meter.
    fn provider(environment: &str) -> (SdkMeterProvider, InMemoryMetricExporter) {
        let exporter =
            InMemoryMetricExporterBuilder::new().with_temporality(Temporality::Cumulative).build();
        let provider = SdkMeterProvider::builder()
            .with_reader(PeriodicReader::builder(exporter.clone()).build())
            .with_resource(resource(&configured(environment)))
            .build();
        (provider, exporter)
    }

    fn collected(
        provider: &SdkMeterProvider,
        exporter: &InMemoryMetricExporter,
    ) -> Vec<ResourceMetrics> {
        provider.force_flush().expect("the reader flushes");
        exporter.get_finished_metrics().expect("the exporter holds the flushed metrics")
    }

    fn find_metric<'a>(collected: &'a [ResourceMetrics], name: &str) -> Option<&'a Metric> {
        collected
            .iter()
            .flat_map(ResourceMetrics::scope_metrics)
            .flat_map(ScopeMetrics::metrics)
            .find(|metric| metric.name() == name)
    }

    fn metric<'a>(collected: &'a [ResourceMetrics], name: &str) -> &'a Metric {
        find_metric(collected, name).unwrap_or_else(|| panic!("{name} was not recorded"))
    }

    fn attributes<'a>(
        attributes: impl Iterator<Item = &'a opentelemetry::KeyValue>,
    ) -> Vec<(String, String)> {
        attributes
            .map(|attribute| (attribute.key.as_str().to_owned(), attribute.value.to_string()))
            .collect()
    }

    type Attributes = Vec<(String, String)>;
    type HistogramPoint = (Attributes, u64, f64);
    type SumPoint<T> = (Attributes, T);

    fn histogram_points(metric: &Metric) -> Vec<HistogramPoint> {
        let AggregatedMetrics::F64(MetricData::Histogram(histogram)) = metric.data() else {
            panic!("{} is not an f64 histogram", metric.name());
        };
        histogram
            .data_points()
            .map(|point| (attributes(point.attributes()), point.count(), point.sum()))
            .collect()
    }

    fn u64_sum_points(metric: &Metric) -> Vec<SumPoint<u64>> {
        let AggregatedMetrics::U64(MetricData::Sum(sum)) = metric.data() else {
            panic!("{} is not a u64 sum", metric.name());
        };
        sum.data_points().map(|point| (attributes(point.attributes()), point.value())).collect()
    }

    fn i64_sum_points(metric: &Metric) -> Vec<SumPoint<i64>> {
        let AggregatedMetrics::I64(MetricData::Sum(sum)) = metric.data() else {
            panic!("{} is not an i64 sum", metric.name());
        };
        sum.data_points().map(|point| (attributes(point.attributes()), point.value())).collect()
    }

    fn gauge_points(metric: &Metric) -> Vec<SumPoint<i64>> {
        let AggregatedMetrics::I64(MetricData::Gauge(gauge)) = metric.data() else {
            panic!("{} is not an i64 gauge", metric.name());
        };
        gauge.data_points().map(|point| (attributes(point.attributes()), point.value())).collect()
    }

    fn attribute<'a>(point: &'a [(String, String)], key: &str) -> &'a str {
        point
            .iter()
            .find(|(name, _)| name == key)
            .map_or_else(|| panic!("{key} is missing from {point:?}"), |(_, value)| value.as_str())
    }

    #[test]
    fn endpoint_prefers_the_metrics_variable_and_appends_the_path() {
        assert_eq!(
            endpoint_from(Some("http://a/v1/metrics"), Some("http://b")).as_deref(),
            Some("http://a/v1/metrics")
        );
        assert_eq!(endpoint_from(None, Some("http://b")).as_deref(), Some("http://b/v1/metrics"));
        assert_eq!(endpoint_from(None, Some("http://b/")).as_deref(), Some("http://b/v1/metrics"));
        assert_eq!(endpoint_from(Some("  "), Some("")).as_deref(), None);
        assert_eq!(endpoint_from(None, None).as_deref(), None);
        assert_eq!(EXPORT_INTERVAL, Duration::from_secs(15));
    }

    #[test]
    fn the_resource_names_the_service_its_version_and_the_environment() {
        use opentelemetry::Key;

        let resource = resource(&configured("staging"));
        let value = |name: &'static str| {
            resource
                .get(&Key::from_static_str(name))
                .unwrap_or_else(|| panic!("{name} is missing from the resource"))
                .to_string()
        };

        assert_eq!(value("service.name"), "urm-api");
        assert_eq!(value("deployment.environment"), "staging");
        assert_eq!(
            value("service.version"),
            super::service_version(),
            "the build revision travels with the metrics"
        );
    }

    #[test]
    fn error_reporting_counts_each_closed_outcome() {
        let (provider, exporter) = provider("test");
        let metrics = super::ErrorReportingMetrics::new(&provider.meter("test"));
        for outcome in [
            super::ErrorReportOutcome::Enabled,
            super::ErrorReportOutcome::Disabled,
            super::ErrorReportOutcome::Delivered,
            super::ErrorReportOutcome::Failed,
            super::ErrorReportOutcome::Dropped,
        ] {
            metrics.record(outcome);
        }

        let collected = collected(&provider, &exporter);
        let points = u64_sum_points(metric(&collected, super::ERROR_REPORTING_EVENTS));
        assert_eq!(points.len(), 5, "one series per closed outcome: {points:?}");
        let mut outcomes: Vec<&str> =
            points.iter().map(|(attrs, _)| attribute(attrs, "outcome")).collect();
        outcomes.sort_unstable();
        assert_eq!(outcomes, ["delivered", "disabled", "dropped", "enabled", "failed"]);
        for (attributes, count) in points {
            assert_eq!(count, 1);
            assert_eq!(attributes.len(), 1, "outcome is the only attribute: {attributes:?}");
        }
    }

    #[tokio::test]
    async fn http_layer_records_duration_and_only_5xx_and_429_errors() {
        let (provider, exporter) = provider("test");
        let http = HttpMetrics::new(&provider.meter("test"));
        let app = Router::new()
            .route("/api/ok", get(|| async { StatusCode::OK }))
            .route("/api/boom", get(|| async { StatusCode::INTERNAL_SERVER_ERROR }))
            .route("/api/limited", get(|| async { StatusCode::TOO_MANY_REQUESTS }))
            .layer(middleware::from_fn_with_state(http, http_request));

        for (path, expected) in [
            ("/api/ok", StatusCode::OK),
            ("/api/boom", StatusCode::INTERNAL_SERVER_ERROR),
            ("/api/limited", StatusCode::TOO_MANY_REQUESTS),
        ] {
            let response = app
                .clone()
                .oneshot(HttpRequest::get(path).body(Body::empty()).expect("a request"))
                .await
                .expect("the router answers");
            assert_eq!(response.status(), expected, "{path}");
        }
        drop(app);

        let collected = collected(&provider, &exporter);
        let duration = metric(&collected, super::HTTP_DURATION);
        assert_eq!(duration.unit(), "s", "the histogram records seconds");
        let points = histogram_points(duration);
        assert_eq!(points.len(), 3, "one series per route: {points:?}");
        for point in &points {
            assert_eq!(attribute(&point.0, "http.request.method"), "GET");
            assert_eq!(point.1, 1);
            assert!(point.2 >= 0.0);
        }
        let routes: Vec<&str> =
            points.iter().map(|point| attribute(&point.0, "http.route")).collect();
        assert!(routes.contains(&"/api/ok") && routes.contains(&"/api/boom"));

        let errors = metric(&collected, super::HTTP_ERRORS);
        let errors = u64_sum_points(errors);
        assert_eq!(errors.len(), 2, "200 is not an error: {errors:?}");
        for point in &errors {
            let route = attribute(&point.0, "http.route");
            let status = attribute(&point.0, "http.response.status_code");
            assert_eq!(point.1, 1);
            match route {
                "/api/boom" => assert_eq!(status, "500"),
                "/api/limited" => assert_eq!(status, "429"),
                other => panic!("unexpected error series for {other}"),
            }
        }

        let active = metric(&collected, super::HTTP_ACTIVE);
        let active = i64_sum_points(active);
        assert_eq!(active, vec![(vec![], 0)], "both requests left the gauge");
    }

    #[tokio::test]
    async fn a_request_without_a_matched_route_is_labelled_unmatched() {
        let (provider, exporter) = provider("test");
        let http = HttpMetrics::new(&provider.meter("test"));
        let app = Router::new()
            .route("/api/known", get(|| async { StatusCode::OK }))
            .fallback(|| async { StatusCode::NOT_FOUND })
            .layer(middleware::from_fn_with_state(http, http_request));

        let response = app
            .oneshot(HttpRequest::get("/api/private/1234").body(Body::empty()).expect("a request"))
            .await
            .expect("the fallback answers");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let collected = collected(&provider, &exporter);
        let points = histogram_points(metric(&collected, super::HTTP_DURATION));
        assert_eq!(points.len(), 1);
        assert_eq!(
            attribute(&points[0].0, "http.route"),
            "unmatched",
            "the raw path never becomes an attribute value"
        );
        assert!(
            find_metric(&collected, super::HTTP_ERRORS)
                .is_none_or(|errors| u64_sum_points(errors).is_empty()),
            "404 is not a page-worthy error"
        );
    }

    #[test]
    fn gauges_report_the_last_observation() {
        let (provider, exporter) = provider("test");
        let observed = std::sync::Arc::new(Observed::default());
        let _business = BusinessMetrics::new(&provider.meter("test"), &observed);

        observed.runs_active.store(3, std::sync::atomic::Ordering::Relaxed);
        observed.grants_active.store(7, std::sync::atomic::Ordering::Relaxed);
        observed.approvals_pending.store(2, std::sync::atomic::Ordering::Relaxed);
        observed.db_used.store(4, std::sync::atomic::Ordering::Relaxed);
        observed.db_idle.store(5, std::sync::atomic::Ordering::Relaxed);
        observed.db_max.store(10, std::sync::atomic::Ordering::Relaxed);

        let collected = collected(&provider, &exporter);
        assert_eq!(gauge_points(metric(&collected, super::RUNS_ACTIVE)), vec![(vec![], 3)]);
        assert_eq!(gauge_points(metric(&collected, super::GRANTS_ACTIVE)), vec![(vec![], 7)]);
        assert_eq!(gauge_points(metric(&collected, super::APPROVALS_PENDING)), vec![(vec![], 2)]);

        let connections = gauge_points(metric(&collected, super::DB_CONNECTIONS));
        assert_eq!(connections.len(), 3);
        for point in &connections {
            let expected = match attribute(&point.0, "state") {
                "used" => 4,
                "idle" => 5,
                "max" => 10,
                other => panic!("unexpected state {other}"),
            };
            assert_eq!(point.1, expected);
        }
    }

    #[test]
    fn runs_count_a_first_insert_and_a_real_terminal_transition_only() {
        let (provider, exporter) = provider("test");
        let observed = std::sync::Arc::new(Observed::default());
        let business = BusinessMetrics::new(&provider.meter("test"), &observed);

        let report = |inserted, previous_status, status| RunTransition {
            workflow_type: "urm.run-template",
            is_dry_run: false,
            inserted,
            previous_status,
            status,
        };
        record_run_on(&business, &report(true, None, "running"));
        record_run_on(&business, &report(false, Some("running"), "succeeded"));
        // A Temporal retry re-sends the same terminal report: not a second run.
        record_run_on(&business, &report(false, Some("succeeded"), "succeeded"));
        record_run_on(&business, &report(true, None, "running"));

        let collected = collected(&provider, &exporter);
        let runs = u64_sum_points(metric(&collected, super::RUNS));
        assert_eq!(runs.len(), 2, "exactly the started and finished series: {runs:?}");
        for point in &runs {
            assert_eq!(attribute(&point.0, "workflow_type"), "urm.run-template");
            assert_eq!(attribute(&point.0, "mode"), "live");
            match attribute(&point.0, "event") {
                "started" => {
                    assert_eq!(attribute(&point.0, "outcome"), "none");
                    assert_eq!(point.1, 2);
                }
                "finished" => {
                    assert_eq!(attribute(&point.0, "outcome"), "succeeded");
                    assert_eq!(point.1, 1, "the repeated terminal report is not counted");
                }
                other => panic!("unexpected event {other}"),
            }
        }
    }

    #[test]
    fn a_terminal_first_report_counts_once_even_when_retried() {
        let (provider, exporter) = provider("test");
        let observed = std::sync::Arc::new(Observed::default());
        let business = BusinessMetrics::new(&provider.meter("test"), &observed);
        for (inserted, previous_status) in [(true, None), (false, Some("succeeded"))] {
            record_run_on(
                &business,
                &RunTransition {
                    workflow_type: "urm.run-template",
                    is_dry_run: true,
                    inserted,
                    previous_status,
                    status: "succeeded",
                },
            );
        }
        let collected = collected(&provider, &exporter);
        let points = u64_sum_points(metric(&collected, super::RUNS));
        assert_eq!(points.len(), 2);
        for (attrs, count) in points {
            assert_eq!(count, 1);
            assert_eq!(attribute(&attrs, "mode"), "dry");
        }
    }

    #[test]
    fn a_dry_run_is_labelled_dry() {
        let (provider, exporter) = provider("test");
        let observed = std::sync::Arc::new(Observed::default());
        let business = BusinessMetrics::new(&provider.meter("test"), &observed);
        record_run_on(
            &business,
            &RunTransition {
                workflow_type: "urm.run-template",
                is_dry_run: true,
                inserted: true,
                previous_status: None,
                status: "running",
            },
        );

        let collected = collected(&provider, &exporter);
        let runs = u64_sum_points(metric(&collected, super::RUNS));
        assert_eq!(runs.len(), 1);
        assert_eq!(attribute(&runs[0].0, "mode"), "dry");
    }

    #[test]
    fn only_terminal_statuses_have_an_outcome() {
        assert_eq!(terminal_outcome("succeeded"), Some("succeeded"));
        assert_eq!(terminal_outcome("failed"), Some("failed"));
        assert_eq!(terminal_outcome("canceled"), Some("canceled"));
        assert_eq!(terminal_outcome("running"), None);
    }
}

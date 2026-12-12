//! Process-wide tracing: OTLP/HTTP trace export, W3C propagation and the
//! `http.request` span every public and `/internal/*` route runs under.
//!
//! Export is optional. A blank or absent endpoint disables the exporter, never
//! the tracing: an incoming `traceparent` is still adopted, the request still
//! carries a span, and the response repeats the resulting `traceparent`, so a
//! collector outage changes where spans land, not whether a trace exists.
//!
//! One sampling decision is made per trace: [`Sampler::ParentBased`] honours a
//! caller's `sampled` flag and applies [`SAMPLE_RATIO_ENV`] only to traces this
//! process starts.
//!
//! Log lines are JSON on stdout and [`init`] installs the process panic hook:
//! a panicking handler becomes one structured `error` line with a stable
//! [`error_fingerprint`] and a scrubbed message, never a raw payload.

use std::{collections::HashMap, env, panic::PanicHookInfo, sync::OnceLock};

use axum::{
    extract::{MatchedPath, Request},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode},
    middleware::Next,
    response::Response,
};
use opentelemetry::{
    Context, KeyValue, global,
    propagation::{Extractor, Injector, TextMapCompositePropagator, TextMapPropagator as _},
    trace::{Status, TraceContextExt as _, TracerProvider as _},
};
use opentelemetry_otlp::{Protocol, SpanExporter, WithExportConfig as _};
use opentelemetry_sdk::{
    Resource,
    propagation::{BaggagePropagator, TraceContextPropagator},
    trace::{Sampler, SdkTracerProvider},
};
use sha2::{Digest as _, Sha256};
use tracing::{Span, instrument::Instrument as _, warn};
use tracing_opentelemetry::OpenTelemetrySpanExt as _;
use tracing_subscriber::{EnvFilter, layer::SubscriberExt as _, util::SubscriberInitExt as _};

/// OTLP endpoint for traces. Used verbatim, without an appended path — the
/// `OTel` variable carries the complete signal endpoint.
pub(crate) const TRACES_ENDPOINT_ENV: &str = "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT";

/// Generic OTLP endpoint. `/v1/traces` is appended, as the `OTel` specification
/// requires for this variable.
pub(crate) const ENDPOINT_ENV: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";

/// `deployment.environment` resource attribute; [`DEFAULT_ENVIRONMENT`] when
/// absent or blank.
pub(crate) const ENVIRONMENT_ENV: &str = "URM_OTEL_ENVIRONMENT";

/// Root-trace sampling probability, `0.0..=1.0`.
pub(crate) const SAMPLE_RATIO_ENV: &str = "URM_OTEL_SAMPLE_RATIO";

/// Sampling probability for traces this process starts when
/// [`SAMPLE_RATIO_ENV`] is absent, blank or not a number in range.
pub(crate) const DEFAULT_SAMPLE_RATIO: f64 = 0.10;

/// `service.name` of every span this process exports.
pub(crate) const SERVICE_NAME: &str = "urm-api";

/// `deployment.environment` value used when none is configured.
pub(crate) const DEFAULT_ENVIRONMENT: &str = "unknown";

/// Path appended to [`ENDPOINT_ENV`] for the traces signal.
const TRACES_PATH: &str = "/v1/traces";

/// W3C trace context header, read from an incoming request and echoed on the
/// response so a caller can open the trace this request joined.
pub(crate) const TRACEPARENT_HEADER: &str = "traceparent";

/// Request-correlation header: a valid inbound value is adopted, any other
/// request gets a fresh UUID v4, and every response echoes the resolved id.
pub(crate) const REQUEST_ID_HEADER: &str = "x-request-id";

/// Longest inbound [`REQUEST_ID_HEADER`] value taken verbatim; a longer one is
/// replaced by a generated id rather than truncating into something ambiguous.
const MAX_REQUEST_ID_LEN: usize = 128;

/// Placeholder a secret collapses to in a scrubbed log field.
pub(crate) const REDACTED: &str = "[redacted]";

/// Hex characters of an [`error_fingerprint`]: enough for grouping, short
/// enough to read in a log line or a dashboard query.
const FINGERPRINT_LEN: usize = 16;

/// Shortest hex run treated as an id rather than a word.
const HEX_ID_MIN_LEN: usize = 8;

/// A token that varies between occurrences of one failure is replaced by this
/// in the fingerprint input.
const NORMALIZED_TOKEN: char = '_';

/// The exporter is process-wide: one batch pipeline per process, shut down
/// once by [`shutdown`].
static PROVIDER: OnceLock<SdkTracerProvider> = OnceLock::new();

/// Resolved trace configuration. `endpoint` is `None` when export is disabled.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TracesConfig {
    pub(crate) endpoint: Option<String>,
    pub(crate) environment: String,
    pub(crate) sample_ratio: f64,
}

impl TracesConfig {
    /// Resolves the configuration from the process environment.
    fn from_env() -> Self {
        let traces = env::var(TRACES_ENDPOINT_ENV).ok();
        let generic = env::var(ENDPOINT_ENV).ok();
        Self {
            endpoint: endpoint_from(traces.as_deref(), generic.as_deref()),
            environment: environment_from(env::var(ENVIRONMENT_ENV).ok().as_deref()),
            sample_ratio: sample_ratio_from(env::var(SAMPLE_RATIO_ENV).ok().as_deref()),
        }
    }
}

fn non_blank(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|candidate| !candidate.is_empty())
}

/// Resolves the traces endpoint: the signal-specific variable wins and is
/// taken verbatim, the generic one gets [`TRACES_PATH`] appended. `None` — both
/// absent or blank — disables export.
#[must_use]
pub(crate) fn endpoint_from(traces: Option<&str>, generic: Option<&str>) -> Option<String> {
    if let Some(endpoint) = non_blank(traces) {
        return Some(endpoint.to_owned());
    }
    let base = non_blank(generic)?.trim_end_matches('/');
    Some(format!("{base}{TRACES_PATH}"))
}

/// Resolves `deployment.environment`, falling back to
/// [`DEFAULT_ENVIRONMENT`] when absent or blank.
#[must_use]
pub(crate) fn environment_from(value: Option<&str>) -> String {
    non_blank(value).unwrap_or(DEFAULT_ENVIRONMENT).to_owned()
}

/// Resolves `deployment.environment` from the process environment. The error
/// reporter uses it for the public client route so those events carry the same
/// environment as traces and metrics.
#[must_use]
pub(crate) fn environment() -> String {
    environment_from(env::var(ENVIRONMENT_ENV).ok().as_deref())
}

/// Resolves the root sampling ratio, falling back to [`DEFAULT_SAMPLE_RATIO`]
/// for anything but a number in `0.0..=1.0`.
#[must_use]
pub(crate) fn sample_ratio_from(value: Option<&str>) -> f64 {
    let Some(raw) = non_blank(value) else {
        return DEFAULT_SAMPLE_RATIO;
    };
    match raw.parse::<f64>() {
        Ok(ratio) if (0.0..=1.0).contains(&ratio) => ratio,
        _ => {
            warn!(
                value = raw,
                default = DEFAULT_SAMPLE_RATIO,
                "{SAMPLE_RATIO_ENV} is not a ratio in 0.0..=1.0; using the default"
            );
            DEFAULT_SAMPLE_RATIO
        }
    }
}

/// Builds the `service.name`/`service.version`/`deployment.environment`
/// resource. Empty rather than default so the identity cannot be inherited
/// from the ambient `OTEL_RESOURCE_ATTRIBUTES`.
fn resource(config: &TracesConfig) -> Resource {
    Resource::builder_empty()
        .with_service_name(SERVICE_NAME)
        .with_attribute(KeyValue::new("service.version", service_version()))
        .with_attribute(KeyValue::new("deployment.environment", config.environment.clone()))
        .build()
}

/// The revision the image was built from (`URM_GIT_REVISION`, set as a build
/// argument), or `unknown` for a local build.
#[must_use]
pub(crate) fn service_version() -> &'static str {
    option_env!("URM_GIT_REVISION").unwrap_or("unknown")
}

/// The request id of this request: a valid inbound [`REQUEST_ID_HEADER`] value,
/// or a fresh UUID v4 when the header is absent, empty, over
/// [`MAX_REQUEST_ID_LEN`] or carries a character a header and a log line do not
/// both carry verbatim.
#[must_use]
pub(crate) fn resolve_request_id(headers: &HeaderMap) -> String {
    headers
        .get(REQUEST_ID_HEADER)
        .and_then(|value| value.to_str().ok())
        .filter(|candidate| is_request_id(candidate))
        .map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned)
}

fn is_request_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_REQUEST_ID_LEN
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
}

/// Stable id of one failure class at one site: `service|kind|component|`
/// normalised message, SHA-256, first [`FINGERPRINT_LEN`] hex characters.
///
/// The message is normalised first ([`normalize_message`]), so a retry that
/// differs only by an id or a number keeps the same fingerprint. Numbers are
/// normalised away, which is why a caller separating two groups of one kind
/// must name the difference in words.
#[must_use]
pub(crate) fn error_fingerprint(kind: &str, component: &str, message: &str) -> String {
    use std::fmt::Write as _;

    let material = format!("{SERVICE_NAME}|{kind}|{component}|{}", normalize_message(message));
    let digest = Sha256::digest(material.as_bytes());
    let mut fingerprint = String::with_capacity(FINGERPRINT_LEN);
    for byte in digest.iter().take(FINGERPRINT_LEN / 2) {
        let _ = write!(fingerprint, "{byte:02x}");
    }
    fingerprint
}

/// Lowercase `message` with every varying token — a UUID, a hex id, a digit
/// run — replaced by [`NORMALIZED_TOKEN`], so one failure class normalises to
/// one string.
fn normalize_message(message: &str) -> String {
    let mut normalized = String::with_capacity(message.len());
    let mut token = String::new();
    for character in message.chars() {
        if character.is_ascii_alphanumeric() || character == '-' {
            token.push(character.to_ascii_lowercase());
        } else {
            push_normalized_token(&mut normalized, &mut token);
            normalized.push(character);
        }
    }
    push_normalized_token(&mut normalized, &mut token);
    normalized
}

/// Flushes `token` into `normalized`: an id or a number collapses to
/// [`NORMALIZED_TOKEN`], a word is kept. A UUID reaches here as one token of
/// hex digits and dashes, which is why the dashes are stripped for the test.
fn push_normalized_token(normalized: &mut String, token: &mut String) {
    if token.is_empty() {
        return;
    }
    let core: String = token.chars().filter(|character| *character != '-').collect();
    let is_number = core.bytes().all(|byte| byte.is_ascii_digit());
    let is_hex_id =
        core.len() >= HEX_ID_MIN_LEN && core.bytes().all(|byte| byte.is_ascii_hexdigit());
    if !core.is_empty() && (is_number || is_hex_id) {
        normalized.push(NORMALIZED_TOKEN);
    } else {
        normalized.push_str(token);
    }
    token.clear();
}

/// Masks the values a log line must never carry: `secret://` references,
/// `Bearer` credentials, `eyJ…` JWTs and `password=`, `secret=`, `token=`,
/// `authorization=` values.
///
/// Every other word is returned unchanged, so a scrubbed message stays
/// readable. The masking is by shape, not by knowledge of the secret: a value
/// this function does not recognise survives.
#[must_use]
pub(crate) fn scrub_log_text(text: &str) -> String {
    let mut scrubbed = String::with_capacity(text.len());
    let mut mask_next = false;
    for word in text.split_inclusive(char::is_whitespace) {
        let content = word.trim_end();
        let whitespace = &word[content.len()..];
        let (core, punctuation) = split_punctuation(content);
        let mask = mask_next;
        mask_next = ends_with_bearer(core);
        scrubbed.push_str(&masked_word(core, mask));
        scrubbed.push_str(punctuation);
        scrubbed.push_str(whitespace);
    }
    scrubbed
}

/// Splits trailing sentence punctuation off `content`, which is a word without
/// whitespace, so masking keeps the punctuation around it.
fn split_punctuation(content: &str) -> (&str, &str) {
    let core_len = content.trim_end_matches(['.', ',', ';', ':', ')', ']', '}', '\'', '"']).len();
    content.split_at(core_len)
}

/// `true` when the next word is the credential of a `Bearer` scheme, in either
/// the bare `Bearer` or the `authorization=Bearer` spelling.
fn ends_with_bearer(core: &str) -> bool {
    let lower = core.to_ascii_lowercase();
    lower == "bearer" || lower.ends_with("=bearer") || lower.ends_with(":bearer")
}

/// Keys whose `=` value is a credential, whatever the spelling of the key
/// around them (`csrf_token=` still ends in one of these).
const SECRET_KEYS: [&str; 4] = ["password", "secret", "token", "authorization"];

fn masked_word(core: &str, mask_next: bool) -> String {
    if mask_next && !core.is_empty() {
        return REDACTED.to_owned();
    }
    let lower = core.to_ascii_lowercase();
    if lower.starts_with("secret://") {
        return format!("secret://{REDACTED}");
    }
    if is_jwt(core, &lower) {
        return REDACTED.to_owned();
    }
    if let Some((key, _)) = core.split_once('=') {
        let keyword = key.trim().to_ascii_lowercase();
        if SECRET_KEYS.contains(&keyword.as_str()) {
            return format!("{key}={REDACTED}");
        }
    }
    core.to_owned()
}

/// A JWT is base64url header, payload and signature: `eyJ…` and two dots.
fn is_jwt(core: &str, lower: &str) -> bool {
    lower.starts_with("eyj") && core.matches('.').count() == 2 && core.len() > HEX_ID_MIN_LEN
}

/// One structured error line per failed request, emitted inside the
/// `http.request` span so the line carries `trace_id`, `request_id` and
/// `release`.
///
/// Only the status class in words is logged, never a header, a query, a body or
/// user data: `canonical_reason` is a bounded static label, and it is what
/// separates the fingerprints of two statuses because numbers are normalised
/// out of the fingerprint input.
fn log_server_error(status: StatusCode) {
    if !status.is_server_error() {
        return;
    }
    let message = format!(
        "http request failed with a {}",
        status.canonical_reason().unwrap_or("server error")
    );
    tracing::error!(
        error.kind = "http.status",
        error.fingerprint = %error_fingerprint("http.status", SERVICE_NAME, &message),
        status_code = status.as_u16(),
        "{message}"
    );
}

/// Guards the one-time hook installation: a second [`init`] leaves the first
/// hook in place.
static PANIC_HOOK: OnceLock<()> = OnceLock::new();

/// Replaces the default hook: the default prints the raw payload, which may
/// quote a secret, and this one prints a single scrubbed structured line.
///
/// Repeat calls are inert once the hook is installed.
fn install_panic_hook() {
    PANIC_HOOK.get_or_init(|| {
        std::panic::set_hook(Box::new(|info| {
            let location = panic_location(info);
            let payload = panic_payload(info);
            // Nothing below may panic: a panic inside the hook aborts the
            // process before the line is written.
            let fingerprint = panic_fingerprint(&location, &payload);
            let stacktrace = std::backtrace::Backtrace::force_capture().to_string();
            tracing::error!(
                error.kind = "panic",
                error.fingerprint = %fingerprint,
                exception.type = "panic",
                exception.message = %scrub_log_text(&payload),
                exception.stacktrace = %scrub_log_text(&stacktrace),
                panic.location = %location,
                "process panicked"
            );
        }));
    });
}

/// Fingerprint of a panic at `location` with `payload`: ids inside the payload
/// and a differing source column do not split one panic site into many.
fn panic_fingerprint(location: &str, payload: &str) -> String {
    error_fingerprint("panic", SERVICE_NAME, &format!("{location} {payload}"))
}

fn panic_location(info: &PanicHookInfo<'_>) -> String {
    info.location().map_or_else(|| "unknown".to_owned(), std::string::ToString::to_string)
}

/// The panic payload as text: `panic!("literal")` carries a `&str`,
/// `panic!("{value}")` a `String`.
fn panic_payload(info: &PanicHookInfo<'_>) -> String {
    if let Some(payload) = info.payload().downcast_ref::<&str>() {
        return (*payload).to_owned();
    }
    info.payload()
        .downcast_ref::<String>()
        .cloned()
        .unwrap_or_else(|| "non-string panic payload".to_owned())
}

fn build_provider(config: &TracesConfig) -> SdkTracerProvider {
    let mut builder = SdkTracerProvider::builder()
        .with_sampler(Sampler::ParentBased(Box::new(Sampler::TraceIdRatioBased(
            config.sample_ratio,
        ))))
        .with_resource(resource(config));
    if let Some(endpoint) = config.endpoint.as_deref() {
        match exporter(endpoint) {
            Ok(exporter) => builder = builder.with_batch_exporter(exporter),
            Err(error) => {
                warn!(%error, endpoint, "otel: trace exporter could not be built; export is off");
            }
        }
    }
    builder.build()
}

fn exporter(endpoint: &str) -> Result<SpanExporter, opentelemetry_otlp::ExporterBuildError> {
    SpanExporter::builder()
        .with_http()
        .with_protocol(Protocol::HttpBinary)
        .with_endpoint(endpoint)
        .build()
}

/// W3C Trace Context plus W3C Baggage: the two headers a caller may send to
/// join or annotate a trace.
#[must_use]
pub(crate) fn propagator() -> TextMapCompositePropagator {
    TextMapCompositePropagator::new(vec![
        Box::new(TraceContextPropagator::new()),
        Box::new(BaggagePropagator::new()),
    ])
}

/// Adopts the incoming trace context and baggage of `headers`.
pub(crate) fn extract_parent(headers: &HeaderMap) -> Context {
    propagator().extract(&HeaderExtractor(headers))
}

/// The `traceparent` of `context`'s span, `None` when it carries none.
#[must_use]
pub(crate) fn traceparent_of(context: &Context) -> Option<String> {
    if !context.span().span_context().is_valid() {
        return None;
    }
    let mut injector = HeaderInjector::default();
    TraceContextPropagator::new().inject_context(context, &mut injector);
    injector.0.remove(TRACEPARENT_HEADER)
}

/// The `traceparent` of the span the caller is running in — what a handler
/// stores so work it enqueues for the worker joins the same trace.
#[must_use]
pub(crate) fn current_traceparent() -> Option<String> {
    traceparent_of(&Span::current().context())
}

/// Reuses the active request's trace identity without creating another span.
pub(crate) fn current_trace_id() -> Option<opentelemetry::trace::TraceId> {
    let context = Span::current().context();
    let span = context.span();
    let identity = span.span_context();
    identity.is_valid().then(|| identity.trace_id())
}

/// Installs the process-wide subscriber: [`EnvFilter`]-driven JSON logs with
/// the current span and its span list (so `trace_id` reaches every line), the
/// OpenTelemetry layer and the panic hook. Repeat calls are inert.
pub(crate) fn init() {
    install_panic_hook();
    let config = TracesConfig::from_env();
    let provider = PROVIDER.get_or_init(|| build_provider(&config));
    // Propagation is installed whether or not an exporter is: adoption and the
    // response header are tracing behaviour, not export behaviour.
    global::set_text_map_propagator(propagator());

    let filter = EnvFilter::try_from_env(crate::LOG_ENV)
        .unwrap_or_else(|_| EnvFilter::new(crate::DEFAULT_LOG));
    let logs = tracing_subscriber::fmt::layer().json().with_current_span(true).with_span_list(true);
    let spans = tracing_opentelemetry::layer().with_tracer(provider.tracer(SERVICE_NAME));
    let _ = tracing_subscriber::registry().with(filter).with(logs).with(spans).try_init();
}

/// Flushes buffered spans and stops the exporter. Safe to call when export was
/// never enabled.
pub(crate) fn shutdown() {
    let Some(provider) = PROVIDER.get() else {
        return;
    };
    if let Err(error) = provider.shutdown() {
        warn!(%error, "otel: trace provider shutdown failed");
    }
}

/// `true` for the operational probes: a liveness or readiness check every few
/// seconds must not become a span per check.
fn is_probe(path: &str) -> bool {
    matches!(path, "/healthz" | "/readyz")
}

/// One `http.request` span around every public and `/internal/*` request,
/// parented to the caller's `traceparent`/`tracestate` when present.
///
/// The response carries the request id this request ran under, and a server
/// error adds one structured `error` line inside the span — that line is what
/// the log pipeline groups and alerts on.
pub(crate) async fn http_request(request: Request, next: Next) -> Response {
    let request_id = resolve_request_id(request.headers());
    if is_probe(request.uri().path()) {
        let mut response = next.run(request).await;
        set_request_id_header(&mut response, &request_id);
        return response;
    }
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map_or_else(|| request.uri().path().to_owned(), |path| path.as_str().to_owned());
    let span = request_span(&request, &request_id, &route);
    let mut response = run_logged(next, request).instrument(span.clone()).await;
    let status = response.status().as_u16();
    span.record("status_code", status);
    span.record("http.response.status_code", status);
    if status >= 500 {
        span.context().span().set_status(Status::error(format!("HTTP {status}")));
    }
    echo_traceparent(&mut response, &span);
    set_request_id_header(&mut response, &request_id);
    response
}

/// The `http.request` span of one non-probe request, parented to the caller's
/// context when it sent one.
fn request_span(request: &Request, request_id: &str, route: &str) -> Span {
    let span = tracing::info_span!(
        parent: None,
        "http.request",
        "otel.kind" = "server",
        "http.request.method" = %request.method(),
        "http.route" = %route,
        "url.path" = %request.uri().path(),
        "http.response.status_code" = tracing::field::Empty,
        method = %request.method(),
        path = %request.uri().path(),
        request_id = %request_id,
        release = service_version(),
        status_code = tracing::field::Empty,
        trace_id = tracing::field::Empty,
        span_id = tracing::field::Empty,
    );
    // Ignored: a layer that is not installed has nothing to parent, and the
    // span still describes this request.
    let _ = span.set_parent(extract_parent(request.headers()));
    record_identity(&span);
    span
}

/// Runs the stack inside the request span and writes the one structured error
/// line a failed request carries.
async fn run_logged(next: Next, request: Request) -> Response {
    let response = next.run(request).await;
    log_server_error(response.status());
    response
}

/// Repeats the trace this request runs in, as `traceparent`, once the span has
/// recorded its status.
fn echo_traceparent(response: &mut Response, span: &Span) {
    let Some(traceparent) = traceparent_of(&span.context()) else {
        return;
    };
    match HeaderValue::from_str(&traceparent) {
        Ok(value) => {
            response.headers_mut().insert(HeaderName::from_static(TRACEPARENT_HEADER), value);
        }
        Err(error) => warn!(%error, "otel: traceparent response header dropped"),
    }
}

/// Echoes `request_id` on `response`, error responses included.
fn set_request_id_header(response: &mut Response, request_id: &str) {
    match HeaderValue::from_str(request_id) {
        Ok(value) => {
            response.headers_mut().insert(HeaderName::from_static(REQUEST_ID_HEADER), value);
        }
        Err(error) => warn!(%error, "otel: request id response header dropped"),
    }
}

/// Copies the span's own ids onto the span fields, which is what puts
/// `trace_id` into every log line the request emits.
fn record_identity(span: &Span) {
    let span_context = span.context().span().span_context().clone();
    if span_context.is_valid() {
        span.record("trace_id", tracing::field::display(span_context.trace_id()));
        span.record("span_id", tracing::field::display(span_context.span_id()));
    }
}

struct HeaderExtractor<'a>(&'a HeaderMap);

impl Extractor for HeaderExtractor<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).and_then(|value| value.to_str().ok())
    }

    fn keys(&self) -> Vec<&str> {
        self.0.keys().map(HeaderName::as_str).collect()
    }
}

#[derive(Default)]
struct HeaderInjector(HashMap<String, String>);

impl Injector for HeaderInjector {
    fn set(&mut self, key: &str, value: String) {
        self.0.insert(key.to_owned(), value);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DEFAULT_SAMPLE_RATIO, FINGERPRINT_LEN, MAX_REQUEST_ID_LEN, REDACTED, REQUEST_ID_HEADER,
        endpoint_from, environment_from, error_fingerprint, extract_parent, panic_fingerprint,
        panic_location, panic_payload, resolve_request_id, sample_ratio_from, scrub_log_text,
        traceparent_of,
    };
    use axum::http::{HeaderMap, HeaderValue};
    use opentelemetry::trace::TraceContextExt as _;

    const REMOTE: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

    /// Synthetic secret that must never survive scrubbing.
    const CANARY: &str = "urm-leak-canary-7f3a";

    fn headers(traceparent: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("traceparent", HeaderValue::from_str(traceparent).unwrap());
        headers
    }

    /// The exporters reach HTTPS through `reqwest::blocking` — the client the
    /// `opentelemetry-otlp` `reqwest-blocking-client` feature builds. A real
    /// handshake against the loopback fixture proves that transport can work at
    /// all: the TLS-less build this crate shipped could not send to the HTTPS
    /// endpoint the compose file defaults to.
    #[test]
    fn the_otlp_blocking_client_completes_a_tls_handshake() {
        let mut fixture = crate::tls_fixture::HttpsFixture::start();
        let client = reqwest::blocking::Client::builder()
            .add_root_certificate(reqwest::Certificate::from_der(&fixture.ca).unwrap())
            .https_only(true)
            .no_proxy()
            .build()
            .unwrap();
        let response = client
            .post(format!("https://127.0.0.1:{}/v1/traces", fixture.addr.port()))
            .header("content-type", "application/x-protobuf")
            .body(vec![0u8])
            .send()
            .unwrap();
        assert_eq!(response.status(), 200);

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the fixture result runtime builds");
        let captured = runtime.block_on(fixture.next_request());
        assert_eq!(captured.request_line, "POST /v1/traces HTTP/1.1");
        assert_eq!(captured.header("content-type"), Some("application/x-protobuf"));
    }

    #[test]
    fn adopting_a_traceparent_keeps_its_trace_id_and_marks_it_remote() {
        let adopted = extract_parent(&headers(REMOTE));
        let span_context = adopted.span().span_context().clone();

        assert_eq!(span_context.trace_id().to_string(), "4bf92f3577b34da6a3ce929d0e0e4736");
        assert_eq!(span_context.span_id().to_string(), "00f067aa0ba902b7");
        assert!(span_context.is_sampled());
        assert!(span_context.is_remote());
        assert_eq!(traceparent_of(&adopted).as_deref(), Some(REMOTE));
    }

    #[test]
    fn tracestate_travels_with_the_adopted_context() {
        let mut incoming = headers(REMOTE);
        incoming.insert("tracestate", HeaderValue::from_static("vendor=value"));
        let adopted = extract_parent(&incoming);

        assert_eq!(adopted.span().span_context().trace_state().header(), "vendor=value");
    }

    #[test]
    fn malformed_or_absent_traceparent_adopts_nothing() {
        assert_eq!(traceparent_of(&extract_parent(&HeaderMap::new())), None);
        assert_eq!(traceparent_of(&extract_parent(&headers("not-a-traceparent"))), None);
        // All-zero ids are invalid even in an otherwise well-formed header.
        assert_eq!(
            traceparent_of(&extract_parent(&headers(
                "00-00000000000000000000000000000000-0000000000000000-01"
            ))),
            None
        );
    }

    #[test]
    fn the_signal_specific_endpoint_is_taken_verbatim_and_the_generic_one_gets_the_path() {
        assert_eq!(
            endpoint_from(Some("http://collector:4318/custom"), Some("http://other:4318")),
            Some("http://collector:4318/custom".to_owned())
        );
        assert_eq!(
            endpoint_from(None, Some("http://collector:4318/")),
            Some("http://collector:4318/v1/traces".to_owned())
        );
        assert_eq!(endpoint_from(Some("  "), None), None);
        assert_eq!(endpoint_from(None, Some("")), None);
        assert_eq!(endpoint_from(None, None), None);
    }

    #[test]
    fn a_ratio_outside_zero_to_one_falls_back_to_the_default() {
        assert!((sample_ratio_from(Some("0.5")) - 0.5).abs() < f64::EPSILON);
        assert!((sample_ratio_from(Some("0")) - 0.0).abs() < f64::EPSILON);
        assert!((sample_ratio_from(Some("1")) - 1.0).abs() < f64::EPSILON);
        for invalid in [Some("1.5"), Some("-0.1"), Some("half"), Some(""), None] {
            assert!(
                (sample_ratio_from(invalid) - DEFAULT_SAMPLE_RATIO).abs() < f64::EPSILON,
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn the_environment_falls_back_to_unknown_when_blank() {
        assert_eq!(environment_from(Some("staging")), "staging");
        assert_eq!(environment_from(Some(" ")), "unknown");
        assert_eq!(environment_from(None), "unknown");
    }

    fn request_id_from(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(REQUEST_ID_HEADER, HeaderValue::from_str(value).unwrap());
        headers
    }

    #[test]
    fn a_valid_request_id_is_kept_and_any_other_value_is_regenerated() {
        let inbound = "urn:urm:req_1.2-3";
        assert_eq!(resolve_request_id(&request_id_from(inbound)), inbound);
        // The bound is inclusive: a 128-character id is still a request id.
        let longest = "a".repeat(MAX_REQUEST_ID_LEN);
        assert_eq!(resolve_request_id(&request_id_from(&longest)), longest);

        let too_long = "a".repeat(MAX_REQUEST_ID_LEN + 1);
        for invalid in ["", "with space", "quote\"d", "slash/es", too_long.as_str()] {
            let generated = resolve_request_id(&request_id_from(invalid));
            assert_ne!(generated, invalid);
            assert!(uuid::Uuid::parse_str(&generated).is_ok(), "{invalid:?}");
        }
        assert!(uuid::Uuid::parse_str(&resolve_request_id(&HeaderMap::new())).is_ok());
    }

    #[test]
    fn one_failure_class_at_one_site_keeps_one_fingerprint() {
        let message = "http request failed with a bad gateway";

        let first = error_fingerprint("http.status", "urm-api", message);

        assert_eq!(first, error_fingerprint("http.status", "urm-api", message));
        assert_eq!(first.len(), FINGERPRINT_LEN);
        assert_ne!(first, error_fingerprint("http.status", "urm-api", "http request failed"));
        assert_ne!(first, error_fingerprint("panic", "urm-api", message));
        assert_ne!(first, error_fingerprint("http.status", "urm-worker", message));
    }

    #[test]
    fn ids_and_numbers_inside_the_message_do_not_change_the_fingerprint() {
        let with_id = error_fingerprint(
            "http.status",
            "urm-api",
            "grant 7f3a9b2c-1d4e-4f60-8a1b-2c3d4e5f6a7b failed after 42 tries",
        );
        let with_other_id = error_fingerprint(
            "http.status",
            "urm-api",
            "grant 0c0ffee0-1234-5678-9abc-def012345678 failed after 7 tries",
        );

        assert_eq!(with_id, with_other_id);
    }

    #[test]
    fn scrubbing_masks_credentials_and_keeps_the_rest_readable() {
        let text = format!(
            "login rejected password={CANARY} Authorization=Bearer {CANARY}-bearer \
             secret://{CANARY}-ref eyJhbGciOiJIUzI1NiJ9.{CANARY}-jwt.sig scheme=https"
        );

        let scrubbed = scrub_log_text(&text);

        assert!(!scrubbed.contains(CANARY), "{scrubbed}");
        assert!(scrubbed.contains("login rejected"), "{scrubbed}");
        assert!(scrubbed.contains("scheme=https"), "{scrubbed}");
        assert!(scrubbed.contains(REDACTED), "{scrubbed}");
    }

    #[test]
    fn a_panic_at_a_fixed_site_reports_the_same_fingerprint_twice() {
        let first = fingerprint_of_one_real_panic("grant 7f3a9b2c missing");
        let second = fingerprint_of_one_real_panic("grant 0c0ffee0 missing");
        let other = fingerprint_of_one_real_panic("grant 7f3a9b2c ambiguous");

        assert_eq!(first, second);
        assert_ne!(first, other);
        assert_eq!(first.len(), FINGERPRINT_LEN);
    }

    /// Panics for real once and fingerprints it exactly as the hook does. The
    /// temporary hook only records, and the previous hook is restored either
    /// way, so the test leaves no global state behind.
    fn fingerprint_of_one_real_panic(message: &str) -> String {
        static RECORDED: std::sync::Mutex<Option<(String, String)>> = std::sync::Mutex::new(None);
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(|info| {
            if let Ok(mut recorded) = RECORDED.lock() {
                *recorded = Some((panic_location(info), panic_payload(info)));
            }
        }));
        let panicked = std::panic::catch_unwind(|| panic_at_fixed_site(message));
        std::panic::set_hook(previous);

        assert!(panicked.is_err(), "the fixed site panics");
        let recorded = RECORDED
            .lock()
            .expect("the test's own hook lock is not poisoned")
            .take()
            .expect("the hook recorded the real panic");
        panic_fingerprint(&recorded.0, &recorded.1)
    }

    /// The one panic site: its location, not the ids in the message, is part of
    /// the fingerprint.
    fn panic_at_fixed_site(message: &str) {
        panic!("{message}");
    }
}

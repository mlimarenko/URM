//! Browser RUM configuration and ingestion: an unauthenticated,
//! operator-controlled batch of product telemetry events.
//!
//! The endpoint is deliberately plain: it writes the product event taxonomy
//! into ordinary `tracing` records (`VictoriaLogs` owns retention) and one
//! `browser.rum` span per event (Tempo owns 168h). It never persists a body,
//! never reads the session, and never records peer IP, cookies or headers.
//! `URM_TELEMETRY_ENABLED` defaults to `true`; setting it to `false` turns off
//! both the config flag and ingestion. `total <= 16 KiB` is enforced before any
//! event is inspected; the rate limit is keyed on the real TCP peer, exactly
//! like the login limiter.

use std::{net::IpAddr, num::NonZeroU32, sync::Arc};

use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, State, rejection::JsonRejection},
    http::{Request, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use governor::{DefaultKeyedRateLimiter, Quota};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{AppState, auth::rate_limit};

/// Environment variable controlling browser telemetry collection (default `true`).
pub(crate) const TELEMETRY_ENABLED_ENV: &str = "URM_TELEMETRY_ENABLED";

/// Public bootstrap payload returned by `GET /api/telemetry/config`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct TelemetryConfig {
    pub(crate) enabled: bool,
}

pub(crate) fn telemetry_enabled_from_value(raw: Option<&str>) -> bool {
    let Some(value) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return true;
    };
    !matches!(value.to_ascii_lowercase().as_str(), "false" | "0" | "no" | "off")
}

pub(crate) fn telemetry_enabled() -> bool {
    telemetry_enabled_from_value(std::env::var(TELEMETRY_ENABLED_ENV).ok().as_deref())
}

/// Maximum batch body accepted by the route.
pub(crate) const MAX_BODY_BYTES: usize = 16 * 1024;
/// Maximum number of events in one batch.
pub(crate) const MAX_EVENTS: usize = 20;

/// The product event taxonomy. Names are the wire contract; adding one is a
/// product change, not a client detail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RumEventName {
    WebVital,
    JsError,
    ApiFailure,
    Navigation,
    ProcessRunStarted,
}

impl RumEventName {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::WebVital => "web_vital",
            Self::JsError => "js_error",
            Self::ApiFailure => "api_failure",
            Self::Navigation => "navigation",
            Self::ProcessRunStarted => "process_run_started",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RumMetric {
    Lcp,
    Cls,
    Inp,
    Fcp,
    Ttfb,
}

impl RumMetric {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Lcp => "lcp",
            Self::Cls => "cls",
            Self::Inp => "inp",
            Self::Fcp => "fcp",
            Self::Ttfb => "ttfb",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RumRating {
    Good,
    NeedsImprovement,
    Poor,
}

impl RumRating {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Good => "good",
            Self::NeedsImprovement => "needs_improvement",
            Self::Poor => "poor",
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RumBatch {
    /// Frontend release identity (`VITE_URM_RELEASE`); `dev` for local builds.
    release: String,
    /// Random per-tab session id, 16 lowercase hex characters.
    session: String,
    /// 1..=20 events; the whole batch stays below [`MAX_BODY_BYTES`].
    events: Vec<RumEvent>,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RumEvent {
    name: RumEventName,
    /// Router template (`/people/$id`) or `/api/<resource>` for API failures.
    route: Option<String>,
    metric: Option<RumMetric>,
    value: Option<f64>,
    rating: Option<RumRating>,
    /// HTTP status; `0` denotes a network failure with no response.
    status: Option<u16>,
    code: Option<String>,
    /// Error class name only, never a message or stack.
    error: Option<String>,
    /// Eight lowercase hex characters, synchronous FNV-1a of the class/site.
    fingerprint: Option<String>,
    /// Resource basename only, never a URL or path.
    source: Option<String>,
    line: Option<u32>,
    column: Option<u32>,
    /// W3C trace id of the API request this failure belongs to.
    trace_id: Option<String>,
    /// Client clock, epoch milliseconds.
    occurred_at: Option<i64>,
}

/// Public telemetry routes: `GET /api/telemetry/config` reports the operator
/// switch, and `POST /api/telemetry/rum` accepts 202 for a valid batch, 404 when
/// disabled, 400 for invalid input, and 429 from the peer limiter.
pub(crate) fn router() -> Router<AppState> {
    let limiter = RumRateLimiter::new();
    let ingest = Router::new()
        .route("/api/telemetry/rum", post(ingest_rum).layer(DefaultBodyLimit::max(MAX_BODY_BYTES)))
        .layer(middleware::from_fn_with_state(limiter, enforce));
    Router::new().route("/api/telemetry/config", get(telemetry_config)).merge(ingest)
}

#[utoipa::path(
    get,
    path = "/api/telemetry/config",
    tag = "telemetry",
    responses(
        (status = 200, description = "Browser telemetry configuration", body = TelemetryConfig),
    )
)]
pub(crate) async fn telemetry_config() -> Json<TelemetryConfig> {
    Json(TelemetryConfig { enabled: telemetry_enabled() })
}

#[utoipa::path(
    post,
    path = "/api/telemetry/rum",
    tag = "telemetry",
    request_body = RumBatch,
    responses(
        (status = 202, description = "Batch accepted"),
        (status = 400, description = "Invalid batch", body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, description = "Telemetry disabled"),
        (status = 429, description = "Peer rate limit exceeded", body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn ingest_rum(body: Result<Json<RumBatch>, JsonRejection>) -> StatusCode {
    handle_ingest_rum(telemetry_enabled(), body)
}

fn handle_ingest_rum(enabled: bool, body: Result<Json<RumBatch>, JsonRejection>) -> StatusCode {
    if !enabled {
        return StatusCode::NOT_FOUND;
    }
    let Ok(Json(batch)) = body else {
        return StatusCode::BAD_REQUEST;
    };
    if validate(&batch).is_err() {
        return StatusCode::BAD_REQUEST;
    }
    record(&batch);
    StatusCode::ACCEPTED
}

/// Pure validation so every boundary is unit-tested without a database.
///
/// `Err` reason is only for tests: the handler never returns it to the client.
pub(crate) fn validate(batch: &RumBatch) -> Result<(), &'static str> {
    if !bounded_token(&batch.release, 64, |ch| {
        ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '+' | '-')
    }) {
        return Err("release");
    }
    if batch.session.len() != 16 || !batch.session.bytes().all(is_lower_hex) {
        return Err("session");
    }
    if batch.events.is_empty() || batch.events.len() > MAX_EVENTS {
        return Err("events");
    }
    for event in &batch.events {
        validate_event(event)?;
    }
    Ok(())
}

fn validate_event(event: &RumEvent) -> Result<(), &'static str> {
    if let Some(route) = event.route.as_deref()
        && !valid_route(route)
    {
        return Err("route");
    }
    if let Some(value) = event.value
        && (!value.is_finite() || !(0.0..=600_000.0).contains(&value))
    {
        return Err("value");
    }
    if let Some(code) = event.code.as_deref()
        && !bounded_token(code, 64, |ch| {
            ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | ':' | '-')
        })
    {
        return Err("code");
    }
    if let Some(error) = event.error.as_deref()
        && !bounded_token(error, 128, |ch| {
            ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '$' | '+' | '-')
        })
    {
        return Err("error");
    }
    if let Some(fingerprint) = event.fingerprint.as_deref()
        && (fingerprint.len() != 8 || !fingerprint.bytes().all(is_lower_hex))
    {
        return Err("fingerprint");
    }
    if let Some(source) = event.source.as_deref()
        && !bounded_token(source, 128, |ch| {
            ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-')
        })
    {
        return Err("source");
    }
    if let Some(trace_id) = event.trace_id.as_deref()
        && (trace_id.len() != 32 || !trace_id.bytes().all(is_lower_hex))
    {
        return Err("trace_id");
    }
    if event.occurred_at.is_some_and(|at| at < 0) {
        return Err("occurred_at");
    }
    match event.name {
        RumEventName::WebVital => {
            if event.metric.is_none() || event.value.is_none() || event.rating.is_none() {
                return Err("web_vital");
            }
        }
        RumEventName::JsError => {
            if event.error.is_none() {
                return Err("js_error");
            }
        }
        RumEventName::ApiFailure => {
            if event.status.is_none() {
                return Err("api_failure");
            }
        }
        RumEventName::Navigation | RumEventName::ProcessRunStarted => {}
    }
    Ok(())
}

fn is_lower_hex(byte: u8) -> bool {
    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
}

/// Non-empty, at most `max` chars, every char accepted by `allowed`.
fn bounded_token(value: &str, max: usize, allowed: impl Fn(char) -> bool) -> bool {
    let mut length = 0;
    for ch in value.chars() {
        if !allowed(ch) {
            return false;
        }
        length += 1;
    }
    (1..=max).contains(&length)
}

/// A UI router template or an API resource prefix. Segments may contain `$`
/// (`TanStack` route params) and `*` (normalised API tail), never query strings,
/// fragments, percent escapes, whitespace or `..`.
fn valid_route(route: &str) -> bool {
    if route == "/" {
        return true;
    }
    if !route.starts_with('/') || route.len() > 200 || route.contains("//") {
        return false;
    }
    route.split('/').skip(1).all(|segment| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && segment.chars().count() <= 64
            && segment
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-' | '$' | '*'))
    })
}

fn text(value: Option<&str>) -> &str {
    value.unwrap_or("")
}

/// One flat `rum event` log record and one `browser.rum` span per event.
/// Missing values stay empty strings: a missing duration is not `0`.
fn record(batch: &RumBatch) {
    for event in &batch.events {
        let metric = event.metric.map_or("", RumMetric::as_str);
        let rating = event.rating.map_or("", RumRating::as_str);
        let value = event.value.as_ref().map_or_default(ToString::to_string);
        let status = event.status.as_ref().map_or_default(ToString::to_string);
        let line = event.line.as_ref().map_or_default(ToString::to_string);
        let column = event.column.as_ref().map_or_default(ToString::to_string);
        let occurred_at = event.occurred_at.as_ref().map_or_default(ToString::to_string);
        let span = tracing::info_span!(
            "browser.rum",
            event = %event.name.as_str(),
            rum_release = %batch.release,
            rum_session = %batch.session,
            rum_route = %text(event.route.as_deref()),
            rum_metric = %metric,
            rum_value = %value,
            rum_rating = %rating,
            rum_status = %status,
            rum_code = %text(event.code.as_deref()),
            rum_error = %text(event.error.as_deref()),
            rum_fingerprint = %text(event.fingerprint.as_deref()),
            rum_source = %text(event.source.as_deref()),
            rum_line = %line,
            rum_column = %column,
            rum_trace_id = %text(event.trace_id.as_deref()),
            rum_occurred_at = %occurred_at,
        );
        let _entered = span.enter();
        tracing::info!(
            event = %event.name.as_str(),
            rum_release = %batch.release,
            rum_session = %batch.session,
            rum_route = %text(event.route.as_deref()),
            rum_metric = %metric,
            rum_value = %value,
            rum_rating = %rating,
            rum_status = %status,
            rum_code = %text(event.code.as_deref()),
            rum_error = %text(event.error.as_deref()),
            rum_fingerprint = %text(event.fingerprint.as_deref()),
            rum_source = %text(event.source.as_deref()),
            rum_line = %line,
            rum_column = %column,
            rum_trace_id = %text(event.trace_id.as_deref()),
            rum_occurred_at = %occurred_at,
            "rum event"
        );
    }
}

fn rum_quota() -> Quota {
    Quota::per_minute(NonZeroU32::new(120).expect("120 is nonzero"))
        .allow_burst(NonZeroU32::new(40).expect("40 is nonzero"))
}

#[derive(Clone)]
struct RumRateLimiter(Arc<DefaultKeyedRateLimiter<IpAddr>>);

impl RumRateLimiter {
    fn new() -> Self {
        Self(Arc::new(DefaultKeyedRateLimiter::keyed(rum_quota())))
    }
}

/// Same peer-key and response shape as the login limiter; the key is the real
/// TCP peer, never `X-Forwarded-For`.
async fn enforce(
    State(limiter): State<RumRateLimiter>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let key = rate_limit::peer_ip(&request);
    match limiter.0.check_key(&key) {
        Ok(()) => next.run(request).await,
        Err(_not_until) => (StatusCode::TOO_MANY_REQUESTS, "rum rate limit").into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Json, RumBatch, RumEventName, StatusCode, TelemetryConfig, handle_ingest_rum,
        telemetry_enabled_from_value, validate,
    };

    fn batch(events: &str) -> String {
        format!(r#"{{"release":"dev","session":"0123456789abcdef","events":[{events}]}}"#)
    }

    fn parse(body: &str) -> Result<RumBatch, serde_json::Error> {
        serde_json::from_str(body)
    }

    fn valid_event() -> &'static str {
        r#"{"name":"navigation","route":"/people/$id"}"#
    }

    #[test]
    fn accepts_a_valid_batch() {
        assert!(validate(&parse(&batch(valid_event())).expect("parses")).is_ok());
    }

    #[test]
    fn accepts_root_navigation_and_web_vitals_in_the_same_batch() {
        let events = r#"{"name":"navigation","route":"/"},{"name":"web_vital","route":"/","metric":"lcp","value":123.0,"rating":"good"}"#;
        assert!(validate(&parse(&batch(events)).expect("parses")).is_ok());
    }

    #[test]
    fn rejects_unknown_fields_at_every_level() {
        assert!(
            parse(&format!(
                r#"{{"release":"dev","session":"0123456789abcdef","events":[{}],"extra":1}}"#,
                valid_event()
            ))
            .is_err()
        );
        assert!(parse(&batch(r#"{"name":"navigation","extra":1}"#)).is_err());
        assert!(parse(&batch(r#"{"name":"navigation","occurredAt":1}"#)).is_err());
    }

    #[test]
    fn rejects_unknown_event_name() {
        assert!(parse(&batch(r#"{"name":"page_view"}"#)).is_err());
    }

    #[test]
    fn requires_the_documented_field_combinations() {
        for invalid in [
            r#"{"name":"web_vital","metric":"lcp","rating":"good"}"#,
            r#"{"name":"web_vital","metric":"lcp","value":1.0}"#,
            r#"{"name":"web_vital","value":1.0,"rating":"good"}"#,
            r#"{"name":"js_error"}"#,
            r#"{"name":"api_failure","route":"/api/people/*"}"#,
        ] {
            assert!(validate(&parse(&batch(invalid)).expect("parses")).is_err(), "{invalid}");
        }
        for valid in [
            r#"{"name":"web_vital","metric":"cls","value":0.05,"rating":"good"}"#,
            r#"{"name":"js_error","error":"TypeError","source":"index-abc.js","line":1,"column":2,"fingerprint":"deadbeef"}"#,
            r#"{"name":"api_failure","route":"/api/people/*","status":0}"#,
            r#"{"name":"process_run_started"}"#,
        ] {
            assert!(validate(&parse(&batch(valid)).expect("parses")).is_ok(), "{valid}");
        }
    }

    #[test]
    fn bounds_status_value_and_time() {
        // u16 overflows and negative numbers are serde errors, not 0.
        assert!(parse(&batch(r#"{"name":"api_failure","status":65536}"#)).is_err());
        assert!(parse(&batch(r#"{"name":"api_failure","status":-1}"#)).is_err());
        assert!(
            validate(
                &parse(&batch(
                    r#"{"name":"web_vital","metric":"lcp","value":-1.0,"rating":"good"}"#
                ))
                .expect("parses")
            )
            .is_err()
        );
        assert!(
            validate(&parse(&batch(r#"{"name":"navigation","occurred_at":-1}"#)).expect("parses"))
                .is_err()
        );
        assert!(
            validate(
                &parse(&batch(
                    r#"{"name":"web_vital","metric":"lcp","value":600001.0,"rating":"poor"}"#
                ))
                .expect("parses")
            )
            .is_err()
        );
        assert!(
            validate(
                &parse(&batch(
                    r#"{"name":"web_vital","metric":"lcp","value":0.0,"rating":"good"}"#
                ))
                .expect("parses")
            )
            .is_ok()
        );
    }

    #[test]
    fn bounds_identifiers_and_charsets() {
        for invalid in [
            r#"{"name":"api_failure","status":500,"trace_id":"ABCDEF0123456789ABCDEF0123456789"}"#,
            r#"{"name":"api_failure","status":500,"trace_id":"abc"}"#,
            r#"{"name":"js_error","error":"Type Error"}"#,
            r#"{"name":"js_error","error":"TypeError","source":"https://example.test/app.js"}"#,
            r#"{"name":"js_error","error":"TypeError","fingerprint":"NOTHEX00"}"#,
            r#"{"name":"navigation","route":"/people/123?tab=access"}"#,
            r#"{"name":"api_failure","status":500,"code":"a b"}"#,
        ] {
            assert!(validate(&parse(&batch(invalid)).expect("parses")).is_err(), "{invalid}");
        }
        assert!(validate(&parse(&batch(valid_event())).expect("parses")).is_ok());
    }

    #[test]
    fn bounds_release_and_session() {
        for body in [
            r#"{"release":"","session":"0123456789abcdef","events":[{"name":"navigation"}]}"#,
            r#"{"release":"dev build","session":"0123456789abcdef","events":[{"name":"navigation"}]}"#,
            r#"{"release":"dev","session":"0123456789abcde","events":[{"name":"navigation"}]}"#,
            r#"{"release":"dev","session":"0123456789ABCDEf","events":[{"name":"navigation"}]}"#,
        ] {
            assert!(validate(&parse(body).expect("parses")).is_err(), "{body}");
        }
    }

    #[test]
    fn rejects_empty_and_oversized_event_lists() {
        assert!(validate(&parse(&batch("")).expect("parses")).is_err());
        let events = std::iter::repeat_n(valid_event(), 20).collect::<Vec<_>>().join(",");
        assert!(validate(&parse(&batch(&events)).expect("parses")).is_ok());
        let events = std::iter::repeat_n(valid_event(), 21).collect::<Vec<_>>().join(",");
        assert!(validate(&parse(&batch(&events)).expect("parses")).is_err());
    }

    #[test]
    fn event_names_have_the_documented_wire_values() {
        assert_eq!(RumEventName::ProcessRunStarted.as_str(), "process_run_started");
        assert_eq!(RumEventName::JsError.as_str(), "js_error");
    }

    #[test]
    fn telemetry_enabled_defaults_true_and_honors_false_values() {
        for raw in [None, Some(""), Some("  "), Some("true"), Some("1"), Some("yes")] {
            assert!(telemetry_enabled_from_value(raw), "{raw:?}");
        }
        for raw in
            [Some("false"), Some("FALSE"), Some("0"), Some("no"), Some("off"), Some(" false ")]
        {
            assert!(!telemetry_enabled_from_value(raw), "{raw:?}");
        }
        assert_eq!(
            serde_json::to_string(&TelemetryConfig { enabled: true }).expect("serialize"),
            r#"{"enabled":true}"#
        );
        let batch = parse(&batch(valid_event())).expect("parses");
        assert_eq!(handle_ingest_rum(false, Ok(Json(batch))), StatusCode::NOT_FOUND);
    }
}

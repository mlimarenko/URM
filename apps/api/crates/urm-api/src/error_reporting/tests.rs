use std::{
    io,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    body::{Bytes, to_bytes},
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode},
    response::IntoResponse as _,
    routing::post,
};
use opentelemetry::trace::TracerProvider as _;
use opentelemetry_sdk::trace::SdkTracerProvider;
use serde_json::{Value, json};
use tokio::{
    net::TcpListener,
    sync::{Semaphore, mpsc},
    time::timeout,
};
use tracing::{Instrument as _, instrument::WithSubscriber as _};
use tracing_opentelemetry::OpenTelemetrySpanExt as _;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

use super::{ErrorReporting, Route, pilot_dsn};
use crate::{metrics, runs::read_run_detail, telemetry};

const REVISION: &str = "83a8e681ddf57d160b8015aaba5e5d802072f6e3";
const TRACE_ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const RUN_ID: &str = "00000000-0000-0000-0000-000000000001";
const WAIT: Duration = Duration::from_secs(5);

#[test]
fn private_dsn_requires_a_service_name_and_an_exact_build_revision() {
    let dsn = "http://test-ingest@receiver.monitoring.svc:8000/1";
    assert_eq!(pilot_dsn(dsn, REVISION).map(|ingest| ingest.route), Some(Route::Private));
    assert!(pilot_dsn(dsn, "unknown").is_none());
    assert!(pilot_dsn(dsn, "83a8e681ddf57d160b8015aaba5e5d802072f6e").is_none());
    assert!(pilot_dsn(dsn, "83a8e681ddf57d160b8015aaba5e5d802072f6eZ").is_none());
    for unsafe_dsn in [
        "",
        "https://test-ingest@receiver.monitoring.svc:8000/1",
        "http://test-ingest@receiver.monitoring.svc.cluster.local:8000/1",
        "http://test-ingest@receiver.monitoring.svc.example.com:8000/1",
        "http://test-ingest@Receiver.monitoring.svc:8000/1",
        "http://test-ingest@receiver.invalid/1",
        "http://test-ingest@127.0.0.1:8000/1",
        "http://test-ingest@localhost:8000/1",
        "http://test-ingest@receiver.monitoring.svc:8000/1?token=value",
        "http://test-ingest:secret@receiver.monitoring.svc:8000/1",
        "http://test-ingest@receiver.monitoring.svc:8000/prefix/1",
        "http://test-ingest@receiver.monitoring.svc:8000/prefix/../1",
        "http://test-ingest@receiver.monitoring.svc:8000/./1",
        "http://test-ingest@receiver.monitoring.svc:8000/1#fragment",
        "http://test-ingest@receiver.monitoring.svc:0/1",
    ] {
        assert!(pilot_dsn(unsafe_dsn, REVISION).is_none(), "{unsafe_dsn}");
    }
}

#[test]
fn public_tls_dsn_is_limited_to_the_canonical_glitchtip_host() {
    // A synthetic public key keeps the shipped client key out of source and tests.
    let dsn = "https://test-ingest@glitchtip.piping.space/1";
    let ingest = pilot_dsn(dsn, REVISION).expect("the client GlitchTip DSN stays enabled");
    assert_eq!(ingest.route, Route::Public);
    assert_eq!(ingest.dsn.host(), "glitchtip.piping.space");
    assert_eq!(
        ingest.dsn.envelope_api_url().as_str(),
        "https://glitchtip.piping.space/api/1/envelope/"
    );
    assert!(pilot_dsn(dsn, "unknown").is_none());

    for unsafe_dsn in [
        "",
        // Downgrade and non-default/non-TLS ports.
        "http://test-ingest@glitchtip.piping.space/1",
        "https://test-ingest@glitchtip.piping.space:8443/1",
        "https://test-ingest@glitchtip.piping.space:80/1",
        // Lookalike hosts, subdomains and a trailing-dot name.
        "https://test-ingest@glitchtip.piping.space./1",
        "https://test-ingest@glitchtip.piping.space.evil.example/1",
        "https://test-ingest@evil.glitchtip.piping.space/1",
        "https://test-ingest@GLITCHTIP.PIPING.SPACE/1",
        "https://test-ingest@127.0.0.1/1",
        // Harmful userinfo: a password or a second authority before the host.
        "https://test-ingest:secret@glitchtip.piping.space/1",
        "https://test-ingest@glitchtip.piping.space@evil.example/1",
        // Query, fragment, path prefix and a non-numeric project.
        "https://test-ingest@glitchtip.piping.space/1?token=value",
        "https://test-ingest@glitchtip.piping.space/1#fragment",
        "https://test-ingest@glitchtip.piping.space/prefix/1",
        "https://test-ingest@glitchtip.piping.space/../1",
        "https://test-ingest@glitchtip.piping.space/./1",
        "https://test-ingest@glitchtip.piping.space/not-a-project",
        "https://test-ingest@/1",
        "https://@glitchtip.piping.space/1",
    ] {
        assert!(pilot_dsn(unsafe_dsn, REVISION).is_none(), "{unsafe_dsn}");
    }
}

#[tokio::test]
async fn a_valid_client_dsn_keeps_reporting_enabled_and_a_lookalike_is_rejected() {
    let enabled = ErrorReporting::from_raw(
        Some("https://test-ingest@glitchtip.piping.space/1"),
        REVISION,
        metrics::error_reporting(),
    );
    assert!(enabled.is_some(), "the shipped client configuration must not disable reporting");
    assert!(
        ErrorReporting::from_raw(
            Some("https://test-ingest@glitchtip.piping.space.evil.example/1"),
            REVISION,
            metrics::error_reporting(),
        )
        .is_none(),
        "a lookalike origin is rejected"
    );
}

/// The public route the compose file ships must actually deliver: a real TLS
/// handshake against a local receiver whose chain and hostname are checked by
/// rustls, and the fixed envelope arriving over it.
#[tokio::test]
async fn the_public_tls_route_delivers_the_fixed_envelope_through_a_real_handshake() {
    let mut fixture = crate::tls_fixture::HttpsFixture::start();
    let client =
        super::client_builder(Arc::new(crate::tls_fixture::FixtureResolver { addr: fixture.addr }))
            .add_root_certificate(reqwest::Certificate::from_der(&fixture.ca).unwrap())
            .build()
            .unwrap();
    let ingest = pilot_dsn("https://test-ingest@glitchtip.piping.space/1", REVISION)
        .expect("the shipped client DSN stays enabled");
    assert_eq!(ingest.route, Route::Public);
    let reporting = ErrorReporting::new(
        REVISION,
        ingest.environment(),
        &ingest.dsn,
        client,
        metrics::error_reporting(),
    )
    .unwrap();

    reporting.run_read_failed(41, 7);
    let captured = fixture.next_request().await;
    assert_eq!(captured.request_line, "POST /api/1/envelope/ HTTP/1.1");
    assert_eq!(captured.header("content-type"), Some("application/x-sentry-envelope"));
    assert!(
        captured.header("x-sentry-auth").is_some_and(|value| value.contains("test-ingest")),
        "the public key travels in the Sentry auth header, never in the log"
    );
    assert!(captured.body.len() < 4096, "the envelope stays a bounded fixed payload");

    // The receiver parses the canonical envelope the existing helper defines:
    // one item, one fixed event, no added fields.
    let event = wire_event(&Bytes::from(captured.body));
    assert_eq!(
        event,
        json!({
            "platform": "rust",
            "environment": telemetry::environment(),
            "release": REVISION,
            "tags": {"service": "urm-api"},
            "exception": {"values": [{
                "type": "UrmRunReadDatabaseError",
                "value": "Run detail database read failed",
                "stacktrace": {"frames": [{
                    "filename": "crates/urm-api/src/runs.rs", "lineno": 41, "colno": 7,
                }]},
            }]},
        })
    );

    // Over the six-second quota nothing else leaves: the queue stays bounded.
    reporting.run_read_failed(1, 1);
    assert!(fixture.no_request().await, "no over-quota event is delivered");
}

/// Trust alone is not enough: a certificate for another hostname must fail the
/// handshake even when its chain is signed by the configured root.
#[tokio::test]
async fn the_public_tls_route_rejects_a_certificate_for_another_host() {
    let mut fixture = crate::tls_fixture::HttpsFixture::start_for("wrong.example");
    let client =
        super::client_builder(Arc::new(crate::tls_fixture::FixtureResolver { addr: fixture.addr }))
            .add_root_certificate(reqwest::Certificate::from_der(&fixture.ca).unwrap())
            .build()
            .unwrap();
    let ingest = pilot_dsn("https://test-ingest@glitchtip.piping.space/1", REVISION)
        .expect("the shipped client DSN stays enabled");
    let reporting = ErrorReporting::new(
        REVISION,
        ingest.environment(),
        &ingest.dsn,
        client,
        metrics::error_reporting(),
    )
    .unwrap();

    reporting.run_read_failed(1, 1);
    fixture.next_rejected_handshake().await;
    assert!(fixture.queued_request().is_none(), "a hostname mismatch never delivers an envelope");
}

#[test]
fn only_the_private_route_forces_the_dev_environment() {
    let private = pilot_dsn("http://test-ingest@receiver.monitoring.svc:8000/1", REVISION)
        .expect("private route");
    assert_eq!(private.environment(), "dev");
    let public =
        pilot_dsn("https://test-ingest@glitchtip.piping.space/1", REVISION).expect("public route");
    assert_eq!(public.environment(), telemetry::environment());
}

struct Capture(Arc<Mutex<Vec<u8>>>);

impl io::Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn enabled_reporting(dsn: &str, client: reqwest::Client) -> Option<ErrorReporting> {
    ErrorReporting::new(
        REVISION,
        "dev".to_owned(),
        &dsn.parse().unwrap(),
        client,
        metrics::error_reporting(),
    )
}

fn wire_event(body: &Bytes) -> Value {
    let lines =
        body.split(|&byte| byte == b'\n').filter(|line| !line.is_empty()).collect::<Vec<_>>();
    assert_eq!(lines.len(), 3, "exactly one envelope item");
    let mut header: Value = serde_json::from_slice(lines[0]).unwrap();
    let header = header.as_object_mut().unwrap();
    let header_id = header.remove("event_id").unwrap();
    assert!(header.is_empty());
    let item: Value = serde_json::from_slice(lines[1]).unwrap();
    assert_eq!(item["type"], "event");
    let mut event: Value = serde_json::from_slice(lines[2]).unwrap();
    let fields = event.as_object_mut().unwrap();
    let event_id = fields.remove("event_id").unwrap();
    assert_eq!(
        uuid::Uuid::parse_str(header_id.as_str().unwrap()).unwrap(),
        uuid::Uuid::parse_str(event_id.as_str().unwrap()).unwrap()
    );
    assert!(fields.remove("timestamp").unwrap().is_number());
    event
}

#[tokio::test]
async fn pilot_bounds_delivery_and_keeps_the_run_error_response() {
    let logs = Arc::new(Mutex::new(Vec::new()));
    let writer = Arc::clone(&logs);
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || Capture(Arc::clone(&writer)))
        .finish()
        .try_init()
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dsn = format!("http://synthetic-sentry-marker@{}/1", listener.local_addr().unwrap());
    let (seen, mut received) = mpsc::unbounded_channel();
    let unblock = Arc::new(Semaphore::new(0));
    let collector = Router::new()
        .route(
            "/api/1/envelope/",
            post(
                |State((seen, unblock)): State<(mpsc::UnboundedSender<Bytes>, Arc<Semaphore>)>,
                 headers: HeaderMap,
                 body: Bytes| async move {
                    assert!(
                        headers["x-sentry-auth"]
                            .to_str()
                            .unwrap()
                            .contains("synthetic-sentry-marker")
                    );
                    seen.send(body).unwrap();
                    let _permit = unblock.acquire().await.unwrap();
                    StatusCode::SERVICE_UNAVAILABLE
                },
            ),
        )
        .with_state((seen, Arc::clone(&unblock)));
    let server = tokio::spawn(async move { axum::serve(listener, collector).await.unwrap() });
    let resolver = hickory_resolver::TokioResolver::builder_tokio().unwrap().build().unwrap();
    let client = super::client(Arc::new(super::SystemResolver(resolver))).unwrap();
    let enabled = enabled_reporting(&dsn, client).unwrap();
    let pool =
        sqlx::postgres::PgPoolOptions::new().connect_lazy("postgresql://127.0.0.1/unused").unwrap();
    pool.close().await;
    let disabled = read_run_detail(&pool, RUN_ID, None).await.unwrap_err().into_response();
    assert_eq!(disabled.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(to_bytes(disabled.into_body(), 100).await.unwrap(), "internal error");
    let err = read_run_detail(&pool, "private-id", Some(&enabled)).await.unwrap_err();
    assert_eq!(err.into_response().status(), StatusCode::BAD_REQUEST);

    let provider = SdkTracerProvider::builder().build();
    let subscriber = tracing_subscriber::registry()
        .with(tracing_opentelemetry::layer().with_tracer(provider.tracer(telemetry::SERVICE_NAME)));
    let response = async {
        let mut headers = HeaderMap::new();
        headers.insert(
            telemetry::TRACEPARENT_HEADER,
            HeaderValue::from_str(&format!("00-{TRACE_ID}-00f067aa0ba902b7-01")).unwrap(),
        );
        let span = tracing::info_span!("request");
        span.set_parent(telemetry::extract_parent(&headers)).unwrap();
        timeout(
            Duration::from_secs(1),
            read_run_detail(&pool, RUN_ID, Some(&enabled)).instrument(span),
        )
        .await
        .expect("run detail responds while the receiver is stalled")
        .unwrap_err()
        .into_response()
    }
    .with_subscriber(subscriber)
    .await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(to_bytes(response.into_body(), 100).await.unwrap(), "internal error");

    let api = timeout(WAIT, received.recv()).await.unwrap().unwrap();
    let response =
        read_run_detail(&pool, RUN_ID, Some(&enabled)).await.unwrap_err().into_response();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    unblock.add_permits(1);
    assert!(
        timeout(Duration::from_millis(250), received.recv()).await.is_err(),
        "no disabled, invalid or over-quota events leave"
    );
    assert!(!String::from_utf8_lossy(&logs.lock().unwrap()).contains("synthetic-sentry-marker"));
    server.abort();

    let mut api = wire_event(&api);
    let frame = api["exception"]["values"][0]["stacktrace"]["frames"][0].as_object_mut().unwrap();
    assert!(frame.remove("lineno").unwrap().as_u64().unwrap() > 0);
    assert!(frame.remove("colno").unwrap().as_u64().unwrap() > 0);
    assert_eq!(
        api,
        json!({
            "platform": "rust", "environment": "dev", "release": REVISION,
            "tags": {"service": "urm-api", "trace_id": TRACE_ID},
            "exception": {"values": [{
                "type": "UrmRunReadDatabaseError", "value": "Run detail database read failed",
                "stacktrace": {"frames":[{"filename":"crates/urm-api/src/runs.rs"}]},
            }]},
        })
    );
}

//! Integration tests for `GET /api/runs/{id}/events` — the Server-Sent Events
//! stream of run updates behind `rbac::Guard<RunsRead>`.
//!
//! Session fabrication follows `tests/run_detail.rs`'s own technique
//! (`common::authenticated_cookie`). Rows are seeded with a `workflow_type`
//! marker unique to each test — the tables are shared by every test binary
//! running concurrently against one Postgres, and they are never cleaned.
//!
//! The stream body is read frame by frame with `http_body_util::BodyExt::frame`
//! and bounded by `tokio::time::timeout` plus a frame cap: `collect` would wait
//! forever on a stream a bug left open, and a bug must fail the suite, not
//! hang it.

use std::time::Duration;

use axum::{
    Router,
    body::Body,
    http::{
        Request, StatusCode,
        header::{CONTENT_TYPE, COOKIE},
    },
    response::Response,
};
use http_body_util::BodyExt as _;
use sqlx::PgPool;
use time::macros::datetime;
use tower::ServiceExt as _;

mod common;

/// No seeded role (`urm-admin`/`urm-operator`/`urm-readonly`) lacks `runs.read`, so an
/// unseeded role name genuinely lacking every permission is the fixture for
/// "a session without this permission".
const NO_PERMISSIONS_ROLE: &str = "test-role-with-no-permissions";

/// A bug that never closes the stream must fail rather than hang: the timeout
/// catches a missing frame and the cap catches a stream that never ends.
const FRAME_TIMEOUT: Duration = Duration::from_secs(10);
const FRAME_LIMIT: usize = 64;

async fn insert_run(pool: &PgPool, workflow_type: &str) -> String {
    sqlx::query_scalar(
        "insert into run \
         (temporal_workflow_id, temporal_run_id, workflow_type, status, started_at, finished_at) \
         values ('workflow', $1, $2, 'succeeded', $3, $4) \
         returning id::text",
    )
    .bind(common::unique_suffix())
    .bind(workflow_type)
    .bind(datetime!(2026-03-01 10:00:00 UTC))
    .bind(datetime!(2026-03-01 10:00:30 UTC))
    .fetch_one(pool)
    .await
    .expect("inserting a run succeeds")
}

/// One canonical step with recorded attempt metadata. Grouping the variable fields keeps
/// [`insert_step`] below clippy's argument threshold.
struct RunStep<'a> {
    name: &'a str,
    status: &'a str,
    started_at: time::OffsetDateTime,
    finished_at: Option<time::OffsetDateTime>,
    detail: Option<&'a str>,
}

async fn insert_step(pool: &PgPool, run_id: &str, step: RunStep<'_>) {
    sqlx::query(
        "with step as (insert into run_step (run_id,node_id,phase,name) \
         values ($1::uuid,$2,'execution',$2) returning id) \
         insert into run_step_attempt (step_id,attempt,max_attempts,status,started_at,finished_at,detail,open_fingerprint) \
         select id,1,1,$3,$4,$5,$6,'fixture'::bytea from step",
    )
    .bind(run_id)
    .bind(step.name)
    .bind(step.status)
    .bind(step.started_at)
    .bind(step.finished_at)
    .bind(step.detail)
    .execute(pool)
    .await
    .expect("inserting a step succeeds");
}

/// Sends `GET /api/runs/{id}/events` and returns the raw response so the test
/// can read its `content-type` and stream frames — `common::request` buffers
/// the body, which an open stream would never finish.
async fn request_events(router: &Router, path: &str, cookie: Option<&str>) -> Response {
    let mut builder = Request::builder().method("GET").uri(path);
    if let Some(cookie) = cookie {
        builder = builder.header(COOKIE, cookie);
    }
    router
        .clone()
        .oneshot(builder.body(Body::empty()).expect("the request is well formed"))
        .await
        .expect("the router is infallible")
}

/// Reads every frame until the body ends, each read bounded by
/// [`FRAME_TIMEOUT`] and the total bounded by [`FRAME_LIMIT`].
async fn read_frames(response: Response) -> Vec<String> {
    let mut body = response.into_body();
    let mut frames = Vec::new();
    loop {
        let next = tokio::time::timeout(FRAME_TIMEOUT, body.frame())
            .await
            .expect("a frame arrives before the timeout")
            .transpose()
            .expect("the SSE body never errors");
        let Some(frame) = next else {
            break;
        };
        if let Some(data) = frame.data_ref() {
            frames.push(String::from_utf8_lossy(data).into_owned());
        }
        assert!(frames.len() <= FRAME_LIMIT, "the stream must end, not run forever: {frames:?}");
    }
    frames
}

#[tokio::test]
async fn events_without_a_session_is_unauthorized() {
    let (router, _pool) = common::router_and_pool().await;

    let response =
        request_events(&router, "/api/runs/00000000-0000-4000-8000-000000000000/events", None)
            .await;

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn events_without_runs_read_is_forbidden() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;

    let response = request_events(
        &router,
        "/api/runs/00000000-0000-4000-8000-000000000000/events",
        Some(&cookie),
    )
    .await;

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_run_id_that_is_not_a_uuid_is_rejected() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;

    let response = request_events(&router, "/api/runs/not-a-uuid/events", Some(&cookie)).await;

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn an_unknown_run_id_is_not_found() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;

    let response = request_events(
        &router,
        "/api/runs/11111111-1111-4111-8111-111111111111/events",
        Some(&cookie),
    )
    .await;

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_finished_run_streams_its_snapshot_and_ends() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let marker = format!("test.runs.events.{}", common::unique_suffix());
    let run_id = insert_run(&pool, &marker).await;

    insert_step(
        &pool,
        &run_id,
        RunStep {
            name: "urm.load-source",
            status: "succeeded",
            started_at: datetime!(2026-03-01 10:00:00 UTC),
            finished_at: Some(datetime!(2026-03-01 10:00:02 UTC)),
            detail: Some("directory.ldap"),
        },
    )
    .await;
    insert_step(
        &pool,
        &run_id,
        RunStep {
            name: "urm.read-directory",
            status: "succeeded",
            started_at: datetime!(2026-03-01 10:00:10 UTC),
            finished_at: Some(datetime!(2026-03-01 10:00:12 UTC)),
            detail: Some("accounts=2"),
        },
    )
    .await;

    let response =
        request_events(&router, &format!("/api/runs/{run_id}/events"), Some(&cookie)).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(CONTENT_TYPE).and_then(|value| value.to_str().ok()),
        Some("text/event-stream"),
    );

    let frames = read_frames(response).await;
    let body = frames.join("\n---\n");

    let open = frames
        .iter()
        .find(|frame| frame.contains("event: open"))
        .unwrap_or_else(|| panic!("an open frame is sent first: {body}"));
    assert!(open.contains("\"lifetime_seconds\":300"), "the bound is announced: {open}");
    assert!(open.contains("\"poll_seconds\":2"), "the poll interval is announced: {open}");

    assert!(
        frames.iter().any(|frame| frame.contains("event: run") && frame.contains(&marker)),
        "the run snapshot is sent: {body}"
    );
    let step_frames: Vec<&String> =
        frames.iter().filter(|frame| frame.contains("event: step")).collect();
    assert_eq!(step_frames.len(), 2, "one step frame per seeded step: {body}");
    assert!(
        step_frames.iter().all(|frame| frame.contains("\"form_wait_id\":null")),
        "ordinary steps have no form wait: {body}"
    );
    for name in ["urm.load-source", "urm.read-directory"] {
        assert!(
            step_frames.iter().any(|frame| frame.contains(name)),
            "step {name} is streamed: {body}"
        );
    }

    assert!(
        frames
            .iter()
            .any(|frame| frame.contains("event: end") && frame.contains("\"reason\":\"finished\"")),
        "a terminal run ends the stream with reason finished: {body}"
    );
    assert!(
        frames.last().is_some_and(|frame| frame.contains("event: end")),
        "the end frame is the last frame: {body}"
    );
}

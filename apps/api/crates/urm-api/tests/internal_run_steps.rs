//! Integration tests for the canonical URM-121 journal step flow — the real
//! internal routes `POST /internal/runs/{temporal_run_id}/journal/open` and
//! `POST /internal/journal/steps/{step_id}/attempts/{attempt}/close`
//! (`internal::router`), over migrations
//! `0037_run_step_journal_identity.sql`,
//! `0038_journal_attempt_metadata_owner.sql` and
//! `0039_journal_open_fingerprint.sql`.
//!
//! A step is the identity `(run_id, node_id, phase)`; `name` is only a
//! display label, never parsed for a phase suffix. `attempt`, `max_attempts`,
//! `status`, timestamps, `detail`, `inputs` and `outputs` belong to
//! `run_step_attempt`, the single metadata owner — `run_step` keeps only
//! identity; all metadata is owned by its recorded attempts.
//!
//! The routes sit behind the same shared bearer guard as every
//! `/internal/*` route, so the first case proves a caller without it is
//! refused before any database work.

use axum::http::StatusCode;
use serde_json::{Value, json};

mod common;

/// Well over the 32-byte minimum `InternalToken` enforces.
const TOKEN: &str = "internal-steps-test-token-0123456789abcdef";

fn run_body(temporal_run_id: &str, status: &str) -> Value {
    json!({
        "temporal_workflow_id": "workflow-id",
        "temporal_run_id": temporal_run_id,
        "workflow_type": "urm.sync-source",
        "source_id": null,
        "status": status,
        "started_at": "2026-01-01T00:00:00Z",
        "finished_at": null,
        "error": null,
    })
}

/// One journal-open body: the canonical identity plus an attempt's metadata.
fn opening(
    node_id: &str,
    phase: &str,
    name: &str,
    attempt: i32,
    max_attempts: i32,
    started_at: &str,
) -> Value {
    json!({
        "node_id": node_id,
        "phase": phase,
        "name": name,
        "attempt": attempt,
        "max_attempts": max_attempts,
        "started_at": started_at,
        "detail": null,
        "inputs": null,
    })
}

async fn create_run(
    router: &axum::Router,
    pool: &sqlx::PgPool,
    temporal_run_id: &str,
) -> sqlx::types::Uuid {
    let (status, _body) = common::request_with_bearer_and_body(
        router,
        "POST",
        "/internal/runs",
        Some(TOKEN),
        run_body(temporal_run_id, "running"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the run must be reported first");
    sqlx::query_scalar("select id from run where temporal_run_id = $1")
        .bind(temporal_run_id)
        .fetch_one(pool)
        .await
        .expect("the run is readable")
}

async fn open_step(
    internal: &axum::Router,
    temporal_run_id: &str,
    body: Value,
) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(
        internal,
        "POST",
        &format!("/internal/runs/{temporal_run_id}/journal/open"),
        Some(TOKEN),
        body,
    )
    .await
}

async fn close_step(
    internal: &axum::Router,
    step_id: &str,
    attempt: i32,
    body: Value,
) -> StatusCode {
    common::request_with_bearer_and_body(
        internal,
        "POST",
        &format!("/internal/journal/steps/{step_id}/attempts/{attempt}/close"),
        Some(TOKEN),
        body,
    )
    .await
    .0
}

/// The number of `run_step` rows the identity `(run, node, phase)` names —
/// `run_step` is the step's home, so a replay must not add a second one.
async fn step_count(
    pool: &sqlx::PgPool,
    run_id: sqlx::types::Uuid,
    node_id: &str,
    phase: &str,
) -> i64 {
    sqlx::query_scalar(
        "select count(*) from run_step where run_id = $1 and node_id = $2 and phase = $3",
    )
    .bind(run_id)
    .bind(node_id)
    .bind(phase)
    .fetch_one(pool)
    .await
    .expect("run_step is readable")
}

#[tokio::test]
async fn journal_open_without_a_bearer_token_is_unauthorized() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let router = common::internal_router(pool, TOKEN);

    let (status, _body) = common::request_with_bearer_and_body(
        &router,
        "POST",
        "/internal/runs/does-not-matter/journal/open",
        None,
        opening("urm.load-source", "execution", "load source", 1, 1, "2026-01-01T00:00:00Z"),
    )
    .await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn journal_open_of_an_unknown_run_is_not_found() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let router = common::internal_router(pool, TOKEN);
    let unknown = format!("unknown-{}", common::unique_suffix());

    let (status, _body) = open_step(
        &router,
        &unknown,
        opening("urm.load-source", "execution", "load source", 1, 1, "2026-01-01T00:00:00Z"),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND, "an open asserts a run that must exist");
}

/// URM-110: the worker percent-encodes a `temporal_run_id` that carries a `/`
/// (the `dry-run/<uuid>` id) into one path segment. The router must match it as
/// a single `{temporal_run_id}` parameter, decode it, and find the run by the
/// decoded value — a `%2F` is not a segment boundary. Without the worker fix the
/// request arrives as two segments and this route answers 404.
#[tokio::test]
async fn a_percent_encoded_dry_run_identifier_addresses_one_run() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let router = common::internal_router(pool.clone(), TOKEN);
    let dry_run_id = format!("dry-run/{}", common::unique_suffix());
    let run_id = create_run(&router, &pool, &dry_run_id).await;

    let (status, opened) = open_step(
        &router,
        &dry_run_id.replace('/', "%2F"),
        opening("urm.run-action", "execution", "run action", 1, 1, "2026-01-01T00:00:00Z"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "an encoded slash is one path segment, not two");
    assert!(!opened["step_id"].is_null(), "the open returns the step it created");
    assert_eq!(
        step_count(&pool, run_id, "urm.run-action", "execution").await,
        1,
        "the dry-run step is persisted against the run the encoded id names"
    );

    // The unencoded shape the defect produced: the slash splits the path into
    // two segments, no route matches, and the open never reaches the handler.
    let (unencoded, _body) = open_step(
        &router,
        &dry_run_id,
        opening("urm.run-action", "execution", "run action", 1, 1, "2026-01-01T00:00:00Z"),
    )
    .await;
    assert_eq!(unencoded, StatusCode::NOT_FOUND, "the unencoded slash matches no route");
    assert_eq!(
        step_count(&pool, run_id, "urm.run-action", "execution").await,
        1,
        "the rejected unencoded open must not add a second row"
    );
}

#[tokio::test]
async fn replaying_the_same_open_payload_yields_one_step_and_one_attempt() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let router = common::internal_router(pool.clone(), TOKEN);
    let temporal_run_id = format!("steps-replay-{}", common::unique_suffix());
    let run_id = create_run(&router, &pool, &temporal_run_id).await;

    let body = opening("urm.load-source", "execution", "load source", 1, 1, "2026-01-01T00:00:00Z");
    let (first_status, first) = open_step(&router, &temporal_run_id, body.clone()).await;
    assert_eq!(first_status, StatusCode::OK, "{first}");
    let (second_status, second) = open_step(&router, &temporal_run_id, body).await;
    assert_eq!(second_status, StatusCode::OK, "the same payload replays cleanly: {second}");

    assert_eq!(first["step_id"], second["step_id"], "one identity is one step");
    assert_eq!(first["attempt_id"], second["attempt_id"], "one opening is one attempt");
    assert_eq!(
        step_count(&pool, run_id, "urm.load-source", "execution").await,
        1,
        "a replay must not insert a second step row"
    );
    let attempt_rows: i64 = sqlx::query_scalar(
        "select count(*) from run_step_attempt a join run_step s on s.id = a.step_id \
         where s.run_id = $1 and s.node_id = 'urm.load-source'",
    )
    .bind(run_id)
    .fetch_one(&pool)
    .await
    .expect("run_step_attempt is readable");
    assert_eq!(attempt_rows, 1, "a replay must not insert a second attempt row");
}

#[tokio::test]
async fn a_differing_open_payload_for_the_same_identity_is_a_conflict() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let router = common::internal_router(pool.clone(), TOKEN);
    let temporal_run_id = format!("steps-conflict-{}", common::unique_suffix());
    create_run(&router, &pool, &temporal_run_id).await;

    let body = opening("urm.load-source", "execution", "load source", 1, 3, "2026-01-01T00:00:00Z");
    let (status, _body) = open_step(&router, &temporal_run_id, body).await;
    assert_eq!(status, StatusCode::OK);

    // Same `(run, node, phase, attempt)`, different opening payload: the
    // recorded attempt already has an identity, so this is not a retry.
    let mut altered =
        opening("urm.load-source", "execution", "load source", 1, 4, "2026-01-01T00:00:00Z");
    altered["detail"] = json!("different");
    let (status, body) = open_step(&router, &temporal_run_id, altered).await;
    assert_eq!(status, StatusCode::CONFLICT, "a differing replay is a conflict: {body}");
}

#[tokio::test]
async fn journal_open_rejects_blank_identity_bad_phase_and_bad_attempt_bounds() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let router = common::internal_router(pool.clone(), TOKEN);
    let temporal_run_id = format!("steps-bad-input-{}", common::unique_suffix());
    create_run(&router, &pool, &temporal_run_id).await;

    let cases = [
        ("blank node_id", opening("   ", "execution", "load source", 1, 1, "2026-01-01T00:00:00Z")),
        ("blank name", opening("n", "execution", "   ", 1, 1, "2026-01-01T00:00:00Z")),
        ("bad phase", opening("n", "undo", "load source", 1, 1, "2026-01-01T00:00:00Z")),
        ("attempt zero", opening("n", "execution", "load source", 0, 1, "2026-01-01T00:00:00Z")),
        (
            "attempt above max",
            opening("n", "execution", "load source", 3, 2, "2026-01-01T00:00:00Z"),
        ),
    ];
    for (label, body) in cases {
        let (status, _body) = open_step(&router, &temporal_run_id, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label} must be rejected at the boundary");
    }

    // Missing required identity fields are a JSON rejection, not a default.
    let (status, _body) =
        open_step(&router, &temporal_run_id, json!({"node_id": "n", "phase": "execution"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "attempt and max_attempts are required");

    // `deny_unknown_fields`: an unknown field is rejected, never ignored.
    let mut unknown = opening("n", "execution", "load source", 1, 1, "2026-01-01T00:00:00Z");
    unknown["bogus"] = json!(true);
    let (status, _body) = open_step(&router, &temporal_run_id, unknown).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "an unknown open field is rejected at the boundary"
    );
}

#[tokio::test]
async fn a_colon_in_node_id_is_plain_data_not_a_phase_suffix() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let router = common::internal_router(pool.clone(), TOKEN);
    let temporal_run_id = format!("steps-opaque-{}", common::unique_suffix());
    let run_id = create_run(&router, &pool, &temporal_run_id).await;

    let (status, colon) = open_step(
        &router,
        &temporal_run_id,
        opening("x:undo", "execution", "label", 1, 1, "2026-01-01T00:00:00Z"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{colon}");
    let (status, bare) = open_step(
        &router,
        &temporal_run_id,
        opening("x", "execution", "label", 1, 1, "2026-01-01T00:00:00Z"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{bare}");

    assert_ne!(colon["step_id"], bare["step_id"], "`x:undo` and `x` are distinct identities");
    assert_eq!(step_count(&pool, run_id, "x:undo", "execution").await, 1);
    assert_eq!(step_count(&pool, run_id, "x", "execution").await, 1);
}

#[tokio::test]
async fn two_phases_of_one_node_coexist_and_name_is_only_a_label() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let router = common::internal_router(pool.clone(), TOKEN);
    let temporal_run_id = format!("steps-phases-{}", common::unique_suffix());
    let run_id = create_run(&router, &pool, &temporal_run_id).await;

    // The same node executed and then compensated is two steps; the same label
    // on distinct identities is not unique.
    let (status, execution) = open_step(
        &router,
        &temporal_run_id,
        opening("node", "execution", "same label", 1, 1, "2026-01-01T00:00:00Z"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{execution}");
    let (status, compensation) = open_step(
        &router,
        &temporal_run_id,
        opening("node", "compensation", "same label", 1, 1, "2026-01-01T00:00:01Z"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{compensation}");

    assert_ne!(execution["step_id"], compensation["step_id"], "phases are distinct steps");
    assert_eq!(step_count(&pool, run_id, "node", "execution").await, 1);
    assert_eq!(step_count(&pool, run_id, "node", "compensation").await, 1);
}

#[tokio::test]
async fn the_reported_start_times_survive_so_the_stored_order_is_the_workflow_order() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let router = common::internal_router(pool.clone(), TOKEN);
    let temporal_run_id = format!("steps-order-{}", common::unique_suffix());
    let run_id = create_run(&router, &pool, &temporal_run_id).await;

    // Opened out of wall-clock order on purpose: the stored attempt `started_at`
    // must be the value the worker sent, not the server's arrival order.
    for (node, started_at) in [
        ("urm.push-snapshot", "2026-01-01T00:02:00Z"),
        ("urm.load-source", "2026-01-01T00:00:00Z"),
        ("urm.read-directory", "2026-01-01T00:01:00Z"),
    ] {
        let (status, body) = open_step(
            &router,
            &temporal_run_id,
            opening(node, "execution", node, 1, 1, started_at),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    let nodes: Vec<String> = sqlx::query_scalar(
        "select s.node_id from run_step s \
         join run_step_attempt a on a.step_id = s.id \
         where s.run_id = $1 order by a.started_at, s.node_id",
    )
    .bind(run_id)
    .fetch_all(&pool)
    .await
    .expect("run_step is readable");

    assert_eq!(
        nodes,
        vec!["urm.load-source", "urm.read-directory", "urm.push-snapshot"],
        "the steps must be ordered by the times the worker reported, not its open order"
    );
}

#[tokio::test]
async fn journal_open_writes_no_audit_row() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let router = common::internal_router(pool.clone(), TOKEN);
    let temporal_run_id = format!("steps-no-audit-{}", common::unique_suffix());
    create_run(&router, &pool, &temporal_run_id).await;

    let (status, _body) = open_step(
        &router,
        &temporal_run_id,
        opening("urm.load-source", "execution", "load source", 1, 1, "2026-01-01T00:00:00Z"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    assert!(
        !common::audit_event_exists(&pool, "run.steps", &temporal_run_id).await,
        "machine journal opens are telemetry and write no audit_event row"
    );
}

/// The API stores the opened attempt metadata verbatim and serves it back
/// through the run detail — it neither drops, re-derives nor redacts it.
#[tokio::test]
async fn opened_attempt_metadata_is_stored_verbatim_and_served_through_run_detail() {
    let (router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let temporal_run_id = format!("steps-payload-{}", common::unique_suffix());
    let run_id = create_run(&internal, &pool, &temporal_run_id).await;

    let inputs = json!({ "login": "jdoe", "groups": ["a", "b"] });
    let outputs = json!({ "login": "jdoe", "changed": 1 });
    let mut body =
        opening("urm.load-source", "execution", "load source", 1, 3, "2026-01-01T00:00:00Z");
    body["detail"] = json!("load-source: account: jdoe");
    body["inputs"] = inputs.clone();
    let (status, opened) = open_step(&internal, &temporal_run_id, body).await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    let step_id = opened["step_id"].as_str().expect("the step id is a UUID").to_owned();

    // Before the close, the open's inputs and detail are the attempt's metadata.
    let (status, detail) =
        common::request(&router, "GET", &format!("/api/runs/{run_id}"), Some(&auditor), None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let served = detail["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|step| step["id"] == step_id.as_str())
        .expect("the served step");
    assert_eq!(served["inputs"], inputs, "{detail}");
    assert_eq!(served["attempt"], 1, "{detail}");
    assert_eq!(served["max_attempts"], 3, "{detail}");

    let stored_inputs: Option<String> = sqlx::query_scalar(
        "select inputs::text from run_step_attempt where step_id = $1 and attempt = 1",
    )
    .bind(sqlx::types::Uuid::parse_str(&step_id).expect("the step id parses"))
    .fetch_one(&pool)
    .await
    .expect("run_step_attempt is readable");
    assert_eq!(
        stored_inputs.as_deref().map(|text| serde_json::from_str::<Value>(text).expect("inputs")),
        Some(inputs),
        "stored inputs must equal what arrived"
    );

    let close = json!({
        "status": "succeeded",
        "finished_at": "2026-01-01T00:00:05Z",
        "detail": null,
        "inputs": null,
        "outputs": outputs,
    });
    assert_eq!(close_step(&internal, &step_id, 1, close).await, StatusCode::NO_CONTENT);

    // The terminal attempt's outputs are served back, untouched.
    let (status, detail) =
        common::request(&router, "GET", &format!("/api/runs/{run_id}"), Some(&auditor), None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["steps"][0]["outputs"], outputs, "{detail}");
    assert_eq!(detail["steps"][0]["status"], "succeeded", "{detail}");

    let stored_outputs: Option<String> = sqlx::query_scalar(
        "select outputs::text from run_step_attempt where step_id = $1 and attempt = 1",
    )
    .bind(sqlx::types::Uuid::parse_str(&step_id).expect("the step id parses"))
    .fetch_one(&pool)
    .await
    .expect("run_step_attempt is readable");
    assert_eq!(
        stored_outputs.as_deref().map(|text| serde_json::from_str::<Value>(text).expect("outputs")),
        Some(outputs),
        "stored outputs must equal what arrived"
    );
}

#[tokio::test]
async fn a_reported_attempt_round_trips_into_the_run_detail() {
    let (router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let temporal_run_id = format!("steps-attempt-{}", common::unique_suffix());
    let run_id = create_run(&internal, &pool, &temporal_run_id).await;

    let (status, opened) = open_step(
        &internal,
        &temporal_run_id,
        opening("urm.push-snapshot", "execution", "push snapshot", 2, 3, "2026-01-01T00:00:00Z"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{opened}");

    let (status, detail) =
        common::request(&router, "GET", &format!("/api/runs/{run_id}"), Some(&auditor), None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["steps"][0]["attempt"], 2, "{detail}");
    assert_eq!(detail["steps"][0]["max_attempts"], 3, "{detail}");
}

#[tokio::test]
async fn closing_a_running_attempt_accepts_a_terminal_status_and_replays_exactly() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let router = common::internal_router(pool.clone(), TOKEN);
    let temporal_run_id = format!("steps-close-{}", common::unique_suffix());
    create_run(&router, &pool, &temporal_run_id).await;

    let (status, opened) = open_step(
        &router,
        &temporal_run_id,
        opening("urm.load-source", "execution", "load source", 1, 1, "2026-01-01T00:00:00Z"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    let step_id = opened["step_id"].as_str().expect("the step id is a UUID");

    let (status, _body) = common::request_with_bearer_and_body(
        &router,
        "POST",
        &format!("/internal/journal/steps/{step_id}/attempts/1/close"),
        Some(TOKEN),
        json!({"status": "sideways", "finished_at": "2026-01-01T00:00:05Z"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "an unknown terminal status is rejected");

    let close = json!({"status": "succeeded", "finished_at": "2026-01-01T00:00:05Z"});
    assert_eq!(close_step(&router, step_id, 1, close.clone()).await, StatusCode::NO_CONTENT);
    assert_eq!(
        close_step(&router, step_id, 1, close).await,
        StatusCode::NO_CONTENT,
        "an exact close replay is idempotent"
    );
}

/// A delayed open of an earlier attempt must not replace the latest attempt's
/// metadata: attempts are separate rows, and the run detail reads the newest.
#[tokio::test]
async fn a_delayed_earlier_attempt_does_not_replace_the_latest_attempt() {
    let (router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let temporal_run_id = format!("steps-attempt-monotonic-{}", common::unique_suffix());
    let run_id = create_run(&internal, &pool, &temporal_run_id).await;

    let first =
        opening("urm.push-snapshot", "execution", "push snapshot", 1, 3, "2026-01-01T00:00:00Z");
    let (status, opened_first) = open_step(&internal, &temporal_run_id, first.clone()).await;
    assert_eq!(status, StatusCode::OK, "{opened_first}");
    let (status, _) = open_step(
        &internal,
        &temporal_run_id,
        opening("urm.push-snapshot", "execution", "push snapshot", 2, 3, "2026-01-01T00:01:00Z"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "attempt 2 begins");
    // A duplicate of the first open arrives late, after attempt 2 began.
    let (status, opened_late) = open_step(&internal, &temporal_run_id, first).await;
    assert_eq!(status, StatusCode::OK, "{opened_late}");
    assert_eq!(
        opened_first["attempt_id"], opened_late["attempt_id"],
        "the delayed replay is the same attempt"
    );

    let step_id = opened_first["step_id"].as_str().expect("the step id is a UUID");
    let (status, detail) =
        common::request(&router, "GET", &format!("/api/runs/{run_id}"), Some(&auditor), None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(
        detail["steps"][0]["attempt"], 2,
        "a late earlier open must not lower the current attempt"
    );

    let first_started: time::OffsetDateTime = sqlx::query_scalar(
        "select started_at from run_step_attempt where step_id = $1 and attempt = 1",
    )
    .bind(sqlx::types::Uuid::parse_str(step_id).expect("the step id parses"))
    .fetch_one(&pool)
    .await
    .expect("run_step_attempt is readable");
    assert_eq!(
        first_started,
        time::macros::datetime!(2026-01-01 00:00:00 UTC),
        "the delayed replay must not rewrite attempt 1's start time"
    );
}

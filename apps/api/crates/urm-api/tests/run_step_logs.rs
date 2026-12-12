//! Integration tests for the canonical URM-121 step-log ingest and read routes:
//! `POST /internal/journal/steps/{step_id}/logs` (`internal::report_run_step_logs`)
//! and `GET /api/runs/{id}/steps/{step_id}/logs` (`runs::get_run_step_logs`),
//! over the post-0037/0038/0039 journal schema
//! (`migrations/0001_init.sql`,
//! `0038_journal_attempt_metadata_owner.sql`,
//! `0039_journal_open_fingerprint.sql`).
//!
//! The ingest is worker-only and behind the shared bearer guard; the read is
//! the browser contract behind `rbac::Guard<RunsRead>`. One test seeds a run
//! and its step through the real journal-open route, so every case exercises
//! the same path the worker uses. Every attempt whose logs are ingested has a
//! recorded `run_step_attempt` row: the ingest locks it and answers 404 without
//! one.

use axum::http::StatusCode;
use serde_json::{Value, json};

mod common;

/// Well over the 32-byte minimum `InternalToken` enforces.
const TOKEN: &str = "internal-step-logs-test-token-0123456789abcdef";

/// No seeded role (`urm-admin`/`urm-operator`/`urm-readonly`) lacks `runs.read`, so an
/// unseeded role name genuinely lacking every permission is the fixture for
/// "a session without this permission" (`tests/run_detail.rs` does the same).
const NO_PERMISSIONS_ROLE: &str = "test-role-with-no-permissions";

/// The opaque node identity the seeded step opens under; `name` is only a
/// label and the log routes address the step by its UUID.
const STEP_NODE: &str = "urm.load-source";
const STEP_NAME: &str = "load source";

fn run_body(temporal_run_id: &str) -> Value {
    json!({
        "temporal_workflow_id": "workflow-id",
        "temporal_run_id": temporal_run_id,
        "workflow_type": "urm.sync-source",
        "source_id": null,
        "status": "running",
        "started_at": "2026-01-01T00:00:00Z",
        "finished_at": null,
        "error": null,
    })
}

fn opening(attempt: i32, started_at: &str) -> Value {
    json!({
        "node_id": STEP_NODE,
        "phase": "execution",
        "name": STEP_NAME,
        "attempt": attempt,
        "max_attempts": 3,
        "started_at": started_at,
        "detail": null,
        "inputs": null,
    })
}

fn line(seq: i32, level: &str, message: &str) -> Value {
    json!({
        "seq": seq,
        "at": "2026-01-01T00:00:00Z",
        "level": level,
        "message": message,
    })
}

/// Opens one attempt of `STEP_NODE` and returns its step UUID.
async fn open_attempt(internal: &axum::Router, temporal_run_id: &str, attempt: i32) -> String {
    let (status, opened) = common::request_with_bearer_and_body(
        internal,
        "POST",
        &format!("/internal/runs/{temporal_run_id}/journal/open"),
        Some(TOKEN),
        opening(attempt, "2026-01-01T00:00:00Z"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the step must be opened: {opened}");
    opened["step_id"].as_str().expect("the step id is a UUID").to_owned()
}

/// Seeds one run plus `STEP_NODE` attempt 1 through the internal routes and
/// returns `(temporal_run_id, run_id, step_id)`.
async fn seed_run_and_step(
    internal: &axum::Router,
    pool: &sqlx::PgPool,
) -> (String, sqlx::types::Uuid, String) {
    let temporal_run_id = format!("step-logs-{}", common::unique_suffix());
    let (status, _body) = common::request_with_bearer_and_body(
        internal,
        "POST",
        "/internal/runs",
        Some(TOKEN),
        run_body(&temporal_run_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the run must be reported first");
    let step_id = open_attempt(internal, &temporal_run_id, 1).await;
    let run_id: sqlx::types::Uuid =
        sqlx::query_scalar("select id from run where temporal_run_id = $1")
            .bind(&temporal_run_id)
            .fetch_one(pool)
            .await
            .expect("the run is readable");
    (temporal_run_id, run_id, step_id)
}

async fn post_logs(
    internal: &axum::Router,
    step_id: &str,
    attempt: i32,
    lines: Vec<Value>,
) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(
        internal,
        "POST",
        &format!("/internal/journal/steps/{step_id}/logs"),
        Some(TOKEN),
        json!({"attempt": attempt, "lines": lines}),
    )
    .await
}

#[tokio::test]
async fn log_pages_report_each_cleanup_class_and_preserve_other_streams() {
    let (router, pool) = common::router_and_pool().await;
    let role = format!("log-page-cleaner-{}", common::unique_suffix());
    sqlx::query("insert into role(name) values($1)")
        .bind(&role)
        .execute(&pool)
        .await
        .expect("role");
    sqlx::query("insert into role_permission(role_id,permission_id) select r.id,p.id from role r join permission p on p.name in ('runs.read','runs.data.cleanup') where r.name=$1")
        .bind(&role).execute(&pool).await.expect("permissions");
    let (cookie, actor) = common::authenticated_cookie_and_principal(&router, &pool, &role).await;
    for class in ["payload", "log", "output", "both", "full"] {
        let name = format!("log-page-{class}-{}", common::unique_suffix());
        let run: sqlx::types::Uuid = sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,finished_at) values($1,$1,'fixture','succeeded',now(),now()) returning id")
            .bind(name).fetch_one(&pool).await.expect("terminal run");
        let step: sqlx::types::Uuid = sqlx::query_scalar("insert into run_step(run_id,node_id,phase,name) values($1,'node','execution','node') returning id")
            .bind(run).fetch_one(&pool).await.expect("step");
        sqlx::query("insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,open_fingerprint) values($1,1,1,'succeeded',now(),decode('42','hex'))")
            .bind(step).execute(&pool).await.expect("attempt");
        sqlx::query("insert into run_step_log(step_id,attempt,seq,at,level,message,stream,tool) values($1,1,1,now(),'info','log','log',null),($1,1,2,now(),'info','stdout','stdout','tool'),($1,1,3,now(),'info','stderr','stderr','tool')")
            .bind(step).execute(&pool).await.expect("streams");
        if class == "full" {
            let (status, _) = common::request(
                &router,
                "DELETE",
                &format!("/api/runs/{run}/data"),
                Some(&cookie),
                Some(json!({"confirm_run_id":run})),
            )
            .await;
            assert_eq!(status, StatusCode::NO_CONTENT);
        } else {
            // Construct a partial retained state through the database fences;
            // the public API has no manual per-class cleanup endpoint.
            let mut tx = pool.begin().await.expect("fixture transaction");
            let payload = class == "payload";
            let logs = class == "log" || class == "both";
            let outputs = class == "output" || class == "both";
            sqlx::query("insert into run_payload_cleanup(run_id,payload_at,payload_by,log_at,log_by,output_at,output_by) values($1,case when $3 then clock_timestamp() end,case when $3 then $2 end,case when $4 then clock_timestamp() end,case when $4 then $2 end,case when $5 then clock_timestamp() end,case when $5 then $2 end)")
                .bind(run).bind(actor).bind(payload).bind(logs).bind(outputs).execute(&mut *tx).await.expect("class fence");
            sqlx::query("delete from run_step_log where step_id=$1 and ((stream='log' and $2) or (stream in ('stdout','stderr') and $3))")
                .bind(step).bind(logs).bind(outputs).execute(&mut *tx).await.expect("fixture removal");
            tx.commit().await.expect("fixture commit");
        }
        let base = format!("/api/runs/{run}/steps/{step}/logs?attempt=1");
        let (status, page) = common::request(&router, "GET", &base, Some(&cookie), None).await;
        assert_eq!(status, StatusCode::OK, "{class}");
        assert!(page.get("cleaned_at").is_none());
        assert!(page.get("log_cleaned_at").is_some());
        assert!(page.get("output_cleaned_at").is_some());
        assert_eq!(page["log_cleaned_at"].is_string(), matches!(class, "log" | "both" | "full"));
        assert_eq!(
            page["output_cleaned_at"].is_string(),
            matches!(class, "output" | "both" | "full")
        );
        let streams: Vec<&str> = page["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| item["stream"].as_str().expect("stream"))
            .collect();
        match class {
            "payload" => assert_eq!(streams, ["log", "stdout", "stderr"]),
            "log" => assert_eq!(streams, ["stdout", "stderr"]),
            "output" => assert_eq!(streams, ["log"]),
            _ => assert_eq!(streams, [] as [&str; 0]),
        }
        let (_, late) =
            common::request(&router, "GET", &format!("{base}&after=99"), Some(&cookie), None).await;
        assert_eq!(late["log_cleaned_at"], page["log_cleaned_at"]);
        assert_eq!(late["output_cleaned_at"], page["output_cleaned_at"]);
        assert_eq!(late["items"], json!([]));
        assert_eq!(late["has_more"], false);
        assert_eq!(
            late["next_after"],
            if matches!(class, "both" | "full") { Value::Null } else { json!(99) }
        );
        let (_, again) = common::request(&router, "GET", &base, Some(&cookie), None).await;
        assert_eq!(again["items"], page["items"]);
        assert_eq!(again["log_cleaned_at"], page["log_cleaned_at"]);
        assert_eq!(again["output_cleaned_at"], page["output_cleaned_at"]);
    }
}

#[tokio::test]
async fn log_ingest_is_idempotent_and_reports_the_last_seq() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_temporal_run_id, _run_id, step_id) = seed_run_and_step(&internal, &pool).await;

    let lines = vec![
        line(1, "info", "loading source"),
        line(2, "warning", "retrying"),
        line(3, "error", "boom"),
    ];
    let (status, body) = post_logs(&internal, &step_id, 1, lines.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accepted"], 3, "{body}");
    assert_eq!(body["last_seq"], 3, "{body}");

    // The same batch again: every line already exists, so nothing is inserted
    // and `last_seq` is unchanged.
    let (status, body) = post_logs(&internal, &step_id, 1, lines).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accepted"], 0, "a resent line is not a new line: {body}");
    assert_eq!(body["last_seq"], 3, "{body}");
}

#[tokio::test]
async fn captured_streams_preserve_their_sources_and_retry_identity() {
    let (router, pool) = common::router_and_pool().await;
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (temporal_run_id, run_id, step_id) = seed_run_and_step(&internal, &pool).await;
    let mut output = line(1, "info", "safe output");
    output["stream"] = json!("stdout");
    output["tool"] = json!("fixture.command");
    output["provider"] = json!("fixture.provider");
    let (status, response) = post_logs(&internal, &step_id, 1, vec![output.clone()]).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let mut replay = output;
    replay["stream"] = json!("stderr");
    replay["tool"] = json!("wrong.replayed.source");
    let (status, _response) = post_logs(&internal, &step_id, 1, vec![replay]).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a replay with different source metadata conflicts instead of rewriting the line"
    );
    // Attempt 2 must be a recorded attempt before its logs are accepted.
    assert_eq!(open_attempt(&internal, &temporal_run_id, 2).await, step_id);
    let mut retry_output = line(1, "warning", "retry output");
    retry_output["stream"] = json!("stderr");
    retry_output["tool"] = json!("fixture.retry");
    let (status, _) = post_logs(&internal, &step_id, 2, vec![retry_output]).await;
    assert_eq!(status, StatusCode::OK);
    for (attempt, stream, tool, provider) in [
        (1, "stdout", "fixture.command", json!("fixture.provider")),
        (2, "stderr", "fixture.retry", Value::Null),
    ] {
        let (status, page) = common::request(
            &router,
            "GET",
            &format!("/api/runs/{run_id}/steps/{step_id}/logs?attempt={attempt}"),
            Some(&auditor),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(page["items"].as_array().expect("items").len(), 1);
        assert_eq!(page["items"][0]["stream"], stream);
        assert_eq!(page["items"][0]["tool"], tool);
        assert_eq!(page["items"][0]["provider"], provider);
    }
}

#[tokio::test]
async fn captured_stream_source_metadata_is_validated_before_ingest() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_temporal_run_id, _run_id, step_id) = seed_run_and_step(&internal, &pool).await;
    for metadata in [
        json!({"stream":"unknown"}),
        json!({"stream":"stdout"}),
        json!({"stream":"stderr", "tool":" "}),
        json!({"tool":"x".repeat(129)}),
        json!({"provider":"x\nsecret"}),
    ] {
        let mut input = line(1, "info", "safe output");
        input
            .as_object_mut()
            .expect("object")
            .extend(metadata.as_object().expect("metadata").clone());
        let (status, _) = post_logs(&internal, &step_id, 1, vec![input]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "invalid source metadata");
    }
}

#[tokio::test]
async fn a_log_batch_beyond_the_line_bound_is_rejected() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_temporal_run_id, _run_id, step_id) = seed_run_and_step(&internal, &pool).await;

    let lines: Vec<Value> = (1..=201).map(|seq| line(seq, "info", "line")).collect();
    let (status, _body) = post_logs(&internal, &step_id, 1, lines).await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "200 lines per request is the bound");
}

#[tokio::test]
async fn a_long_log_message_is_truncated_not_rejected() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_temporal_run_id, _run_id, step_id) = seed_run_and_step(&internal, &pool).await;

    let long = "x".repeat(5000);
    let (status, body) = post_logs(&internal, &step_id, 1, vec![line(1, "info", &long)]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accepted"], 1, "{body}");

    let length: i32 = sqlx::query_scalar(
        "select length(message) from run_step_log where step_id = $1 and attempt = 1 and seq = 1",
    )
    .bind(sqlx::types::Uuid::parse_str(&step_id).expect("the step id parses"))
    .fetch_one(&pool)
    .await
    .expect("the line is readable");
    assert_eq!(length, 2048, "a long message is truncated to 2048 characters, never dropped");
}

#[tokio::test]
async fn an_invalid_log_line_is_rejected_at_the_boundary() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_temporal_run_id, _run_id, step_id) = seed_run_and_step(&internal, &pool).await;

    for (label, lines) in [
        ("unknown level", vec![line(1, "fatal", "boom")]),
        ("zero seq", vec![line(0, "info", "line")]),
    ] {
        let (status, _body) = post_logs(&internal, &step_id, 1, lines).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label} must be rejected");
    }

    let (status, _body) = post_logs(&internal, &step_id, 0, vec![line(1, "info", "line")]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "attempt zero must be rejected");
}

#[tokio::test]
async fn logs_for_an_unknown_step_or_attempt_are_not_found() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_temporal_run_id, _run_id, step_id) = seed_run_and_step(&internal, &pool).await;

    let unknown_step = sqlx::types::Uuid::new_v4().to_string();
    let (status, _body) =
        post_logs(&internal, &unknown_step, 1, vec![line(1, "info", "line")]).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "a log asserts a step that must exist");

    let (status, _body) = post_logs(&internal, &step_id, 99, vec![line(1, "info", "line")]).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "the request attempt must have a recorded attempt row"
    );
}

/// The cursor walk: two pages split on `limit`, no gap and no duplicate, with
/// `has_more` turning false once the last page is served.
#[tokio::test]
async fn the_cursor_walks_two_pages_without_gaps_or_duplicates() {
    let (router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let (_temporal_run_id, run_id, step_id) = seed_run_and_step(&internal, &pool).await;

    let lines: Vec<Value> = (1..=5).map(|seq| line(seq, "info", &format!("line {seq}"))).collect();
    let (status, body) = post_logs(&internal, &step_id, 1, lines).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, first) = common::request(
        &router,
        "GET",
        &format!("/api/runs/{run_id}/steps/{step_id}/logs?limit=2"),
        Some(&auditor),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let seqs: Vec<i64> = first["items"]
        .as_array()
        .expect("items is an array")
        .iter()
        .map(|item| item["seq"].as_i64().expect("seq is an integer"))
        .collect();
    assert_eq!(seqs, vec![1, 2], "{first}");
    assert_eq!(first["has_more"], true, "{first}");
    assert_eq!(first["attempt"], 1, "{first}");
    let cursor = first["next_after"].as_i64().expect("a full page carries a cursor");
    assert_eq!(cursor, 2, "{first}");

    let (status, second) = common::request(
        &router,
        "GET",
        &format!("/api/runs/{run_id}/steps/{step_id}/logs?limit=2&after={cursor}"),
        Some(&auditor),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let seqs: Vec<i64> = second["items"]
        .as_array()
        .expect("items is an array")
        .iter()
        .map(|item| item["seq"].as_i64().expect("seq is an integer"))
        .collect();
    assert_eq!(
        seqs,
        vec![3, 4],
        "the second page continues exactly where the first stopped: {second}"
    );

    let (status, third) = common::request(
        &router,
        "GET",
        &format!("/api/runs/{run_id}/steps/{step_id}/logs?limit=2&after=4"),
        Some(&auditor),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{third}");
    let seqs: Vec<i64> = third["items"]
        .as_array()
        .expect("items is an array")
        .iter()
        .map(|item| item["seq"].as_i64().expect("seq is an integer"))
        .collect();
    assert_eq!(seqs, vec![5], "{third}");
    assert_eq!(third["has_more"], false, "{third}");
    assert_eq!(
        third["next_after"], 5,
        "the last seq is the cursor even at the present end: {third}"
    );
}

/// `next_after` is the last returned seq on any non-empty page, whatever
/// `has_more` says, so a live follow can reconnect from the last line it saw;
/// an empty page echoes the request's `after` back, or `null` when none was
/// given.
#[tokio::test]
async fn next_after_is_the_last_seq_at_the_present_end() {
    let (router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let (_temporal_run_id, run_id, step_id) = seed_run_and_step(&internal, &pool).await;
    let base = format!("/api/runs/{run_id}/steps/{step_id}/logs");

    // Nothing logged yet: an empty page with no incoming cursor carries none.
    let (status, empty) = common::request(&router, "GET", &base, Some(&auditor), None).await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    assert_eq!(empty["items"].as_array().map(Vec::len), Some(0), "{empty}");
    assert_eq!(empty["has_more"], false, "{empty}");
    assert_eq!(empty["next_after"], Value::Null, "{empty}");

    let lines: Vec<Value> = (1..=3).map(|seq| line(seq, "info", "line")).collect();
    let (status, body) = post_logs(&internal, &step_id, 1, lines).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // One page holds the whole log: `has_more` is false, yet the cursor is the
    // last line, so a poller resumes without re-reading from the start.
    let (status, page) =
        common::request(&router, "GET", &format!("{base}?limit=10"), Some(&auditor), None).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["has_more"], false, "{page}");
    assert_eq!(page["next_after"], 3, "{page}");

    // A page past the end is empty and gives the caller its own cursor back.
    let (status, tail) =
        common::request(&router, "GET", &format!("{base}?after=3"), Some(&auditor), None).await;
    assert_eq!(status, StatusCode::OK, "{tail}");
    assert_eq!(tail["items"].as_array().map(Vec::len), Some(0), "{tail}");
    assert_eq!(tail["next_after"], 3, "an empty page echoes the incoming cursor: {tail}");
}

#[tokio::test]
async fn the_read_defaults_to_the_steps_current_attempt_and_honours_an_explicit_one() {
    let (router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let (temporal_run_id, run_id, step_id) = seed_run_and_step(&internal, &pool).await;

    // Attempt 1 is recorded by the seed; open attempt 2 so the step's latest
    // journal ordinal is 2, then write a line for each attempt. The default
    // read must follow the latest ordinal, the explicit one must select 1.
    assert_eq!(open_attempt(&internal, &temporal_run_id, 2).await, step_id);
    for attempt in [1, 2] {
        let (status, body) =
            post_logs(&internal, &step_id, attempt, vec![line(1, "info", "line")]).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    let (status, default_page) = common::request(
        &router,
        "GET",
        &format!("/api/runs/{run_id}/steps/{step_id}/logs"),
        Some(&auditor),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{default_page}");
    assert_eq!(
        default_page["attempt"], 2,
        "the default follows the step's latest journal ordinal: {default_page}"
    );

    let (status, first_attempt) = common::request(
        &router,
        "GET",
        &format!("/api/runs/{run_id}/steps/{step_id}/logs?attempt=1"),
        Some(&auditor),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first_attempt}");
    assert_eq!(first_attempt["attempt"], 1, "{first_attempt}");
    assert_eq!(first_attempt["items"].as_array().map(Vec::len), Some(1), "{first_attempt}");
    assert_eq!(first_attempt["items"][0]["seq"], 1, "{first_attempt}");
}

#[tokio::test]
async fn the_read_of_an_unknown_run_or_step_is_not_found() {
    let (router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let (_temporal_run_id, run_id, step_id) = seed_run_and_step(&internal, &pool).await;

    let (status, _body) = common::request(
        &router,
        "GET",
        &format!("/api/runs/11111111-1111-4111-8111-111111111111/steps/{step_id}/logs"),
        Some(&auditor),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "an unknown run has no step log");

    let unknown_step = sqlx::types::Uuid::new_v4().to_string();
    let (status, _body) = common::request(
        &router,
        "GET",
        &format!("/api/runs/{run_id}/steps/{unknown_step}/logs"),
        Some(&auditor),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "a step the run never reported has no log");
}

#[tokio::test]
async fn the_read_without_runs_read_is_forbidden() {
    let (router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let cookie = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;
    let (_temporal_run_id, run_id, step_id) = seed_run_and_step(&internal, &pool).await;

    let (status, _body) = common::request(
        &router,
        "GET",
        &format!("/api/runs/{run_id}/steps/{step_id}/logs"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_malformed_cursor_or_limit_is_rejected() {
    let (router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let (_temporal_run_id, run_id, step_id) = seed_run_and_step(&internal, &pool).await;
    let base = format!("/api/runs/{run_id}/steps/{step_id}/logs");

    for query in ["?after=not-a-number", "?after=-1", "?limit=0", "?limit=501", "?attempt=0"] {
        let (status, body) =
            common::request(&router, "GET", &format!("{base}{query}"), Some(&auditor), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
    }
}

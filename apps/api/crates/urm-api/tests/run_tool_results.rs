//! Integration tests for the tool-result slice of URM-121: the worker ingest
//! route `POST /internal/journal/steps/{step_id}/tools`
//! (`run_tools::report_run_tool_results`), the browser routes
//! `GET /api/runs/{id}/steps/{step_id}/tools`, its `/output` download and the
//! `DELETE` cleanup, over `migrations/0001_init.sql` keyed by the
//! canonical step UUID (`migrations/0001_init.sql`).
//!
//! The ingest is worker-only behind the shared bearer guard; the reads are
//! behind `rbac::Guard<RunsRead>` and the cleanup behind `RunsToolsCleanup`.
//! Runs and steps are seeded through the real internal routes — the run report
//! and `POST /internal/runs/{temporal_run_id}/journal/open` — so every case
//! exercises the same path the worker uses.

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header::COOKIE},
    response::Response,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tower::ServiceExt as _;

mod common;

/// Well over the 32-byte minimum `InternalToken` enforces.
const TOKEN: &str = "internal-tool-results-test-token-0123456789abcdef";

/// No seeded role lacks `runs.read`, so an unseeded role name is the fixture
/// for "a session without this permission" (`tests/run_step_logs.rs` does the
/// same).
const NO_PERMISSIONS_ROLE: &str = "test-role-with-no-permissions";

const STEP_NAME: &str = "urm.run-tool";

/// Opaque node identity the fixture step records; the wire addresses it by the
/// API-issued step UUID, never by this label.
const NODE_ID: &str = "urn:urm:fixture:run-tool";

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

fn result(invocation: i32, tool: &str) -> Value {
    json!({
        "invocation": invocation,
        "tool": tool,
        "provider": "fixture.provider",
        "started_at": "2026-01-01T00:00:00Z",
        "finished_at": "2026-01-01T00:00:01Z",
        "outcome": "completed",
        "exit_code": 0,
        "stdout": "hello stdout",
        "stderr": "hello stderr",
        "stdout_truncated": false,
        "stderr_truncated": false,
        "stdout_line_split": false,
        "stderr_line_split": false,
        "redaction_gap": false,
        "capture_errors": [],
        "artifacts": [captured_artifact(b"abc")]
    })
}

fn captured_artifact(bytes: &[u8]) -> Value {
    json!({"state": "captured", "name": "Отчёт.bin", "content_base64": STANDARD.encode(bytes)})
}

#[tokio::test]
async fn binary_artifacts_roundtrip_metadata_rbac_and_cleanup() {
    let (router, pool) = common::router_and_pool().await;
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let denied = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_, run_id, step_id) = seed_run_and_step(&internal, &pool).await;
    let bytes: Vec<u8> = (0..=255).collect();
    let mut record = result(1, "fixture.binary");
    record["artifacts"] = json!([
        captured_artifact(&bytes), captured_artifact(b""),
        {"state": "unavailable", "name": "missing.pdf", "reason": "not_found"}
    ]);
    let (status, _) = post_results(&internal, &step_id, 1, vec![record.clone()]).await;
    assert_eq!(status, StatusCode::OK);
    let base = format!("/api/runs/{run_id}/steps/{step_id}/tools");
    let download = format!("{base}/1/artifacts/1?attempt=1");
    let response = raw_get(&router, &download, &auditor).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "application/octet-stream");
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert!(
        response.headers()["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("attachment; filename=\"tool-artifact-")
    );
    assert_eq!(response.into_body().collect().await.unwrap().to_bytes().as_ref(), bytes);
    let (_, page) =
        common::request(&router, "GET", &format!("{base}?attempt=1"), Some(&auditor), None).await;
    let artifacts = &page["items"][0]["artifacts"];
    assert_eq!(artifacts[0]["bytes"], 256);
    assert_eq!(
        artifacts[0]["sha256"],
        "40aff2e9d2d8922e47afd4648e6967497158785fbd1da870e7110266bf944880"
    );
    assert!(artifacts[0].get("content_base64").is_none());
    assert_eq!(artifacts[1]["bytes"], 0);
    assert_eq!(artifacts[2]["state"], "unavailable");
    assert_eq!(
        raw_get(&router, &format!("{base}/1/artifacts/3?attempt=1"), &auditor).await.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        raw_get(&router, &format!("{base}/1/artifacts/4?attempt=1"), &auditor).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(raw_get(&router, &download, &denied).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(raw_get(&router, &download, "").await.status(), StatusCode::UNAUTHORIZED);
    let (_, other_run, _) = seed_run_and_step(&internal, &pool).await;
    assert_eq!(
        raw_get(&router, &download.replace(&run_id.to_string(), &other_run.to_string()), &auditor)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    let (_, retry) = post_results(&internal, &step_id, 1, vec![record.clone()]).await;
    assert_eq!(retry["accepted"], 0);
    let mut conflict = record.clone();
    conflict["artifacts"][0]["name"] = json!("other.bin");
    assert_eq!(post_results(&internal, &step_id, 1, vec![conflict]).await.0, StatusCode::CONFLICT);
    finish_run(&pool, run_id, "succeeded").await;
    let (status, _) = common::request(
        &router,
        "DELETE",
        &format!("{base}?attempt=1"),
        Some(&admin),
        Some(json!({"confirm_run_id": run_id.to_string()})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let remaining: i64 =
        sqlx::query_scalar("select count(*) from run_tool_artifact where step_id=$1::uuid")
            .bind(&step_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(remaining, 0);
    assert_eq!(raw_get(&router, &download, &auditor).await.status(), StatusCode::GONE);
    assert_eq!(post_results(&internal, &step_id, 1, vec![record]).await.0, StatusCode::GONE);
}

#[tokio::test]
async fn binary_artifact_validation_is_atomic() {
    let (_, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_, _, step) = seed_run_and_step(&internal, &pool).await;
    let invalid = [
        json!([captured_artifact(&vec![0; 1024 * 1024 + 1])]),
        json!(vec![captured_artifact(b"x"); 5]),
        json!([{"state":"captured","name":"x","content_base64":"@@@"}]),
        json!([{"state":"captured","name":"../secret","content_base64":""}]),
        json!([{"state":"captured","name":"x\n","content_base64":""}]),
        json!([{"state":"unavailable","name":"x","reason":"raw exception"}]),
        json!([{"state":"unavailable","name":"x","reason":"not_found","content_base64":"eA=="}]),
    ];
    for artifacts in invalid {
        let mut bad = result(2, "fixture.binary");
        bad["artifacts"] = artifacts;
        let (status, _) =
            post_results(&internal, &step, 1, vec![result(1, "fixture.valid"), bad]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "invalid artifact accepted");
        assert_eq!(count_results(&pool, &step).await, 0);
    }
}

#[tokio::test]
async fn late_sensitive_suppression_reconciles_an_accepted_invocation_and_new_tail_atomically() {
    let (router, pool) = common::router_and_pool().await;
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_, run_id, step) = seed_run_and_step(&internal, &pool).await;
    let original = result(1, "fixture.suppress");
    assert_eq!(post_results(&internal, &step, 1, vec![original.clone()]).await.0, StatusCode::OK);
    let mut suppressed = original.clone();
    suppressed["suppress_sensitive"] = json!(true);
    suppressed["redaction_gap"] = json!(true);
    suppressed["stdout"] = json!("");
    suppressed["stderr"] = json!("");
    suppressed["artifacts"] = json!([
        {"state":"unavailable","name":"Артефакт","reason":"sensitive_content"}
    ]);
    let (status, body) =
        post_results(&internal, &step, 1, vec![suppressed.clone(), result(2, "fixture.tail")])
            .await;
    assert_eq!(status, StatusCode::OK, "suppression reconciles ambiguous acceptance: {body}");
    assert_eq!(body["accepted"], 1);
    assert_eq!(count_results(&pool, &step).await, 2);
    let path = format!("/api/runs/{run_id}/steps/{step}/tools/1/artifacts/1?attempt=1");
    assert_eq!(raw_get(&router, &path, &auditor).await.status(), StatusCode::CONFLICT);
    let output = format!("/api/runs/{run_id}/steps/{step}/tools/1/output?attempt=1&stream=stdout");
    let response = raw_get(&router, &output, &auditor).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.into_body().collect().await.unwrap().to_bytes().is_empty());
    assert_eq!(
        post_results(&internal, &step, 1, vec![original]).await.0,
        StatusCode::CONFLICT,
        "a stale writer cannot restore removed sensitive content"
    );
    let (_, body) = post_results(&internal, &step, 1, vec![suppressed.clone()]).await;
    assert_eq!(body["accepted"], 0);
    let mut changed_identity = suppressed.clone();
    changed_identity["outcome"] = json!("timed_out");
    assert_eq!(
        post_results(&internal, &step, 1, vec![changed_identity]).await.0,
        StatusCode::CONFLICT
    );
    let mut changed_ordinals = suppressed.clone();
    changed_ordinals["artifacts"] = json!([]);
    assert_eq!(
        post_results(
            &internal,
            &step,
            1,
            vec![changed_ordinals, result(3, "fixture.rejected-tail")]
        )
        .await
        .0,
        StatusCode::CONFLICT,
    );
    assert_eq!(count_results(&pool, &step).await, 2, "a malformed suppression rolls back its tail");
    let mut captured = suppressed.clone();
    captured["artifacts"] = json!([captured_artifact(b"must not be restored")]);
    assert_eq!(post_results(&internal, &step, 1, vec![captured]).await.0, StatusCode::BAD_REQUEST);
    let mut malformed = suppressed;
    malformed["stdout"] = json!("still contains output");
    assert_eq!(post_results(&internal, &step, 1, vec![malformed]).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn tool_artifact_body_limit_is_route_local_and_authenticated() {
    let (_, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_, _, step) = seed_run_and_step(&internal, &pool).await;
    let tools = format!("/internal/journal/steps/{step}/tools");
    for (path, size, token, expected) in [
        (tools.as_str(), 32 * 1024 * 1024 + 1, TOKEN, StatusCode::PAYLOAD_TOO_LARGE),
        ("/internal/runs", 2 * 1024 * 1024 + 1, TOKEN, StatusCode::PAYLOAD_TOO_LARGE),
        (tools.as_str(), 0, "not-the-internal-token", StatusCode::UNAUTHORIZED),
    ] {
        let response = internal
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(path)
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::from(" ".repeat(size)))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
    assert_eq!(count_results(&pool, &step).await, 0);
}

#[tokio::test]
async fn binary_artifact_attempt_budget_is_durable_and_retry_does_not_spend_it_twice() {
    let (_, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (temporal, _, step) = seed_run_and_step(&internal, &pool).await;
    let full = captured_artifact(&vec![0; 1024 * 1024]);
    let records: Vec<_> = (1..=4)
        .map(|i| {
            let mut record = result(i, "fixture.binary");
            record["artifacts"] = json!(vec![full.clone(); 4]);
            record
        })
        .collect();
    let (status, body) = post_results(&internal, &step, 1, records.clone()).await;
    assert_eq!(status, StatusCode::OK, "a 16 MiB batch fits its route body limit: {body}");
    let (status, body) = post_results(&internal, &step, 1, records).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["accepted"], 0);
    assert_eq!(
        post_results(&internal, &step, 1, vec![result(5, "over.budget")]).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(count_results(&pool, &step).await, 4);
    let (_, opened) = common::request_with_bearer_and_body(&internal, "POST", &format!("/internal/runs/{temporal}/journal/open"), Some(TOKEN), json!({
        "node_id":NODE_ID,"phase":"execution","name":STEP_NAME,"attempt":1,"max_attempts":1,"started_at":"2026-01-01T00:00:00Z"
    })).await;
    assert_eq!(opened["artifact_bytes"], 16 * 1024 * 1024);
}

#[tokio::test]
async fn concurrent_artifact_writers_share_one_durable_attempt_budget() {
    let (_, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_, _, step) = seed_run_and_step(&internal, &pool).await;
    let full = captured_artifact(&vec![0; 1024 * 1024]);
    let records = (1..=4)
        .map(|invocation| {
            let mut record = result(invocation, "fixture.binary");
            let count = if invocation == 4 { 3 } else { 4 };
            record["artifacts"] = json!(vec![full.clone(); count]);
            record
        })
        .collect();
    assert_eq!(post_results(&internal, &step, 1, records).await.0, StatusCode::OK);
    let mut first = result(5, "fixture.concurrent");
    first["artifacts"] = json!([full]);
    let mut second = first.clone();
    second["invocation"] = json!(6);
    let (left, right) = tokio::join!(
        post_results(&internal, &step, 1, vec![first]),
        post_results(&internal, &step, 1, vec![second]),
    );
    assert!(
        matches!(
            (left.0, right.0),
            (StatusCode::OK, StatusCode::BAD_REQUEST) | (StatusCode::BAD_REQUEST, StatusCode::OK)
        ),
        "exactly one writer fits the last MiB: {left:?}, {right:?}"
    );
    let bytes: i64 = sqlx::query_scalar(
        "select sum(bytes)::bigint from run_tool_artifact where step_id=$1::uuid and attempt=1",
    )
    .bind(&step)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(bytes, 16 * 1024 * 1024);
    assert_eq!(count_results(&pool, &step).await, 5, "the losing batch rolls back atomically");
}

#[tokio::test]
async fn concurrent_artifact_download_and_cleanup_never_return_partial_or_missing_content() {
    let (router, pool) = common::router_and_pool().await;
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_, run_id, step) = seed_run_and_step(&internal, &pool).await;
    let bytes = vec![0x5a; 1024 * 1024];
    let mut record = result(1, "fixture.binary");
    record["artifacts"] = json!([captured_artifact(&bytes)]);
    assert_eq!(post_results(&internal, &step, 1, vec![record.clone()]).await.0, StatusCode::OK);
    finish_run(&pool, run_id, "succeeded").await;
    let base = format!("/api/runs/{run_id}/steps/{step}/tools");
    let download = format!("{base}/1/artifacts/1?attempt=1");
    let cleanup = format!("{base}?attempt=1");
    let (response, deleted) = tokio::join!(
        raw_get(&router, &download, &auditor),
        common::request(
            &router,
            "DELETE",
            &cleanup,
            Some(&admin),
            Some(json!({"confirm_run_id": run_id.to_string()})),
        ),
    );
    assert_eq!(deleted.0, StatusCode::NO_CONTENT);
    match response.status() {
        StatusCode::OK => {
            assert_eq!(response.into_body().collect().await.unwrap().to_bytes().as_ref(), bytes);
        }
        StatusCode::GONE => {}
        other => panic!("download must linearize before or after cleanup, not return {other}"),
    }
    assert_eq!(raw_get(&router, &download, &auditor).await.status(), StatusCode::GONE);
    assert_eq!(post_results(&internal, &step, 1, vec![record]).await.0, StatusCode::GONE);
    assert_eq!(count_results(&pool, &step).await, 0);
    let count: i64 =
        sqlx::query_scalar("select count(*) from run_tool_artifact where step_id=$1::uuid")
            .bind(&step)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
}

/// Opens (or replays) one attempt of the fixture step through the real journal
/// route and returns the canonical step UUID. The route is idempotent on
/// `(run, node_id, phase)`, so a later attempt for the same node reuses the
/// step and only adds an attempt row.
async fn open_step(
    internal: &Router,
    temporal_run_id: &str,
    attempt: i32,
    max_attempts: i32,
) -> String {
    let (status, body) = common::request_with_bearer_and_body(
        internal,
        "POST",
        &format!("/internal/runs/{temporal_run_id}/journal/open"),
        Some(TOKEN),
        json!({
            "node_id": NODE_ID,
            "phase": "execution",
            "name": STEP_NAME,
            "attempt": attempt,
            "max_attempts": max_attempts,
            "started_at": "2026-01-01T00:00:00Z",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the step must open: {body}");
    body["step_id"].as_str().expect("the open response carries a step_id").to_owned()
}

/// Seeds one run plus a recorded attempt-1 step through the internal routes and
/// returns `(temporal_run_id, run_id, step_id)`.
async fn seed_run_and_step(
    internal: &Router,
    pool: &sqlx::PgPool,
) -> (String, sqlx::types::Uuid, String) {
    let temporal_run_id = format!("tool-results-{}", common::unique_suffix());
    let (status, _) = common::request_with_bearer_and_body(
        internal,
        "POST",
        "/internal/runs",
        Some(TOKEN),
        run_body(&temporal_run_id, "running"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the run must be reported first");
    let step_id = open_step(internal, &temporal_run_id, 1, 1).await;
    let run_id: sqlx::types::Uuid =
        sqlx::query_scalar("select id from run where temporal_run_id = $1")
            .bind(&temporal_run_id)
            .fetch_one(pool)
            .await
            .expect("the run is readable");
    (temporal_run_id, run_id, step_id)
}

async fn finish_run(pool: &sqlx::PgPool, run_id: sqlx::types::Uuid, status: &str) {
    sqlx::query("update run set status = $2, finished_at = now() where id = $1")
        .bind(run_id)
        .bind(status)
        .execute(pool)
        .await
        .expect("the run status is updated");
}

async fn post_results(
    internal: &Router,
    step_id: &str,
    attempt: i32,
    results: Vec<Value>,
) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(
        internal,
        "POST",
        &format!("/internal/journal/steps/{step_id}/tools"),
        Some(TOKEN),
        json!({ "attempt": attempt, "results": results }),
    )
    .await
}

async fn raw_get(router: &Router, path: &str, cookie: &str) -> Response {
    router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(path)
                .header(COOKIE, cookie)
                .body(Body::empty())
                .expect("the request is well formed"),
        )
        .await
        .expect("the router is infallible")
}

async fn count_results(pool: &sqlx::PgPool, step_id: &str) -> i64 {
    sqlx::query_scalar("select count(*) from run_tool_result where step_id = $1::uuid")
        .bind(step_id)
        .fetch_one(pool)
        .await
        .expect("run_tool_result is readable")
}

#[tokio::test]
async fn roundtrip_lists_summaries_and_downloads_streams() {
    let (router, pool) = common::router_and_pool().await;
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_temporal_run_id, run_id, step_id) = seed_run_and_step(&internal, &pool).await;

    let (status, body) = post_results(
        &internal,
        &step_id,
        1,
        vec![result(2, "fixture.second"), result(1, "fixture.first")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accepted"], 2, "{body}");

    let (status, page) = common::request(
        &router,
        "GET",
        &format!("/api/runs/{run_id}/steps/{step_id}/tools?attempt=1"),
        Some(&auditor),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["run_id"], run_id.to_string());
    assert_eq!(page["step_id"], step_id);
    assert_eq!(page["attempt"], 1);
    assert_eq!(page["cleaned_at"], Value::Null);
    let items = page["items"].as_array().expect("items");
    assert_eq!(items.len(), 2);
    // Ascending invocation, regardless of arrival order.
    assert_eq!(items[0]["invocation"], 1);
    assert_eq!(items[0]["tool"], "fixture.first");
    assert_eq!(items[1]["invocation"], 2);
    // Summaries carry byte counts, never the streams themselves.
    assert_eq!(items[0]["stdout_bytes"], "hello stdout".len());
    assert_eq!(items[0]["stderr_bytes"], "hello stderr".len());
    assert!(items[0].get("stdout").is_none(), "no raw stdout in the summary");
    assert!(items[0].get("stderr").is_none(), "no raw stderr in the summary");

    let response = raw_get(
        &router,
        &format!("/api/runs/{run_id}/steps/{step_id}/tools/1/output?attempt=1&stream=stdout"),
        &auditor,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get("content-type").expect("content type").to_str().expect("ascii"),
        "text/plain; charset=utf-8"
    );
    assert_eq!(
        response
            .headers()
            .get("x-content-type-options")
            .expect("nosniff header")
            .to_str()
            .expect("ascii"),
        "nosniff"
    );
    let disposition = response
        .headers()
        .get("content-disposition")
        .expect("disposition")
        .to_str()
        .expect("ascii")
        .to_owned();
    assert!(disposition.contains("attachment;"), "{disposition}");
    assert!(disposition.contains(&run_id.to_string()), "filename names the run: {disposition}");
    assert!(!disposition.contains(&step_id), "filename must not name the step: {disposition}");
    let bytes = response.into_body().collect().await.expect("body").to_bytes();
    assert_eq!(std::str::from_utf8(&bytes).expect("utf8"), "hello stdout");

    // The download is audited against the run.
    let audited: bool = sqlx::query_scalar(
        "select exists(select 1 from audit_event where action = $1 and run_id = $2)",
    )
    .bind("run.tools.download")
    .bind(run_id)
    .fetch_one(&pool)
    .await
    .expect("audit_event is readable");
    assert!(audited, "a download writes an audit event");
}

#[tokio::test]
async fn exact_retry_is_idempotent_and_conflict_is_409() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_temporal_run_id, _run_id, step_id) = seed_run_and_step(&internal, &pool).await;

    let batch = vec![result(1, "fixture.first")];
    let (status, body) = post_results(&internal, &step_id, 1, batch.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accepted"], 1, "{body}");

    // The same identity with identical content: no new row, `accepted` 0.
    let (status, body) = post_results(&internal, &step_id, 1, batch).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accepted"], 0, "an exact retry is not a new result: {body}");

    // The same identity with different content: 409, nothing changes.
    let mut conflict = result(1, "fixture.first");
    conflict["stdout"] = json!("different stdout");
    let (status, _) = post_results(&internal, &step_id, 1, vec![conflict]).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let stdout: String = sqlx::query_scalar(
        "select stdout from run_tool_result where step_id = $1::uuid \
         and attempt = 1 and invocation = 1",
    )
    .bind(&step_id)
    .fetch_one(&pool)
    .await
    .expect("the stored row is readable");
    assert_eq!(stdout, "hello stdout", "a conflict leaves the stored row intact");
}

#[tokio::test]
async fn a_bad_result_fails_the_whole_batch() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_temporal_run_id, _run_id, step_id) = seed_run_and_step(&internal, &pool).await;

    // The valid result must not be stored: the batch is all-or-nothing.
    let (status, _) = post_results(
        &internal,
        &step_id,
        1,
        vec![result(1, "fixture.ok"), result(0, "fixture.bad")],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(count_results(&pool, &step_id).await, 0, "a rejected batch writes nothing");

    for (label, bad) in [
        ("invocation above the cap", result(65, "fixture.tool")),
        ("exit code missing for completed", {
            let mut r = result(1, "fixture.tool");
            r["exit_code"] = Value::Null;
            r
        }),
        ("exit code on canceled", {
            let mut r = result(1, "fixture.tool");
            r["outcome"] = json!("canceled");
            r
        }),
        ("finish before start", {
            let mut r = result(1, "fixture.tool");
            r["finished_at"] = json!("2025-12-31T23:59:59Z");
            r
        }),
        ("unknown outcome", {
            let mut r = result(1, "fixture.tool");
            r["outcome"] = json!("exploded");
            r
        }),
        ("tool with whitespace", result(1, "bad tool")),
        ("blank tool", result(1, "   ")),
        ("nul byte in a stream", {
            let mut r = result(1, "fixture.tool");
            r["stdout"] = json!("before\0after");
            r
        }),
        ("oversized stream", {
            let mut r = result(1, "fixture.tool");
            r["stdout"] = json!("a".repeat(64 * 1024 + 1));
            r
        }),
        ("raw exception text as a category", {
            let mut r = result(1, "fixture.tool");
            r["capture_errors"] = json!(["Traceback: boom at line 3"]);
            r
        }),
    ] {
        let (status, body) = post_results(&internal, &step_id, 1, vec![bad]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {body}");
    }

    // Too many and too few results, and a bad attempt.
    let (status, _) = post_results(
        &internal,
        &step_id,
        1,
        vec![
            result(1, "fixture.a"),
            result(2, "fixture.b"),
            result(3, "fixture.c"),
            result(4, "fixture.d"),
            result(5, "fixture.e"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "at most 4 per batch");
    let (status, _) = post_results(&internal, &step_id, 1, vec![]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "at least 1 per batch");
    let (status, _) = post_results(&internal, &step_id, 0, vec![result(1, "fixture.a")]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "attempt must be positive");
    assert_eq!(count_results(&pool, &step_id).await, 0, "still nothing stored");
}

#[tokio::test]
async fn unknown_run_and_step_are_404() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let internal = common::internal_router(pool.clone(), TOKEN);

    // The journal route still addresses the run by its temporal id; a run that
    // was never reported is a 404 before any step is opened.
    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/runs/no-such-run/journal/open",
        Some(TOKEN),
        json!({
            "node_id": NODE_ID,
            "phase": "execution",
            "name": STEP_NAME,
            "attempt": 1,
            "max_attempts": 1,
            "started_at": "2026-01-01T00:00:00Z",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "unknown run: {body}");

    // An ingest addressed by a step UUID that no run_step carries is a 404.
    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/journal/steps/22222222-2222-4222-8222-222222222222/tools",
        Some(TOKEN),
        json!({"attempt": 1, "results": [result(1, "fixture.a")]}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "unknown step: {body}");
}

#[tokio::test]
async fn reads_are_guarded_and_attempt_is_required() {
    let (router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_temporal_run_id, run_id, step_id) = seed_run_and_step(&internal, &pool).await;
    let (status, _) = post_results(&internal, &step_id, 1, vec![result(1, "fixture.a")]).await;
    assert_eq!(status, StatusCode::OK);

    let list = format!("/api/runs/{run_id}/steps/{step_id}/tools?attempt=1");
    common::assert_unauthorized(&router, "GET", &list).await;

    let no_permissions = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;
    common::assert_forbidden(&router, &no_permissions, "GET", &list).await;

    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    common::assert_bad_request(
        &router,
        &format!("/api/runs/{run_id}/steps/{step_id}/tools"),
        &auditor,
    )
    .await;
    common::assert_bad_request(
        &router,
        &format!("/api/runs/{run_id}/steps/{step_id}/tools?attempt=0"),
        &auditor,
    )
    .await;
    common::assert_bad_request(
        &router,
        &format!("/api/runs/{run_id}/steps/{step_id}/tools/1/output?attempt=1&stream=sideways"),
        &auditor,
    )
    .await;
    let (status, _) = common::request(
        &router,
        "GET",
        &format!("/api/runs/{run_id}/steps/{step_id}/tools?attempt=1"),
        Some(&auditor),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn cleanup_needs_permission_a_finished_run_and_exact_confirmation() {
    let (router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_temporal_run_id, run_id, step_id) = seed_run_and_step(&internal, &pool).await;
    let (status, _) = post_results(&internal, &step_id, 1, vec![result(1, "fixture.a")]).await;
    assert_eq!(status, StatusCode::OK);

    let operator = common::authenticated_cookie(&router, &pool, "urm-operator").await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let delete_path = format!("/api/runs/{run_id}/steps/{step_id}/tools?attempt=1");
    let confirm = json!({ "confirm_run_id": run_id.to_string() });

    // The operator holds runs.read/runs.cancel but not runs.tools.cleanup.
    let (status, _) =
        common::request(&router, "DELETE", &delete_path, Some(&operator), Some(confirm.clone()))
            .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "cleanup needs its own permission");

    // A running run cannot be cleaned.
    let (status, _) =
        common::request(&router, "DELETE", &delete_path, Some(&admin), Some(confirm.clone())).await;
    assert_eq!(status, StatusCode::CONFLICT, "a running run refuses cleanup");

    // A mismatched confirmation is a 400.
    finish_run(&pool, run_id, "succeeded").await;
    let (status, _) = common::request(
        &router,
        "DELETE",
        &delete_path,
        Some(&admin),
        Some(json!({ "confirm_run_id": "11111111-1111-4111-8111-111111111111" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "confirmation must match the run");

    // The right confirmation cleans the attempt and audits it.
    let (status, _) =
        common::request(&router, "DELETE", &delete_path, Some(&admin), Some(confirm.clone())).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(count_results(&pool, &step_id).await, 0, "the attempt's results are gone");
    let audited: bool = sqlx::query_scalar(
        "select exists(select 1 from audit_event where action = $1 and run_id = $2)",
    )
    .bind("run.tools.cleaned")
    .bind(run_id)
    .fetch_one(&pool)
    .await
    .expect("audit_event is readable");
    assert!(audited, "cleanup is audited against the run");

    // Repeating the same cleanup is still 204.
    let (status, _) =
        common::request(&router, "DELETE", &delete_path, Some(&admin), Some(confirm)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "a repeat cleanup is a no-op 204");

    // The attempt now reads as cleaned, and the download is a 410.
    let (status, page) = common::request(
        &router,
        "GET",
        &format!("/api/runs/{run_id}/steps/{step_id}/tools?attempt=1"),
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(page["cleaned_at"] != Value::Null, "cleaned_at records the cleanup");
    assert!(
        page["items"].as_array().expect("items").is_empty(),
        "cleaned items array should be empty"
    );

    let response = raw_get(
        &router,
        &format!("/api/runs/{run_id}/steps/{step_id}/tools/1/output?attempt=1&stream=stdout"),
        &admin,
    )
    .await;
    assert_eq!(response.status(), StatusCode::GONE, "a cleaned attempt is gone");
}

#[tokio::test]
async fn cleanup_fences_a_late_retry_and_a_concurrent_write() {
    let (router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (temporal_run_id, run_id, step_id) = seed_run_and_step(&internal, &pool).await;
    let (status, _) = post_results(&internal, &step_id, 1, vec![result(1, "fixture.a")]).await;
    assert_eq!(status, StatusCode::OK);
    finish_run(&pool, run_id, "succeeded").await;

    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let confirm = json!({ "confirm_run_id": run_id.to_string() });
    let (status, _) = common::request(
        &router,
        "DELETE",
        &format!("/api/runs/{run_id}/steps/{step_id}/tools?attempt=1"),
        Some(&admin),
        Some(confirm),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // A late retry cannot resurrect the attempt: the fence answers 410.
    let (status, _) = post_results(&internal, &step_id, 1, vec![result(1, "fixture.a")]).await;
    assert_eq!(status, StatusCode::GONE, "a late retry is fenced off");
    assert_eq!(count_results(&pool, &step_id).await, 0, "the fence cannot be recreated through");

    // The same race, run concurrently: whichever writer wins the run_step lock,
    // no result survives the cleanup.
    let (status, _) = post_results(&internal, &step_id, 1, vec![result(1, "fixture.b")]).await;
    assert_eq!(status, StatusCode::GONE, "the attempt stays fenced");

    // Attempt 2 is a distinct retry and must be recorded before ingest.
    let attempt_two = open_step(&internal, &temporal_run_id, 2, 2).await;
    assert_eq!(attempt_two, step_id, "the same node and phase reuse the step");
    let late = post_results(&internal, &step_id, 2, vec![result(1, "fixture.c")]);
    let cleanup_path = format!("/api/runs/{run_id}/steps/{step_id}/tools?attempt=2");
    let cleanup = common::request(
        &router,
        "DELETE",
        &cleanup_path,
        Some(&admin),
        Some(json!({ "confirm_run_id": run_id.to_string() })),
    );
    let ((late_status, late_body), (cleanup_status, _)) = tokio::join!(late, cleanup);
    assert!(
        late_status == StatusCode::OK || late_status == StatusCode::GONE,
        "a racing write is either stored-then-deleted or fenced: {late_status} {late_body}"
    );
    assert_eq!(cleanup_status, StatusCode::NO_CONTENT);
    assert_eq!(
        count_results(&pool, &step_id).await,
        0,
        "no concurrent write survives the cleanup fence"
    );
}

#[tokio::test]
async fn capture_error_categories_are_a_finite_allowlist() {
    let (router, pool) = common::router_and_pool().await;
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_temporal_run_id, run_id, step_id) = seed_run_and_step(&internal, &pool).await;

    // A category from the worker's finite list is accepted and round-trips.
    let mut known = result(1, "fixture.tool");
    known["capture_errors"] = json!(["reader_failed"]);
    let (status, body) = post_results(&internal, &step_id, 1, vec![known]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accepted"], 1, "{body}");
    let (_, page) = common::request(
        &router,
        "GET",
        &format!("/api/runs/{run_id}/steps/{step_id}/tools?attempt=1"),
        Some(&auditor),
        None,
    )
    .await;
    assert_eq!(page["items"][0]["capture_errors"], json!(["reader_failed"]));

    // Any name outside the list — including raw exception text — is a 400.
    for name in ["not_a_category", "Traceback: boom at line 3", "reader_failed extra"] {
        let mut bad = result(2, "fixture.tool");
        bad["capture_errors"] = json!([name]);
        let (status, body) = post_results(&internal, &step_id, 1, vec![bad]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {body}");
    }

    // A batch mixing a known and an unknown name is rejected atomically.
    let (_, _, other_step_id) = seed_run_and_step(&internal, &pool).await;
    let mut mixed_known = result(1, "fixture.tool");
    mixed_known["capture_errors"] = json!(["drain_timeout"]);
    let mut mixed_bad = result(2, "fixture.tool");
    mixed_bad["capture_errors"] = json!(["nope"]);
    let (status, _) = post_results(&internal, &step_id, 2, vec![mixed_known, mixed_bad]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        count_results(&pool, &other_step_id).await,
        0,
        "a rejected mixed batch writes nothing"
    );
}

#[tokio::test]
async fn a_maximal_text_batch_fits_the_tool_body_limit() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_temporal_run_id, _run_id, step_id) = seed_run_and_step(&internal, &pool).await;

    // Four maximal text results still roundtrip when no binary data is attached.
    let chunk = "a".repeat(64 * 1024);
    let mut batch = Vec::new();
    for invocation in 1..=4 {
        let mut r = result(invocation, "fixture.tool");
        r["stdout"] = json!(chunk);
        r["stderr"] = json!(chunk);
        batch.push(r);
    }
    let (status, body) = post_results(&internal, &step_id, 1, batch).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accepted"], 4, "{body}");
    assert_eq!(count_results(&pool, &step_id).await, 4);
    let stored: i32 = sqlx::query_scalar(
        "select max(octet_length(stdout)) from run_tool_result where step_id = $1::uuid",
    )
    .bind(&step_id)
    .fetch_one(&pool)
    .await
    .expect("run_tool_result is readable");
    assert_eq!(stored, 64 * 1024, "a maximal stream is stored whole");
}

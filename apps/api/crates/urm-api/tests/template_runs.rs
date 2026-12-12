//! Integration tests for `POST /api/templates/{name}/run`,
//! `POST /api/templates/{name}/dry-run` and the graph template body — the
//! `rbac::Guard<RunsStart>`-guarded template execution and the run identity
//! fields every run query now carries.
//!
//! Session fabrication follows `tests/templates_crud.rs`'s technique. Template
//! names are unique per test — the tables are shared by every test binary
//! running concurrently against one Postgres and are never cleaned.

use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Request, StatusCode},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt as _;

mod common;

const TOKEN: &str = "dry-trace-retry-test-token-0123456789abcdef";

#[tokio::test]
async fn keycloak_process_requires_access_manage_on_both_start_routes() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let role = format!("keycloak-runner-{}", common::unique_suffix());
    sqlx::query("insert into role(name) values($1)").bind(&role).execute(&pool).await.unwrap();
    sqlx::query("insert into role_permission(role_id,permission_id) select r.id,p.id from role r cross join permission p where r.name=$1 and p.name='runs.start'")
        .bind(&role).execute(&pool).await.unwrap();
    let runner = common::authenticated_cookie(&router, &pool, &role).await;
    common::register_action(&pool, "keycloak-policy-fixture", "keycloak.reset_otp", json!({}))
        .await;
    let name = format!("keycloak-policy-{}", common::unique_suffix());
    create_published_template(
        &router,
        &pool,
        &admin,
        &name,
        one_action_graph("keycloak.reset_otp", &json!({})),
        common::empty_launch_form(),
    )
    .await;
    for (path, inputs) in [
        (format!("/api/templates/{name}/run"), json!({"expected_revision": 2})),
        ("/api/runs".to_owned(), json!({"template":name,"expected_revision":2,"variables":{}})),
    ] {
        let (status, _) =
            common::request(&router, "POST", &path, Some(&runner), Some(inputs)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let queued: i64 =
        sqlx::query_scalar("select count(*) from template_run_request where template_name=$1")
            .bind(&name)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(queued, 0);
    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/run"),
        Some(&admin),
        Some(json!({"expected_revision": 2})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{response}");
}

/// A one-action graph: the action completes through its terminal edge.
fn one_action_graph(action: &str, inputs: &Value) -> Value {
    json!({
        "schema_version": 1,
        "start": "lookup",
        "nodes": [
            { "id": "lookup", "type": "action", "action": action, "inputs": inputs },
        ],
        "edges": [{ "from": "lookup", "to": null }],
    })
}

/// Creates a template under a unique name and publishes its current revision. The
/// one action every graph here names is registered first, so the save gate
/// accepts it. URM-159 requires the publication to carry an explicit inline
/// launch form; `launch_form` is the caller's frozen schema.
async fn create_published_template(
    router: &Router,
    pool: &PgPool,
    cookie: &str,
    name: &str,
    body: Value,
    launch_form: Value,
) {
    common::register_action(pool, "template-run-test-fixture", "directory.find_user", json!({}))
        .await;
    let mut body = body;
    body.as_object_mut()
        .expect("a graph body is an object")
        .insert("launch_form".to_owned(), launch_form);
    let (status, response) = common::request(
        router,
        "POST",
        "/api/templates",
        Some(cookie),
        Some(json!({ "name": name, "body": body })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    let (status, response) = common::request(
        router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(cookie),
        Some(json!({"expected_revision": response["revision"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
}

/// The frozen launch form for the `{{ form.login }}` fixture in this binary.
fn login_launch_form() -> Value {
    common::inline_launch_form(
        json!({ "login": { "type": "string", "title": "Login" } }),
        json!(["login"]),
    )
}

/// Stable authoring identity copied into accepted requests.
async fn template_id(pool: &PgPool, name: &str) -> sqlx::types::Uuid {
    sqlx::query_scalar("select id from template where name = $1 and published")
        .bind(name)
        .fetch_one(pool)
        .await
        .expect("the published template exists")
}

async fn post_text(router: &Router, cookie: &str, path: &str, body: Value) -> (StatusCode, String) {
    common::request_text(router, "POST", path, Some(cookie), Some(body)).await
}

async fn pending_contains(internal: &Router, request: sqlx::types::Uuid) -> bool {
    let (status, pending) =
        common::request_with_bearer(internal, "/internal/template-runs/pending", Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK);
    pending["requests"]
        .as_array()
        .expect("pending requests")
        .iter()
        .any(|row| row["id"] == request.to_string())
}

#[tokio::test]
async fn dry_terminal_report_keeps_trace_retry_pending_until_explicit_finish() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("dry-trace-retry-{}", common::unique_suffix());
    create_published_template(
        &router,
        &pool,
        &cookie,
        &name,
        common::minimal_graph(),
        common::empty_launch_form(),
    )
    .await;
    let (status, detail) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/dry-run"),
        Some(&cookie),
        Some(json!({"expected_revision": 2})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{detail}");
    let run = detail["run"]["temporal_run_id"].as_str().expect("concrete dry identity");
    let request: sqlx::types::Uuid =
        sqlx::query_scalar("select template_run_request_id from run where temporal_run_id=$1")
            .bind(run)
            .fetch_one(&pool)
            .await
            .expect("request provenance");
    sqlx::query("update template_run_request set created_at=(select min(created_at)-interval '1 second' from template_run_request) where id=$1")
        .bind(request).execute(&pool).await.expect("fixture is in bounded pending page");
    let internal = common::internal_router(pool.clone(), TOKEN);
    let report = json!({"temporal_workflow_id":format!("dry-run/{run}"),"temporal_run_id":run,
        "workflow_type":"urm.run-template","status":"succeeded","started_at":"2026-10-01T00:00:00Z",
        "finished_at":"2026-10-01T00:01:00Z","is_dry_run":true,"template_name":name,
        "template_revision":2,"template_run_request_id":request});
    let (status, frozen) = common::request_with_bearer_and_body(&internal,"POST",&format!("/internal/template-runs/{request}/dry-result"),Some(TOKEN),json!({"run":report,"steps":{"temporal_run_id":run,"steps":[{"node_id":"done","name":"done","status":"succeeded","started_at":"2026-10-01T00:00:00Z","finished_at":"2026-10-01T00:00:00Z","detail":"Dry run step completed","inputs":null,"outputs":null,"attempt":1,"max_attempts":1}]}})).await;
    assert_eq!(status, StatusCode::OK, "{frozen}");
    let report = frozen["run"].clone();
    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/runs",
        Some(TOKEN),
        report.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stored: String = sqlx::query_scalar("select status from template_run_request where id=$1")
        .bind(request)
        .fetch_one(&pool)
        .await
        .expect("request state");
    assert_eq!(stored, "pending", "terminal run telemetry must not lose the pending trace retry");
    let opening = json!({"node_id":"done","name":"done","phase":"execution","attempt":1,"max_attempts":1,"started_at":"2026-10-01T00:00:00Z"});
    let mut invalid = opening.clone();
    invalid["phase"] = json!("invalid");
    let path = format!("/internal/runs/{run}/journal/open");
    let (status, _) =
        common::request_with_bearer_and_body(&internal, "POST", &path, Some(TOKEN), invalid).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(pending_contains(&internal, request).await);
    let (status, _) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/runs",
        Some(TOKEN),
        report,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "same terminal run report can retry while trace is pending");
    let (status, opened) =
        common::request_with_bearer_and_body(&internal, "POST", &path, Some(TOKEN), opening).await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    let step = opened["step_id"].as_str().expect("step identity");
    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/journal/steps/{step}/attempts/1/close"),
        Some(TOKEN),
        json!({"status":"succeeded","finished_at":"2026-10-01T00:00:00Z","detail":"Dry run step completed"}),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/template-runs/{request}/finished"),
        Some(TOKEN),
        json!({"status":"succeeded"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!pending_contains(&internal, request).await);
}

#[tokio::test]
async fn run_without_a_session_is_unauthorized() {
    let (router, _pool) = common::router_and_pool().await;

    let (status, _body) = common::request(
        &router,
        "POST",
        "/api/templates/whatever/run",
        None,
        Some(json!({ "expected_revision": 2,  "variables": {} })),
    )
    .await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn run_without_runs_start_is_forbidden() {
    let (router, pool) = common::router_and_pool().await;
    // `urm-readonly` carries `runs.read` but not `runs.start` (0019 grants it to
    // admin only).
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;

    let (status, _body) = common::request(
        &router,
        "POST",
        "/api/templates/whatever/run",
        Some(&cookie),
        Some(json!({ "expected_revision": 2,  "variables": {} })),
    )
    .await;

    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn run_an_unknown_template_is_not_found() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-template-run-missing-{}", common::unique_suffix());

    let (status, body) = post_text(
        &router,
        &cookie,
        &format!("/api/templates/{name}/run"),
        json!({"expected_revision": 2}),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn run_a_draft_template_is_conflict() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-template-run-draft-{}", common::unique_suffix());
    // A newly created current definition is a draft and cannot run.
    let (status, response) = common::request(
        &router,
        "POST",
        "/api/templates",
        Some(&cookie),
        Some(json!({ "name": name, "body": common::minimal_graph() })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{response}");

    let (status, body) = post_text(
        &router,
        &cookie,
        &format!("/api/templates/{name}/run"),
        json!({"expected_revision": 2}),
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

/// A body without graph nodes is rejected at create and cannot be launched.
#[tokio::test]
async fn a_body_without_graph_nodes_is_rejected_at_create_and_cannot_run() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-template-run-missing-nodes-{}", common::unique_suffix());
    let (status, response) = common::request(
        &router,
        "POST",
        "/api/templates",
        Some(&cookie),
        Some(json!({
            "name": name,
            "body": { "schema_version": 1, "variables": [], "steps": [
                { "id": "lookup", "action": "directory.find_user", "params": {} }
            ] },
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    let violations = response["violations"].as_array().expect("violations is an array");
    assert!(
        violations.iter().any(|violation| {
            violation["code"] == "nodes_not_array" && violation["path"] == "/nodes"
        }),
        "{response}"
    );
    assert_eq!(response["message"], violations[0]["message"], "{response}");

    let (status, body) = post_text(
        &router,
        &cookie,
        &format!("/api/templates/{name}/run"),
        json!({"expected_revision": 2}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn a_real_run_keeps_its_accepted_snapshot_after_current_edit() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, principal) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let name = format!("test-template-run-real-{}", common::unique_suffix());
    let mut body = one_action_graph("directory.find_user", &json!({ "login": "{{ form.login }}" }));
    body["launch_form"] = login_launch_form();
    create_published_template(&router, &pool, &cookie, &name, body.clone(), login_launch_form())
        .await;
    let template_id = template_id(&pool, &name).await;

    let (status, response) = post_text(
        &router,
        &cookie,
        &format!("/api/templates/{name}/run"),
        json!({ "expected_revision": 2, "variables": { "login": "jdoe" } }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{response}");
    let response: Value = serde_json::from_str(&response).expect("the 202 body is JSON");
    assert_eq!(response["template_name"], name, "{response}");
    assert_eq!(response["template_revision"], 2, "{response}");
    assert_eq!(response["dry_run"], false, "{response}");
    assert_eq!(response["status"], "pending", "{response}");
    assert!(response["id"].is_string(), "{response}");
    assert!(response["created_at"].is_string(), "{response}");

    let (dry_run, stored_body, stored_variables, stored_status, stored_template): (
        bool,
        String,
        Value,
        String,
        sqlx::types::Uuid,
    ) = sqlx::query_as(
        "select dry_run, body::text as body, variables, status, template_id \
         from template_run_request where id = $1::uuid",
    )
    .bind(response["id"].as_str().expect("id is a string"))
    .fetch_one(&pool)
    .await
    .expect("the request row exists");
    assert!(!dry_run, "a real run request must not be a dry run");
    assert_eq!(
        serde_json::from_str::<Value>(&stored_body).expect("stored body is JSON"),
        body,
        "the body snapshot must be stored"
    );
    assert_eq!(stored_variables, json!({ "login": "jdoe" }), "the variables must be stored");
    assert_eq!(stored_status, "pending");
    assert_eq!(stored_template, template_id, "the request retains the stable template identity");
    let request_id = response["id"].as_str().expect("request id");
    let accepted: (Value, Value, Value, i64) = sqlx::query_as(
        "select body, execution_manifest, variables, template_revision from template_run_request where id=$1::uuid",
    ).bind(request_id).fetch_one(&pool).await.expect("accepted snapshot");
    let mut edited = body.clone();
    edited["nodes"][0]["inputs"]["login"] = json!("other-login");
    let (status, current) = common::request(
        &router,
        "PUT",
        &format!("/api/templates/{name}"),
        Some(&cookie),
        Some(json!({"expected_revision":2,"body":edited})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{current}");
    assert_eq!(current["published"], false);
    let retained: (Value, Value, Value, i64) = sqlx::query_as(
        "select body, execution_manifest, variables, template_revision from template_run_request where id=$1::uuid",
    ).bind(request_id).fetch_one(&pool).await.expect("retained snapshot");
    assert_eq!(retained, accepted, "editing current authoring cannot change accepted execution");
    let run = format!("manual-{}", common::unique_suffix());
    let internal =
        common::internal_router(pool.clone(), "template-identity-test-token-0123456789abcdef");
    let (status, result) = common::request_with_bearer_and_body(&internal,"POST","/internal/runs",
        Some("template-identity-test-token-0123456789abcdef"),json!({
            "temporal_workflow_id":format!("template-run-{request_id}"),"temporal_run_id":run,
            "workflow_type":"urm.run-template","status":"running","started_at":"2026-10-01T00:00:00Z",
            "template_name":name,"template_revision":2,"template_run_request_id":request_id,
        })).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let owner: sqlx::types::Uuid = sqlx::query_scalar("select q.requested_by_principal_id from run r join template_run_request q on q.id=r.template_run_request_id where r.temporal_run_id=$1")
        .bind(&run).fetch_one(&pool).await.expect("run initiator");
    assert_eq!(owner, principal, "initiator comes from the API request, not a worker actor field");
    assert!(
        sqlx::query("delete from principal where id=$1")
            .bind(principal)
            .execute(&pool)
            .await
            .is_err(),
        "execution initiator cannot be erased"
    );
}

#[tokio::test]
async fn a_dry_run_materialises_a_run_and_queues_it_for_the_worker() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, principal) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let name = format!("test-template-run-dry-{}", common::unique_suffix());
    create_published_template(
        &router,
        &pool,
        &cookie,
        &name,
        one_action_graph("directory.find_user", &json!({ "login": "{{ form.login }}" })),
        login_launch_form(),
    )
    .await;

    let (status, detail) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/dry-run"),
        Some(&cookie),
        Some(json!({ "expected_revision": 2,  "variables": { "login": "jdoe" } })),
    )
    .await;

    assert_eq!(status, StatusCode::ACCEPTED, "{detail}");
    assert_eq!(detail["run"]["is_dry_run"], true, "{detail}");
    assert_eq!(detail["run"]["template_name"], name, "{detail}");
    assert_eq!(detail["run"]["template_revision"], 2, "{detail}");
    assert_eq!(detail["run"]["workflow_type"], "urm.run-template", "{detail}");
    // The API only opens the run; the worker's interpreter core fills the trace,
    // so the steps are empty until it reports.
    assert_eq!(detail["run"]["status"], "running", "{detail}");
    assert!(
        detail["run"]["template_run_request_id"].is_string(),
        "a dry run must name its immutable execution request: {detail}"
    );
    assert!(
        detail["steps"].as_array().expect("steps is an array").is_empty(),
        "the API no longer plans steps synchronously: {detail}"
    );
    let run_id = detail["run"]["temporal_run_id"]
        .as_str()
        .expect("the API names the run the worker reports against");

    // The queued request is the worker's signal: `dry_run = true` routes it to
    // the in-process core, never a workflow, and `temporal_run_id` names the run.
    let (dry_run, status, temporal_run_id, revision): (bool, String, Option<String>, i64) =
        sqlx::query_as(
            "select dry_run, status, temporal_run_id, template_revision \
         from template_run_request where template_name = $1",
        )
        .bind(&name)
        .fetch_one(&pool)
        .await
        .expect("the dry run queues exactly one request");
    assert!(dry_run, "a dry run must queue a request marked dry_run = true");
    assert_eq!(status, "pending");
    assert_eq!(temporal_run_id.as_deref(), Some(run_id));
    assert_eq!(revision, 2, "the request records the accepted revision");
    let (queued_manifest, published_manifest): (Value, Value) = sqlx::query_as(
        "select request.execution_manifest, current.execution_manifest \
         from template_run_request request \
         join template current on current.id = request.template_id \
         where request.template_name = $1",
    )
    .bind(&name)
    .fetch_one(&pool)
    .await
    .expect("the queued request names its publication");
    assert_eq!(published_manifest["state"], "pinned");
    assert_eq!(
        queued_manifest, published_manifest,
        "the worker must receive the publication's complete execution identity, including its form"
    );
    let (request_id, owner): (sqlx::types::Uuid,sqlx::types::Uuid) = sqlx::query_as("select q.id,q.requested_by_principal_id from run r join template_run_request q on q.id=r.template_run_request_id where r.temporal_run_id=$1")
        .bind(run_id).fetch_one(&pool).await.expect("dry-run provenance exists at enqueue");
    assert_eq!(owner, principal);
    let internal =
        common::internal_router(pool.clone(), "template-identity-test-token-0123456789abcdef");
    let report = json!({
        "temporal_workflow_id":format!("dry-run/{run_id}"),"temporal_run_id":run_id,
        "workflow_type":"urm.run-template","status":"succeeded","started_at":"2026-10-01T00:00:00Z",
        "finished_at":"2026-10-01T00:01:00Z","is_dry_run":true,"template_name":name,
        "template_revision":2,"template_run_request_id":request_id,
    });
    let (status, frozen) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/template-runs/{request_id}/dry-result"),
        Some("template-identity-test-token-0123456789abcdef"),
        json!({"run":report,"steps":{"temporal_run_id":run_id,"steps":[]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{frozen}");
    let (status, result) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/runs",
        Some("template-identity-test-token-0123456789abcdef"),
        frozen["run"].clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
}

#[tokio::test]
async fn the_run_summary_exposes_the_template_identity() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let name = format!("test-template-run-summary-{}", common::unique_suffix());
    let body = one_action_graph("directory.find_user", &json!({}));
    create_published_template(&router, &pool, &admin, &name, body, common::empty_launch_form())
        .await;

    let (status, detail) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/dry-run"),
        Some(&admin),
        Some(json!({"expected_revision": 2})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{detail}");
    let run_id = detail["run"]["id"].as_str().expect("id is a string").to_owned();

    let (status, detail) =
        common::request(&router, "GET", &format!("/api/runs/{run_id}"), Some(&auditor), None).await;

    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["run"]["is_dry_run"], true, "{detail}");
    assert_eq!(detail["run"]["template_name"], name, "{detail}");
    assert_eq!(detail["run"]["template_revision"], 2, "{detail}");
    assert!(detail["run"]["template_run_request_id"].is_string(), "{detail}");
    assert!(detail["run"].get("template_version_id").is_none(), "{detail}");
    assert!(
        detail["steps"].as_array().expect("steps is an array").is_empty(),
        "the worker has not reported the trace yet: {detail}"
    );
}

/// Posts `body` with the caller's `traceparent`, returning the response status
/// and headers — the run routes' trace behaviour is read from both.
async fn post_with_traceparent(
    router: &Router,
    path: &str,
    cookie: &str,
    traceparent: &str,
    body: Value,
) -> (StatusCode, HeaderMap) {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header("cookie", cookie)
        .header("content-type", "application/json")
        .header("traceparent", traceparent)
        .body(Body::from(serde_json::to_vec(&body).expect("the body serializes")))
        .expect("the request is well formed");
    let response = router.clone().oneshot(request).await.expect("the router is infallible");
    (response.status(), response.headers().clone())
}

fn traceparts(traceparent: &str) -> (String, String, String) {
    let parts: Vec<&str> = traceparent.split('-').collect();
    assert_eq!(parts.len(), 4, "a traceparent is version-trace-span-flags: {traceparent}");
    (parts[0].to_owned(), parts[1].to_owned(), parts[2].to_owned())
}

/// An accepted run keeps the trace it was accepted under: the API adopts the
/// caller's `traceparent`, answers in the same trace, and stores its own span
/// so the worker's execution can continue that trace. Both accepting inserts
/// (real request and dry run) do this.
#[tokio::test]
async fn accepted_runs_store_the_traceparent_they_joined() {
    urm_api::init_tracing();
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("traceparent-{}", common::unique_suffix());
    create_published_template(
        &router,
        &pool,
        &admin,
        &name,
        one_action_graph("directory.find_user", &json!({})),
        common::empty_launch_form(),
    )
    .await;
    let remote = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

    let (status, headers) = post_with_traceparent(
        &router,
        &format!("/api/templates/{name}/run"),
        &admin,
        remote,
        json!({"expected_revision": 2}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let real: Option<String> =
        sqlx::query_scalar("select traceparent from template_run_request where template_name=$1")
            .bind(&name)
            .fetch_one(&pool)
            .await
            .expect("the accepted request is readable");
    let real = real.expect("the accepted request carries the trace it joined");
    let (_, trace_id, span_id) = traceparts(&real);
    assert_eq!(trace_id, "4bf92f3577b34da6a3ce929d0e0e4736");
    assert_ne!(span_id, "00f067aa0ba902b7", "the API's own span, not the caller's");
    assert_eq!(
        headers.get("traceparent").and_then(|value| value.to_str().ok()),
        Some(real.as_str()),
        "the response names the same span the request stored"
    );

    let (status, _) = post_with_traceparent(
        &router,
        &format!("/api/templates/{name}/dry-run"),
        &admin,
        remote,
        json!({"expected_revision": 2}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let dry: Option<String> = sqlx::query_scalar(
        "select traceparent from template_run_request where template_name=$1 and dry_run",
    )
    .bind(&name)
    .fetch_one(&pool)
    .await
    .expect("the dry-run request is readable");
    let dry = dry.expect("the dry run carries the trace it joined");
    let (_, dry_trace_id, dry_span_id) = traceparts(&dry);
    assert_eq!(dry_trace_id, "4bf92f3577b34da6a3ce929d0e0e4736");
    assert_ne!(dry_span_id, span_id, "each accepted request gets its own span");
}

//! Durable dry delivery across independent clients and partial journal writes.
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use sqlx::{PgPool, Row as _, types::Uuid};
use tower::ServiceExt as _;

mod common;
const TOKEN: &str = "dry-freeze-test-token-0123456789abcdef";
const CANARY: &str = "synthetic-dry-result-secret-canary";

async fn post(app: &Router, path: &str, value: Value) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(app, "POST", path, Some(TOKEN), value).await
}

async fn pin_fixture_schemas(pool: &PgPool, name: &str, output_schema: Option<Value>) {
    // Both schemas are publication fixtures, captured before request creation.
    sqlx::query("update template set execution_manifest=jsonb_set(execution_manifest,'{actions,0,inputs_schema}',$2) where name=$1")
        .bind(name).bind(json!({"type":"object","properties":{"opaque":{"type":"string","writeOnly":true}}}))
        .execute(pool).await.expect("frozen fixture schema");
    sqlx::query("update template set execution_manifest=jsonb_set(execution_manifest,'{actions,0,outputs_schema}',$2) where name=$1")
        .bind(name).bind(output_schema.unwrap_or_else(||json!({"type":"object","properties":{"answer":{"type":"string"},"count":{"type":"integer"},"flag":{"type":"boolean"}},"additionalProperties":{"type":"string","writeOnly":true}})))
        .execute(pool).await.expect("secret dictionary output schema");
}

async fn fixture(output_schema: Option<Value>) -> (Router, PgPool, Uuid, Uuid, Value) {
    let (public, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&public, &pool, "urm-admin").await;
    let name = format!("frozen-dry-{}", common::unique_suffix());
    let source_name = format!("{name}-source");
    let source = common::insert_source(&pool, &source_name).await;
    common::register_action(
        &pool,
        "dry-result-fixture",
        "directory.find_user",
        json!({"type":"object"}),
    )
    .await;
    let body = json!({"schema_version":1,"start":"lookup","nodes":[
        {"id":"lookup","type":"action","action":"directory.find_user","inputs":{"source":source_name}},
        ],"edges":[{"from":"lookup","to":null}],"launch_form":common::empty_launch_form()});
    let (status, value) = common::request(
        &public,
        "POST",
        "/api/templates",
        Some(&cookie),
        Some(json!({"name":name,"body":body})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    let (status, value) = common::request(
        &public,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(&cookie),
        Some(json!({"expected_revision":value["revision"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    // Fixture publication pins a secret under a non-secret-looking name. The
    // staging boundary must use this snapshot, not the live action registry.
    pin_fixture_schemas(&pool, &name, output_schema).await;
    let (status, detail) = common::request(
        &public,
        "POST",
        &format!("/api/templates/{name}/dry-run"),
        Some(&cookie),
        Some(json!({"expected_revision":value["revision"]})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{detail}");
    let run = detail["run"]["temporal_run_id"].as_str().expect("dry identity");
    let request: Uuid = detail["run"]["template_run_request_id"]
        .as_str()
        .expect("public request provenance")
        .parse()
        .expect("request UUID");
    sqlx::query("update template_run_request set created_at=(select min(created_at)-interval '1 second' from template_run_request) where id=$1")
        .bind(request).execute(&pool).await.expect("fixture in pending page");
    let proposal = json!({"run":{"temporal_workflow_id":format!("dry-run/{run}"),"temporal_run_id":run,
        "workflow_type":"urm.run-template","status":"succeeded","started_at":"2026-10-01T00:00:00.123456789Z",
        "finished_at":"2026-10-01T00:01:00.123456789Z","is_dry_run":true,"template_name":name,
        "template_revision":detail["run"]["template_revision"],"template_run_request_id":request},
        "steps":{"temporal_run_id":run,"steps":[{"node_id":"lookup","name":"lookup","status":"succeeded",
        "started_at":"2026-10-01T00:00:00.123456789Z","finished_at":"2026-10-01T00:00:00.123456789Z",
        "attempt":1,"max_attempts":1,"detail":"Dry run step completed",
        "inputs":{"source":source_name,"opaque":CANARY,"password":CANARY,"nested":{"api_key":CANARY},"ordinary":"original"},
        "outputs":{"answer":"original","count":0,"flag":false,"opaque":CANARY}}]}});
    (common::internal_router(pool.clone(), TOKEN), pool, request, source, proposal)
}

fn opening(frozen: &Value) -> Value {
    let step = &frozen["steps"]["steps"][0];
    json!({"node_id":step["node_id"],"name":step["name"],"phase":"execution","attempt":1,"max_attempts":1,"started_at":step["started_at"],"detail":null,"inputs":null})
}

async fn form_fixture() -> (Router, PgPool, Uuid, Value) {
    let (public, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&public, &pool, "urm-admin").await;
    let name = format!("planned-form-{}", common::unique_suffix());
    let schema = json!({"type":"object","title":"Isolated form","properties":{},
        "required":[],"additionalProperties":false});
    let body = json!({"schema_version":1,"start":"ask","nodes":[
        {"id":"ask","name":"Collect details","type":"form","form":{"kind":"inline","schema":schema}}
    ],"edges":[{"from":"ask","to":null}],"launch_form":common::empty_launch_form()});
    let (status, result) = common::request(
        &public,
        "POST",
        "/api/templates",
        Some(&cookie),
        Some(json!({"name":name,"body":body})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{result}");
    let (status, result) = common::request(
        &public,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(&cookie),
        Some(json!({"expected_revision":result["revision"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let (status, result) = common::request(
        &public,
        "POST",
        &format!("/api/templates/{name}/dry-run"),
        Some(&cookie),
        Some(json!({"expected_revision":result["revision"]})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{result}");
    let run = result["run"]["temporal_run_id"].as_str().expect("dry run identity");
    let request: Uuid = result["run"]["template_run_request_id"]
        .as_str()
        .expect("public form request provenance")
        .parse()
        .expect("request UUID");
    let proposal = json!({"run":{"temporal_workflow_id":format!("dry-run/{run}"),"temporal_run_id":run,
        "workflow_type":"urm.run-template","status":"succeeded","started_at":"2026-10-01T00:00:00Z",
        "finished_at":"2026-10-01T00:00:00Z","is_dry_run":true,"template_name":name,
        "template_revision":result["run"]["template_revision"],"template_run_request_id":request},
        "steps":{"temporal_run_id":run,"steps":[{"node_id":"ask","name":"Collect details","status":"succeeded",
        "started_at":"2026-10-01T00:00:00Z","finished_at":"2026-10-01T00:00:00Z",
        "attempt":1,"max_attempts":1,"detail":"Dry run step planned","inputs":null,"outputs":null}]}});
    (common::internal_router(pool.clone(), TOKEN), pool, request, proposal)
}

#[tokio::test]
async fn successful_form_preview_freezes_and_delivers_its_planned_journal() {
    let (app, pool, request, proposal) = form_fixture().await;
    let (status, frozen) =
        post(&app, &format!("/internal/template-runs/{request}/dry-result"), proposal).await;
    assert_eq!(status, StatusCode::OK, "the worker's planned form must freeze: {frozen}");
    assert_eq!(frozen["steps"]["steps"][0]["detail"], "Dry run step planned");
    let run = frozen["run"]["temporal_run_id"].as_str().expect("run identity");
    assert_eq!(post(&app, "/internal/runs", frozen["run"].clone()).await.0, StatusCode::OK);
    let (status, opened) =
        post(&app, &format!("/internal/runs/{run}/journal/open"), opening(&frozen)).await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    let step = opened["step_id"].as_str().expect("step identity");
    assert_eq!(
        post(&app, &format!("/internal/journal/steps/{step}/attempts/1/close"), closing(&frozen))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        post(
            &app,
            &format!("/internal/template-runs/{request}/finished"),
            json!({"status":"succeeded"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let row = sqlx::query("select q.status,q.dry_result,a.detail,a.inputs,a.outputs from template_run_request q join run r on r.template_run_request_id=q.id join run_step s on s.run_id=r.id join run_step_attempt a on a.step_id=s.id where q.id=$1")
        .bind(request).fetch_one(&pool).await.expect("durable planned form and result");
    assert_eq!(row.get::<String, _>("status"), "succeeded");
    assert_eq!(row.get::<Value, _>("dry_result"), frozen);
    assert_eq!(row.get::<String, _>("detail"), "Dry run step planned");
    assert!(row.get::<Option<Value>, _>("inputs").is_none());
    assert!(row.get::<Option<Value>, _>("outputs").is_none());
}

#[tokio::test]
async fn dry_form_metadata_remains_node_bound_and_literal() {
    let (app, pool, request, proposal) = form_fixture().await;
    let path = format!("/internal/template-runs/{request}/dry-result");
    for detail in ["Dry run step completed", "arbitrary detail", "Dry run step failed"] {
        let mut changed = proposal.clone();
        changed["steps"]["steps"][0]["detail"] = json!(detail);
        assert_eq!(post(&app, &path, changed).await.0, StatusCode::BAD_REQUEST);
    }
    let stored: Option<Value> =
        sqlx::query_scalar("select dry_result from template_run_request where id=$1")
            .bind(request)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(stored.is_none());
    let (app, _, request, _, mut action) = fixture(None).await;
    action["steps"]["steps"][0]["detail"] = json!("Dry run step planned");
    assert_eq!(
        post(&app, &format!("/internal/template-runs/{request}/dry-result"), action).await.0,
        StatusCode::BAD_REQUEST
    );
}

fn closing(frozen: &Value) -> Value {
    let step = &frozen["steps"]["steps"][0];
    json!({"status":step["status"],"finished_at":step["finished_at"],"detail":step["detail"],"inputs":step["inputs"],"outputs":step["outputs"]})
}

#[tokio::test]
async fn frozen_result_survives_source_deletion_and_partial_journal_delivery() {
    let captured = common::CapturedLogs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();
    tracing::subscriber::set_global_default(subscriber)
        .expect("one log capture in this integration binary");
    let (app, pool, request, source, proposal) = fixture(None).await;
    let freeze_path = format!("/internal/template-runs/{request}/dry-result");
    let (status, frozen) = post(&app, &freeze_path, proposal).await;
    assert_eq!(status, StatusCode::OK, "{frozen}");
    assert!(!frozen.to_string().contains(CANARY));
    assert_eq!(frozen["steps"]["steps"][0]["inputs"]["ordinary"], "[redacted]");
    assert_eq!(frozen["steps"]["steps"][0]["outputs"]["count"], 0);
    assert_eq!(frozen["steps"]["steps"][0]["outputs"]["flag"], false);
    assert_eq!(frozen["run"]["started_at"], "2026-10-01T00:00:00.123456Z");
    let run = frozen["run"]["temporal_run_id"].as_str().expect("run");
    assert_eq!(post(&app, "/internal/runs", frozen["run"].clone()).await.0, StatusCode::OK);
    let path = format!("/internal/runs/{run}/journal/open");
    let (status, opened) = post(&app, &path, opening(&frozen)).await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    let step = opened["step_id"].as_str().expect("step");
    let close_path = format!("/internal/journal/steps/{step}/attempts/1/close");
    assert_eq!(
        post(&app, &close_path, json!({"status":"invalid","finished_at":"2026-10-01T00:00:00Z"}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let finish_path = format!("/internal/template-runs/{request}/finished");
    assert_eq!(
        post(&app, &finish_path, json!({"status":"succeeded"})).await.0,
        StatusCode::CONFLICT
    );
    sqlx::query("delete from source where id=$1")
        .bind(source)
        .execute(&pool)
        .await
        .expect("source disappears");
    // A fresh router/client obtains the original staged payload after the lost
    // delivery response, not a new interpretation against the changed source.
    let fresh = common::internal_router(pool.clone(), TOKEN);
    let (_, pending) =
        common::request_with_bearer(&fresh, "/internal/template-runs/pending", Some(TOKEN)).await;
    let saved = pending["requests"]
        .as_array()
        .expect("pending")
        .iter()
        .find(|row| row["id"] == request.to_string())
        .expect("still pending")["dry_result"]
        .clone();
    assert_eq!(saved, frozen);
    let mut changed = saved["run"].clone();
    changed["finished_at"] = json!("2026-10-02T00:00:00Z");
    assert_eq!(post(&fresh, "/internal/runs", changed).await.0, StatusCode::CONFLICT);
    let (status, reopened) = post(&fresh, &path, opening(&saved)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reopened["step_id"], opened["step_id"]);
    assert_eq!(post(&fresh, &close_path, closing(&saved)).await.0, StatusCode::NO_CONTENT);
    assert_eq!(post(&fresh, &finish_path, json!({"status":"succeeded"})).await.0, StatusCode::OK);
    let row = sqlx::query("select q.status,q.dry_result,a.inputs,a.outputs from template_run_request q join run r on r.template_run_request_id=q.id join run_step s on s.run_id=r.id join run_step_attempt a on a.step_id=s.id where q.id=$1")
        .bind(request).fetch_one(&pool).await.expect("durable result and journal");
    assert_eq!(row.get::<String, _>("status"), "succeeded");
    for field in ["dry_result", "inputs", "outputs"] {
        assert!(!row.get::<Value, _>(field).to_string().contains(CANARY));
    }
    let run_id: Uuid = sqlx::query_scalar("select id from run where temporal_run_id=$1")
        .bind(run)
        .fetch_one(&pool)
        .await
        .expect("public run identity");
    let (public, public_pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&public, &public_pool, "urm-admin").await;
    let public_history = common::get_ok(&public, &format!("/api/runs/{run_id}"), &cookie).await;
    assert!(
        !public_history.to_string().contains(CANARY),
        "public run history must not expose the canary"
    );
    let logs = captured.as_string();
    assert!(logs.contains("froze dry-run delivery"));
    assert!(!logs.contains(CANARY));
}

#[tokio::test]
async fn frozen_result_compare_and_set_is_exact_concurrent_and_immutable() {
    let (app, pool, request, _, proposal) = fixture(None).await;
    let path = format!("/internal/template-runs/{request}/dry-result");
    let (first, second) =
        tokio::join!(post(&app, &path, proposal.clone()), post(&app, &path, proposal.clone()));
    assert_eq!(first.0, StatusCode::OK);
    assert_eq!(second.0, StatusCode::OK);
    assert_eq!(first.1, second.1);
    let mut changed_secret = proposal.clone();
    changed_secret["steps"]["steps"][0]["outputs"]["opaque"] =
        json!("different synthetic sensitive value");
    let (status, canonical_retry) = post(&app, &path, changed_secret).await;
    assert_eq!(status, StatusCode::OK, "CAS compares the sanitized canonical result");
    assert!(canonical_retry == first.1, "canonical masked retry must be identical");
    let mut changed = proposal.clone();
    changed["steps"]["steps"][0]["outputs"]["answer"] = json!("different");
    assert_eq!(post(&app, &path, changed).await.0, StatusCode::CONFLICT);
    let mut unsafe_error = proposal.clone();
    unsafe_error["run"]["error"] = json!(CANARY);
    assert_eq!(post(&app, &path, unsafe_error).await.0, StatusCode::BAD_REQUEST);
    let mut malformed = proposal.clone();
    malformed["steps"]["steps"][0]["attempt"] = json!(CANARY);
    let (status, rejection) = post(&app, &path, malformed).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        !rejection.to_string().contains(CANARY),
        "malformed secret-bearing values are not reflected"
    );
    let mut wrong_revision = proposal;
    wrong_revision["run"]["template_revision"] = json!(3_000_000_000_i64);
    assert_eq!(post(&app, &path, wrong_revision).await.0, StatusCode::CONFLICT);
    let error = sqlx::query("update template_run_request set dry_result=null where id=$1")
        .bind(request)
        .execute(&pool)
        .await
        .expect_err("cannot clear a frozen result");
    assert_eq!(
        error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some("UR160")
    );
    sqlx::query("update template_run_request set status='succeeded' where id=$1")
        .bind(request)
        .execute(&pool)
        .await
        .expect("terminal fixture");
    assert_eq!(
        post(&app, &path, first.1).await.0,
        StatusCode::OK,
        "identical terminal retry is a no-op"
    );
}

#[tokio::test]
async fn competing_results_freeze_once_and_terminal_requests_cannot_first_freeze() {
    let (app, pool, request, _, proposal) = fixture(None).await;
    let path = format!("/internal/template-runs/{request}/dry-result");
    let (status, _) =
        common::request_with_bearer_and_body(&app, "POST", &path, None, proposal.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let mut other = proposal.clone();
    other["steps"]["steps"][0]["outputs"]["answer"] = json!("competing");
    let (first, second) = tokio::join!(post(&app, &path, proposal), post(&app, &path, other));
    let mut outcomes = [first.0, second.0];
    outcomes.sort();
    assert_eq!(outcomes, [StatusCode::OK, StatusCode::CONFLICT]);
    let (status, _) =
        post(&app, &path, if first.0 == StatusCode::OK { first.1 } else { second.1 }).await;
    assert_eq!(status, StatusCode::OK);
    let stored: Option<Value> =
        sqlx::query_scalar("select dry_result from template_run_request where id=$1")
            .bind(request)
            .fetch_one(&pool)
            .await
            .expect("one committed result");
    assert!(stored.is_some());
    let (app, pool, request, _, proposal) = fixture(None).await;
    sqlx::query("update template_run_request set status='succeeded' where id=$1")
        .bind(request)
        .execute(&pool)
        .await
        .expect("terminal before freeze fixture");
    assert_eq!(
        post(&app, &format!("/internal/template-runs/{request}/dry-result"), proposal).await.0,
        StatusCode::CONFLICT
    );
    let stored: Option<Value> =
        sqlx::query_scalar("select dry_result from template_run_request where id=$1")
            .bind(request)
            .fetch_one(&pool)
            .await
            .expect("terminal snapshot remains absent");
    assert!(stored.is_none());
}

#[tokio::test]
async fn failed_action_trace_without_its_frozen_output_schema_cannot_persist() {
    let (app, pool, valid_request, _, mut proposal) = fixture(None).await;
    // Deliberately corrupt a schema pin to exercise classification rejection,
    // without introducing a second historical authoring model.
    let run = format!("incomplete-dry-{}", common::unique_suffix());
    let request: Uuid = sqlx::query_scalar("insert into template_run_request (template_id, template_name, template_revision, dry_run, body, variables, execution_manifest, temporal_run_id, requested_by_principal_id) select template_id, template_name, template_revision, dry_run, body, variables, execution_manifest #- '{actions,0,outputs_schema}', $2, requested_by_principal_id from template_run_request where id=$1 returning id")
        .bind(valid_request).bind(&run).fetch_one(&pool).await.expect("incomplete pin fixture insertion");
    proposal["run"]["temporal_run_id"] = json!(run);
    proposal["run"]["temporal_workflow_id"] = json!(format!("dry-run/{run}"));
    proposal["run"]["template_run_request_id"] = json!(request);
    proposal["steps"]["temporal_run_id"] = json!(run);
    proposal["run"]["status"] = json!("failed");
    proposal["run"]["error"] = json!("Dry run failed");
    proposal["steps"]["steps"][0]["status"] = json!("failed");
    proposal["steps"]["steps"][0]["detail"] = json!("Dry run step failed");
    proposal["steps"]["steps"][0]["outputs"] = json!({"opaque":CANARY});
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/internal/template-runs/{request}/dry-result"))
                .header("authorization", format!("Bearer {TOKEN}"))
                .header("content-type", "application/json")
                .body(Body::from(proposal.to_string()))
                .expect("dry result request"),
        )
        .await
        .expect("dry result response");
    let status = response.status();
    let rejection = String::from_utf8(
        axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("bounded rejection body")
            .to_vec(),
    )
    .expect("rejection text");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!rejection.contains(CANARY));
    assert_eq!(rejection, "dry action trace requires its frozen input and output schemas");
    let stored: Option<Value> =
        sqlx::query_scalar("select dry_result from template_run_request where id=$1")
            .bind(request)
            .fetch_one(&pool)
            .await
            .expect("missing schema does not authorize persistence");
    assert!(stored.is_none());
}

#[tokio::test]
async fn unclassifiable_schema_annotations_mask_before_freeze_persistence() {
    let dependency = json!({"$schema":"http://json-schema.org/draft-07/schema#","type":"object","properties":{"opaque":{"type":"string"}},"dependencies":{"opaque":{"properties":{"opaque":{"writeOnly":true}}}}});
    for schema in [
        dependency,
        json!({"type":7,"properties":{"opaque":{"type":"string"}}}),
        json!({"type":null,"properties":{"opaque":{"type":"string"}}}),
        json!({"type":"object","$defs":{"plain":{"type":"string"}},"properties":{"opaque":{"$ref":"#/$defs/plain","type":"object"}}}),
        json!({"type":"object","$defs":{"plain":{"type":"string"}},"properties":{"opaque":{"$ref":"#/$defs/plain","type":7}}}),
        json!({"type":"object","$defs":{"first":{"$ref":"#/$defs/plain","type":"object"},"plain":{"type":"string"}},"additionalProperties":{"$ref":"#/$defs/first"}}),
    ] {
        let (app, pool, request, _, mut proposal) = fixture(Some(schema)).await;
        proposal["steps"]["steps"][0]["outputs"] = json!({"opaque":CANARY});
        let (status, frozen) =
            post(&app, &format!("/internal/template-runs/{request}/dry-result"), proposal).await;
        assert_eq!(status, StatusCode::OK, "unclassified payload is masked");
        assert!(!frozen.to_string().contains(CANARY));
        assert_eq!(frozen["steps"]["steps"][0]["outputs"]["opaque"], "[redacted]");
        let stored: Value =
            sqlx::query_scalar("select dry_result from template_run_request where id=$1")
                .bind(request)
                .fetch_one(&pool)
                .await
                .expect("durable masked result");
        assert!(!stored.to_string().contains(CANARY));
    }
}

#[tokio::test]
async fn failed_dry_delivery_requires_actual_request_provenance() {
    let (app, pool, request, _, mut result) = fixture(None).await;
    result["run"]["status"] = json!("failed");
    result["run"]["error"] = json!("Dry run failed");
    result["steps"]["steps"] = json!([]);
    let run = result["run"]["temporal_run_id"].as_str().expect("dry run identity").to_owned();
    let mut missing_request = result.clone();
    missing_request["run"].as_object_mut().expect("run report").remove("template_run_request_id");
    let path = format!("/internal/template-runs/{request}/dry-result");
    let (status, rejection) = post(&app, &path, missing_request.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!rejection.to_string().contains(CANARY));
    assert_eq!(
        post(&app, "/internal/runs", missing_request["run"].clone()).await.0,
        StatusCode::BAD_REQUEST
    );
    let stored: Option<Value> =
        sqlx::query_scalar("select dry_result from template_run_request where id=$1")
            .bind(request)
            .fetch_one(&pool)
            .await
            .expect("requestless failure not persisted");
    assert!(stored.is_none());
    let (status, frozen) =
        post(&app, &format!("/internal/template-runs/{request}/dry-result"), result).await;
    assert_eq!(status, StatusCode::OK, "{frozen}");
    let finish = format!("/internal/template-runs/{request}/finished");
    assert_eq!(
        post(&app, &finish, json!({"status":"failed","error":"Dry run failed"})).await.0,
        StatusCode::CONFLICT
    );
    let status: String = sqlx::query_scalar("select status from template_run_request where id=$1")
        .bind(request)
        .fetch_one(&pool)
        .await
        .expect("premature finish remains pending");
    assert_eq!(status, "pending");
    assert_eq!(post(&app, "/internal/runs", frozen["run"].clone()).await.0, StatusCode::OK);
    assert_eq!(
        post(
            &app,
            &format!("/internal/template-runs/{request}/finished"),
            json!({"status":"failed","error":"Dry run failed"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let outcome: (String,String) = sqlx::query_as("select q.status,r.status from template_run_request q join run r on r.template_run_request_id=q.id where q.id=$1")
        .bind(request).fetch_one(&pool).await.expect("failure delivered");
    assert_eq!(outcome, ("failed".to_owned(), "failed".to_owned()));
    let finished: String = sqlx::query_scalar("select to_char(finished_at at time zone 'UTC','YYYY-MM-DD HH24:MI:SS') from run where temporal_run_id=$1")
        .bind(run).fetch_one(&pool).await.expect("original terminal timestamp");
    assert_eq!(finished, "2026-10-01 00:01:00");
}

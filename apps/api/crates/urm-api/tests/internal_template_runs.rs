//! Integration tests for the internal template-run endpoints
//! (`GET /internal/template-runs/pending`, `POST .../{id}/started`,
//! `POST .../{id}/finished`) and the `dry_run` flag the drain list must carry:
//! a dry request drains through the worker too, and that flag is the worker's
//! only signal to run the interpreter in-process instead of starting a
//! workflow.
//!
//! These use the bearer-token `/internal/*` router, not a browser session,
//! like `tests/internal_plugin_manifest.rs`.

use axum::http::StatusCode;
use serde_json::json;
use sqlx::PgPool;

mod common;

const TOKEN: &str = "test-internal-worker-token-not-a-real-secret";

fn pinned_manifest() -> serde_json::Value {
    common::empty_execution_manifest()
}

/// Inserts a request row directly — the pending scan and the transitions are
/// the subject here, not the `/api/templates/*/run` writer (covered by
/// `tests/template_runs.rs`).
async fn insert_request(
    pool: &PgPool,
    template_name: &str,
    dry_run: bool,
    status: &str,
) -> sqlx::types::Uuid {
    let template_id = insert_template(pool, template_name).await;
    sqlx::query_scalar(
        "with actor as (insert into principal(subject,display_name) \
         values ('test-requester-' || gen_random_uuid()::text,'test requester') returning id) \
         insert into template_run_request \
         (template_name, template_revision, dry_run, body, variables, status, template_id, execution_manifest, requested_by_principal_id) \
         select $1, 1, $2, '{}'::jsonb, '{}'::jsonb, $3, $4, $5, actor.id from actor \
         returning id",
    )
    .bind(template_name)
    .bind(dry_run)
    .bind(status)
    .bind(template_id)
    .bind(pinned_manifest())
    .fetch_one(pool)
    .await
    .expect("inserting a template run request succeeds")
}

/// The worker drains only the oldest 50 pending requests. Existing requests
/// from previous runs of this shared test database must not push this test's
/// rows off that page. Move only our new rows before the oldest pending row;
/// leave production's bounded scan and all foreign requests untouched.
async fn put_pending_first(pool: &PgPool, request_ids: &[sqlx::types::Uuid]) {
    let earliest: Option<time::OffsetDateTime> = sqlx::query_scalar(
        "select min(created_at) from template_run_request where status = 'pending'",
    )
    .fetch_one(pool)
    .await
    .expect("pending requests are readable");
    let earliest = earliest.unwrap_or_else(time::OffsetDateTime::now_utc);
    for (index, id) in request_ids.iter().enumerate() {
        let seconds = i64::try_from(request_ids.len() - index)
            .expect("the test places at most two requests before the oldest row");
        let created_at = earliest - time::Duration::seconds(seconds);
        sqlx::query("update template_run_request set created_at = $2 where id = $1")
            .bind(id)
            .bind(created_at)
            .execute(pool)
            .await
            .expect("the test request is placed before existing pending rows");
    }
}

/// Inserts the current template identity named by a request snapshot.
async fn insert_template(pool: &PgPool, name: &str) -> sqlx::types::Uuid {
    sqlx::query_scalar(
        "insert into template (name, body) values ($1, '{}'::jsonb) \
         on conflict (name) do update set name=excluded.name returning id",
    )
    .bind(name)
    .fetch_one(pool)
    .await
    .expect("inserting a template succeeds")
}

/// Inserts a request carrying its current template identity and execution pins.
async fn insert_bound_request(
    pool: &PgPool,
    status: &str,
    temporal_run_id: &str,
    template_id: sqlx::types::Uuid,
) -> sqlx::types::Uuid {
    sqlx::query_scalar(
        "with actor as (insert into principal(subject,display_name) \
         values ('test-requester-' || gen_random_uuid()::text,'test requester') returning id) \
         insert into template_run_request \
         (template_name, template_revision, dry_run, body, variables, status, temporal_run_id, \
          template_id, execution_manifest, requested_by_principal_id) \
         select template.name, 1, false, '{}'::jsonb, '{}'::jsonb, $1, $2, template.id, $4, actor.id \
         from template cross join actor where template.id=$3 returning id",
    )
    .bind(status)
    .bind((!temporal_run_id.is_empty()).then_some(temporal_run_id))
    .bind(template_id)
    .bind(pinned_manifest())
    .fetch_one(pool)
    .await
    .expect("inserting a template run request succeeds")
}

#[tokio::test]
async fn pending_without_a_token_is_unauthorized() {
    let (_router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool, TOKEN);

    let (status, _body) =
        common::request_with_bearer(&internal, "/internal/template-runs/pending", None).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// URM-91: both request kinds drain here, so the record must carry `dry_run`;
/// the worker routes `true` to the in-process interpreter and `false` to a
/// workflow. A dry request drained as `dry_run = false` would start a workflow
/// and run action handlers; a real request marked dry would never start at all.
#[tokio::test]
async fn pending_labels_each_request_with_its_dry_run_flag() {
    let (_router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let real_name = format!("test-template-pending-real-{}", common::unique_suffix());
    let dry_name = format!("test-template-pending-dry-{}", common::unique_suffix());
    let real_id = insert_request(&pool, &real_name, false, "pending").await;
    let dry_id = insert_request(&pool, &dry_name, true, "pending").await;
    put_pending_first(&pool, &[real_id, dry_id]).await;

    let (status, body) =
        common::request_with_bearer(&internal, "/internal/template-runs/pending", Some(TOKEN))
            .await;

    assert_eq!(status, StatusCode::OK);
    let requests = body["requests"].as_array().expect("requests is an array");
    let real =
        requests.iter().find(|request| request["id"] == real_id.to_string()).unwrap_or_else(|| {
            panic!("the real request {real_id} is absent from {} rows", requests.len())
        });
    let dry =
        requests.iter().find(|request| request["id"] == dry_id.to_string()).unwrap_or_else(|| {
            panic!("the dry request {dry_id} is absent from {} rows", requests.len())
        });
    assert_eq!(real["dry_run"], false, "a real request must not be marked dry");
    assert_eq!(
        dry["dry_run"], true,
        "a dry request must be marked dry or the worker starts a workflow for it"
    );
}

#[tokio::test]
async fn pending_returns_the_body_and_variables_snapshot() {
    let (_router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let name = format!("test-template-pending-body-{}", common::unique_suffix());
    let template_id = insert_template(&pool, &name).await;
    let id: sqlx::types::Uuid = sqlx::query_scalar(
        "with actor as (insert into principal(subject,display_name) \
         values ('test-requester-' || gen_random_uuid()::text,'test requester') returning id) \
         insert into template_run_request \
         (template_name, template_revision, dry_run, body, variables, status, template_id, execution_manifest, requested_by_principal_id) \
         select $1, 3000000000, false, $2::jsonb, $3::jsonb, 'pending', $4, $5, actor.id from actor returning id",
    )
    .bind(&name)
    .bind(json!({ "schema_version": 1 }).to_string())
    .bind(json!({ "login": "jdoe" }).to_string())
    .bind(template_id)
    .bind(pinned_manifest())
    .fetch_one(&pool)
    .await
    .expect("inserting a request succeeds");
    put_pending_first(&pool, &[id]).await;

    let (status, body) =
        common::request_with_bearer(&internal, "/internal/template-runs/pending", Some(TOKEN))
            .await;

    assert_eq!(status, StatusCode::OK);
    let request = body["requests"]
        .as_array()
        .expect("requests is an array")
        .iter()
        .find(|request| request["id"] == id.to_string())
        .unwrap_or_else(|| {
            panic!(
                "the request {id} is absent from {} rows",
                body["requests"].as_array().map_or(0, Vec::len)
            )
        });
    assert_eq!(request["template_name"], name);
    assert_eq!(request["template_revision"], 3_000_000_000_i64);
    assert_eq!(request["body"], json!({ "schema_version": 1 }));
    assert_eq!(request["variables"], json!({ "login": "jdoe" }));
}

#[tokio::test]
async fn pending_carries_the_traceparent_the_run_was_accepted_under() {
    let (_router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let name = format!("test-template-pending-trace-{}", common::unique_suffix());
    let template_id = insert_template(&pool, &name).await;
    let traceparent = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    let traced: sqlx::types::Uuid = sqlx::query_scalar(
        "with actor as (insert into principal(subject,display_name) \
         values ('test-requester-' || gen_random_uuid()::text,'test requester') returning id) \
         insert into template_run_request \
         (template_name, template_revision, dry_run, body, variables, status, template_id, \
          execution_manifest, requested_by_principal_id, traceparent) \
         select $1, 1, false, '{}'::jsonb, '{}'::jsonb, 'pending', $2, $3, actor.id, $4 from actor \
         returning id",
    )
    .bind(&name)
    .bind(template_id)
    .bind(pinned_manifest())
    .bind(traceparent)
    .fetch_one(&pool)
    .await
    .expect("inserting a traced request succeeds");
    let untraced = insert_request(&pool, &format!("{name}-untraced"), false, "pending").await;
    put_pending_first(&pool, &[traced, untraced]).await;

    let (status, body) =
        common::request_with_bearer(&internal, "/internal/template-runs/pending", Some(TOKEN))
            .await;

    assert_eq!(status, StatusCode::OK);
    let requests = body["requests"].as_array().expect("requests is an array");
    let find = |id: sqlx::types::Uuid| {
        requests
            .iter()
            .find(|request| request["id"] == id.to_string())
            .unwrap_or_else(|| panic!("the request {id} is absent from the pending page"))
    };
    assert_eq!(find(traced)["traceparent"], traceparent);
    assert_eq!(find(untraced)["traceparent"], serde_json::Value::Null);
}

#[tokio::test]
async fn started_marks_a_pending_request_and_refuses_a_second_time() {
    let (_router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let id =
        insert_request(&pool, &format!("started-{}", common::unique_suffix()), false, "pending")
            .await;

    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/template-runs/{id}/started"),
        Some(TOKEN),
        json!({ "temporal_run_id": "workflow-1" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "started", "{body}");
    assert_eq!(body["temporal_run_id"], "workflow-1", "{body}");

    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/template-runs/{id}/started"),
        Some(TOKEN),
        json!({ "temporal_run_id": "workflow-2" }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "a second start must be refused: {body}");
}

#[tokio::test]
async fn started_on_an_unknown_request_is_not_found() {
    let (_router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool, TOKEN);

    let (status, _body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/template-runs/11111111-1111-4111-8111-111111111111/started",
        Some(TOKEN),
        json!({ "temporal_run_id": "workflow-1" }),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn finished_records_the_outcome_and_rejects_an_unknown_request() {
    let (_router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let id =
        insert_request(&pool, &format!("finished-{}", common::unique_suffix()), false, "started")
            .await;

    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/template-runs/{id}/finished"),
        Some(TOKEN),
        json!({ "status": "failed", "error": "step 'lookup' failed" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "failed", "{body}");

    let stored: String =
        sqlx::query_scalar("select status from template_run_request where id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("the request exists");
    assert_eq!(stored, "failed");

    let (status, _body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/template-runs/22222222-2222-4222-8222-222222222222/finished",
        Some(TOKEN),
        json!({ "status": "succeeded", "error": null }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

fn template_report(id: sqlx::types::Uuid, run: &str) -> serde_json::Value {
    json!({
        "temporal_workflow_id": format!("template-run-{id}"),
        "temporal_run_id": run, "workflow_type": "urm.run-template", "status": "running",
        "started_at": "2026-05-01T10:00:00Z", "template_name": "onboarding", "template_revision": 1,
        "template_run_request_id": id,
    })
}

#[tokio::test]
async fn template_reporting_requires_request_provenance() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let internal = common::internal_router(pool.clone(), TOKEN);
    let run = format!("missing-provenance-{}", common::unique_suffix());
    let mut report = template_report(sqlx::types::Uuid::new_v4(), &run);
    report.as_object_mut().expect("report object").remove("template_run_request_id");
    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/runs",
        Some(TOKEN),
        report,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let count: i64 = sqlx::query_scalar("select count(*) from run where temporal_run_id=$1")
        .bind(&run)
        .fetch_one(&pool)
        .await
        .expect("rejected report leaves no run");
    assert_eq!(count, 0);
}

#[tokio::test]
async fn reporting_cannot_claim_a_requestless_source_sync_execution() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let internal = common::internal_router(pool.clone(), TOKEN);
    let template_id = insert_template(&pool, "onboarding").await;
    let run = format!("requestless-sync-{}", common::unique_suffix());
    let id = insert_bound_request(&pool, "started", &run, template_id).await;
    sqlx::query("insert into run (temporal_workflow_id,temporal_run_id,workflow_type,status,started_at) values ('source-sync',$1,'urm.sync-source','running',now())")
        .bind(&run).execute(&pool).await.expect("legitimate requestless sync run");
    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/runs",
        Some(TOKEN),
        template_report(id, &run),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let dry_request: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into template_run_request (template_id,template_name,template_revision,dry_run,body,execution_manifest,temporal_run_id,requested_by_principal_id) \
         select template_id,template_name,template_revision,true,body,execution_manifest,temporal_run_id,requested_by_principal_id \
         from template_run_request where id=$1 returning id",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .expect("failed dry request with genuine provenance");
    let mut dry_report = template_report(dry_request, &run);
    dry_report["temporal_workflow_id"] = json!(format!("dry-run/{run}"));
    dry_report["is_dry_run"] = json!(true);
    dry_report["status"] = json!("failed");
    dry_report["finished_at"] = json!("2026-05-01T11:00:00Z");
    dry_report["error"] = json!("Dry run failed");
    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/runs",
        Some(TOKEN),
        dry_report,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "failed dry reporting cannot claim sync: {body}");
    let stored: (String, Option<sqlx::types::Uuid>) = sqlx::query_as(
        "select workflow_type,template_run_request_id from run where temporal_run_id=$1",
    )
    .bind(&run)
    .fetch_one(&pool)
    .await
    .expect("source sync remains unchanged");
    assert_eq!(stored, ("urm.sync-source".to_owned(), None));
}

#[tokio::test]
async fn request_snapshot_and_link_are_database_immutable() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let internal = common::internal_router(pool.clone(), TOKEN);
    let template_id = insert_template(&pool, "onboarding").await;
    let run = format!("immutable-{}", common::unique_suffix());
    let id = insert_bound_request(&pool, "pending", &run, template_id).await;
    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/runs",
        Some(TOKEN),
        template_report(id, &run),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for assignment in [
        "update template_run_request set body='{\"changed\":true}'::jsonb where id=$1",
        "update template_run_request set variables='{\"changed\":true}'::jsonb where id=$1",
        "update template_run_request set template_revision=99 where id=$1",
        "update template_run_request set template_id=gen_random_uuid() where id=$1",
        "update template_run_request set schedule_id=gen_random_uuid() where id=$1",
        "update template_run_request set requested_by_principal_id=gen_random_uuid() where id=$1",
        "update template_run_request set temporal_run_id='different-execution' where id=$1",
        "update template_run_request set dry_run=true where id=$1",
    ] {
        let error = sqlx::query(assignment)
            .bind(id)
            .execute(&pool)
            .await
            .expect_err("request identity cannot mutate");
        assert_eq!(
            error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
            Some("UR160"),
            "{assignment}"
        );
    }
    assert!(
        sqlx::query("delete from template_run_request where id=$1")
            .bind(id)
            .execute(&pool)
            .await
            .is_err(),
        "linked request is retained"
    );
    let error = sqlx::query("insert into run (temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,template_run_request_id,template_name,template_revision) values ('duplicate',$1,'urm.run-template','running',now(),$2,'onboarding',1)")
        .bind(format!("duplicate-{}",common::unique_suffix())).bind(id).execute(&pool).await.expect_err("request cannot be claimed by a different execution");
    assert_eq!(
        error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some("UR160")
    );
    let owner: (i64, String) = sqlx::query_as(
        "select count(*),min(temporal_run_id) from run where template_run_request_id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .expect("the original execution retains exclusive request ownership");
    assert_eq!(owner, (1, run));
}

#[tokio::test]
async fn both_start_report_orders_bind_the_request_and_revision() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let internal = common::internal_router(pool.clone(), TOKEN);
    for start_first in [true, false] {
        let template_id = insert_template(&pool, "onboarding").await;
        let run = format!("identity-{}", common::unique_suffix());
        let id = insert_bound_request(&pool, "pending", "", template_id).await;
        let start_path = format!("/internal/template-runs/{id}/started");
        if start_first {
            let (status, body) = common::request_with_bearer_and_body(
                &internal,
                "POST",
                &start_path,
                Some(TOKEN),
                json!({"temporal_run_id":run}),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        let report = template_report(id, &run);
        let (status, body) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            "/internal/runs",
            Some(TOKEN),
            report.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        for _ in 0..2 {
            let (status, body) = common::request_with_bearer_and_body(
                &internal,
                "POST",
                &start_path,
                Some(TOKEN),
                json!({"temporal_run_id":run}),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "same execution retry: {body}");
        }
        let stored: (Option<sqlx::types::Uuid>, Option<i64>) = sqlx::query_as(
            "select template_run_request_id,template_revision from run where temporal_run_id=$1",
        )
        .bind(&run)
        .fetch_one(&pool)
        .await
        .expect("run is readable");
        assert_eq!(stored, (Some(id), Some(1)));
        for field in [
            "template_run_request_id",
            "temporal_workflow_id",
            "temporal_run_id",
            "template_name",
            "template_revision",
            "is_dry_run",
            "schedule_id",
        ] {
            let mut wrong = report.clone();
            wrong[field] = match field {
                "template_run_request_id" | "schedule_id" => {
                    json!(sqlx::types::Uuid::new_v4())
                }
                "template_revision" => json!(99),
                "is_dry_run" => json!(true),
                _ => json!("wrong"),
            };
            let (status, _) = common::request_with_bearer_and_body(
                &internal,
                "POST",
                "/internal/runs",
                Some(TOKEN),
                wrong,
            )
            .await;
            assert!(
                matches!(status, StatusCode::CONFLICT | StatusCode::NOT_FOUND),
                "{field}: {status}"
            );
        }
    }
}

#[tokio::test]
async fn cancel_intent_stays_running_until_confirmation_reconciles_the_request() {
    let (public, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let template_id = insert_template(&pool, "onboarding").await;
    let run = format!("cancel-identity-{}", common::unique_suffix());
    let id = insert_bound_request(&pool, "pending", &run, template_id).await;
    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/runs",
        Some(TOKEN),
        template_report(id, &run),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let run_id = body["id"].as_str().expect("run id");
    let cookie = common::authenticated_cookie(&public, &pool, "urm-admin").await;
    let (status, body) = common::request(
        &public,
        "POST",
        &format!("/api/runs/{run_id}/cancel"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let lifecycle: (String,String) = sqlx::query_as("select r.status,q.status from run r join template_run_request q on q.id=r.template_run_request_id where q.id=$1")
        .bind(id).fetch_one(&pool).await.expect("intent lifecycle");
    assert_eq!(lifecycle, ("running".to_owned(), "pending".to_owned()));
    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/runs/{run_id}/canceled"),
        Some(TOKEN),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let lifecycle: (String,String) = sqlx::query_as("select r.status,q.status from run r join template_run_request q on q.id=r.template_run_request_id where q.id=$1")
        .bind(id).fetch_one(&pool).await.expect("confirmed lifecycle");
    assert_eq!(lifecycle, ("canceled".to_owned(), "canceled".to_owned()));
}

#[tokio::test]
async fn concurrent_start_and_first_report_serialize_on_request_identity() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let internal = common::internal_router(pool.clone(), TOKEN);
    let template_id = insert_template(&pool, "onboarding").await;
    let run = format!("concurrent-{}", common::unique_suffix());
    let id = insert_bound_request(&pool, "pending", "", template_id).await;
    let path = format!("/internal/template-runs/{id}/started");
    let (start, report) = tokio::join!(
        common::request_with_bearer_and_body(
            &internal,
            "POST",
            &path,
            Some(TOKEN),
            json!({"temporal_run_id":run})
        ),
        common::request_with_bearer_and_body(
            &internal,
            "POST",
            "/internal/runs",
            Some(TOKEN),
            template_report(id, &run)
        )
    );
    assert_eq!(start.0, StatusCode::OK, "{:?}", start.1);
    assert_eq!(report.0, StatusCode::OK, "{:?}", report.1);
    let stored: Option<sqlx::types::Uuid> =
        sqlx::query_scalar("select template_run_request_id from run where temporal_run_id=$1")
            .bind(&run)
            .fetch_one(&pool)
            .await
            .expect("one bound execution");
    assert_eq!(stored, Some(id));
}

#[tokio::test]
async fn canceled_finish_matches_report_and_recovers_a_missing_terminal_report() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let internal = common::internal_router(pool.clone(), TOKEN);
    for report_first in [true, false] {
        let template_id = insert_template(&pool, "onboarding").await;
        let run = format!("cancel-finish-{}", common::unique_suffix());
        let request = insert_bound_request(&pool, "started", &run, template_id).await;
        let mut report = template_report(request, &run);
        let (status, body) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            "/internal/runs",
            Some(TOKEN),
            report.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        report["status"] = json!("canceled");
        report["finished_at"] = json!("2026-05-01T11:00:00Z");
        if report_first {
            let (status, body) = common::request_with_bearer_and_body(
                &internal,
                "POST",
                "/internal/runs",
                Some(TOKEN),
                report.clone(),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        let path = format!("/internal/template-runs/{request}/finished");
        let (status, body) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &path,
            Some(TOKEN),
            json!({"status":"canceled"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "cancellation backstop: {body}");
        let lifecycle: (String,String) = sqlx::query_as("select r.status,q.status from run r join template_run_request q on q.id=r.template_run_request_id where q.id=$1")
            .bind(request).fetch_one(&pool).await.expect("cancellation outcome");
        assert_eq!(lifecycle, ("canceled".to_owned(), "canceled".to_owned()));
        let (status, body) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            "/internal/runs",
            Some(TOKEN),
            report,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "late same-outcome report: {body}");
        let (status, body) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &path,
            Some(TOKEN),
            json!({"status":"canceled"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "same-outcome finish retry: {body}");
    }
}

#[tokio::test]
async fn terminal_request_and_run_writers_cannot_resurrect_or_change_outcome() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let internal = common::internal_router(pool.clone(), TOKEN);
    for outcome in ["succeeded", "failed", "canceled"] {
        let template_id = insert_template(&pool, "onboarding").await;
        let run = format!("terminal-{}", common::unique_suffix());
        let id = insert_bound_request(&pool, "pending", &run, template_id).await;
        let mut report = template_report(id, &run);
        let (status, body) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            "/internal/runs",
            Some(TOKEN),
            report.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let run_id = body["id"].as_str().expect("run id").to_owned();
        report["status"] = json!(outcome);
        report["finished_at"] = json!("2026-05-01T11:00:00Z");
        report["error"] = json!("original");
        let (status, body) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            "/internal/runs",
            Some(TOKEN),
            report.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        sqlx::query("update template_run_request set status=$2,error='original' where id=$1")
            .bind(id)
            .bind(outcome)
            .execute(&pool)
            .await
            .expect("terminal fixture");
        report["finished_at"] = json!("2026-05-02T11:00:00Z");
        report["error"] = json!("retry metadata");
        let (status, body) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            "/internal/runs",
            Some(TOKEN),
            report.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let error: String = sqlx::query_scalar("select error from run where temporal_run_id=$1")
            .bind(&run)
            .fetch_one(&pool)
            .await
            .expect("run error");
        assert_eq!(error, "original");
        for next in ["running", "succeeded", "failed", "canceled"] {
            if next == outcome {
                continue;
            }
            report["status"] = json!(next);
            let (status, _) = common::request_with_bearer_and_body(
                &internal,
                "POST",
                "/internal/runs",
                Some(TOKEN),
                report.clone(),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "{outcome} -> {next}");
        }
        let (status, _) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &format!("/internal/template-runs/{id}/started"),
            Some(TOKEN),
            json!({"temporal_run_id":run}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        for next in ["succeeded", "failed", "canceled"] {
            let (status, _) = common::request_with_bearer_and_body(
                &internal,
                "POST",
                &format!("/internal/template-runs/{id}/finished"),
                Some(TOKEN),
                json!({"status":next,"error":"retry"}),
            )
            .await;
            assert_eq!(status, if next == outcome { StatusCode::OK } else { StatusCode::CONFLICT });
        }
        let (status, _) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &format!("/internal/runs/{run_id}/canceled"),
            Some(TOKEN),
            json!({}),
        )
        .await;
        assert_eq!(
            status,
            if outcome == "canceled" { StatusCode::OK } else { StatusCode::CONFLICT }
        );
    }
}

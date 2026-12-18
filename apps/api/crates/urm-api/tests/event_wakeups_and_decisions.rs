//! Integration tests for event-driven wakeups, due decision lookup,
//! and bulk SQL ingestion endpoints.

mod common;

use std::sync::Arc;

use axum::{
    body::Body,
    http::{Request, StatusCode, header::AUTHORIZATION},
};
use http_body_util::BodyExt as _;
use serde_json::json;
use sqlx::{Row as _, types::Uuid};
use tower::ServiceExt as _;
use urm_api::wakeups::WakeupHub;

const TOPIC_TEMPLATE_RUNS: &str = "template_runs";

const TOKEN: &str = "wakeup-internal-token-0123456789abcdef";

#[tokio::test]
async fn internal_wakeups_sse_streams_published_topics() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let hub = Arc::new(WakeupHub::new());
    let router = urm_api::internal::router_with_wakeups(
        pool,
        Arc::new(common::test_keyring()),
        urm_api::internal::InternalToken::from_value(Some(TOKEN)).expect("valid token"),
        Arc::new(urm_api::auth::AuthState::stub()),
        Arc::clone(&hub),
    );

    let request = Request::builder()
        .method("GET")
        .uri("/internal/events/wakeups")
        .header(AUTHORIZATION, format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .expect("request");
    let response = router.oneshot(request).await.expect("sse response");
    assert_eq!(response.status(), StatusCode::OK);

    let mut body = response.into_body();
    let initial = tokio::time::timeout(std::time::Duration::from_secs(2), body.frame())
        .await
        .expect("initial wakeup arrives before timeout")
        .expect("body yields initial frame")
        .expect("ok initial frame")
        .into_data()
        .expect("initial data frame");
    let initial_text = String::from_utf8_lossy(&initial);
    assert!(initial_text.contains("event: wakeup"), "{initial_text}");

    hub.publish_dispatch(TOPIC_TEMPLATE_RUNS);
    let frame_chunk = tokio::time::timeout(std::time::Duration::from_secs(2), body.frame())
        .await
        .expect("wakeup frame arrives before timeout")
        .expect("body yields frame")
        .expect("ok frame")
        .into_data()
        .expect("data frame");
    let text = String::from_utf8_lossy(&frame_chunk);
    assert!(text.contains("event: wakeup") && text.contains(TOPIC_TEMPLATE_RUNS), "{text}");
}

#[tokio::test]
async fn run_decisions_due_and_bulk_step_logs_work_against_postgres() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let internal = common::internal_router(pool.clone(), TOKEN);
    let mut tx = pool.begin().await.expect("tx");
    let actor: Uuid = sqlx::query_scalar(
        "insert into principal(subject,display_name) values($1,'Wave1 Actor') returning id",
    )
    .bind(format!("wakeup-{}", Uuid::new_v4()))
    .fetch_one(&mut *tx)
    .await
    .expect("principal");
    let tpl_id = Uuid::new_v4();
    let body = json!({
        "schema_version": 1,
        "start": "approve",
        "nodes": [{"id":"approve","type":"approval","assignees":"admin"}],
        "edges": [{"from":"approve","to":null}]
    });
    let manifest = common::empty_execution_manifest();
    sqlx::query("insert into template(id,name,body) values($1,$2,'{}')")
        .bind(tpl_id)
        .bind(format!("wakeup-tpl-{tpl_id}"))
        .execute(&mut *tx)
        .await
        .expect("template");
    let req_id: Uuid = sqlx::query_scalar(
        "insert into template_run_request(template_id,template_name,template_revision,body,variables,install_vars,execution_manifest,status,temporal_run_id,requested_by_principal_id) values($1,$2,1,$3,'{}','{}',$4,'started',$5,$6) returning id",
    )
    .bind(tpl_id)
    .bind(format!("wakeup-tpl-{tpl_id}"))
    .bind(&body)
    .bind(&manifest)
    .bind(format!("trun-{tpl_id}"))
    .bind(actor)
    .fetch_one(&mut *tx)
    .await
    .expect("request");
    let run_id: Uuid = sqlx::query_scalar(
        "insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,template_run_request_id,template_name,template_revision) values($1,$1,'urm.run-template','running',now(),$2,$3,1) returning id",
    )
    .bind(format!("trun-{tpl_id}"))
    .bind(req_id)
    .bind(format!("wakeup-tpl-{tpl_id}"))
    .fetch_one(&mut *tx)
    .await
    .expect("run");
    let wait_id: Uuid = sqlx::query_scalar(
        "insert into run_decision_wait(run_id,template_run_request_id,node_id,occurrence,kind,status,revision,action,decision_id,decision_revision,decided_by_principal_id,decided_at,assignees,opened_at) values($1,$2,'approve',1,'approval','decided',2,'approve',gen_random_uuid(),1,$3,now(),'[{\"kind\":\"role\",\"name\":\"admin\"}]'::jsonb,now()) returning id",
    )
    .bind(run_id)
    .bind(req_id)
    .bind(actor)
    .fetch_one(&mut *tx)
    .await
    .expect("wait");
    let step_id: Uuid = sqlx::query_scalar(
        "insert into run_step(run_id,node_id,phase,name,occurrence) values($1,'approve','execution','Approve',1) returning id",
    )
    .bind(run_id)
    .fetch_one(&mut *tx)
    .await
    .expect("step");
    sqlx::query("insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,open_fingerprint) values($1,1,1,'running',now(),sha256(convert_to('wakeup-fixture','UTF8')))")
        .bind(step_id)
        .execute(&mut *tx)
        .await
        .expect("attempt");
    tx.commit().await.expect("commit");

    let (status, due_list) =
        common::request_with_bearer(&internal, "/internal/run-decisions/due", Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{due_list}");
    assert!(
        due_list
            .as_array()
            .expect("due array")
            .iter()
            .any(|row| row["wait_id"] == wait_id.to_string()),
        "{due_list}"
    );

    let (log_status, log_resp) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/journal/steps/{step_id}/logs"),
        Some(TOKEN),
        json!({
            "attempt": 1,
            "lines": [
                {"seq": 1, "at": "2026-12-18T12:00:00Z", "level": "info", "message": "line 1", "stream": "stdout", "tool": "wakeup-tool"},
                {"seq": 2, "at": "2026-12-18T12:00:01Z", "level": "error", "message": "line 2", "stream": "stderr", "tool": "wakeup-tool"}
            ]
        }),
    )
    .await;
    assert!(
        log_status == StatusCode::NO_CONTENT || log_status == StatusCode::OK,
        "status={log_status} body={log_resp}"
    );
    let stored_rows: Vec<(i32, String)> =
        sqlx::query("select seq, message from run_step_log where step_id=$1 order by seq asc")
            .bind(step_id)
            .fetch_all(&pool)
            .await
            .expect("logs")
            .into_iter()
            .map(|row| (row.get("seq"), row.get("message")))
            .collect();
    assert_eq!(stored_rows, vec![(1, "line 1".to_owned()), (2, "line 2".to_owned())]);
}

//! Integration tests for `GET /api/runs/{id}` — the `rbac::Guard<RunsRead>`-
//! guarded read API over one run and its ordered steps (`run_step` after
//! `migrations/0001_init.sql`).
//!
//! Session fabrication follows `tests/audit_crud.rs`'s own technique
//! (`common::authenticated_cookie*`). Rows are seeded with a `workflow_type`
//! marker unique to each test — the tables are shared by every test binary
//! running concurrently against one Postgres, and they are never cleaned.

use axum::http::StatusCode;
use serde_json::{Value, json};
use sqlx::{PgPool, types::Uuid};
use time::macros::datetime;

mod common;

/// No seeded role (`urm-admin`/`urm-operator`/`urm-readonly`) lacks `runs.read`, so an
/// unseeded role name genuinely lacking every permission is the fixture for
/// "a session without this permission".
const NO_PERMISSIONS_ROLE: &str = "test-role-with-no-permissions";

async fn graph_fixture(pool: &PgPool, actor: Uuid, body: &Value) -> (Uuid, String) {
    let name = format!("run-graph-{}", common::unique_suffix());
    let manifest = common::empty_execution_manifest();
    let template: Uuid = sqlx::query_scalar("insert into template(name,body,revision,published,execution_manifest) values($1,$2,1,true,$3) returning id")
        .bind(&name).bind(body).bind(&manifest).fetch_one(pool).await.expect("current graph");
    let request: Uuid = sqlx::query_scalar("insert into template_run_request(template_id,template_name,template_revision,requested_by_principal_id,body,execution_manifest,status,temporal_run_id) values($1,$2,1,$3,$4,$5,'succeeded',$6) returning id")
        .bind(template).bind(&name).bind(actor).bind(body).bind(manifest).bind(&name)
        .fetch_one(pool).await.expect("accepted graph snapshot");
    let run: Uuid = sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,finished_at,template_run_request_id,template_name,template_revision) values($1,$2,'urm.run-template','succeeded',now(),now(),$3,$4,1) returning id")
        .bind(format!("template-run-{request}")).bind(&name).bind(request).bind(&name)
        .fetch_one(pool).await.expect("snapshot-owned run");
    (run, name)
}

async fn graph_cookie(router: &axum::Router, pool: &PgPool, permissions: &[&str]) -> String {
    let role = format!("run-graph-role-{}", common::unique_suffix());
    sqlx::query("insert into role(name) values($1)")
        .bind(&role)
        .execute(pool)
        .await
        .expect("graph role");
    for permission in permissions {
        sqlx::query("insert into role_permission(role_id,permission_id) select r.id,p.id from role r cross join permission p where r.name=$1 and p.name=$2")
            .bind(&role).bind(permission).execute(pool).await.expect("graph permission");
    }
    common::authenticated_cookie(router, pool, &role).await
}

#[tokio::test]
async fn run_graph_remains_the_accepted_snapshot_after_authoring_edit() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let body = common::minimal_graph();
    let (run, name) = graph_fixture(&pool, actor, &body).await;
    let mut edited = body.clone();
    edited["nodes"][0]["name"] = json!("Changed current graph");
    let (status, current) = common::request(
        &router,
        "PUT",
        &format!("/api/templates/{name}"),
        Some(&cookie),
        Some(json!({"expected_revision":1,"body":edited})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{current}");
    assert_eq!(current["published"], false);
    assert_eq!(current["body"], edited);
    let graph = common::get_ok(&router, &format!("/api/runs/{run}/graph"), &cookie).await;
    assert_eq!(graph, json!({"body":body}));
}

#[tokio::test]
async fn run_graph_requires_both_run_view_and_template_read_permissions() {
    let (router, pool) = common::router_and_pool().await;
    let (_, actor) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let (run, _) = graph_fixture(&pool, actor, &common::minimal_graph()).await;
    let path = format!("/api/runs/{run}/graph");
    common::assert_unauthorized(&router, "GET", &path).await;
    for permissions in [&[][..], &["runs.read"][..], &["templates.publish"][..]] {
        let cookie = graph_cookie(&router, &pool, permissions).await;
        common::assert_forbidden(&router, &cookie, "GET", &path).await;
    }
    let cookie = graph_cookie(&router, &pool, &["runs.read", "templates.publish"]).await;
    assert_eq!(common::request(&router, "GET", &path, Some(&cookie), None).await.0, StatusCode::OK);
}

#[tokio::test]
async fn run_graph_is_unavailable_for_source_sync_unknown_and_empty_snapshots() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let source_run = insert_run(&pool, "urm.sync-source").await;
    let (empty, _) = graph_fixture(&pool, actor, &json!({})).await;
    for id in [source_run, empty.to_string(), Uuid::new_v4().to_string()] {
        let (status, _) =
            common::request(&router, "GET", &format!("/api/runs/{id}/graph"), Some(&cookie), None)
                .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    assert_eq!(
        common::request(&router, "GET", "/api/runs/not-a-uuid/graph", Some(&cookie), None).await.0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn run_graph_reports_removed_payload_without_exposing_the_snapshot() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let (run, _) = graph_fixture(&pool, actor, &common::minimal_graph()).await;
    let cleaner = graph_cookie(&router, &pool, &["runs.data.cleanup"]).await;
    let (status, result) = common::request(
        &router,
        "DELETE",
        &format!("/api/runs/{run}/data"),
        Some(&cleaner),
        Some(json!({"confirm_run_id":run})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{result}");
    let (status, result) =
        common::request(&router, "GET", &format!("/api/runs/{run}/graph"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::GONE, "{result}");
    assert!(result.get("body").is_none(), "{result}");
}

async fn insert_run(pool: &PgPool, workflow_type: &str) -> String {
    sqlx::query_scalar(
        "insert into run \
         (temporal_workflow_id, temporal_run_id, workflow_type, status, started_at) \
         values ('workflow', $1, $2, 'succeeded', $3) \
         returning id::text",
    )
    .bind(common::unique_suffix())
    .bind(workflow_type)
    .bind(datetime!(2026-03-01 10:00:00 UTC))
    .fetch_one(pool)
    .await
    .expect("inserting a run succeeds")
}

/// One canonical step with recorded attempt metadata. Grouping the
/// variable fields keeps [`insert_step`] below clippy's argument threshold.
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

#[tokio::test]
async fn detail_without_a_session_is_unauthorized() {
    let (router, _pool) = common::router_and_pool().await;

    let (status, _body) = common::request(
        &router,
        "GET",
        "/api/runs/00000000-0000-4000-8000-000000000000",
        None,
        None,
    )
    .await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn detail_without_runs_read_is_forbidden() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;

    let (status, _body) = common::request(
        &router,
        "GET",
        "/api/runs/00000000-0000-4000-8000-000000000000",
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn an_unknown_run_id_is_not_found() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;

    let (status, _body) = common::request(
        &router,
        "GET",
        "/api/runs/11111111-1111-4111-8111-111111111111",
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_run_id_that_is_not_a_uuid_is_rejected() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;

    let (status, _body) =
        common::request(&router, "GET", "/api/runs/not-a-uuid", Some(&cookie), None).await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn detail_returns_the_run_and_its_steps_in_order() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let marker = format!("test.runs.detail.{}", common::unique_suffix());
    let run_id = insert_run(&pool, &marker).await;

    // Inserted out of order on purpose: the response order is the workflow's
    // `started_at` order, not the insertion order.
    insert_step(
        &pool,
        &run_id,
        RunStep {
            name: "urm.push-snapshot",
            status: "succeeded",
            started_at: datetime!(2026-03-01 10:00:20 UTC),
            finished_at: Some(datetime!(2026-03-01 10:00:25 UTC)),
            detail: Some("accounts=2, groups=1, memberships=1"),
        },
    )
    .await;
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
            status: "running",
            started_at: datetime!(2026-03-01 10:00:10 UTC),
            finished_at: None,
            detail: None,
        },
    )
    .await;

    let (status, body) =
        common::request(&router, "GET", &format!("/api/runs/{run_id}"), Some(&cookie), None).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["run"]["id"], run_id, "{body}");
    assert_eq!(body["run"]["workflow_type"], marker, "{body}");
    assert!(body["run"]["started_at"].is_string(), "{body}");
    assert!(body["run"]["template_run_request_id"].is_null(), "{body}");
    assert!(body["run"]["template_revision"].is_null(), "{body}");

    let names: Vec<&str> = body["steps"]
        .as_array()
        .expect("steps is an array")
        .iter()
        .map(|s| s["name"].as_str().expect("name is a string"))
        .collect();
    assert_eq!(names, vec!["urm.load-source", "urm.read-directory", "urm.push-snapshot"], "{body}");

    let steps = body["steps"].as_array().expect("steps is an array");
    assert_eq!(steps[0]["detail"], "directory.ldap", "{body}");
    assert_eq!(steps[0]["finished_at"], "2026-03-01T10:00:02Z", "{body}");
    assert_eq!(steps[1]["status"], "running", "{body}");
    assert!(steps[1]["finished_at"].is_null(), "{body}");
    assert!(steps[1]["detail"].is_null(), "{body}");
    assert_eq!(steps[2]["detail"], "accounts=2, groups=1, memberships=1", "{body}");

    assert!(steps[0].get("metadata_state").is_none(), "{body}");
    assert!(steps[0].get("journal_attempts").is_none(), "{body}");
    assert!(
        steps.iter().all(|step| step["form_wait_id"].is_null()),
        "ordinary steps have no form wait: {body}"
    );
    assert_eq!(steps[0]["node_id"], "urm.load-source", "{body}");
    assert_eq!(steps[0]["phase"], "execution", "{body}");
    assert_eq!(steps[0]["attempt"], 1, "{body}");
    assert_eq!(steps[0]["attempts"].as_array().expect("attempts").len(), 1, "{body}");
}

#[tokio::test]
async fn a_run_without_steps_returns_an_empty_list() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let marker = format!("test.runs.detail.empty.{}", common::unique_suffix());
    let run_id = insert_run(&pool, &marker).await;

    let (status, body) =
        common::request(&router, "GET", &format!("/api/runs/{run_id}"), Some(&cookie), None).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["steps"].as_array().expect("steps is an array").len(), 0, "{body}");
}

#[tokio::test]
async fn every_seeded_role_can_read_a_run_detail() {
    let (router, pool) = common::router_and_pool().await;
    let marker = format!("test.runs.detail.roles.{}", common::unique_suffix());
    let run_id = insert_run(&pool, &marker).await;

    for role in ["urm-admin", "urm-operator", "urm-readonly"] {
        let cookie = common::authenticated_cookie(&router, &pool, role).await;

        let (status, body) =
            common::request(&router, "GET", &format!("/api/runs/{run_id}"), Some(&cookie), None)
                .await;

        assert_eq!(status, StatusCode::OK, "role {role}: {body}");
    }
}

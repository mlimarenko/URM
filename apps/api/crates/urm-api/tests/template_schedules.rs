//! Integration tests for the template-schedule API: the public
//! `/api/templates/{name}/schedules` CRUD behind `rbac::Guard<SchedulesManage>`
//! and the internal reconcile/request endpoints the worker drives.
//!
//! Session fabrication follows `tests/templates_crud.rs`; the bearer-token
//! `/internal/*` calls follow `tests/internal_template_runs.rs`. Template,
//! source and action names are unique per test — the tables are shared by every
//! test binary running concurrently against one Postgres and are never cleaned.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, Row as _};

mod common;
#[path = "common/lock_queue.rs"]
mod lock_queue;

const TOKEN: &str = "test-internal-worker-token-not-a-real-secret";
const ACTION: &str = "template.schedule.echo";

/// Registers the single action every schedule template here names.
async fn register_action(pool: &PgPool) {
    sqlx::query(
        "insert into plugin_manifest (package, kind, name, inputs_schema, outputs_schema, content_digest) \
         values ('template-schedule-test-fixture', 'action', $1, '{\"type\":\"object\"}'::jsonb, \
                 '{}'::jsonb, $2) \
         on conflict (package, kind, name) do update set inputs_schema = excluded.inputs_schema",
    )
    .bind(ACTION)
    .bind(common::TEST_CONTENT_DIGEST)
    .execute(pool)
    .await
    .expect("the action manifest is registered");
}

/// A one-action graph template body; `variables` become `form.*` substitution
/// placeholders in the action's inputs and are declared as ordinary fields of
/// the explicit launch form URM-159 requires, so a schedule carrying them is
/// accepted.
fn echo_body(variables: &[&str]) -> Value {
    let inputs: Value = variables
        .iter()
        .map(|name| ((*name).to_owned(), json!(format!("{{{{ form.{name} }}}}"))))
        .collect::<serde_json::Map<String, Value>>()
        .into();
    let properties: serde_json::Map<String, Value> = variables
        .iter()
        .map(|name| ((*name).to_owned(), json!({ "type": "string", "title": name })))
        .collect();
    json!({
        "schema_version": 1,
        "start": "lookup",
        "nodes": [
            { "id": "lookup", "type": "action", "action": ACTION, "inputs": inputs },
        ],
        "edges": [{ "from": "lookup", "to": null }],
        "launch_form": common::inline_launch_form(Value::Object(properties), json!([])),
    })
}

async fn create_published_template(router: &Router, cookie: &str, name: &str, body: Value) {
    // URM-159 requires an explicit inline launch form. Bodies that already
    // declare one (the echo fixture) keep it; the rest carry no `form.*`
    // reference and take the canonical empty form.
    let mut body = body;
    if body.get("launch_form").is_none() {
        body.as_object_mut()
            .expect("a graph body is an object")
            .insert("launch_form".to_owned(), common::empty_launch_form());
    }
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
        Some(json!({"expected_revision": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
}

/// Registers the action, creates a unique published template and returns its
/// name.
async fn published_echo_template(
    router: &Router,
    pool: &PgPool,
    cookie: &str,
    variables: &[&str],
) -> String {
    register_action(pool).await;
    let name = format!("test-schedule-{}", common::unique_suffix());
    create_published_template(router, cookie, &name, echo_body(variables)).await;
    name
}

async fn create_schedule(
    router: &Router,
    cookie: &str,
    name: &str,
    body: Value,
) -> (StatusCode, Value) {
    common::request(
        router,
        "POST",
        &format!("/api/templates/{name}/schedules"),
        Some(cookie),
        Some(body),
    )
    .await
}

async fn post_text(router: &Router, cookie: &str, path: &str, body: Value) -> (StatusCode, String) {
    common::request_text(router, "POST", path, Some(cookie), Some(body)).await
}

async fn request_scheduled_run(
    internal: &Router,
    schedule_id: &str,
    fire_key: &str,
) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(
        internal,
        "POST",
        &format!("/internal/template-schedules/{schedule_id}/request"),
        Some(TOKEN),
        json!({ "fire_key": fire_key }),
    )
    .await
}

#[tokio::test]
async fn person_schedule_rechecks_registry_when_created_and_fired() {
    check_registry_schedule(&["person"]).await;
}

#[tokio::test]
async fn account_group_schedule_rechecks_registry_when_created_and_fired() {
    check_registry_schedule(&["account", "group"]).await;
}

async fn check_registry_schedule(kinds: &[&str]) {
    for &kind in kinds {
        let (router, pool) = common::router_and_pool().await;
        let (cookie, creator) =
            common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
        register_action(&pool).await;
        let source = common::insert_source_with_config(
            &pool,
            &format!("schedule-person-{}", common::unique_suffix()),
            json!({}),
        )
        .await;
        let query = match kind {
            "person" => {
                "insert into person(primary_source_id,display_name) values($1,'Person') returning id"
            }
            "account" => {
                "insert into account(source_id,external_id) values($1,'account') returning id"
            }
            _ => {
                "insert into directory_group(source_id,external_id) values($1,'group') returning id"
            }
        };
        let person: sqlx::types::Uuid =
            sqlx::query_scalar(query).bind(source).fetch_one(&pool).await.unwrap();
        let missing = sqlx::types::Uuid::new_v4().to_string();
        let name = format!("person-schedule-{}", common::unique_suffix());
        let mut body = echo_body(&["person"]);
        body["launch_form"] = common::inline_launch_form(
            json!({"person":{"type":"string","title":"Person","format":format!("urm-{kind}-id")}}),
            json!(["person"]),
        );
        create_published_template(&router, &cookie, &name, body).await;
        let (status, _) = create_schedule(
            &router,
            &cookie,
            &name,
            json!({"expected_revision":2,"every_seconds":3600,"variables":{"person":missing}}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, schedule) = create_schedule(&router, &cookie, &name, json!({"expected_revision":2,"every_seconds":3600,"variables":{"person":person.to_string()}})).await;
        assert_eq!(status, StatusCode::CREATED, "{schedule}");
        let id = schedule["id"].as_str().unwrap();
        let internal = common::internal_router(pool.clone(), TOKEN);
        let accepted = format!("person-fire-{}", common::unique_suffix());
        let (status, receipt) = request_scheduled_run(&internal, id, &accepted).await;
        assert_eq!(status, StatusCode::OK, "{receipt}");
        let variables: Value =
            sqlx::query_scalar("select variables from template_run_request where fire_key=$1")
                .bind(&accepted)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(variables["person"], person.to_string());
        sqlx::query("update template_schedule set variables=$2 where id=$1::uuid")
            .bind(id)
            .bind(json!({"person":missing}))
            .execute(&pool)
            .await
            .unwrap();
        let rejected = format!("person-fire-invalid-{}", common::unique_suffix());
        let (status, _) = request_scheduled_run(&internal, id, &rejected).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let count: i64 =
            sqlx::query_scalar("select count(*) from template_run_request where fire_key=$1")
                .bind(&rejected)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count, 0);
        let (status, replay) = request_scheduled_run(&internal, id, &accepted).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(receipt["id"], replay["id"]);
        sqlx::query("update template_schedule set variables=$2 where id=$1::uuid")
            .bind(id)
            .bind(json!({"person":person.to_string()}))
            .execute(&pool)
            .await
            .unwrap();
        let role = format!("person-scheduler-no-read-{}", common::unique_suffix());
        sqlx::query("insert into role(name) values($1)").bind(&role).execute(&pool).await.unwrap();
        sqlx::query("update group_role_mapping set role_id=(select id from role where name=$2) where group_name=$1")
        .bind(format!("test-live-{creator}")).bind(&role).execute(&pool).await.unwrap();
        let forbidden = format!("person-fire-forbidden-{}", common::unique_suffix());
        let (status, _) = request_scheduled_run(&internal, id, &forbidden).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let count: i64 =
            sqlx::query_scalar("select count(*) from template_run_request where fire_key=$1")
                .bind(&forbidden)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count, 0);
        assert_eq!(request_scheduled_run(&internal, id, &accepted).await.0, StatusCode::OK);
    }
}

#[tokio::test]
async fn schedule_fire_preserves_string_lists_and_rejects_stored_list_references() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    register_action(&pool).await;
    let name = format!("urm168-scheduled-list-{}", common::unique_suffix());
    let mut body = echo_body(&["groups"]);
    body["launch_form"] = common::inline_launch_form(
        json!({"groups":{
            "type":"array","title":"Groups","uniqueItems":true,"items":{"type":"string"}
        }}),
        json!(["groups"]),
    );
    create_published_template(&router, &cookie, &name, body).await;
    let values = json!({"groups":["b","a"]});
    let (status, schedule) = create_schedule(
        &router,
        &cookie,
        &name,
        json!({"expected_revision":2, "every_seconds":3600,"variables":values}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{schedule}");
    let id = schedule["id"].as_str().expect("schedule id");
    let internal = common::internal_router(pool.clone(), TOKEN);
    let fire = format!("list-fire-{}", common::unique_suffix());
    let (status, request) = request_scheduled_run(&internal, id, &fire).await;
    assert_eq!(status, StatusCode::OK, "{request}");
    let queued: String =
        sqlx::query_scalar("select variables::text from template_run_request where fire_key=$1")
            .bind(&fire)
            .fetch_one(&pool)
            .await
            .expect("scheduled list snapshot");
    assert_eq!(serde_json::from_str::<Value>(&queued).expect("queued JSON"), values);
    sqlx::query("update template_schedule set variables=$2::jsonb where id=$1::uuid")
        .bind(id)
        .bind(json!({"groups":[format!("{}synthetic-stored-list", "secret://")]}).to_string())
        .execute(&pool)
        .await
        .expect("simulate untrusted stored list");
    let rejected_fire = format!("list-rejected-fire-{}", common::unique_suffix());
    let (status, _) = request_scheduled_run(&internal, id, &rejected_fire).await;
    // A stored schedule conflicting with its pinned form is a 409, unlike a
    // malformed public creation request; either path must enqueue nothing.
    assert_eq!(status, StatusCode::CONFLICT);
    let count: i64 =
        sqlx::query_scalar("select count(*) from template_run_request where fire_key=$1")
            .bind(&rejected_fire)
            .fetch_one(&pool)
            .await
            .expect("rejected fire count");
    assert_eq!(count, 0);
}

#[tokio::test]
async fn every_schedule_route_without_a_session_is_unauthorized() {
    let (router, _pool) = common::router_and_pool().await;

    common::assert_unauthorized(&router, "GET", "/api/templates/whatever/schedules").await;
    common::assert_unauthorized(&router, "POST", "/api/templates/whatever/schedules").await;
    common::assert_unauthorized(
        &router,
        "PATCH",
        "/api/templates/whatever/schedules/11111111-1111-4111-8111-111111111111",
    )
    .await;
    common::assert_unauthorized(
        &router,
        "DELETE",
        "/api/templates/whatever/schedules/11111111-1111-4111-8111-111111111111",
    )
    .await;
}

#[tokio::test]
async fn scheduling_without_schedules_manage_is_forbidden() {
    let (router, pool) = common::router_and_pool().await;
    // `urm-readonly` carries only read permissions (migrations/0001_init.sql)
    // and 0021 grants schedules.manage to admin alone.
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let name = published_echo_template(&router, &pool, &admin, &[]).await;
    // The template exists and is publishable; scheduling it as an auditor must
    // still be refused.
    let (status, _body) = create_schedule(
        &router,
        &auditor,
        &name,
        json!({"expected_revision":2,  "every_seconds": 3600 }),
    )
    .await;

    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn scheduling_an_unknown_template_is_not_found() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-schedule-missing-{}", common::unique_suffix());

    let (status, body) = post_text(
        &router,
        &cookie,
        &format!("/api/templates/{name}/schedules"),
        json!({"expected_revision":2,  "every_seconds": 3600 }),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn scheduling_a_draft_template_is_conflict() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-schedule-draft-{}", common::unique_suffix());
    // Created but never published.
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
        &format!("/api/templates/{name}/schedules"),
        json!({"expected_revision":2,  "every_seconds": 3600 }),
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn scheduling_rejects_a_cadence_below_the_minimum() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = published_echo_template(&router, &pool, &cookie, &[]).await;

    let (status, _body) = create_schedule(
        &router,
        &cookie,
        &name,
        json!({"expected_revision":2,  "every_seconds": 59 }),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn scheduling_rejects_a_cadence_above_the_maximum() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = published_echo_template(&router, &pool, &cookie, &[]).await;

    let (status, _body) = create_schedule(
        &router,
        &cookie,
        &name,
        json!({"expected_revision":2,  "every_seconds": 31_536_001 }),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn scheduling_rejects_a_non_integer_cadence_with_bad_request() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = published_echo_template(&router, &pool, &cookie, &[]).await;

    let (status, _body) = create_schedule(
        &router,
        &cookie,
        &name,
        json!({"expected_revision":2,  "every_seconds": 60.5 }),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "a fractional cadence is not an integer");
}

#[tokio::test]
async fn scheduling_rejects_malformed_variables() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = published_echo_template(&router, &pool, &cookie, &[]).await;

    let (status, body) = post_text(
        &router,
        &cookie,
        &format!("/api/templates/{name}/schedules"),
        json!({"expected_revision":2,  "every_seconds": 3600, "variables": [1, 2, 3] }),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body, "variables must be a JSON object", "{body}");
}

#[tokio::test]
async fn create_list_disable_enable_delete_round_trip_with_audit() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = published_echo_template(&router, &pool, &cookie, &["login"]).await;

    let (status, created) = create_schedule(
        &router,
        &cookie,
        &name,
        json!({"expected_revision":2,  "every_seconds": 3600, "variables": { "login": "jdoe" } }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["template_name"], name, "{created}");
    assert_eq!(created["every_seconds"], 3600, "{created}");
    assert_eq!(created["variables"], json!({ "login": "jdoe" }), "{created}");
    assert_eq!(created["enabled"], true, "{created}");
    assert!(created["created_by"].is_string(), "{created}");
    assert!(created["last_run"].is_null(), "{created}");
    assert!(created["created_at"].is_string(), "{created}");
    let id = created["id"].as_str().expect("id is a string").to_owned();
    let target = format!("{name}/{id}");
    assert!(
        common::audit_event_exists(&pool, "template.schedule.create", &target).await,
        "creating a schedule must write its audit row"
    );

    let (status, list) = common::request(
        &router,
        "GET",
        &format!("/api/templates/{name}/schedules"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let items = list["items"].as_array().expect("items is an array");
    assert_eq!(items.len(), 1, "{list}");
    assert_eq!(items[0]["id"], id, "{list}");

    let (status, updated) = common::request(
        &router,
        "PATCH",
        &format!("/api/templates/{name}/schedules/{id}"),
        Some(&cookie),
        Some(json!({ "enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["enabled"], false, "{updated}");
    assert!(
        common::audit_event_exists(&pool, "template.schedule.update", &target).await,
        "disabling a schedule must write its audit row"
    );

    let (status, enabled) = common::request(
        &router,
        "PATCH",
        &format!("/api/templates/{name}/schedules/{id}"),
        Some(&cookie),
        Some(json!({ "enabled": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{enabled}");
    assert_eq!(enabled["enabled"], true, "{enabled}");

    let (status, _body) = common::request(
        &router,
        "DELETE",
        &format!("/api/templates/{name}/schedules/{id}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        common::audit_event_exists(&pool, "template.schedule.delete", &target).await,
        "deleting a schedule must write its audit row"
    );

    let (status, list) = common::request(
        &router,
        "GET",
        &format!("/api/templates/{name}/schedules"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert!(list["items"].as_array().expect("items is an array").is_empty(), "{list}");
}

#[tokio::test]
async fn update_or_delete_on_a_foreign_schedule_is_not_found() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let ours = published_echo_template(&router, &pool, &cookie, &[]).await;
    let other = published_echo_template(&router, &pool, &cookie, &[]).await;
    let (status, other_schedule) = create_schedule(
        &router,
        &cookie,
        &other,
        json!({"expected_revision":2,  "every_seconds": 3600 }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{other_schedule}");
    let other_id = other_schedule["id"].as_str().expect("id is a string");

    let (status, _body) = common::request(
        &router,
        "PATCH",
        &format!("/api/templates/{ours}/schedules/{other_id}"),
        Some(&cookie),
        Some(json!({ "enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "a schedule must not answer under another template");

    let (status, _body) = common::request(
        &router,
        "DELETE",
        &format!("/api/templates/{ours}/schedules/{other_id}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a schedule must not be deleted through another template"
    );
}

/// Creates a schedule through the API, then reports a run for it through the
/// internal route and proves the identity is persisted and readable back.
#[tokio::test]
async fn report_run_persists_schedule_id_and_last_run_is_derivable() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, principal) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let name = published_echo_template(&router, &pool, &cookie, &[]).await;
    let (status, schedule) = create_schedule(
        &router,
        &cookie,
        &name,
        json!({"expected_revision":2,  "every_seconds": 3600 }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{schedule}");
    let schedule_id = schedule["id"].as_str().expect("id is a string").to_owned();

    let internal = common::internal_router(pool.clone(), TOKEN);
    let temporal_run_id = format!("scheduled-run-{}", common::unique_suffix());
    let (status, request) = request_scheduled_run(&internal, &schedule_id, &temporal_run_id).await;
    assert_eq!(status, StatusCode::OK, "{request}");
    let request_id = request["id"].as_str().expect("request id");
    let revision: i64 =
        sqlx::query_scalar("select template_revision from template_run_request where id=$1::uuid")
            .bind(request_id)
            .fetch_one(&pool)
            .await
            .expect("accepted revision");
    let (status, reported) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/runs",
        Some(TOKEN),
        json!({
            "temporal_workflow_id": format!("template-run-{request_id}"),
            "temporal_run_id": temporal_run_id,
            "workflow_type": "urm.run-template",
            "status": "succeeded",
            "started_at": "2026-05-01T10:00:00Z",
            "schedule_id": schedule_id,
            "template_name": name,
            "template_revision": revision,
            "template_run_request_id": request_id,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reported}");
    let run_id = reported["id"].as_str().expect("id is a string").to_owned();

    let stored: Option<sqlx::types::Uuid> =
        sqlx::query_scalar("select schedule_id from run where temporal_run_id = $1")
            .bind(&temporal_run_id)
            .fetch_one(&pool)
            .await
            .expect("the reported run exists");
    assert_eq!(stored.map(|id| id.to_string()).as_deref(), Some(schedule_id.as_str()));
    let owner: sqlx::types::Uuid = sqlx::query_scalar("select q.requested_by_principal_id from run r join template_run_request q on q.id=r.template_run_request_id where r.temporal_run_id=$1")
        .bind(&temporal_run_id).fetch_one(&pool).await.expect("scheduled run owner");
    assert_eq!(owner, principal, "schedule creator is the immutable request initiator");

    // A report without its immutable request identity is rejected, not merged
    // with stored provenance through a compatibility fallback.
    let (status, second) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/runs",
        Some(TOKEN),
        json!({
            "temporal_workflow_id": "workflow",
            "temporal_run_id": temporal_run_id,
            "workflow_type": "urm.run-template",
            "status": "succeeded",
            "started_at": "2026-05-01T10:00:00Z",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{second}");
    let stored_after: Option<sqlx::types::Uuid> =
        sqlx::query_scalar("select schedule_id from run where temporal_run_id = $1")
            .bind(&temporal_run_id)
            .fetch_one(&pool)
            .await
            .expect("the reported run exists");
    assert_eq!(
        stored_after.map(|id| id.to_string()).as_deref(),
        Some(schedule_id.as_str()),
        "a later report must not erase the schedule identity"
    );

    // The read model exposes the identity on both surfaces.
    let (status, detail) =
        common::request(&router, "GET", &format!("/api/runs/{run_id}"), Some(&auditor), None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["run"]["schedule_id"], schedule_id, "{detail}");

    let (status, list) = common::request(
        &router,
        "GET",
        &format!("/api/templates/{name}/schedules"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let last_run = &list["items"][0]["last_run"];
    assert_eq!(last_run["id"], run_id, "{list}");
    assert_eq!(last_run["status"], "succeeded", "{list}");
    assert_eq!(last_run["started_at"], "2026-05-01T10:00:00Z", "{list}");
}

#[tokio::test]
async fn internal_reconcile_lists_schedule_definitions() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = published_echo_template(&router, &pool, &cookie, &[]).await;
    let (status, schedule) = create_schedule(
        &router,
        &cookie,
        &name,
        json!({"expected_revision":2,  "every_seconds": 7200 }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{schedule}");
    let id = schedule["id"].as_str().expect("id is a string").to_owned();

    let internal = common::internal_router(pool.clone(), TOKEN);
    let (status, body) =
        common::request_with_bearer(&internal, "/internal/template-schedules", Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let record = body
        .as_array()
        .expect("the reconcile input is a plain array")
        .iter()
        .find(|record| record["id"] == id)
        .unwrap_or_else(|| panic!("the schedule is listed: {body}"));
    assert_eq!(record["template_name"], name, "{body}");
    assert_eq!(record["every_seconds"], 7200, "{body}");
    assert_eq!(record["enabled"], true, "{body}");
}

#[tokio::test]
async fn internal_request_creates_a_pending_request_carrying_schedule_and_creator() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, creator_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let name = published_echo_template(&router, &pool, &cookie, &["login"]).await;
    let body = echo_body(&["login"]);
    let (status, schedule) = create_schedule(
        &router,
        &cookie,
        &name,
        json!({"expected_revision":2,  "every_seconds": 900, "variables": { "login": "jdoe" } }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{schedule}");
    let schedule_id = schedule["id"].as_str().expect("id is a string").to_owned();
    let fire_key = format!("fire-1-{}", common::unique_suffix());

    let internal = common::internal_router(pool.clone(), TOKEN);
    let (status, request) = request_scheduled_run(&internal, &schedule_id, &fire_key).await;
    assert_eq!(status, StatusCode::OK, "{request}");
    assert_eq!(request["template_name"], name, "{request}");
    assert_eq!(request["template_revision"], 2, "{request}");
    assert_eq!(request["schedule_id"], schedule_id, "{request}");
    let request_id = request["id"].as_str().expect("id is a string");

    let row = sqlx::query(
        "select dry_run, status, schedule_id, requested_by_principal_id, \
                variables::text as variables, body::text as body \
         from template_run_request where id = $1::uuid",
    )
    .bind(request_id)
    .fetch_one(&pool)
    .await
    .expect("the request row exists");
    let dry_run: bool = row.get("dry_run");
    let status: String = row.get("status");
    let stored_schedule: Option<sqlx::types::Uuid> = row.get("schedule_id");
    let requester: Option<sqlx::types::Uuid> = row.get("requested_by_principal_id");
    let variables: Value =
        serde_json::from_str(&row.get::<String, _>("variables")).expect("variables are JSON");
    let stored_body: Value =
        serde_json::from_str(&row.get::<String, _>("body")).expect("the body is JSON");
    assert!(!dry_run, "a scheduled run is a real request");
    assert_eq!(status, "pending");
    assert_eq!(stored_schedule.map(|id| id.to_string()).as_deref(), Some(schedule_id.as_str()));
    assert_eq!(requester, Some(creator_id), "the request carries the schedule's creator");
    assert_eq!(variables, json!({ "login": "jdoe" }));
    assert_eq!(stored_body, body, "the request snapshots the published body");
}

#[tokio::test]
async fn internal_request_is_idempotent_on_fire_key() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = published_echo_template(&router, &pool, &cookie, &[]).await;
    let (status, schedule) = create_schedule(
        &router,
        &cookie,
        &name,
        json!({"expected_revision":2,  "every_seconds": 900 }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{schedule}");
    let schedule_id = schedule["id"].as_str().expect("id is a string").to_owned();
    let fire_key = format!("fire-stable-{}", common::unique_suffix());

    let internal = common::internal_router(pool.clone(), TOKEN);
    let (status, first) = request_scheduled_run(&internal, &schedule_id, &fire_key).await;
    assert_eq!(status, StatusCode::OK, "{first}");

    // Повтор приходит уже после выключения расписания: заявка заведена первым
    // вызовом, и повтор обязан вернуть её, а не отказать по выключенному
    // расписанию.
    let (status, body) = common::request(
        &router,
        "PATCH",
        &format!("/api/templates/{name}/schedules/{schedule_id}"),
        Some(&cookie),
        Some(json!({ "enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, second) = request_scheduled_run(&internal, &schedule_id, &fire_key).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(first["id"], second["id"], "a repeated fire must return the first request");

    let (status, other) = create_schedule(
        &router,
        &cookie,
        &name,
        json!({"expected_revision":2,"every_seconds":900}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{other}");
    let (status, _) =
        request_scheduled_run(&internal, other["id"].as_str().expect("other schedule"), &fire_key)
            .await;
    assert_eq!(status, StatusCode::CONFLICT, "another schedule cannot borrow an accepted fire key");

    let count: i64 =
        sqlx::query_scalar("select count(*) from template_run_request where fire_key = $1")
            .bind(&fire_key)
            .fetch_one(&pool)
            .await
            .expect("template_run_request is readable");
    assert_eq!(count, 1, "one fire must enqueue exactly one request");

    // Two valid schedules racing the same new key must not share the winner's receipt.
    let (status, third) = create_schedule(
        &router,
        &cookie,
        &name,
        json!({"expected_revision":2,"every_seconds":900}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{third}");
    let race_key = format!("fire-collision-{}", common::unique_suffix());
    let (left, right) = tokio::join!(
        request_scheduled_run(&internal, other["id"].as_str().expect("other schedule"), &race_key),
        request_scheduled_run(&internal, third["id"].as_str().expect("third schedule"), &race_key),
    );
    assert!(
        (left.0 == StatusCode::OK && right.0 == StatusCode::CONFLICT)
            || (left.0 == StatusCode::CONFLICT && right.0 == StatusCode::OK),
        "cross-schedule collision: {left:?}, {right:?}"
    );
    let stored: Vec<sqlx::types::Uuid> =
        sqlx::query_scalar("select schedule_id from template_run_request where fire_key=$1")
            .bind(&race_key)
            .fetch_all(&pool)
            .await
            .expect("collision receipt");
    let winner = if left.0 == StatusCode::OK { &other } else { &third };
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].to_string(), winner["id"].as_str().expect("winning schedule"));
}

#[tokio::test]
async fn overlapping_same_fire_returns_accepted_receipt_after_current_template_replacement() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = published_echo_template(&router, &pool, &cookie, &["value"]).await;
    let (status, schedule) = create_schedule(
        &router,
        &cookie,
        &name,
        json!({"expected_revision":2,"every_seconds":900,"variables":{"value":"accepted"}}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{schedule}");
    let schedule_id = schedule["id"].as_str().expect("schedule id").to_owned();
    let fire_key = format!("overlapping-fire-{}", common::unique_suffix());
    let internal = common::internal_router(pool.clone(), TOKEN);

    // Queue A's publication read, the authoring replacement, then B. PostgreSQL
    // tuple-lock ordering puts the edit between the two intake attempts; the
    // observed wait graph, not task timing, establishes each barrier.
    let mut barrier = pool.begin().await.expect("template row barrier");
    let blocker: i32 = sqlx::query_scalar("select pg_backend_pid()")
        .fetch_one(&mut *barrier)
        .await
        .expect("barrier backend");
    sqlx::query("select id from template where name=$1 for update")
        .bind(&name)
        .fetch_one(&mut *barrier)
        .await
        .expect("hold publication row");
    let first = {
        let internal = internal.clone();
        let schedule_id = schedule_id.clone();
        let fire_key = fire_key.clone();
        tokio::spawn(async move { request_scheduled_run(&internal, &schedule_id, &fire_key).await })
    };
    lock_queue::blocked_writers(&pool, blocker, 1).await;

    let replacement = {
        let router = router.clone();
        let cookie = cookie.clone();
        let name = name.clone();
        let mut edited = echo_body(&["value"]);
        edited["nodes"][0]["name"] = json!("Replaced current template");
        tokio::spawn(async move {
            common::request(
                &router,
                "PUT",
                &format!("/api/templates/{name}"),
                Some(&cookie),
                Some(json!({"expected_revision":2,"body":edited})),
            )
            .await
        })
    };
    lock_queue::blocked_writers(&pool, blocker, 2).await;
    let overlapping = {
        let internal = internal.clone();
        let schedule_id = schedule_id.clone();
        let fire_key = fire_key.clone();
        tokio::spawn(async move { request_scheduled_run(&internal, &schedule_id, &fire_key).await })
    };
    // Before serialization, both requests have missed the receipt and B waits
    // behind the edit. With global fire-key serialization, B instead waits on
    // A's transaction, still transitively behind this same native barrier.
    lock_queue::blocked_writers(&pool, blocker, 3).await;
    let before: i64 =
        sqlx::query_scalar("select count(*) from template_run_request where fire_key=$1")
            .bind(&fire_key)
            .fetch_one(&pool)
            .await
            .expect("neither intake has accepted the identity yet");
    assert_eq!(before, 0);
    barrier.commit().await.expect("release the ordered intake/edit queue");

    let (first, replacement, overlapping) =
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            (
                first.await.expect("first intake task"),
                replacement.await.expect("replacement task"),
                overlapping.await.expect("overlapping intake task"),
            )
        })
        .await
        .expect("ordered intake/edit transactions finish without deadlock");
    assert_eq!(first.0, StatusCode::OK, "first intake: {}", first.1);
    assert_eq!(replacement.0, StatusCode::OK, "author edit: {}", replacement.1);
    assert_eq!(replacement.1["published"], false);
    assert_eq!(replacement.1["revision"], 3);
    assert_eq!(overlapping.0, StatusCode::OK, "accepted fire retry: {}", overlapping.1);
    assert_eq!(overlapping.1, first.1, "overlapping retry returns the winning immutable receipt");
    let accepted: (i64, i64, Value) = sqlx::query_as(
        "select count(*),min(template_revision),min(variables::text)::jsonb \
         from template_run_request where fire_key=$1",
    )
    .bind(&fire_key)
    .fetch_one(&pool)
    .await
    .expect("exactly one original snapshot remains accepted");
    assert_eq!(accepted, (1, 2, json!({"value":"accepted"})));
}

#[tokio::test]
async fn current_edit_invalidates_new_fires_but_preserves_accepted_fire_retries() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = published_echo_template(&router, &pool, &cookie, &["login"]).await;
    let (status, schedule) = create_schedule(
        &router,
        &cookie,
        &name,
        json!({"expected_revision":2,"every_seconds":900,"variables":{"login":"jdoe"}}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{schedule}");
    let id = schedule["id"].as_str().expect("schedule id");
    let stored_revision: i64 =
        sqlx::query_scalar("select template_revision from template_schedule where id=$1::uuid")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("stored schedule revision");
    assert_eq!(stored_revision, 2);
    let internal = common::internal_router(pool.clone(), TOKEN);
    let fire_key = format!("accepted-fire-{}", common::unique_suffix());
    let (status, accepted) = request_scheduled_run(&internal, id, &fire_key).await;
    assert_eq!(status, StatusCode::OK, "{accepted}");
    assert_eq!(accepted["template_revision"], 2);
    let snapshot: (Value,Value,Value,i64) = sqlx::query_as(
        "select body,execution_manifest,variables,template_revision from template_run_request where fire_key=$1"
    ).bind(&fire_key).fetch_one(&pool).await.expect("accepted snapshot");
    assert_eq!(snapshot.0, echo_body(&["login"]));
    assert_eq!(snapshot.2, json!({"login":"jdoe"}));

    let (status, current) = common::request(
        &router,
        "PUT",
        &format!("/api/templates/{name}"),
        Some(&cookie),
        Some(json!({"expected_revision":2,"body":echo_body(&["other_login"])})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{current}");
    assert_eq!(current["published"], false);
    let new_fire = format!("new-fire-{}", common::unique_suffix());
    let (status, _) = request_scheduled_run(&internal, id, &new_fire).await;
    assert_eq!(status, StatusCode::CONFLICT, "draft authoring invalidates schedules");
    let (status, retried) = request_scheduled_run(&internal, id, &fire_key).await;
    assert_eq!(status, StatusCode::OK, "{retried}");
    assert_eq!(retried, accepted, "an accepted fire is retried by identity, not current authoring");

    let (status, published) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(&cookie),
        Some(json!({"expected_revision":3})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published}");
    let (status, _) = request_scheduled_run(&internal, id, &new_fire).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "republishing cannot silently rebind stored variables"
    );
    let (status, retried) = request_scheduled_run(&internal, id, &fire_key).await;
    assert_eq!(status, StatusCode::OK, "{retried}");
    assert_eq!(retried, accepted);
    let retained: (Value,Value,Value,i64) = sqlx::query_as(
        "select body,execution_manifest,variables,template_revision from template_run_request where fire_key=$1"
    ).bind(&fire_key).fetch_one(&pool).await.expect("retained snapshot");
    assert_eq!(retained, snapshot);
    let queued: i64 =
        sqlx::query_scalar("select count(*) from template_run_request where fire_key=$1")
            .bind(new_fire)
            .fetch_one(&pool)
            .await
            .expect("invalidated fire count");
    assert_eq!(queued, 0);
}

#[tokio::test]
async fn schedule_without_a_revision_is_rejected_at_storage_boundary() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, creator) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let name = published_echo_template(&router, &pool, &cookie, &[]).await;
    // A ready publication does not authorize inference of a missing revision.
    let result = sqlx::query(
        "insert into template_schedule (template_id, every_seconds, template_revision, created_by_principal_id) \
         select id, 900, null, $2 from template where name = $1 returning id",
    )
    .bind(&name)
    .bind(creator)
    .execute(&pool)
    .await;
    let error = result.expect_err("a schedule requires an explicit revision");
    assert_eq!(
        error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some("23502")
    );
}

#[tokio::test]
async fn internal_request_rejects_a_blank_fire_key() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = published_echo_template(&router, &pool, &cookie, &[]).await;
    let (status, schedule) = create_schedule(
        &router,
        &cookie,
        &name,
        json!({"expected_revision":2,  "every_seconds": 900 }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{schedule}");
    let schedule_id = schedule["id"].as_str().expect("id is a string");

    let internal = common::internal_router(pool.clone(), TOKEN);
    let (status, _body) = request_scheduled_run(&internal, schedule_id, "   ").await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn internal_request_on_an_unknown_schedule_is_not_found() {
    let (router, pool) = common::router_and_pool().await;
    let _cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;

    let internal = common::internal_router(pool, TOKEN);
    let (status, _body) =
        request_scheduled_run(&internal, "11111111-1111-4111-8111-111111111111", "fire-missing")
            .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn internal_request_on_a_disabled_schedule_is_conflict() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = published_echo_template(&router, &pool, &cookie, &[]).await;
    let (status, schedule) = create_schedule(
        &router,
        &cookie,
        &name,
        json!({"expected_revision":2,  "every_seconds": 900 }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{schedule}");
    let schedule_id = schedule["id"].as_str().expect("id is a string").to_owned();
    let (status, _body) = common::request(
        &router,
        "PATCH",
        &format!("/api/templates/{name}/schedules/{schedule_id}"),
        Some(&cookie),
        Some(json!({ "enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let internal = common::internal_router(pool.clone(), TOKEN);
    let (status, _body) = request_scheduled_run(&internal, &schedule_id, "fire-disabled").await;

    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn internal_request_for_a_draft_template_is_conflict() {
    let (router, pool) = common::router_and_pool().await;
    let (_, creator) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let name = format!("test-schedule-unpublished-{suffix}");
    // A draft-only template and a schedule pointing at it, both written
    // directly: the public create route refuses this pair, so a stale schedule
    // is the only way the worker can meet an unpublished template.
    let template_id: sqlx::types::Uuid =
        sqlx::query_scalar("insert into template (name,body) values ($1,'{}') returning id")
            .bind(&name)
            .fetch_one(&pool)
            .await
            .expect("template insert succeeds");
    let schedule_id: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into template_schedule (template_id, every_seconds, template_revision, created_by_principal_id) values ($1, 900, 1, $2) returning id",
    )
    .bind(template_id)
    .bind(creator)
    .fetch_one(&pool)
    .await
    .expect("schedule insert succeeds");

    let internal = common::internal_router(pool.clone(), TOKEN);
    let (status, _body) =
        request_scheduled_run(&internal, &schedule_id.to_string(), "fire-unpublished").await;

    assert_eq!(status, StatusCode::CONFLICT);
}

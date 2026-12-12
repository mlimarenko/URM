//! `/api/notifications` inbox/recipient reads plus the worker terminal-report
//! protocol that produces them.
//!
//! The delivery path is exercised the way production reaches it: a template
//! body with `notifications` is published through the public API, a run request
//! is queued, and the worker reports the run's terminal state over the
//! bearer-guarded `/internal/runs` (or `/internal/runs/{id}/canceled`) route.
//! The endpoint carries no policy, recipient or actor of its own — the audience
//! is the immutable `template_run_request` snapshot and its
//! `requested_by_principal_id` — so these tests assert the outcome rows, never
//! a private delivery export.
//!
//! `process_notification` rows for the inbox-read tests are seeded directly:
//! those cases own the read surface, not the delivery protocol, and the generic
//! `'test'` run they attach to is never a real delivery fixture.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, Row as _};
use uuid::Uuid;

mod common;

const EVENT_SUCCEEDED: &str = "run.succeeded";
/// The shared bearer guard token every `/internal/*` call needs. Synthetic, not
/// a production secret.
const INTERNAL_TOKEN: &str = "notifications-protocol-test-token-0123456789abcdef";
/// `template_runs::WORKFLOW_TYPE` — the only workflow kind with a request link.
const WORKFLOW_TYPE: &str = "urm.run-template";

// ---------------------------------------------------------------------------
// Inbox fixtures (direct SQL: the read surface owns these rows).
// ---------------------------------------------------------------------------

/// Inserts a generic `'test'` run and returns its id. `temporal_run_id` is
/// unique per run, so the shared `run` table never collides across tests. This
/// run kind has no request link and is never a delivery fixture.
async fn insert_run(pool: &PgPool, status: &str) -> Uuid {
    let suffix = common::unique_suffix();
    sqlx::query(
        "insert into run (temporal_workflow_id, temporal_run_id, workflow_type, status, started_at, finished_at) \
         values ($1, $2, $3, $4, now(), now()) returning id",
    )
    .bind(format!("wf-{suffix}"))
    .bind(format!("run-{suffix}"))
    .bind("test")
    .bind(status)
    .fetch_one(pool)
    .await
    .expect("run insert succeeds")
    .get("id")
}

async fn insert_notification(
    pool: &PgPool,
    run_id: Uuid,
    principal_id: Uuid,
    rule_id: &str,
    subject: &str,
    body: &str,
) -> Uuid {
    sqlx::query(
        "insert into process_notification (run_id, rule_id, event, principal_id, subject, body) \
         values ($1, $2, $3, $4, $5, $6) returning id",
    )
    .bind(run_id)
    .bind(rule_id)
    .bind(EVENT_SUCCEEDED)
    .bind(principal_id)
    .bind(subject)
    .bind(body)
    .fetch_one(pool)
    .await
    .expect("notification insert succeeds")
    .get("id")
}

async fn insert_principal(pool: &PgPool, label: &str) -> Uuid {
    let subject = format!("{label}-{}", common::unique_suffix());
    sqlx::query_scalar("insert into principal (subject, display_name) values ($1, $1) returning id")
        .bind(&subject)
        .fetch_one(pool)
        .await
        .expect("principal insert succeeds")
}

// ---------------------------------------------------------------------------
// The canonical run protocol fixtures.
// ---------------------------------------------------------------------------

/// The minimal graph plus a `notifications` array — the body the publish gate
/// validates.
fn graph_with_notifications(notifications: Value) -> Value {
    let mut body = common::minimal_graph();
    body.as_object_mut()
        .expect("the graph is an object")
        .insert("notifications".to_owned(), notifications);
    body
}

/// Publishes the current template with `notifications`.
async fn publish_template(router: &Router, cookie: &str, name: &str, notifications: Value) {
    let body = graph_with_notifications(notifications);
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

/// A running real run opened through the public API and the worker report.
struct RunningRun {
    request: Uuid,
    revision: i64,
    run_id: String,
    run_uuid: Uuid,
}

fn run_report(name: &str, request: Uuid, revision: i64, run_id: &str, status: &str) -> Value {
    let finished_at = if status == "running" { Value::Null } else { json!("2026-10-01T00:01:00Z") };
    json!({
        "temporal_workflow_id": format!("template-run-{request}"),
        "temporal_run_id": run_id,
        "workflow_type": WORKFLOW_TYPE,
        "status": status,
        "started_at": "2026-10-01T00:00:00Z",
        "finished_at": finished_at,
        "template_name": name,
        "template_revision": revision,
        "template_run_request_id": request,
    })
}

async fn post_report(internal: &Router, payload: Value) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(
        internal,
        "POST",
        "/internal/runs",
        Some(INTERNAL_TOKEN),
        payload,
    )
    .await
}

async fn finish(
    internal: &Router,
    name: &str,
    run: &RunningRun,
    status: &str,
) -> (StatusCode, Value) {
    post_report(internal, run_report(name, run.request, run.revision, &run.run_id, status)).await
}

/// A request-terminal acknowledgement: `POST /internal/template-runs/{id}/finished`.
async fn post_finish(internal: &Router, request: Uuid, status: &str) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(
        internal,
        "POST",
        &format!("/internal/template-runs/{request}/finished"),
        Some(INTERNAL_TOKEN),
        json!({ "status": status }),
    )
    .await
}

/// Queues a real run request through the public API and reads its pinned
/// revision.
async fn queue_request(router: &Router, pool: &PgPool, cookie: &str, name: &str) -> (Uuid, i64) {
    let revision: i64 = sqlx::query_scalar("select revision from template where name=$1")
        .bind(name)
        .fetch_one(pool)
        .await
        .expect("current revision");
    let (status, response) = common::request(
        router,
        "POST",
        &format!("/api/templates/{name}/run"),
        Some(cookie),
        Some(json!({"expected_revision":revision})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{response}");
    let request: Uuid =
        response["id"].as_str().expect("the 202 names the request").parse().expect("request uuid");
    let revision: i64 =
        sqlx::query_scalar("select template_revision from template_run_request where id = $1")
            .bind(request)
            .fetch_one(pool)
            .await
            .expect("the queued request pins a revision");
    (request, revision)
}

/// Queues a real run request and opens it with a `running` report.
async fn open_running_run(
    router: &Router,
    pool: &PgPool,
    internal: &Router,
    cookie: &str,
    name: &str,
) -> RunningRun {
    let (request, revision) = queue_request(router, pool, cookie, name).await;
    let run_id = format!("notif-{}", common::unique_suffix());
    let (status, body) =
        post_report(internal, run_report(name, request, revision, &run_id, "running")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let run_uuid: Uuid =
        body["id"].as_str().expect("the report names the run").parse().expect("run uuid");
    RunningRun { request, revision, run_id, run_uuid }
}

#[tokio::test]
async fn request_owned_recipients_preserve_all_terminal_outcomes() {
    let (_, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let recipient = insert_principal(&pool, "explicit-recipient").await;
    let requester = insert_principal(&pool, "request-initiator").await;
    for protocol in ["report", "canceled", "finished"] {
        let name = format!("request-owned-{protocol}-{}", common::unique_suffix());
        let event = if protocol == "canceled" { "run.canceled" } else { EVENT_SUCCEEDED };
        let body = graph_with_notifications(json!([
            { "id": "explicit", "event": event, "subject": "Known audience", "body": "literal",
               "recipients": { "initiator": false, "principal_ids": [recipient] } },
            { "id": "initiator-only", "event": event, "subject": "Request audience", "body": "literal" }
        ]));
        let (request, revision) = seed_request_with_body(&pool, &name, &body, requester).await;
        let run_id = format!("request-owned-{}", common::unique_suffix());
        let report = run_report(&name, request, revision, &run_id, "running");
        let (status, response) = post_report(&internal, report).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        let run_uuid: Uuid = response["id"].as_str().unwrap().parse().unwrap();
        let run = RunningRun { request, revision, run_id, run_uuid };
        let (status, response) = match protocol {
            "report" => finish(&internal, &name, &run, "succeeded").await,
            "finished" => post_finish(&internal, request, "succeeded").await,
            _ => {
                common::request_with_bearer_and_body(
                    &internal,
                    "POST",
                    &format!("/internal/runs/{run_uuid}/canceled"),
                    Some(INTERNAL_TOKEN),
                    json!({}),
                )
                .await
            }
        };
        assert_eq!(status, StatusCode::OK, "{protocol}: {response}");
        let mut expected = vec![recipient, requester];
        expected.sort_unstable();
        assert_eq!(notification_principals(&pool, run_uuid).await, expected);
        assert_eq!(
            notification_rows(&pool, run_uuid).await,
            vec![
                ("explicit".into(), "Known audience".into(), "literal".into()),
                ("initiator-only".into(), "Request audience".into(), "literal".into()),
            ]
        );
        let statuses: (String, String) = sqlx::query_as(
            "select r.status, q.status from run r join template_run_request q on q.id=r.template_run_request_id where r.id=$1",
        ).bind(run_uuid).fetch_one(&pool).await.unwrap();
        let expected = if protocol == "canceled" { "canceled" } else { "succeeded" };
        assert_eq!(statuses, (expected.into(), expected.into()));
    }
}

async fn notification_rows(pool: &PgPool, run_id: Uuid) -> Vec<(String, String, String)> {
    sqlx::query_as(
        "select rule_id, subject, body from process_notification where run_id = $1 order by rule_id",
    )
    .bind(run_id)
    .fetch_all(pool)
    .await
    .expect("notification rows are readable")
}

async fn notification_principals(pool: &PgPool, run_id: Uuid) -> Vec<Uuid> {
    sqlx::query_scalar(
        "select principal_id from process_notification where run_id = $1 order by principal_id",
    )
    .bind(run_id)
    .fetch_all(pool)
    .await
    .expect("notification recipients are readable")
}

/// Seeds a current publication and an actor-owned pending request for untrusted
/// stored snapshot tests.
async fn seed_request_with_body(
    pool: &PgPool,
    name: &str,
    body: &Value,
    requester: Uuid,
) -> (Uuid, i64) {
    let manifest = json!({"state":"pinned","actions":[],
        "launch_form":common::empty_launch_form()["schema"],
        "launch_form_origin":{"kind":"inline"},"late_forms":{},"late_form_origins":{},"subflows":{}});
    let template_id: Uuid =
        sqlx::query_scalar("insert into template (name,body,revision,published,execution_manifest) values ($1,$2,1,true,$3) returning id")
            .bind(name)
            .bind(body)
            .bind(&manifest)
            .fetch_one(pool)
            .await
            .expect("template insert succeeds");
    let body_text = serde_json::to_string(body).expect("the body serializes");
    let request: Uuid = sqlx::query_scalar(
        "insert into template_run_request \
          (template_name, template_revision, template_id, requested_by_principal_id, body, \
           status, dry_run, execution_manifest) \
          values ($1, 1, $2, $3, $4::jsonb, 'pending', false, $5) returning id",
    )
    .bind(name)
    .bind(template_id)
    .bind(requester)
    .bind(&body_text)
    .bind(manifest)
    .fetch_one(pool)
    .await
    .expect("request insert succeeds");
    (request, 1)
}

// ---------------------------------------------------------------------------
// Inbox and recipient reads (unchanged public surface).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn routes_require_a_session_and_the_permission() {
    let (router, pool) = common::router_and_pool().await;
    common::assert_unauthorized(&router, "GET", "/api/notifications").await;
    common::assert_unauthorized(
        &router,
        "POST",
        &format!("/api/notifications/{}/read", Uuid::new_v4()),
    )
    .await;
    common::assert_unauthorized(&router, "GET", "/api/notifications/recipients").await;

    let unknown_role = common::authenticated_cookie(&router, &pool, "no-such-role").await;
    common::assert_forbidden(&router, &unknown_role, "GET", "/api/notifications").await;
    common::assert_forbidden(&router, &unknown_role, "GET", "/api/notifications/recipients").await;
}

#[tokio::test]
async fn list_is_owner_scoped_with_stable_order_and_counts() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, owner) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let (_, other) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;

    let run_id = insert_run(&pool, "succeeded").await;
    let first = insert_notification(&pool, run_id, owner, "r1", "Первое", "тело 1").await;
    let _second = insert_notification(&pool, run_id, owner, "r2", "Второе", "тело 2").await;
    insert_notification(&pool, run_id, other, "r-other", "Чужое", "тело").await;

    let body = common::get_ok(&router, "/api/notifications", &cookie).await;
    assert_eq!(body["total"], 2, "{body}");
    assert_eq!(body["unread_count"], 2, "{body}");
    let items = body["items"].as_array().expect("items is an array");
    assert_eq!(items.len(), 2, "{body}");
    for item in items {
        assert_ne!(item["subject"], "Чужое", "{body}");
        assert!(item["run_id"].as_str().is_some(), "{body}");
        assert!(item["created_at"].as_str().is_some(), "{body}");
        assert!(item["read_at"].is_null(), "{body}");
    }

    let (status, marked) = common::request(
        &router,
        "POST",
        &format!("/api/notifications/{first}/read"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{marked}");
    let read_at = marked["read_at"].as_str().expect("read_at is set").to_owned();

    let (status, again) = common::request(
        &router,
        "POST",
        &format!("/api/notifications/{first}/read"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["read_at"].as_str(), Some(read_at.as_str()), "{again}");

    let body = common::get_ok(&router, "/api/notifications?unread_only=true", &cookie).await;
    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(body["unread_count"], 1, "{body}");
}

#[tokio::test]
async fn marking_another_owners_or_missing_notification_is_not_found() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let (_, other) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;

    let run_id = insert_run(&pool, "succeeded").await;
    let foreign = insert_notification(&pool, run_id, other, "r1", "Чужое", "тело").await;

    let (status, _) = common::request(
        &router,
        "POST",
        &format!("/api/notifications/{foreign}/read"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = common::request(
        &router,
        "POST",
        &format!("/api/notifications/{}/read", Uuid::new_v4()),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) =
        common::request(&router, "POST", "/api/notifications/not-a-uuid/read", Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn recipients_need_publish_and_never_leak_subject() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;

    let marker = format!("Recipient-{}", common::unique_suffix());
    let principal: Uuid = sqlx::query_scalar(
        "insert into principal (subject, display_name) values ($1, $2) returning id",
    )
    .bind(format!("subject-{}", common::unique_suffix()))
    .bind(&marker)
    .fetch_one(&pool)
    .await
    .expect("principal insert succeeds");

    common::assert_forbidden(&router, &auditor, "GET", "/api/notifications/recipients").await;

    let body =
        common::get_ok(&router, &format!("/api/notifications/recipients?search={marker}"), &admin)
            .await;
    assert_eq!(body["total"], 1, "{body}");
    let item = &body["items"][0];
    assert_eq!(item["id"], principal.to_string(), "{body}");
    assert_eq!(item["display_name"], marker, "{body}");
    assert!(item.get("subject").is_none(), "subject must not leak: {body}");
}

#[tokio::test]
async fn recipients_by_ids_hydrate_names_beyond_the_first_page() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;

    let prefix = format!("ZZZ-recipient-{}", common::unique_suffix());
    let mut selected = None;
    for index in 0..55 {
        let display = format!("{prefix}-{index:02}");
        let id: Uuid = sqlx::query_scalar(
            "insert into principal (subject, display_name) values ($1, $2) returning id",
        )
        .bind(format!("{display}-subject"))
        .bind(&display)
        .fetch_one(&pool)
        .await
        .expect("principal insert succeeds");
        selected = Some(id);
    }
    let selected = selected.expect("the loop inserts principals");
    let body =
        common::get_ok(&router, &format!("/api/notifications/recipients?ids={selected}"), &admin)
            .await;
    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(body["items"][0]["id"], selected.to_string(), "{body}");

    let ghost = Uuid::new_v4();
    let body = common::get_ok(
        &router,
        &format!("/api/notifications/recipients?ids={selected},{ghost}"),
        &admin,
    )
    .await;
    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(body["items"].as_array().map(Vec::len), Some(1), "{body}");
}

#[tokio::test]
async fn recipients_by_ids_reject_bad_or_combined_queries() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let id = Uuid::new_v4();

    common::assert_bad_request(&router, "/api/notifications/recipients?ids=not-a-uuid", &admin)
        .await;
    common::assert_bad_request(&router, "/api/notifications/recipients?ids=", &admin).await;
    common::assert_bad_request(
        &router,
        &format!("/api/notifications/recipients?ids={id}&search=anything"),
        &admin,
    )
    .await;
    let too_many = (0..101).map(|_| Uuid::new_v4().to_string()).collect::<Vec<_>>().join(",");
    common::assert_bad_request(
        &router,
        &format!("/api/notifications/recipients?ids={too_many}"),
        &admin,
    )
    .await;
}

#[tokio::test]
async fn recipients_by_ids_collapse_canonical_duplicates() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let display = format!("dedup-{}", common::unique_suffix());
    let id: Uuid = sqlx::query_scalar(
        "insert into principal (subject, display_name) values ($1, $2) returning id",
    )
    .bind(format!("{display}-subject"))
    .bind(&display)
    .fetch_one(&pool)
    .await
    .expect("principal insert succeeds");
    let body = common::get_ok(
        &router,
        &format!(
            "/api/notifications/recipients?ids={},{}",
            id.to_string().to_uppercase(),
            id.to_string().to_lowercase()
        ),
        &admin,
    )
    .await;
    assert_eq!(body["total"], 1, "{body}");
}

#[tokio::test]
async fn a_settings_authority_reads_recipients_but_not_an_inbox() {
    let (router, pool) = common::router_and_pool().await;
    let role = format!("notif-fixture-{}", common::unique_suffix());
    sqlx::query("insert into role (name) values ($1)")
        .bind(&role)
        .execute(&pool)
        .await
        .expect("role insert succeeds");
    sqlx::query(
        "insert into role_permission (role_id, permission_id) \
         select r.id, p.id from role r join permission p on p.name = 'templates.publish' \
         where r.name = $1",
    )
    .bind(&role)
    .execute(&pool)
    .await
    .expect("role permission insert succeeds");
    let cookie = common::authenticated_cookie(&router, &pool, &role).await;

    common::get_ok(&router, "/api/notifications/recipients?limit=1", &cookie).await;
    common::assert_forbidden(&router, &cookie, "GET", "/api/notifications").await;
}

#[tokio::test]
async fn list_can_read_past_ten_thousand_notifications() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, owner) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let run_id = insert_run(&pool, "succeeded").await;
    sqlx::query(
        "insert into process_notification (run_id, principal_id, rule_id, event, subject, body) \
         select $1, $2, 'rule-' || n, 'run.succeeded', 'Message', 'Body' \
         from generate_series(1, 10021) n",
    )
    .bind(run_id)
    .bind(owner)
    .execute(&pool)
    .await
    .expect("large inbox fixture is inserted");
    let body = common::get_ok(&router, "/api/notifications?limit=20&offset=10020", &cookie).await;
    assert_eq!(body["total"], 10021, "{body}");
    assert_eq!(body["items"].as_array().expect("items array").len(), 1, "{body}");
    common::assert_bad_request(&router, "/api/notifications?offset=-1", &cookie).await;
}

// ---------------------------------------------------------------------------
// Terminal-report delivery protocol.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_running_report_delivers_nothing() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let name = format!("notif-running-{}", common::unique_suffix());
    publish_template(
        &router,
        &cookie,
        &name,
        json!([{ "id": "on-done", "event": "run.succeeded", "subject": "Готово", "body": "Запуск завершён" }]),
    )
    .await;

    let run = open_running_run(&router, &pool, &internal, &cookie, &name).await;
    assert_eq!(
        notification_rows(&pool, run.run_uuid).await,
        [] as [(std::string::String, std::string::String, std::string::String); 0]
    );
}

#[tokio::test]
async fn terminal_status_selects_only_its_matching_rules() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let name = format!("notif-events-{}", common::unique_suffix());
    publish_template(
        &router,
        &cookie,
        &name,
        json!([
            { "id": "on-succeeded", "event": "run.succeeded", "subject": "Успех", "body": "Тело успеха" },
            { "id": "on-failed", "event": "run.failed", "subject": "Сбой", "body": "Тело сбоя" },
            { "id": "on-canceled", "event": "run.canceled", "subject": "Отмена", "body": "Тело отмены" }
        ]),
    )
    .await;

    let succeeded = open_running_run(&router, &pool, &internal, &cookie, &name).await;
    let (status, body) = finish(&internal, &name, &succeeded, "succeeded").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        notification_rows(&pool, succeeded.run_uuid).await,
        vec![("on-succeeded".to_owned(), "Успех".to_owned(), "Тело успеха".to_owned())]
    );

    let failed = open_running_run(&router, &pool, &internal, &cookie, &name).await;
    let (status, body) = finish(&internal, &name, &failed, "failed").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        notification_rows(&pool, failed.run_uuid).await,
        vec![("on-failed".to_owned(), "Сбой".to_owned(), "Тело сбоя".to_owned())]
    );

    let canceled = open_running_run(&router, &pool, &internal, &cookie, &name).await;
    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/runs/{}/canceled", canceled.run_uuid),
        Some(INTERNAL_TOKEN),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        notification_rows(&pool, canceled.run_uuid).await,
        vec![("on-canceled".to_owned(), "Отмена".to_owned(), "Тело отмены".to_owned())]
    );
}

#[tokio::test]
async fn explicit_and_initiator_recipients_are_cross_deduplicated() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, initiator) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let explicit = insert_principal(&pool, "explicit").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let name = format!("notif-dedup-{}", common::unique_suffix());
    publish_template(
        &router,
        &cookie,
        &name,
        json!([{
            "id": "on-done",
            "event": "run.succeeded",
            "subject": "Готово",
            "body": "Запуск завершён",
            "recipients": {
                "initiator": true,
                "principal_ids": [explicit.to_string(), initiator.to_string()]
            }
        }]),
    )
    .await;

    let run = open_running_run(&router, &pool, &internal, &cookie, &name).await;
    let (status, body) = finish(&internal, &name, &run, "succeeded").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut principals = notification_principals(&pool, run.run_uuid).await;
    principals.sort_unstable();
    let mut expected = vec![initiator, explicit];
    expected.sort_unstable();
    assert_eq!(principals, expected, "the initiator and explicit recipient are one row each");
}

#[tokio::test]
async fn a_template_report_without_its_request_is_rejected_without_delivery() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let name = format!("notif-missing-request-{}", common::unique_suffix());
    publish_template(
        &router,
        &cookie,
        &name,
        json!([{ "id":"done", "event":"run.succeeded", "subject":"Done", "body":"Done" }]),
    )
    .await;
    let run = open_running_run(&router, &pool, &internal, &cookie, &name).await;
    let mut payload = run_report(&name, run.request, run.revision, &run.run_id, "succeeded");
    payload.as_object_mut().unwrap().remove("template_run_request_id");
    let (status, response) = post_report(&internal, payload).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    assert_eq!(
        notification_rows(&pool, run.run_uuid).await,
        [] as [(std::string::String, std::string::String, std::string::String); 0]
    );
    let status: String = sqlx::query_scalar("select status from run where id=$1")
        .bind(run.run_uuid)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "running", "rejection must not record a successful outcome");
}

#[tokio::test]
async fn a_source_sync_run_without_a_request_delivers_nothing() {
    let (_, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let run_id = format!("notif-historical-{}", common::unique_suffix());
    let (status, body) = post_report(
        &internal,
        json!({
            "temporal_workflow_id": format!("sync-{run_id}"),
            "temporal_run_id": run_id,
            "workflow_type": "urm.sync-source",
            "status": "succeeded",
            "started_at": "2026-10-01T00:00:00Z",
            "finished_at": "2026-10-01T00:01:00Z",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let run_uuid: Uuid = body["id"].as_str().expect("run id").parse().expect("run uuid");
    assert!(
        notification_rows(&pool, run_uuid).await.is_empty(),
        "a run with no request link cannot infer a policy"
    );
}

#[tokio::test]
async fn a_dry_request_delivers_nothing() {
    assert_dry_request_delivers_nothing(false).await;
}

async fn assert_dry_request_delivers_nothing(with_smtp: bool) {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let name = format!("notif-dry-{}", common::unique_suffix());
    let rule = dry_notification_rule(&pool, with_smtp).await;
    publish_template(&router, &cookie, &name, json!([rule])).await;

    let (status, detail) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/dry-run"),
        Some(&cookie),
        Some(json!({"expected_revision":2})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{detail}");
    let run_id = detail["run"]["temporal_run_id"].as_str().expect("dry run id").to_owned();
    let revision = detail["run"]["template_revision"].as_i64().expect("dry run revision");
    let request: Uuid =
        sqlx::query_scalar("select template_run_request_id from run where temporal_run_id = $1")
            .bind(&run_id)
            .fetch_one(&pool)
            .await
            .expect("the dry run has a request");
    let report = json!({
        "temporal_workflow_id": format!("dry-run/{run_id}"),
        "temporal_run_id": run_id,
        "workflow_type": WORKFLOW_TYPE,
        "status": "succeeded",
        "started_at": "2026-10-01T00:00:00Z",
        "finished_at": "2026-10-01T00:01:00Z",
        "is_dry_run": true,
        "template_name": name,
        "template_revision": revision,
        "template_run_request_id": request,
    });
    let (status, frozen) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/template-runs/{request}/dry-result"),
        Some(INTERNAL_TOKEN),
        json!({
            "run": report.clone(),
            "steps": {
                "temporal_run_id": report["temporal_run_id"],
                "steps": [{
                    "node_id": "done", "name": "done", "status": "succeeded",
                    "started_at": "2026-10-01T00:00:00Z", "finished_at": "2026-10-01T00:00:00Z",
                    "detail": "Dry run step completed", "inputs": null, "outputs": null,
                    "attempt": 1, "max_attempts": 1
                }]
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{frozen}");
    let (status, body) = post_report(&internal, frozen["run"].clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let run_uuid: Uuid = body["id"].as_str().expect("run id").parse().expect("run uuid");
    assert_empty_notification_channels(&pool, run_uuid).await;
}

async fn assert_empty_notification_channels(pool: &PgPool, run_uuid: Uuid) {
    assert!(
        notification_rows(pool, run_uuid).await.is_empty(),
        "a dry request carries no portal policy"
    );
    assert!(
        delivery_rows(pool, run_uuid).await.is_empty(),
        "a dry request enqueues no SMTP delivery"
    );
}

#[tokio::test]
async fn an_exact_terminal_retry_keeps_one_row_and_preserves_read_at() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let name = format!("notif-retry-{}", common::unique_suffix());
    publish_template(
        &router,
        &cookie,
        &name,
        json!([{ "id": "on-done", "event": "run.succeeded", "subject": "Готово", "body": "Запуск завершён" }]),
    )
    .await;

    let run = open_running_run(&router, &pool, &internal, &cookie, &name).await;
    let (status, body) = finish(&internal, &name, &run, "succeeded").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rows = notification_rows(&pool, run.run_uuid).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let (stored_id, created_at, stored_subject, stored_body): (
        Uuid,
        time::OffsetDateTime,
        String,
        String,
    ) = sqlx::query_as(
        "select id, created_at, subject, body from process_notification where run_id = $1",
    )
    .bind(run.run_uuid)
    .fetch_one(&pool)
    .await
    .expect("row reads");

    // Mark read as the owner, then repeat the exact terminal report.
    let (status, _) = common::request(
        &router,
        "POST",
        &format!("/api/notifications/{stored_id}/read"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let read_at: time::OffsetDateTime =
        sqlx::query_scalar("select read_at from process_notification where id = $1")
            .bind(stored_id)
            .fetch_one(&pool)
            .await
            .expect("read_at reads");

    let (status, body) = finish(&internal, &name, &run, "succeeded").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (id, created_after, subject, body_text, read_after): (
        Uuid,
        time::OffsetDateTime,
        String,
        String,
        Option<time::OffsetDateTime>,
    ) = sqlx::query_as(
        "select id, created_at, subject, body, read_at from process_notification where run_id = $1",
    )
    .bind(run.run_uuid)
    .fetch_one(&pool)
    .await
    .expect("row still reads");
    assert_eq!(id, stored_id);
    assert_eq!(created_after, created_at);
    assert_eq!(subject, stored_subject);
    assert_eq!(body_text, stored_body);
    assert_eq!(read_after, Some(read_at), "a repeated event never rewrites the row");
}

#[tokio::test]
async fn a_conflicting_terminal_report_is_refused_without_rows() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let name = format!("notif-conflict-{}", common::unique_suffix());
    publish_template(
        &router,
        &cookie,
        &name,
        json!([
            { "id": "on-succeeded", "event": "run.succeeded", "subject": "Успех", "body": "Тело" },
            { "id": "on-failed", "event": "run.failed", "subject": "Сбой", "body": "Тело" }
        ]),
    )
    .await;

    let run = open_running_run(&router, &pool, &internal, &cookie, &name).await;
    let (status, body) = finish(&internal, &name, &run, "succeeded").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let before = notification_rows(&pool, run.run_uuid).await;
    assert_eq!(before.len(), 1, "{before:?}");

    let (status, body) = finish(&internal, &name, &run, "failed").await;
    assert_eq!(status, StatusCode::CONFLICT, "a terminal outcome cannot be rewritten: {body}");
    assert_eq!(notification_rows(&pool, run.run_uuid).await, before);
}

#[tokio::test]
async fn an_unknown_worker_field_cannot_override_the_recipient() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let name = format!("notif-unknown-{}", common::unique_suffix());
    publish_template(
        &router,
        &cookie,
        &name,
        json!([{ "id": "on-done", "event": "run.succeeded", "subject": "Готово", "body": "Запуск завершён" }]),
    )
    .await;

    let run = open_running_run(&router, &pool, &internal, &cookie, &name).await;
    let mut payload = run_report(&name, run.request, run.revision, &run.run_id, "succeeded");
    payload["recipients"] = json!([insert_principal(&pool, "override").await.to_string()]);
    let (status, _) = post_report(&internal, payload).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "the worker cannot name recipients");
    assert_eq!(
        notification_rows(&pool, run.run_uuid).await,
        [] as [(std::string::String, std::string::String, std::string::String); 0]
    );
}

#[tokio::test]
async fn a_published_edit_does_not_rewrite_a_queued_body() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let name = format!("notif-frozen-{}", common::unique_suffix());
    let text_a = "Текст из очереди";
    publish_template(
        &router,
        &cookie,
        &name,
        json!([{ "id": "on-done", "event": "run.succeeded", "subject": "Готово", "body": text_a }]),
    )
    .await;
    let run = open_running_run(&router, &pool, &internal, &cookie, &name).await;
    // Replace the current content through the authoring boundary. The accepted
    // request must remain executable even though the template is now a draft.
    let edited = graph_with_notifications(
        json!([{ "id": "on-done", "event": "run.succeeded", "subject": "Готово", "body": "Новый текст" }]),
    );
    let (status, response) = common::request(
        &router,
        "PUT",
        &format!("/api/templates/{name}"),
        Some(&cookie),
        Some(json!({"body":edited,"expected_revision":run.revision})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["published"], false);

    let (status, body) = finish(&internal, &name, &run, "succeeded").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        notification_rows(&pool, run.run_uuid).await,
        vec![("on-done".to_owned(), "Готово".to_owned(), text_a.to_owned())],
        "delivery reads the queued immutable snapshot, not the live publication"
    );
}

#[tokio::test]
async fn the_initiator_is_the_requesting_principal_not_the_worker() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, requester) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let name = format!("notif-init-{}", common::unique_suffix());
    publish_template(
        &router,
        &cookie,
        &name,
        json!([{ "id": "on-done", "event": "run.succeeded", "subject": "Готово", "body": "Запуск завершён" }]),
    )
    .await;

    let run = open_running_run(&router, &pool, &internal, &cookie, &name).await;
    let (status, body) = finish(&internal, &name, &run, "succeeded").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(notification_principals(&pool, run.run_uuid).await, vec![requester]);
}

#[tokio::test]
async fn an_explicit_missing_principal_is_skipped() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let name = format!("notif-missing-{}", common::unique_suffix());
    let ghost = Uuid::new_v4();
    publish_template(
        &router,
        &cookie,
        &name,
        json!([{
            "id": "on-done",
            "event": "run.succeeded",
            "subject": "Готово",
            "body": "Запуск завершён",
            "recipients": { "initiator": false, "principal_ids": [ghost.to_string()] }
        }]),
    )
    .await;

    let run = open_running_run(&router, &pool, &internal, &cookie, &name).await;
    let (status, body) = finish(&internal, &name, &run, "succeeded").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        notification_rows(&pool, run.run_uuid).await.is_empty(),
        "a recipient that no longer exists is skipped, never invented"
    );
}

#[tokio::test]
async fn no_configuration_keeps_the_terminal_outcome_without_messages() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);

    for notifications in [json!([]), Value::Null] {
        let name = format!("notif-noconfig-{}", common::unique_suffix());
        if notifications.is_null() {
            // A body with no `notifications` key at all.
            let mut body = common::minimal_graph();
            body.as_object_mut().expect("graph").remove("notifications");
            let (status, response) = common::request(
                &router,
                "POST",
                "/api/templates",
                Some(&cookie),
                Some(json!({ "name": name, "body": body })),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{response}");
            let (status, response) = common::request(
                &router,
                "POST",
                &format!("/api/templates/{name}/publish"),
                Some(&cookie),
                Some(json!({"expected_revision":response["revision"]})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{response}");
        } else {
            publish_template(&router, &cookie, &name, notifications).await;
        }

        let run = open_running_run(&router, &pool, &internal, &cookie, &name).await;
        let (status, body) = finish(&internal, &name, &run, "succeeded").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            notification_rows(&pool, run.run_uuid).await,
            [] as [(std::string::String, std::string::String, std::string::String); 0]
        );
        let stored: String = sqlx::query_scalar("select status from run where id = $1")
            .bind(run.run_uuid)
            .fetch_one(&pool)
            .await
            .expect("run status reads");
        assert_eq!(stored, "succeeded", "the terminal outcome is still recorded");
    }
}

#[tokio::test]
async fn a_scheduled_request_uses_the_schedule_creator_as_initiator() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, creator) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let name = format!("notif-schedule-{}", common::unique_suffix());
    publish_template(
        &router,
        &cookie,
        &name,
        json!([{ "id": "on-done", "event": "run.succeeded", "subject": "Готово", "body": "По расписанию" }]),
    )
    .await;

    let (status, schedule) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/schedules"),
        Some(&cookie),
        Some(json!({ "every_seconds": 3600, "expected_revision":2 })),
    )
    .await;
    assert!(status.is_success(), "{schedule}");
    let schedule_id = schedule["id"].as_str().expect("schedule id");
    let fire_key = format!("fire-{}", common::unique_suffix());
    let (status, enqueued) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/template-schedules/{schedule_id}/request"),
        Some(INTERNAL_TOKEN),
        json!({ "fire_key": fire_key }),
    )
    .await;
    assert!(status.is_success(), "{enqueued}");
    let request: Uuid = enqueued["id"].as_str().expect("request id").parse().expect("request uuid");
    let revision: i64 =
        sqlx::query_scalar("select template_revision from template_run_request where id = $1")
            .bind(request)
            .fetch_one(&pool)
            .await
            .expect("the scheduled request pins a revision");
    let run_id = format!("notif-sched-{}", common::unique_suffix());
    let mut payload = run_report(&name, request, revision, &run_id, "running");
    payload["schedule_id"] = json!(schedule_id);
    let (status, body) = post_report(&internal, payload).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let run_uuid: Uuid = body["id"].as_str().expect("run id").parse().expect("run uuid");
    let mut payload = run_report(&name, request, revision, &run_id, "succeeded");
    payload["schedule_id"] = json!(schedule_id);
    let (status, body) = post_report(&internal, payload).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(notification_principals(&pool, run_uuid).await, vec![creator]);
}

#[tokio::test]
async fn canceled_ack_delivers_one_canceled_notice_after_the_public_intent() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let name = format!("notif-cancel-{}", common::unique_suffix());
    publish_template(
        &router,
        &cookie,
        &name,
        json!([
            { "id": "on-canceled", "event": "run.canceled", "subject": "Отмена", "body": "Запуск отменён" },
            { "id": "on-succeeded", "event": "run.succeeded", "subject": "Успех", "body": "Тело" }
        ]),
    )
    .await;

    let run = open_running_run(&router, &pool, &internal, &cookie, &name).await;
    let (status, _) = common::request(
        &router,
        "POST",
        &format!("/api/runs/{}/cancel", run.run_uuid),
        Some(&cookie),
        None,
    )
    .await;
    assert!(status.is_success());
    assert!(
        notification_rows(&pool, run.run_uuid).await.is_empty(),
        "the portal's intent notices nothing until the worker acks the cancel"
    );

    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/runs/{}/canceled", run.run_uuid),
        Some(INTERNAL_TOKEN),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        notification_rows(&pool, run.run_uuid).await,
        vec![("on-canceled".to_owned(), "Отмена".to_owned(), "Запуск отменён".to_owned())]
    );
}

#[tokio::test]
async fn a_storage_constraint_failure_rolls_back_run_and_request() {
    let (router, pool) = common::router_and_pool().await;
    let (_, requester) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let name = format!("notif-rollback-{}", common::unique_suffix());
    // A 4001-character body cannot be published (the graph gate refuses it), so
    // the bad snapshot is seeded directly: the negative stored-snapshot case.
    let oversize = "я".repeat(4001);
    let body = graph_with_notifications(json!([{
        "id": "on-failed",
        "event": "run.failed",
        "subject": "Сбой",
        "body": oversize
    }]));
    let (request, revision) = seed_request_with_body(&pool, &name, &body, requester).await;
    let run_id = format!("notif-badstore-{}", common::unique_suffix());
    let (status, body) =
        post_report(&internal, run_report(&name, request, revision, &run_id, "running")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let run_uuid: Uuid = body["id"].as_str().expect("run id").parse().expect("run uuid");

    let (status, _) =
        post_report(&internal, run_report(&name, request, revision, &run_id, "failed")).await;
    assert_eq!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "the storage boundary rejects the oversize body"
    );

    let run_status: String = sqlx::query_scalar("select status from run where id = $1")
        .bind(run_uuid)
        .fetch_one(&pool)
        .await
        .expect("run status reads");
    assert_eq!(run_status, "running", "the failed delivery rolls the run's terminal status back");
    let request_status: String =
        sqlx::query_scalar("select status from template_run_request where id = $1")
            .bind(request)
            .fetch_one(&pool)
            .await
            .expect("request status reads");
    assert_eq!(request_status, "pending", "the request terminal transition rolls back too");
    assert_eq!(
        notification_rows(&pool, run_uuid).await,
        [] as [(std::string::String, std::string::String, std::string::String); 0]
    );
}

#[tokio::test]
async fn storage_rejects_an_over_limit_body() {
    let (_, pool) = common::router_and_pool().await;
    let run_id = insert_run(&pool, "succeeded").await;
    let owner = insert_principal(&pool, "storage-bound").await;
    let result = sqlx::query(
        "insert into process_notification (run_id, rule_id, event, principal_id, subject, body) \
         values ($1, 'r1', 'run.succeeded', $2, 's', $3)",
    )
    .bind(run_id)
    .bind(owner)
    .bind("я".repeat(4001))
    .execute(&pool)
    .await;
    assert!(result.is_err(), "the storage bound is characters, and 4001 exceeds it");
}

#[tokio::test]
async fn unicode_text_is_measured_in_characters() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);

    // 2100 two-byte characters (4200 bytes) and 4000 four-byte emoji (16000
    // bytes): both are 4000-or-fewer characters, so both must be deliverable.
    let cases = [("я".repeat(2100), 2100), ("😀".repeat(4000), 4000)];
    for (text, expected_chars) in cases {
        let name = format!("notif-unicode-{}", common::unique_suffix());
        publish_template(
            &router,
            &cookie,
            &name,
            json!([{ "id": "on-done", "event": "run.succeeded", "subject": "Готово", "body": text }]),
        )
        .await;
        let run = open_running_run(&router, &pool, &internal, &cookie, &name).await;
        let (status, body) = finish(&internal, &name, &run, "succeeded").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let stored: i32 = sqlx::query_scalar(
            "select char_length(body) from process_notification where run_id = $1",
        )
        .bind(run.run_uuid)
        .fetch_one(&pool)
        .await
        .expect("body reads");
        assert_eq!(stored, expected_chars);
    }

    // A 160-character subject of four-byte emoji is inside the subject bound.
    let name = format!("notif-unicode-subject-{}", common::unique_suffix());
    publish_template(
        &router,
        &cookie,
        &name,
        json!([{
            "id": "on-done",
            "event": "run.succeeded",
            "subject": "😀".repeat(160),
            "body": "Запуск завершён"
        }]),
    )
    .await;
    let run = open_running_run(&router, &pool, &internal, &cookie, &name).await;
    let (status, body) = finish(&internal, &name, &run, "succeeded").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stored: i32 = sqlx::query_scalar(
        "select char_length(subject) from process_notification where run_id = $1",
    )
    .bind(run.run_uuid)
    .fetch_one(&pool)
    .await
    .expect("subject reads");
    assert_eq!(stored, 160);
}

#[tokio::test]
async fn a_finish_report_delivers_and_an_exact_retry_does_not_duplicate() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let name = format!("notif-finish-{}", common::unique_suffix());
    publish_template(
        &router,
        &cookie,
        &name,
        json!([{ "id": "on-done", "event": "run.succeeded", "subject": "Готово", "body": "Запуск завершён" }]),
    )
    .await;

    let run = open_running_run(&router, &pool, &internal, &cookie, &name).await;
    let (status, body) = post_finish(&internal, run.request, "succeeded").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rows = notification_rows(&pool, run.run_uuid).await;
    assert_eq!(
        rows,
        vec![("on-done".to_owned(), "Готово".to_owned(), "Запуск завершён".to_owned())]
    );
    let stored_id: Uuid =
        sqlx::query_scalar("select id from process_notification where run_id = $1")
            .bind(run.run_uuid)
            .fetch_one(&pool)
            .await
            .expect("row id reads");

    let (status, body) = post_finish(&internal, run.request, "succeeded").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(notification_rows(&pool, run.run_uuid).await, rows);
    let after: Uuid = sqlx::query_scalar("select id from process_notification where run_id = $1")
        .bind(run.run_uuid)
        .fetch_one(&pool)
        .await
        .expect("row id reads");
    assert_eq!(after, stored_id, "an exact finish retry never creates a second row");
}

#[tokio::test]
async fn a_finish_without_a_materialized_run_invents_nothing() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let name = format!("notif-finish-none-{}", common::unique_suffix());
    publish_template(
        &router,
        &cookie,
        &name,
        json!([{ "id": "on-done", "event": "run.succeeded", "subject": "Готово", "body": "Запуск завершён" }]),
    )
    .await;

    // Queue but never report a run: the request has no materialized execution.
    let (request, _revision) = queue_request(&router, &pool, &cookie, &name).await;
    let (status, body) = post_finish(&internal, request, "succeeded").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let runs: i64 =
        sqlx::query_scalar("select count(*) from run where template_run_request_id = $1")
            .bind(request)
            .fetch_one(&pool)
            .await
            .expect("run count reads");
    assert_eq!(runs, 0, "a finish never materialises a run");
    let notices: i64 = sqlx::query_scalar(
        "select count(*) from process_notification n join run r on r.id = n.run_id \
         where r.template_run_request_id = $1",
    )
    .bind(request)
    .fetch_one(&pool)
    .await
    .expect("notice count reads");
    assert_eq!(notices, 0);
}

// ---------------------------------------------------------------------------
// SMTP channel: durable delivery rows in the terminal transaction (URM-163).
// ---------------------------------------------------------------------------

/// A real `notify.smtp` source — the transport a rule pins by exact UUID.
async fn insert_smtp_source(pool: &PgPool) -> Uuid {
    sqlx::query_scalar(
        "insert into source (name, kind, config) values ($1, 'notify.smtp', '{}'::jsonb) \
         returning id",
    )
    .bind(format!("smtp-{}", common::unique_suffix()))
    .fetch_one(pool)
    .await
    .expect("smtp source insert succeeds")
}

/// `(mail_to, last_state, last_reason, source_id)` of one run's delivery rows.
async fn delivery_rows(pool: &PgPool, run_id: Uuid) -> Vec<(String, String, String, String)> {
    sqlx::query_as(
        "select mail_to, last_state, coalesce(last_reason, ''), source_id::text \
         from notification_delivery where run_id = $1 order by mail_to",
    )
    .bind(run_id)
    .fetch_all(pool)
    .await
    .expect("delivery rows are readable")
}

/// Opens a seeded run and returns it after a terminal report.
async fn seed_and_open(
    pool: &PgPool,
    internal: &Router,
    name: &str,
    body: &Value,
) -> (RunningRun, Uuid) {
    let requester = insert_principal(pool, "smtp-requester").await;
    let (request, revision) = seed_request_with_body(pool, name, body, requester).await;
    let run_id = format!("smtp-{}", common::unique_suffix());
    let (status, response) =
        post_report(internal, run_report(name, request, revision, &run_id, "running")).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let run_uuid: Uuid =
        response["id"].as_str().expect("the report names the run").parse().unwrap();
    (RunningRun { request, revision, run_id, run_uuid }, run_uuid)
}

#[tokio::test]
async fn smtp_only_rule_enqueues_durable_delivery_and_no_portal_row() {
    let (_, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let source = insert_smtp_source(&pool).await;
    let name = format!("smtp-only-{}", common::unique_suffix());
    let body = graph_with_notifications(json!([{
        "id": "ext",
        "event": "run.succeeded",
        "subject": "Done",
        "body": "literal",
        "channels": ["smtp"],
        "smtp": { "source_id": source, "recipients": ["ops@example.com", "Ops@Example.com", "  dev@example.com "] },
    }]));
    let (run, run_uuid) = seed_and_open(&pool, &internal, &name, &body).await;
    let (status, response) = finish(&internal, &name, &run, "succeeded").await;
    assert_eq!(status, StatusCode::OK, "{response}");

    assert!(notification_rows(&pool, run_uuid).await.is_empty(), "smtp-only creates no portal row");
    assert_eq!(
        delivery_rows(&pool, run_uuid).await,
        vec![
            ("dev@example.com".to_owned(), "pending".to_owned(), String::new(), source.to_string()),
            ("ops@example.com".to_owned(), "pending".to_owned(), String::new(), source.to_string()),
        ],
        "one canonical row per explicit address, case-insensitively de-duplicated"
    );

    let (status, response) = finish(&internal, &name, &run, "succeeded").await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(delivery_rows(&pool, run_uuid).await.len(), 2, "an exact retry never duplicates");
}

#[tokio::test]
async fn combined_channels_deliver_to_portal_and_smtp_in_one_transaction() {
    let (_, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let source = insert_smtp_source(&pool).await;
    let recipient = insert_principal(&pool, "combined").await;
    let name = format!("combined-{}", common::unique_suffix());
    let body = graph_with_notifications(json!([{
        "id": "both",
        "event": "run.succeeded",
        "subject": "Done",
        "body": "literal",
        "recipients": { "initiator": false, "principal_ids": [recipient] },
        "channels": ["portal", "smtp"],
        "smtp": { "source_id": source, "recipients": ["ops@example.com"] },
    }]));
    let (run, run_uuid) = seed_and_open(&pool, &internal, &name, &body).await;
    let (status, response) = finish(&internal, &name, &run, "succeeded").await;
    assert_eq!(status, StatusCode::OK, "{response}");

    assert_eq!(notification_principals(&pool, run_uuid).await, vec![recipient]);
    assert_eq!(
        delivery_rows(&pool, run_uuid).await,
        vec![(
            "ops@example.com".to_owned(),
            "pending".to_owned(),
            String::new(),
            source.to_string()
        )]
    );
}

#[tokio::test]
async fn missing_smtp_source_keeps_the_terminal_outcome_and_records_source_unavailable() {
    let (_, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let ghost = Uuid::new_v4();
    let name = format!("smtp-missing-{}", common::unique_suffix());
    let body = graph_with_notifications(json!([{
        "id": "ext",
        "event": "run.succeeded",
        "subject": "Done",
        "body": "literal",
        "channels": ["smtp"],
        "smtp": { "source_id": ghost, "recipients": ["ops@example.com"] },
    }]));
    let (run, run_uuid) = seed_and_open(&pool, &internal, &name, &body).await;
    let (status, response) = finish(&internal, &name, &run, "succeeded").await;
    assert_eq!(status, StatusCode::OK, "{response}");

    let statuses: (String, String) = sqlx::query_as(
        "select r.status, q.status from run r join template_run_request q on q.id=r.template_run_request_id where r.id=$1",
    )
    .bind(run_uuid)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(statuses, ("succeeded".to_owned(), "succeeded".to_owned()));
    assert_eq!(
        delivery_rows(&pool, run_uuid).await,
        vec![(
            "ops@example.com".to_owned(),
            "failed".to_owned(),
            "source_unavailable".to_owned(),
            ghost.to_string(),
        )],
        "a deleted/unknown source preserves the intent as a terminal failed row"
    );
}

#[tokio::test]
async fn a_dry_request_with_smtp_enqueues_no_delivery() {
    assert_dry_request_delivers_nothing(true).await;
}

async fn dry_notification_rule(pool: &PgPool, with_smtp: bool) -> Value {
    let mut rule = json!({ "id": "on-done", "event": "run.succeeded", "subject": "Готово", "body": "Запуск завершён" });
    if with_smtp {
        let source = insert_smtp_source(pool).await;
        rule["channels"] = json!(["portal", "smtp"]);
        rule["smtp"] = json!({ "source_id": source, "recipients": ["qa@example.invalid"] });
    }
    rule
}

#[tokio::test]
async fn publishing_an_smtp_rule_with_an_unknown_source_is_refused() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let name = format!("smtp-publish-{}", common::unique_suffix());
    let body = graph_with_notifications(json!([{
        "id": "ext",
        "event": "run.succeeded",
        "subject": "Done",
        "body": "literal",
        "channels": ["smtp"],
        "smtp": { "source_id": Uuid::new_v4(), "recipients": ["ops@example.com"] },
    }]));
    let (status, response) = common::request(
        &router,
        "POST",
        "/api/templates",
        Some(&cookie),
        Some(json!({ "name": name, "body": body })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    assert!(
        response["violations"]
            .as_array()
            .expect("violations")
            .iter()
            .any(|violation| violation["code"] == "notification_smtp_source_unavailable"),
        "{response}"
    );
}

#[tokio::test]
async fn publishing_an_smtp_rule_with_a_known_source_succeeds() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let source = insert_smtp_source(&pool).await;
    let name = format!("smtp-publish-ok-{}", common::unique_suffix());
    publish_template(
        &router,
        &cookie,
        &name,
        json!([{
            "id": "ext",
            "event": "run.succeeded",
            "subject": "Done",
            "body": "literal",
            "channels": ["smtp"],
            "smtp": { "source_id": source, "recipients": ["ops@example.com"] },
        }]),
    )
    .await;
}

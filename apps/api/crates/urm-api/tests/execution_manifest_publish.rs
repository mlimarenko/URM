//! URM-121 immutable execution manifest: the canonical publication decision.
//! A publish freezes the exact action identity (package, digest, schemas) and
//! the ORIGINAL undo binding from one locked registry snapshot; a missing
//! action/undo refuses publication and leaves the current definition a draft.

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt as _;

mod common;

/// The run route carrying the caller's `traceparent`, so the accepted request
/// stores the trace it joined — and a materialised child can be checked against
/// it.
async fn post_run_with_traceparent(
    router: &axum::Router,
    path: &str,
    cookie: &str,
    traceparent: &str,
    body: Value,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header("cookie", cookie)
        .header("content-type", "application/json")
        .header("traceparent", traceparent)
        .body(Body::from(serde_json::to_vec(&body).expect("the body serializes")))
        .expect("the request is well formed");
    let response = router.clone().oneshot(request).await.expect("the router is infallible");
    let status = response.status();
    let bytes = response.into_body().collect().await.expect("the body is buffered").to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// Registers a `kind = 'action'` row directly so a test can set the `undo`
/// column, which the manifest wire has no field for.
async fn seed_action(
    pool: &PgPool,
    package: &str,
    name: &str,
    inputs: Value,
    outputs: Value,
    undo: Option<&str>,
) {
    sqlx::query(
        "insert into plugin_manifest \
          (package, kind, name, inputs_schema, outputs_schema, undo, content_digest) \
          values ($1, 'action', $2, $3::jsonb, $4::jsonb, $5, $6)",
    )
    .bind(package)
    .bind(name)
    .bind(serde_json::to_string(&inputs).expect("inputs serialize"))
    .bind(serde_json::to_string(&outputs).expect("outputs serialize"))
    .bind(undo)
    .bind(common::TEST_CONTENT_DIGEST)
    .execute(pool)
    .await
    .expect("action manifest is registered");
}

fn action_body(action: &str) -> Value {
    json!({
        "schema_version": 1,
        "start": "call",
        "nodes": [
            { "id": "call", "type": "action", "action": action, "inputs": {} },

        ],
        "edges": [{ "from": "call", "to":null }],
        "launch_form": common::empty_launch_form(),
    })
}

async fn create_template(
    router: &axum::Router,
    cookie: &str,
    name: &str,
    body: Value,
) -> StatusCode {
    let (status, response) = common::request(
        router,
        "POST",
        "/api/templates",
        Some(cookie),
        Some(json!({ "name": name, "body": body })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    status
}

async fn publish(router: &axum::Router, cookie: &str, name: &str) -> (StatusCode, Value) {
    common::request(
        router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(cookie),
        Some(json!({"expected_revision":1})),
    )
    .await
}

async fn current_detail(router: &axum::Router, cookie: &str, name: &str) -> Value {
    let (status, body) =
        common::request(router, "GET", &format!("/api/templates/{name}"), Some(cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// Minimal executable graph with explicit launch metadata.
fn publishable_empty_graph() -> Value {
    json!({
        "schema_version": 1,
        "start": "done",
        "nodes": [{ "id": "done", "type": "condition" }],
        "edges": [],
        "launch_form": common::empty_launch_form(),
    })
}

#[tokio::test]
async fn child_only_payload_cleanup_refuses_parent_materialization_retry() {
    let (router, pool) = common::router_and_pool().await;
    let role = format!("child-cleaner-{}", common::unique_suffix());
    sqlx::query("insert into role(name) values($1)")
        .bind(&role)
        .execute(&pool)
        .await
        .expect("role");
    sqlx::query("insert into role_permission(role_id,permission_id) select r.id,p.id from role r join permission p on p.name in ('runs.read','runs.data.cleanup') where r.name=$1")
        .bind(&role).execute(&pool).await.expect("permissions");
    let (cookie, actor) = common::authenticated_cookie_and_principal(&router, &pool, &role).await;
    let name = format!("child-retention-{}", common::unique_suffix());
    let manifest = json!({"state":"pinned","actions":[],"launch_form":{},"launch_form_origin":{},"late_forms":{},"late_form_origins":{},"subflows":{}});
    let template: sqlx::types::Uuid = sqlx::query_scalar("insert into template(name,body,revision,published,execution_manifest) values($1,'{}',1,true,$2) returning id")
        .bind(&name).bind(&manifest).fetch_one(&pool).await.expect("template");
    let mut requests = Vec::new();
    for label in ["parent", "child"] {
        let request = sqlx::types::Uuid::new_v4();
        let temporal = format!("{name}-{label}");
        sqlx::query("insert into template_run_request(id,template_id,template_name,template_revision,requested_by_principal_id,body,variables,execution_manifest,status,temporal_run_id) values($1,$2,$3,1,$4,'{}','{\"count\":2}',$5,'succeeded',$6)")
            .bind(request).bind(template).bind(&name).bind(actor).bind(&manifest).bind(&temporal).execute(&pool).await.expect("request");
        let run: sqlx::types::Uuid = sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,finished_at,template_run_request_id,template_name,template_revision) values($1,$1,'urm.run-template','succeeded',now(),now(),$2,$3,1) returning id")
            .bind(&temporal).bind(request).bind(&name).fetch_one(&pool).await.expect("run");
        requests.push((request, run));
    }
    let (parent, parent_run) = requests[0];
    let (child, child_run) = requests[1];
    sqlx::query("insert into template_run_child(parent_request_id,node_id,occurrence,child_request_id,input_fingerprint) values($1,'nested',1,$2,sha256(convert_to(($3::jsonb)::text,'UTF8')))")
        .bind(parent).bind(child).bind(json!({"count":2})).execute(&pool).await.expect("link");
    let (status, _) = common::request(
        &router,
        "DELETE",
        &format!("/api/runs/{child_run}/data"),
        Some(&cookie),
        Some(json!({"confirm_run_id":child_run})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let parent_removed: bool =
        sqlx::query_scalar("select exists(select 1 from run_payload_cleanup where run_id=$1)")
            .bind(parent_run)
            .fetch_one(&pool)
            .await
            .expect("parent fence");
    assert!(!parent_removed);
    let before: Value = sqlx::query_scalar("select to_jsonb(c) from template_run_child c where parent_request_id=$1 and node_id='nested' and occurrence=1")
        .bind(parent).fetch_one(&pool).await.expect("link retained");
    assert_eq!(before["child_request_id"], child.to_string());
    assert!(before["input_fingerprint"].is_null());
    let internal =
        common::internal_router(pool.clone(), "test-internal-worker-token-not-a-real-secret");
    let (status, _) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/template-runs/{parent}/children"),
        Some("test-internal-worker-token-not-a-real-secret"),
        json!({"node_id":"nested","occurrence":1,"variables":{"count":2}}),
    )
    .await;
    assert_eq!(status, StatusCode::GONE);
    let after: Value = sqlx::query_scalar("select to_jsonb(c) from template_run_child c where parent_request_id=$1 and node_id='nested' and occurrence=1")
        .bind(parent).fetch_one(&pool).await.expect("link retained after retry");
    assert_eq!(before, after);
    let count: i64 =
        sqlx::query_scalar("select count(*) from template_run_child where parent_request_id=$1")
            .bind(parent)
            .fetch_one(&pool)
            .await
            .expect("one child");
    assert_eq!(count, 1);
}

#[tokio::test]
async fn new_child_occurrence_checks_person_registry_before_insertion() {
    check_child_registry_occurrence(&["person"]).await;
}

#[tokio::test]
async fn new_child_occurrence_checks_account_group_registry_before_insertion() {
    check_child_registry_occurrence(&["account", "group"]).await;
}

async fn check_child_registry_occurrence(kinds: &[&str]) {
    for &kind in kinds {
        let (router, pool) = common::router_and_pool().await;
        let (cookie, actor) =
            common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
        let suffix = common::unique_suffix();
        let source =
            common::insert_source_with_config(&pool, &format!("child-person-{suffix}"), json!({}))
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
        let child = format!("person-child-{suffix}");
        let mut body = publishable_empty_graph();
        body["launch_form"] = common::inline_launch_form(
            json!({"person":{"type":"string","title":"Person","format":format!("urm-{kind}-id")}}),
            json!(["person"]),
        );
        create_template(&router, &cookie, &child, body).await;
        assert_eq!(publish(&router, &cookie, &child).await.0, StatusCode::OK);
        let parent = format!("person-parent-{suffix}");
        let body = json!({"schema_version":1,"start":"nested","nodes":[
        {"id":"nested","type":"subflow","template":child,"inputs":{"person":person.to_string()}}
    ],"edges":[],"launch_form":common::empty_launch_form()});
        create_template(&router, &cookie, &parent, body).await;
        assert_eq!(publish(&router, &cookie, &parent).await.0, StatusCode::OK);
        let (status, request) = common::request(
            &router,
            "POST",
            &format!("/api/templates/{parent}/run"),
            Some(&cookie),
            Some(json!({"expected_revision":2,"variables":{}})),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{request}");
        let request_id = request["id"].as_str().unwrap();
        let token = "test-internal-worker-token-not-a-real-secret";
        let internal = common::internal_router(pool.clone(), token);
        let temporal = format!("person-child-run-{suffix}");
        let (status, _) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &format!("/internal/template-runs/{request_id}/started"),
            Some(token),
            json!({"temporal_run_id":temporal}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, run) = common::request_with_bearer_and_body(&internal, "POST", "/internal/runs", Some(token), json!({"temporal_workflow_id":format!("template-run-{request_id}"),"temporal_run_id":temporal,"workflow_type":"urm.run-template","template_run_request_id":request_id,"template_name":parent,"template_revision":2,"status":"running","started_at":"2026-10-08T00:00:00Z"})).await;
        assert_eq!(status, StatusCode::OK, "{run}");
        let path = format!("/internal/template-runs/{request_id}/children");
        let invalid = json!({"node_id":"nested","occurrence":1,"variables":{"person":sqlx::types::Uuid::new_v4().to_string()}});
        let (status, _) =
            common::request_with_bearer_and_body(&internal, "POST", &path, Some(token), invalid)
                .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let count: i64 = sqlx::query_scalar(
            "select count(*) from template_run_child where parent_request_id=$1::uuid",
        )
        .bind(request_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 0);
        let valid =
            json!({"node_id":"nested","occurrence":1,"variables":{"person":person.to_string()}});
        let (status, accepted) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &path,
            Some(token),
            valid.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{accepted}");
        assert_eq!(accepted["variables"]["person"], person.to_string());
        let (status, replay) =
            common::request_with_bearer_and_body(&internal, "POST", &path, Some(token), valid)
                .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(accepted["id"], replay["id"]);
        let role = format!("child-no-people-read-{suffix}");
        sqlx::query("insert into role(name) values($1)").bind(&role).execute(&pool).await.unwrap();
        sqlx::query("update group_role_mapping set role_id=(select id from role where name=$2) where group_name=$1")
        .bind(format!("test-live-{actor}")).bind(&role).execute(&pool).await.unwrap();
        let (status, _) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &path,
            Some(token),
            json!({"node_id":"nested","occurrence":2,"variables":{"person":person.to_string()}}),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let count: i64 = sqlx::query_scalar(
            "select count(*) from template_run_child where parent_request_id=$1::uuid",
        )
        .bind(request_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 1);
        assert_eq!(
            common::request_with_bearer_and_body(
                &internal,
                "POST",
                &path,
                Some(token),
                json!({"node_id":"nested","occurrence":1,"variables":{"person":person.to_string()}})
            )
            .await
            .0,
            StatusCode::OK
        );
    }
}

#[tokio::test]
async fn draft_and_publish_typed_child_producer_and_destination() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let child = format!("typed-child-{suffix}");
    let mut child_body = publishable_empty_graph();
    child_body["launch_form"] = common::inline_launch_form(
        json!({"count":{"type":"integer","title":"Count"}}),
        json!(["count"]),
    );
    child_body["outputs"] = json!({"result":42});
    child_body["outputs_schema"] = json!({"type":"object","title":"Output","additionalProperties":false,
        "properties":{"result":{"type":"integer","title":"Result"}},"required":["result"]});
    create_template(&router, &cookie, &child, child_body).await;
    assert_eq!(publish(&router, &cookie, &child).await.0, StatusCode::OK);

    let schema = json!({"type":"object","title":"Input","additionalProperties":false,
        "properties":{"count":{"type":"integer","title":"Count"}},"required":["count"]});
    let parent = format!("typed-parent-{suffix}");
    let body = json!({"schema_version":1,"start":"ask","launch_form":common::empty_launch_form(),
        "nodes":[
            {"id":"ask","type":"form","form":{"kind":"inline","schema":schema}},
            {"id":"first","type":"subflow","template":child,"inputs":{"count":"{{ steps.ask.output.count }}"}},
            {"id":"second","type":"subflow","template":child,"inputs":{"count":"{{ steps.first.output.result }}"}}
        ],
        "edges":[{"from":"ask","to":"first"},{"from":"first","to":"second"},{"from":"second","to":null}],
        "outputs":{"result":"{{ steps.second.output.result }}"},
        "outputs_schema":{"type":"object","title":"Output","additionalProperties":false,
            "properties":{"result":{"type":"integer","title":"Result"}},"required":["result"]}});
    create_template(&router, &cookie, &parent, body).await;
    assert_eq!(publish(&router, &cookie, &parent).await.0, StatusCode::OK);
}

#[tokio::test]
async fn publication_freezes_child_and_rejects_input_type_mismatch() {
    // A traceparent only reaches the accepted request through the installed
    // tracing stack, exactly as the process installs it.
    urm_api::init_tracing();
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let child = format!("child-{suffix}");
    let mut child_body = publishable_empty_graph();
    child_body["launch_form"] = common::inline_launch_form(
        json!({"count":{"type":"integer","title":"Count"}}),
        json!(["count"]),
    );
    child_body["outputs"] = json!({"result": 42});
    child_body["outputs_schema"] = json!({"type":"object","title":"Output","additionalProperties":false,
        "properties":{"result":{"type":"integer","title":"Result"}},"required":["result"]});
    create_template(&router, &cookie, &child, child_body.clone()).await;
    assert_eq!(publish(&router, &cookie, &child).await.0, StatusCode::OK);
    let parent_body = |input: Value| {
        json!({"schema_version":1,"start":"nested",
        "nodes":[{"id":"nested","type":"subflow","template":child,"inputs":{"count":input}}],
        "edges":[],"launch_form":common::empty_launch_form()})
    };
    let parent = format!("parent-{suffix}");
    create_template(&router, &cookie, &parent, parent_body(json!(2))).await;
    assert_eq!(publish(&router, &cookie, &parent).await.0, StatusCode::OK);
    let manifest: Value =
        sqlx::query_scalar("select execution_manifest from template where name=$1")
            .bind(&parent)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(manifest["subflows"]["nested"]["body"], child_body);
    assert_eq!(manifest["subflows"]["nested"]["template_revision"], 2);
    let (status, request) = post_run_with_traceparent(
        &router,
        &format!("/api/templates/{parent}/run"),
        &cookie,
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        json!({"expected_revision":2,"variables":{}}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{request}");
    let internal =
        common::internal_router(pool.clone(), "test-internal-worker-token-not-a-real-secret");
    let path = format!("/internal/template-runs/{}/children", request["id"].as_str().unwrap());
    let input = json!({"node_id":"nested","occurrence":1,"variables":{"count":2}});
    let call = |body| {
        common::request_with_bearer_and_body(
            &internal,
            "POST",
            &path,
            Some("test-internal-worker-token-not-a-real-secret"),
            body,
        )
    };
    let (status, _) = call(input.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "an unreported execution cannot create children");
    let request_id = request["id"].as_str().unwrap();
    let temporal = format!("subflow-parent-{suffix}");
    let (status, started) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/template-runs/{request_id}/started"),
        Some("test-internal-worker-token-not-a-real-secret"),
        json!({"temporal_run_id":temporal}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let (status, run) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/runs",
        Some("test-internal-worker-token-not-a-real-secret"),
        json!({"temporal_workflow_id":format!("template-run-{request_id}"),
            "temporal_run_id":temporal,"workflow_type":"urm.run-template",
            "template_run_request_id":request_id,"template_name":parent,"template_revision":2,
            "status":"running","started_at":"2026-10-08T00:00:00Z"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{run}");
    let (status, first) = call(input.clone()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    // The child request continues the parent's trace: the accepting span, not a
    // fresh root, is what its worker activity will parent to.
    let parent_traceparent: Option<String> =
        sqlx::query_scalar("select traceparent from template_run_request where id=$1::uuid")
            .bind(request_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let child_traceparent: Option<String> =
        sqlx::query_scalar("select traceparent from template_run_request where id=$1::uuid")
            .bind(first["id"].as_str().expect("the child request id"))
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        parent_traceparent
            .as_deref()
            .is_some_and(|value| value.starts_with("00-4bf92f3577b34da6a3ce929d0e0e4736-")),
        "{parent_traceparent:?}"
    );
    assert_eq!(child_traceparent, parent_traceparent, "the child continues the parent's trace");
    let (status, retry) = call(input).await;
    assert_eq!(status, StatusCode::OK, "{retry}");
    assert_eq!(first["id"], retry["id"]);
    let (status, _) =
        call(json!({"node_id":"nested","occurrence":1,"variables":{"count":3}})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, canceled) = common::request(
        &router,
        "POST",
        &format!("/api/runs/{}/cancel", run["id"].as_str().unwrap()),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{canceled}");
    let request_status: String =
        sqlx::query_scalar("select status from template_run_request where id=$1::uuid")
            .bind(request_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(request_status, "started", "cancel intent precedes terminal request outcome");
    let (status, retry) =
        call(json!({"node_id":"nested","occurrence":1,"variables":{"count":2}})).await;
    assert_eq!(status, StatusCode::OK, "existing child retry after cancel: {retry}");
    assert_eq!(first["id"], retry["id"]);
    let (status, _) =
        call(json!({"node_id":"nested","occurrence":2,"variables":{"count":2}})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let count: i64 = sqlx::query_scalar(
        "select count(*) from template_run_child where parent_request_id=$1::uuid",
    )
    .bind(request_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 1, "cancellation must prevent another child row");
    let bad = format!("bad-parent-{suffix}");
    create_template(&router, &cookie, &bad, parent_body(json!("wrong"))).await;
    assert_ne!(publish(&router, &cookie, &bad).await.0, StatusCode::OK);
}

#[tokio::test]
async fn form_checks_use_live_eligibility_and_publish() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let action = format!("test.form.check.{suffix}");
    seed_action(
        &pool,
        &action,
        &action,
        json!({"type":"object","properties":{"email":{"type":"string"}},"required":["email"]}),
        json!({"type":"object"}),
        None,
    )
    .await;
    let body = form_check_body(&action);
    let name = format!("form-check-{suffix}");
    let (status, _) = common::request(
        &router,
        "POST",
        "/api/templates",
        Some(&cookie),
        Some(json!({"name":name,"body":body})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    sqlx::query("update plugin_manifest set form_check=true where name=$1")
        .bind(&action)
        .execute(&pool)
        .await
        .unwrap();
    create_template(&router, &cookie, &name, body).await;
    let (status, message) = common::request_text(
        &router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(&cookie),
        Some(json!({"expected_revision":1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{message}");
    assert_eq!(current_detail(&router, &cookie, &name).await["published"], true);
}

fn form_check_body(action: &str) -> Value {
    let schema = common::inline_launch_form(
        json!({"email":{"type":"string","title":"Email"}}),
        json!(["email"]),
    );
    json!({"schema_version":1,"start":"confirm","launch_form":common::empty_launch_form(),"nodes":[
        {"id":"confirm","type":"form","form":schema,"checks":[{"id":"available","action":action,"inputs":{"email":"{{ answer.email }}"}}]}
    ],"edges":[]})
}

#[tokio::test]
async fn form_check_frozen_intake_enforces_capability_and_exact_coverage() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let action = format!("test.frozen.check.{}", common::unique_suffix());
    seed_action(&pool, &action, &action, json!({"type":"object"}), json!({"type":"object"}), None)
        .await;
    // Live eligibility is deliberately opposite to every frozen true-pin case.
    for (label, capability, covered, expected) in [
        ("eligible", true, true, ""),
        ("ineligible", false, true, "read-only capability"),
        ("uncovered", true, false, ""),
        ("extra", true, true, ""),
    ] {
        let name = format!("{label}-{}", common::unique_suffix());
        create_template(&router, &cookie, &name, publishable_empty_graph()).await;
        let body = form_check_body(&action);
        let mut actions = if covered {
            json!([{"name":action,"package":action,"content_digest":common::TEST_CONTENT_DIGEST,
            "inputs_schema":{"type":"object","properties":{"email":{"type":"string"}},"required":["email"]},"outputs_schema":{"type":"object"},"form_check":capability,"undo":null}])
        } else {
            json!([])
        };
        if label == "extra" {
            actions.as_array_mut().unwrap().push(json!({"name":"zz.unused","package":"fixture","content_digest":common::TEST_CONTENT_DIGEST,"inputs_schema":{"type":"object"},"outputs_schema":{"type":"object"},"form_check":false,"undo":null}));
        }
        let mut manifest = common::empty_execution_manifest();
        manifest["actions"] = actions;
        manifest["late_forms"] = json!({"confirm":body["nodes"][0]["form"]["schema"]});
        manifest["late_form_origins"] = json!({"confirm":{"kind":"inline"}});
        sqlx::query(
            "update template set body=$1,execution_manifest=$2,published=true where name=$3",
        )
        .bind(&body)
        .bind(manifest)
        .bind(&name)
        .execute(&pool)
        .await
        .unwrap();
        let (status, response) = common::request_text(
            &router,
            "POST",
            &format!("/api/templates/{name}/run"),
            Some(&cookie),
            Some(json!({"variables":{},"expected_revision":1})),
        )
        .await;
        if label == "eligible" {
            assert_eq!(status, StatusCode::ACCEPTED, "{label}: {response}");
        } else {
            assert!(status.is_client_error(), "{label}: {status} {response}");
        }
        if matches!(label, "uncovered" | "extra") {
            assert_eq!(status, StatusCode::CONFLICT, "{label}: {response}");
        }
        if !expected.is_empty() {
            assert!(response.contains(expected), "{label}: {status} {response}");
        }
        let queued: i64 =
            sqlx::query_scalar("select count(*) from template_run_request where template_name=$1")
                .bind(&name)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(queued, i64::from(label == "eligible"));
    }
}

#[tokio::test]
async fn publish_freezes_form_check_declaration() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let package = format!("test-check-pin-{suffix}");
    let action = format!("test.check.pin.{suffix}");
    seed_action(&pool, &package, &action, json!({"type":"object"}), json!({"type":"object"}), None)
        .await;
    let name = format!("check-pin-{suffix}");
    create_template(&router, &cookie, &name, action_body(&action)).await;
    sqlx::query("update plugin_manifest set form_check = true where package = $1 and name = $2")
        .bind(&package)
        .bind(&action)
        .execute(&pool)
        .await
        .expect("declaration recorded");
    let (status, body) = publish(&router, &cookie, &name).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let pinned = current_detail(&router, &cookie, &name).await["execution_manifest"].clone();
    assert_eq!(pinned["actions"][0]["form_check"], true);

    sqlx::query("update plugin_manifest set form_check = false where package = $1 and name = $2")
        .bind(&package)
        .bind(&action)
        .execute(&pool)
        .await
        .expect("declaration replaced");
    assert_eq!(current_detail(&router, &cookie, &name).await["execution_manifest"], pinned);
    let ordinary_name = format!("ordinary-pin-{suffix}");
    create_template(&router, &cookie, &ordinary_name, action_body(&action)).await;
    let (status, body) = publish(&router, &cookie, &ordinary_name).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        current_detail(&router, &cookie, &ordinary_name).await["execution_manifest"]["actions"][0]
            ["form_check"],
        false
    );
}

#[tokio::test]
async fn publish_freezes_identity_and_original_undo() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let package = format!("test-pin-{suffix}");
    let action = format!("test.pin.{suffix}");
    let undo = format!("test.pin.undo.{suffix}");
    seed_action(
        &pool,
        &package,
        &action,
        json!({"type": "object"}),
        json!({"type": "object"}),
        Some(&undo),
    )
    .await;
    seed_action(&pool, &package, &undo, json!({"type": "object"}), json!({"type": "object"}), None)
        .await;

    let name = format!("pin-{suffix}");
    create_template(&router, &cookie, &name, action_body(&action)).await;
    let (status, message) = publish(&router, &cookie, &name).await;
    assert_eq!(status, StatusCode::OK, "{message}");

    let detail = current_detail(&router, &cookie, &name).await;
    let manifest = &detail["execution_manifest"];
    assert_eq!(manifest["state"], "pinned", "{manifest}");
    assert_eq!(
        manifest["launch_form"],
        common::empty_launch_form()["schema"],
        "the frozen launch form is embedded in the manifest: {manifest}"
    );
    let actions = manifest["actions"].as_array().expect("actions is an array");
    assert_eq!(actions.len(), 1, "{manifest}");
    let pinned = &actions[0];
    assert_eq!(pinned["name"], action);
    assert_eq!(pinned["package"], package);
    assert_eq!(pinned["content_digest"], common::TEST_CONTENT_DIGEST);
    assert_eq!(pinned["inputs_schema"], json!({"type": "object"}));
    assert_eq!(pinned["outputs_schema"], json!({"type": "object"}));
    assert_eq!(pinned["undo"]["name"], undo, "the ORIGINAL undo binding is embedded");
    assert_eq!(pinned["undo"]["content_digest"], common::TEST_CONTENT_DIGEST);
}

#[tokio::test]
async fn membership_actions_are_lifecycle_only_not_authorable() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let (status, actions) =
        common::request(&router, "GET", "/api/actions", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{actions}");
    for action in ["directory.add_to_groups", "directory.remove_from_groups"] {
        assert!(!actions.as_array().unwrap().iter().any(|item| item["name"] == action));
        let installed: bool = sqlx::query_scalar(
            "select exists(select 1 from plugin_manifest where kind='action' and name=$1)",
        )
        .bind(action)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(installed, "provider lifecycle manifest must remain installed");
        let name = format!("reserved-{}", common::unique_suffix());
        let (status, response) = common::request(
            &router,
            "POST",
            "/api/templates",
            Some(&cookie),
            Some(json!({"name":name,"body":action_body(action)})),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    }
}

#[tokio::test]
async fn membership_compensation_cannot_be_published() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    for undo in ["directory.add_to_groups", "directory.remove_from_groups"] {
        let suffix = common::unique_suffix();
        let action = format!("test.reserved.undo.{suffix}");
        seed_action(
            &pool,
            &format!("reserved-{suffix}"),
            &action,
            json!({"type":"object"}),
            json!({"type":"object"}),
            Some(undo),
        )
        .await;
        let name = format!("reserved-undo-{suffix}");
        create_template(&router, &cookie, &name, action_body(&action)).await;
        let (status, response) = publish(&router, &cookie, &name).await;
        assert_eq!(status, StatusCode::CONFLICT, "{response}");
        assert_eq!(current_detail(&router, &cookie, &name).await["published"], false);
    }
}

#[tokio::test]
async fn reserved_membership_pins_cannot_prepare_new_runs_or_schedules() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    for action in ["directory.add_to_groups", "directory.remove_from_groups"] {
        for compensation in [false, true] {
            let name = format!("reserved-membership-{}", common::unique_suffix());
            let (id, manifest) =
                seed_reserved_membership_template(&pool, &name, action, compensation).await;
            for (suffix, input) in [
                ("run", json!({"expected_revision":1})),
                (
                    "schedules",
                    json!({"every_seconds":3600,"variables":{},"enabled":true,"expected_revision":1}),
                ),
            ] {
                let (status, response) = common::request(
                    &router,
                    "POST",
                    &format!("/api/templates/{name}/{suffix}"),
                    Some(&cookie),
                    Some(input),
                )
                .await;
                assert_eq!(
                    status,
                    StatusCode::CONFLICT,
                    "historical pin must fail closed: {response}"
                );
            }
            let (status, detail) = common::request(
                &router,
                "GET",
                &format!("/api/templates/{name}"),
                Some(&cookie),
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{detail}");
            assert_eq!(detail["execution_manifest"], manifest, "historical pin remains immutable");
            let requests: i64 = sqlx::query_scalar(
                "select count(*) from template_run_request where template_name=$1",
            )
            .bind(&name)
            .fetch_one(&pool)
            .await
            .unwrap();
            let schedules: i64 =
                sqlx::query_scalar("select count(*) from template_schedule where template_id=$1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!((requests, schedules), (0, 0), "rejected preparation must not persist work");
        }
    }
}

async fn seed_reserved_membership_template(
    pool: &sqlx::PgPool,
    name: &str,
    action: &str,
    compensation: bool,
) -> (sqlx::types::Uuid, Value) {
    let selected_action = if compensation { "directory.create_user" } else { action };
    let pin = |name: &str| {
        json!({"name":name,"package":"test-source-fixture",
        "content_digest":common::TEST_CONTENT_DIGEST,"inputs_schema":{},"outputs_schema":{},"form_check":false,"undo":null})
    };
    let mut pinned = pin(selected_action);
    if compensation {
        let mut undo = pin(action);
        undo.as_object_mut().unwrap().remove("undo");
        pinned["undo"] = undo;
    }
    let body = action_body(selected_action);
    let mut manifest = common::empty_execution_manifest();
    manifest["actions"] = json!([pinned]);
    let id = sqlx::query_scalar("insert into template(name,body,published,execution_manifest) values($1,$2,true,$3) returning id")
        .bind(name).bind(&body).bind(&manifest).fetch_one(pool).await.unwrap();
    (id, manifest)
}

#[tokio::test]
async fn late_form_pin_survives_catalog_replacement_and_rejects_unpublished_current_schema() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("late-pin-{}", common::unique_suffix());
    let schema = common::empty_launch_form()["schema"].clone();
    sqlx::query("insert into form(name,schema,published) values($1,$2,true)")
        .bind(&name)
        .bind(&schema)
        .execute(&pool)
        .await
        .unwrap();
    let mut body = publishable_empty_graph();
    body["start"] = json!("ask");
    body["nodes"] = json!([{"id":"ask","type":"form","form":{"kind":"catalog","name":name}}]);
    create_template(&router, &cookie, &name, body.clone()).await;
    assert_eq!(publish(&router, &cookie, &name).await.0, StatusCode::OK);
    let frozen = current_detail(&router, &cookie, &name).await["execution_manifest"].clone();
    assert_eq!(frozen["late_forms"]["ask"], schema);
    assert_eq!(
        frozen["late_form_origins"]["ask"],
        json!({"kind":"catalog","name":name,"revision":1})
    );
    let mut later = schema.clone();
    later["title"] = json!("Later catalog");
    sqlx::query("update form set schema=$2,revision=revision+1,published=false where name=$1")
        .bind(&name)
        .bind(&later)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(current_detail(&router, &cookie, &name).await["execution_manifest"], frozen);
    let (status, response) = common::request(
        &router,
        "POST",
        "/api/templates",
        Some(&cookie),
        Some(json!({"name":format!("draft-{name}"),"body":body})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
}

#[tokio::test]
async fn late_secret_publication_matrix() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let action = format!("test.late.{suffix}");
    seed_action(&pool, &format!("late-{suffix}"), &action,
        json!({"type":"object","properties":{"password":{"type":"string","writeOnly":true},"plain":{"type":"string"}}}),
        json!({"type":"object"}), None).await;
    let mut schema = common::empty_launch_form()["schema"].clone();
    schema["properties"] = json!({
        "password":{"type":"string","title":"Password","writeOnly":true},
        "get":{"type":"string","title":"Get"}
    });
    schema["required"] = json!(["password", "get"]);
    for (index, consumer) in [
        json!({"id":"call","type":"action","action":action,"inputs":{"password":"{{ steps.ask.output.password }}"}}),
        json!({"id":"call","type":"action","action":action,"inputs":{"plain":"{{ steps.ask.output.password }}"}}),
        json!({"id":"call","type":"action","action":action,"inputs":{"password":"prefix {{ steps.ask.output.password }}"}}),
        json!({"id":"call","type":"set","values":{"alias":"{{ steps.ask.output.password }}"}}),
        json!({"id":"call","type":"condition"}),
        json!({"id":"call","type":"subflow","template":"child","inputs":{"password":"{{ steps.ask.output.password }}"}}),
        json!({"id":"call","type":"action","action":action,"inputs":{"plain":"{{ steps.ask.output }}"}}),
        json!({"id":"call","type":"set","values":{"alias":"{{ steps.ask.output.get('password') }}"}}),
    ].into_iter().enumerate() {
        let name = format!("late-matrix-{suffix}-{index}");
        let mut body = json!({"schema_version":1,"start":"ask","launch_form":common::empty_launch_form(),
            "nodes":[{"id":"ask","type":"form","form":{"kind":"inline","schema":schema}},consumer, ],
            "edges":[{"from":"ask","to":"call"},{"from":"call","to":null}]});
        if index == 4 {
            body["edges"].as_array_mut().unwrap().push(json!({"from":"call","to":null,"when":"steps.ask.output.password == 'x'"}));
        }
        if index == 1 {
            body["nodes"].as_array_mut().unwrap().push(json!({"id":"child","type":"subflow","template":"child","inputs":{}}));
            body["edges"][1]["to"] = json!("child");
            body["edges"].as_array_mut().unwrap().push(json!({"from":"child","to":null}));
        }
        let (status, response) = common::request(&router,"POST","/api/templates",Some(&cookie),Some(json!({"name":name,"body":body}))).await;
        if index == 0 {
            assert_eq!(status,StatusCode::CREATED,"{response}");
            assert_eq!(publish(&router,&cookie,&name).await.0,StatusCode::OK);
        } else {
            assert!(status.is_client_error(),"matrix case {index} unexpectedly accepted");
        }
    }
}

#[tokio::test]
async fn a_missing_undo_target_refuses_publication() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let package = format!("test-no-undo-{suffix}");
    let action = format!("test.no_undo.{suffix}");
    seed_action(
        &pool,
        &package,
        &action,
        json!({"type": "object"}),
        json!({"type": "object"}),
        Some("test.missing.undo"),
    )
    .await;

    let name = format!("no-undo-{suffix}");
    create_template(&router, &cookie, &name, action_body(&action)).await;
    let (status, message) = publish(&router, &cookie, &name).await;
    assert_eq!(status, StatusCode::CONFLICT, "{message}");

    let detail = current_detail(&router, &cookie, &name).await;
    assert_eq!(detail["published"], false, "a refused publication leaves the draft");
    assert!(detail["execution_manifest"].is_null());
}

#[tokio::test]
async fn a_non_object_schema_cannot_be_published_as_an_executable_pin() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let action = format!("test.null_output.{suffix}");
    seed_action(
        &pool,
        &format!("test-schema-{suffix}"),
        &action,
        json!({"type": "object"}),
        Value::Null,
        None,
    )
    .await;
    let name = format!("null-output-{suffix}");
    create_template(&router, &cookie, &name, action_body(&action)).await;
    let (status, _) = publish(&router, &cookie, &name).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(current_detail(&router, &cookie, &name).await["published"], false);
}

#[tokio::test]
async fn an_actionless_graph_pins_an_empty_list() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("actionless-{}", common::unique_suffix());
    create_template(&router, &cookie, &name, publishable_empty_graph()).await;
    let (status, message) = publish(&router, &cookie, &name).await;
    assert_eq!(status, StatusCode::OK, "{message}");
    let detail = current_detail(&router, &cookie, &name).await;
    assert_eq!(detail["execution_manifest"], common::empty_execution_manifest());
}

#[tokio::test]
async fn a_current_draft_has_a_null_manifest() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("historical-{}", common::unique_suffix());
    create_template(&router, &cookie, &name, publishable_empty_graph()).await;
    let detail = current_detail(&router, &cookie, &name).await;
    assert!(detail["execution_manifest"].is_null());
}

fn secret_schema() -> Value {
    json!({
        "type": "object",
        "properties": { "password": { "type": "string", "format": "urm-secret-ref" } }
    })
}

fn secret_body(action: &str) -> Value {
    json!({
        "schema_version": 1,
        "start": "call",
        "nodes": [
            { "id": "call", "type": "action", "action": action,
              "inputs": { "password": "{{ form.password }}" } },

        ],
        "edges": [{ "from": "call", "to":null }],
        "launch_form": common::inline_launch_form(
            json!({ "password": { "type": "string", "title": "Password", "format": "password" } }),
            json!([]),
        ),
    })
}

/// A later registry (P2) must not reclassify a version published against P1:
/// the run form, the secret substitution and the copied pins all use the frozen
/// schemas/digest, even after the live schema drops the secret marker.
#[tokio::test]
async fn a_changed_registry_does_not_reclassify_a_publication() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let package = format!("test-p1-{suffix}");
    let action = format!("test.p1.{suffix}");
    seed_action(&pool, &package, &action, secret_schema(), json!({"type": "object"}), None).await;

    let name = format!("p1-{suffix}");
    create_template(&router, &cookie, &name, secret_body(&action)).await;
    let (status, message) = publish(&router, &cookie, &name).await;
    assert_eq!(status, StatusCode::OK, "{message}");

    // P2: the same action now has a non-secret schema and a different digest.
    sqlx::query(
        "update plugin_manifest set inputs_schema = $1::jsonb, content_digest = $2 \
         where kind = 'action' and name = $3",
    )
    .bind(json!({"type": "object", "properties": {"password": {"type": "string"}}}).to_string())
    .bind("sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
    .bind(&action)
    .execute(&pool)
    .await
    .expect("registry P2 write");

    // The run form still classifies password as secret from the frozen schema.
    let (status, form) = common::request(
        &router,
        "GET",
        &format!("/api/templates/{name}/run-form"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{form}");
    assert_eq!(
        form["schema"]["properties"]["password"]["format"], "password",
        "P1 secret classification must survive P2: {form}"
    );

    // A run substitutes the plaintext using the frozen schema.
    let canary = common::leak_canary("p1");
    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/run"),
        Some(&cookie),
        Some(json!({ "variables": { "password": canary }, "expected_revision":2 })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{response}");
    let stored: String = sqlx::query_scalar(
        "select variables::text from template_run_request where template_name = $1 \
         order by created_at desc limit 1",
    )
    .bind(&name)
    .fetch_one(&pool)
    .await
    .expect("the request row");
    assert!(!stored.contains(&canary), "the plaintext secret must not be stored: {stored}");
    assert!(stored.contains("secret://"), "the frozen schema marks it secret: {stored}");

    // The published pins themselves are unchanged by P2.
    let detail = current_detail(&router, &cookie, &name).await;
    assert_eq!(
        detail["execution_manifest"]["actions"][0]["content_digest"],
        common::TEST_CONTENT_DIGEST
    );
    assert_eq!(detail["execution_manifest"]["actions"][0]["inputs_schema"], secret_schema());
}

#[tokio::test]
async fn preview_and_confirm_refresh_preserve_accepted_snapshots() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let action = format!("test.refresh.{suffix}");
    let name = format!("refresh-{suffix}");
    seed_action(
        &pool,
        &format!("test-refresh-{suffix}"),
        &action,
        json!({"type":"object"}),
        json!({"type":"object"}),
        None,
    )
    .await;
    create_template(&router, &cookie, &name, action_body(&action)).await;
    assert_eq!(publish(&router, &cookie, &name).await.0, StatusCode::OK);
    let pinned = current_detail(&router, &cookie, &name).await;
    let publish_url = format!("/api/templates/{name}/publish");
    let preview_url = format!("{publish_url}/preview");
    let run_url = format!("/api/templates/{name}/run");
    let (status, response) = common::request(
        &router,
        "POST",
        &run_url,
        Some(&cookie),
        Some(json!({"variables":{},"expected_revision":2})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{response}");
    let old: (Value, Value) = sqlx::query_as("select body,execution_manifest from template_run_request where template_name=$1 and template_revision=2")
        .bind(&name).fetch_one(&pool).await.unwrap();
    sqlx::query("update plugin_manifest set content_digest=$1 where kind='action' and name=$2")
        .bind(format!("sha256:{}", "b".repeat(64)))
        .bind(&action)
        .execute(&pool)
        .await
        .unwrap();
    let (status, ordinary) = common::request(
        &router,
        "POST",
        &publish_url,
        Some(&cookie),
        Some(json!({"expected_revision":2})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ordinary, pinned);
    let (status, preview) = common::request(
        &router,
        "POST",
        &preview_url,
        Some(&cookie),
        Some(json!({"expected_revision":2})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["revision"], 2);
    assert_eq!(preview["changed"], true);
    assert_eq!(current_detail(&router, &cookie, &name).await, pinned);
    let count = || async {
        sqlx::query_scalar::<_, i64>("select count(*) from audit_event where target=$1")
            .bind(&name)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let before = count().await;
    let fingerprint = preview["candidate_fingerprint"].clone();
    let refresh = |revision, fingerprint: Value| json!({"expected_revision":revision,"refresh_pins":true,"expected_manifest_fingerprint":fingerprint});
    let (status, _) = common::request(
        &router,
        "POST",
        &publish_url,
        Some(&cookie),
        Some(refresh(2, json!("stale"))),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, updated) = common::request(
        &router,
        "POST",
        &publish_url,
        Some(&cookie),
        Some(refresh(2, fingerprint.clone())),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["revision"], 3);
    assert_ne!(updated["execution_manifest"], pinned["execution_manifest"]);
    assert_eq!(count().await, before + 1);
    let (status, _) = common::request(
        &router,
        "POST",
        &publish_url,
        Some(&cookie),
        Some(refresh(2, fingerprint.clone())),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, repeated) = common::request(
        &router,
        "POST",
        &publish_url,
        Some(&cookie),
        Some(refresh(3, fingerprint.clone())),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(repeated, updated);
    assert_eq!(count().await, before + 1);
    let (status, response) = common::request(
        &router,
        "POST",
        &run_url,
        Some(&cookie),
        Some(json!({"variables":{},"expected_revision":3})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{response}");
    let old_after: (Value, Value) = sqlx::query_as("select body,execution_manifest from template_run_request where template_name=$1 and template_revision=2")
        .bind(&name).fetch_one(&pool).await.unwrap();
    let fresh: (Value, Value) = sqlx::query_as("select body,execution_manifest from template_run_request where template_name=$1 and template_revision=3")
        .bind(&name).fetch_one(&pool).await.unwrap();
    assert_eq!(old_after, old);
    assert_eq!(fresh.0, old.0);
    assert_eq!(fresh.1, updated["execution_manifest"]);
    sqlx::query("delete from plugin_manifest where kind='action' and name=$1")
        .bind(&action)
        .execute(&pool)
        .await
        .unwrap();
    let (status, _) = common::request(
        &router,
        "POST",
        &publish_url,
        Some(&cookie),
        Some(refresh(3, fingerprint)),
    )
    .await;
    assert!(status == StatusCode::CONFLICT || status == StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(current_detail(&router, &cookie, &name).await, updated);
    assert_eq!(count().await, before + 1);
    let (status, _) =
        common::request(&router, "POST", &preview_url, None, Some(json!({"expected_revision":3})))
            .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

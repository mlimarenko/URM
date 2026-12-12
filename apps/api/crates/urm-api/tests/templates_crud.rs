//! Current template lifecycle and API boundaries.
use axum::http::StatusCode;
use serde_json::{Value, json};
mod common;

async fn create(
    router: &axum::Router,
    cookie: &str,
    name: &str,
    body: Value,
) -> (StatusCode, Value) {
    common::request(
        router,
        "POST",
        "/api/templates",
        Some(cookie),
        Some(json!({"name":name,"body":body})),
    )
    .await
}
async fn template_row_exists(pool: &sqlx::PgPool, name: &str) -> bool {
    sqlx::query_scalar("select exists(select 1 from template where name=$1)")
        .bind(name)
        .fetch_one(pool)
        .await
        .unwrap()
}
async fn resource(
    router: &axum::Router,
    cookie: &str,
    name: &str,
    method: &str,
    payload: Option<Value>,
) -> (StatusCode, Value) {
    common::request(router, method, &format!("/api/templates/{name}"), Some(cookie), payload).await
}
async fn publish(
    router: &axum::Router,
    cookie: &str,
    name: &str,
    revision: i64,
) -> (StatusCode, Value) {
    common::request(
        router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(cookie),
        Some(json!({"expected_revision":revision})),
    )
    .await
}

fn subflow_body(child: &str) -> Value {
    json!({"schema_version":1,"start":"child","nodes":[
        {"id":"child","type":"subflow","template":child,"inputs":{}}
    ],"edges":[],"launch_form":common::empty_launch_form()})
}

#[tokio::test]
async fn published_subflow_pin_blocks_child_deletion_but_not_unreferenced_deletion() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let child = format!("frozen-child-{suffix}");
    let parent = format!("frozen-parent-{suffix}");
    let free = format!("frozen-free-{suffix}");
    for name in [&child, &free] {
        assert_eq!(
            create(&router, &cookie, name, common::minimal_graph()).await.0,
            StatusCode::CREATED
        );
    }
    assert_eq!(publish(&router, &cookie, &child, 1).await.0, StatusCode::OK);
    assert_eq!(
        create(&router, &cookie, &parent, subflow_body(&child)).await.0,
        StatusCode::CREATED
    );
    assert_eq!(publish(&router, &cookie, &parent, 1).await.0, StatusCode::OK);
    assert_eq!(resource(&router, &cookie, &child, "DELETE", None).await.0, StatusCode::CONFLICT);
    assert!(template_row_exists(&pool, &child).await);
    assert_eq!(resource(&router, &cookie, &free, "DELETE", None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(resource(&router, &cookie, &free, "DELETE", None).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn accepted_snapshot_protects_nested_pins_after_publications_are_edited() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let leaf = format!("frozen-leaf-{suffix}");
    let middle = format!("frozen-middle-{suffix}");
    let root = format!("frozen-root-{suffix}");
    for (name, body) in [
        (&leaf, common::minimal_graph()),
        (&middle, subflow_body(&leaf)),
        (&root, subflow_body(&middle)),
    ] {
        let (status, response) = create(&router, &cookie, name, body).await;
        assert_eq!(status, StatusCode::CREATED, "{response}");
        let (status, response) = publish(&router, &cookie, name, 1).await;
        assert_eq!(status, StatusCode::OK, "{response}");
    }
    let (status, request) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{root}/run"),
        Some(&cookie),
        Some(json!({"expected_revision":2,"variables":{}})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{request}");
    for name in [&root, &middle] {
        let (status, response) = resource(
            &router,
            &cookie,
            name,
            "PUT",
            Some(json!({"body":common::minimal_graph(),"expected_revision":2})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert_eq!(response["published"], false);
    }
    for name in [&middle, &leaf] {
        let (status, response) = resource(&router, &cookie, name, "DELETE", None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{response}");
        assert!(template_row_exists(&pool, name).await);
    }
}

/// The graph scan above sees the template only through a subflow pin. A
/// template that carries its own accepted request is pinned instead by
/// `template_run_request.template_id` (`migrations/0001_init.sql`,
/// `on delete restrict`), so the refusal comes from the delete statement
/// itself — with `23001`, not `23503` — and must still be the documented
/// `409` that keeps the template and the accepted request history.
#[tokio::test]
async fn accepted_request_reference_refuses_deletion_and_keeps_run_history() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("accepted-root-{}", common::unique_suffix());
    let (status, created) = create(&router, &cookie, &name, common::minimal_graph()).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let (status, published) = publish(&router, &cookie, &name, 1).await;
    assert_eq!(status, StatusCode::OK, "{published}");
    let (status, request) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/run"),
        Some(&cookie),
        Some(json!({"expected_revision":2,"variables":{}})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{request}");
    let request_id =
        sqlx::types::Uuid::parse_str(request["id"].as_str().expect("run request id")).unwrap();
    let (status, response) = resource(&router, &cookie, &name, "DELETE", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert!(template_row_exists(&pool, &name).await, "a refused delete keeps the template");
    let accepted: bool =
        sqlx::query_scalar("select exists(select 1 from template_run_request where id=$1)")
            .bind(request_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(accepted, "a refused delete keeps the accepted request");
}

#[tokio::test]
async fn current_edits_publication_noops_and_revision_conflicts_keep_one_identity() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("current-{}", common::unique_suffix());
    let mut body = common::minimal_graph();
    let (status, created) = create(&router, &cookie, &name, body.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["revision"], 1);
    assert_eq!(created["published"], false);
    let id: sqlx::types::Uuid = sqlx::query_scalar("select id from template where name=$1")
        .bind(&name)
        .fetch_one(&pool)
        .await
        .unwrap();
    let (_, draft) = resource(&router, &cookie, &name, "GET", None).await;
    assert!(draft["execution_manifest"].is_null());
    let sql_null: bool =
        sqlx::query_scalar("select execution_manifest is null from template where id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(sql_null, "draft storage must be SQL NULL");
    let (status, unchanged) =
        resource(&router, &cookie, &name, "PUT", Some(json!({"body":body,"expected_revision":1})))
            .await;
    assert_eq!(status, StatusCode::OK, "{unchanged}");
    assert_eq!(unchanged["revision"], 1);
    let (status, pinned) = publish(&router, &cookie, &name, 1).await;
    assert_eq!(status, StatusCode::OK, "{pinned}");
    assert_eq!(pinned["revision"], 2);
    assert_eq!(pinned["execution_manifest"]["state"], "pinned");
    assert_eq!(pinned["execution_manifest"]["late_forms"], json!({}));
    let (status, repeated) = publish(&router, &cookie, &name, 2).await;
    assert_eq!(status, StatusCode::OK, "{repeated}");
    assert_eq!(repeated, pinned, "publication is idempotent");
    let (status, stale) = publish(&router, &cookie, &name, 1).await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    body["launch_form"]["schema"]["title"] = json!("Changed title");
    let (status, changed) =
        resource(&router, &cookie, &name, "PUT", Some(json!({"body":body,"expected_revision":2})))
            .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    assert_eq!(changed["revision"], 3);
    assert_eq!(changed["published"], false);
    assert!(changed["execution_manifest"].is_null());
    let (status, stale) =
        resource(&router, &cookie, &name, "PUT", Some(json!({"body":body,"expected_revision":2})))
            .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    let (status, published) = publish(&router, &cookie, &name, 3).await;
    assert_eq!(status, StatusCode::OK, "{published}");
    assert_eq!(published["revision"], 4);
    let stored: (sqlx::types::Uuid, i64) =
        sqlx::query_as("select id,revision from template where name=$1")
            .bind(&name)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored, (id, 4));
    let count: i64 = sqlx::query_scalar("select count(*) from template where name=$1")
        .bind(&name)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    let (status, duplicate) = create(&router, &cookie, &name, body).await;
    assert_eq!(status, StatusCode::CONFLICT, "{duplicate}");
    let audit_count: i64 = sqlx::query_scalar("select count(*) from audit_event where target=$1")
        .bind(&name)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(audit_count, 4, "only create, edit and two effective publications are audited");
    let (status, deleted) = resource(&router, &cookie, &name, "DELETE", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{deleted}");
    assert!(!template_row_exists(&pool, &name).await);
}

#[tokio::test]
async fn removed_routes_and_invalid_revisions_do_not_mutate_the_resource() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("routes-{}", common::unique_suffix());
    create(&router, &cookie, &name, common::minimal_graph()).await;
    for (method, suffix, payload) in [
        ("GET", "versions", None),
        ("POST", "versions", Some(json!({"body":common::minimal_graph()}))),
        ("GET", "versions/1", None),
        ("PUT", "draft", Some(json!({"body":common::minimal_graph(),"expected_revision":1}))),
    ] {
        let (status, response) = common::request(
            &router,
            method,
            &format!("/api/templates/{name}/{suffix}"),
            Some(&cookie),
            payload,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{response}");
    }
    let (status, response) = publish(&router, &cookie, &name, 0).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    let (status, response) =
        resource(&router, &cookie, &name, "PUT", Some(json!({"body":common::minimal_graph()})))
            .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    let (status, response) = resource(
        &router,
        &cookie,
        &name,
        "PUT",
        Some(json!({"body":{"schema_version":1,"steps":[]},"expected_revision":1})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    let (_, current) = resource(&router, &cookie, &name, "GET", None).await;
    assert_eq!(current["revision"], 1);
    assert_eq!(current["body"], common::minimal_graph());
}

#[tokio::test]
async fn invalid_names_and_graphs_write_nothing() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    for name in ["Not A Slug", "../bad", ""] {
        let (status, response) = create(&router, &cookie, name, common::minimal_graph()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
        assert!(!template_row_exists(&pool, name).await);
    }
    let name = format!("invalid-{}", common::unique_suffix());
    let (status, response) =
        create(&router, &cookie, &name, json!({"schema_version":1,"steps":[]})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    assert!(!template_row_exists(&pool, &name).await);
}

#[tokio::test]
async fn action_catalog_uses_worker_manifest_and_requires_template_permission() {
    let (router, pool) = common::router_and_pool().await;
    let action_name = format!("test.action.{}", common::unique_suffix());
    sqlx::query(
        "insert into plugin_manifest (package, kind, name, inputs_schema, outputs_schema, content_digest) \
         values ('test-source-fixture', 'action', $1, '{\"type\":\"object\"}'::jsonb, '{}'::jsonb, $2)",
    )
    .bind(&action_name)
    .bind(common::TEST_CONTENT_DIGEST)
    .execute(&pool)
    .await
    .expect("isolated action manifest");
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let (blocked, _) = common::request(&router, "GET", "/api/actions", Some(&auditor), None).await;
    assert_eq!(blocked, StatusCode::FORBIDDEN);
    let (status, body) = common::request(&router, "GET", "/api/actions", Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let action = body
        .as_array()
        .expect("catalog array")
        .iter()
        .find(|action| action["name"] == action_name && action["package"] == "test-source-fixture")
        .expect("manifest-registered action");
    assert_eq!(action["inputs_schema"], json!({"type":"object"}));
    assert!(
        action["provider_kinds"]
            .as_array()
            .is_some_and(|kinds| kinds.contains(&json!("directory.ldap")))
    );
}

#[tokio::test]
async fn post_without_a_session_is_unauthorized_and_writes_nothing() {
    let (router, pool) = common::router_and_pool().await;
    let name = format!("test-template-{}", common::unique_suffix());

    let (status, _body) = create(&router, "no-session", &name, common::minimal_graph()).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(!template_row_exists(&pool, &name).await, "an unauthorized POST must not create one");
}

#[tokio::test]
async fn post_without_templates_publish_is_forbidden_and_writes_nothing() {
    let (router, pool) = common::router_and_pool().await;
    // `urm-readonly` carries `people.read`/`audit.read` but not `templates.publish`
    // (seed: migrations/0001_init.sql) — a permission-specific 403.
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let name = format!("test-template-{}", common::unique_suffix());

    let (status, _body) = create(&router, &cookie, &name, common::minimal_graph()).await;

    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!template_row_exists(&pool, &name).await, "a forbidden POST must not create one");
}

//! Process execution authority is independent of permission to author templates.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, types::Uuid};

mod common;

fn external_selector() -> Value {
    json!({"selector":{"kind":"external",
        "source_id":Uuid::new_v4(),"external_id":Uuid::new_v4()}})
}

fn registry_selector() -> Value {
    json!({"selector":{"kind":"registry","account_id":Uuid::new_v4(),
        "person_id":Uuid::new_v4(),"source_id":Uuid::new_v4()}})
}

async fn actor_with_permissions(
    router: &Router,
    pool: &PgPool,
    permissions: &[&str],
) -> (String, Uuid) {
    let name = format!("process-policy-{}", Uuid::new_v4());
    let role: Uuid = sqlx::query_scalar("insert into role(name) values($1) returning id")
        .bind(&name)
        .fetch_one(pool)
        .await
        .unwrap();
    sqlx::query("insert into role_permission(role_id,permission_id) select $1,id from permission where name=any($2)")
        .bind(role).bind(permissions).execute(pool).await.unwrap();
    common::authenticated_cookie_and_principal(router, pool, &name).await
}

async fn resolution_process(router: &Router, pool: &PgPool, admin: &str, inputs: Value) -> String {
    common::register_action(
        pool,
        "urm-access",
        "access.resolve_account",
        json!({
            "type":"object","required":["selector"],"additionalProperties":false,
            "properties":{"selector":{"type":"object","required":["kind"],
                "properties":{"kind":{"type":"string"}}}}
        }),
    )
    .await;
    let name = format!("resolve-policy-{}", Uuid::new_v4());
    let body = json!({"schema_version":1,"start":"resolve","launch_form":common::empty_launch_form(),
        "nodes":[{"id":"resolve","type":"action","action":"access.resolve_account",
            "inputs":inputs}],
        "edges":[{"from":"resolve","to":null}]});
    let (status, response) = common::request(
        router,
        "POST",
        "/api/templates",
        Some(admin),
        Some(json!({"name":name,"body":body})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    let (status, response) = common::request(
        router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(admin),
        Some(json!({"expected_revision":response["revision"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    name
}

#[tokio::test]
async fn manual_start_does_not_upgrade_launch_only_or_access_only_rights() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = resolution_process(&router, &pool, &admin, external_selector()).await;
    for rights in [
        vec!["runs.start"],
        vec!["runs.start", "access.manage"],
        vec!["access.manage", "sources.manage"],
        // The registry permission does not authorize the external branch.
        vec!["runs.start", "access.manage", "people.read"],
    ] {
        let (cookie, actor) = actor_with_permissions(&router, &pool, &rights).await;
        let (status, _) = common::request(
            &router,
            "POST",
            "/api/runs",
            Some(&cookie),
            Some(json!({"template":name,"variables":{},"expected_revision":2})),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "insufficient authority cannot enqueue a process"
        );
        let count: i64 = sqlx::query_scalar(
            "select count(*) from template_run_request where requested_by_principal_id=$1",
        )
        .bind(actor)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 0);
    }
    let (cookie, actor) =
        actor_with_permissions(&router, &pool, &["runs.start", "access.manage", "sources.manage"])
            .await;
    let (status, _) = common::request(
        &router,
        "POST",
        "/api/runs",
        Some(&cookie),
        Some(json!({"template":name,"variables":{},"expected_revision":2})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let count: i64 = sqlx::query_scalar(
        "select count(*) from template_run_request where requested_by_principal_id=$1",
    )
    .bind(actor)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn registry_selector_process_requires_people_read_without_sources_manage() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = resolution_process(&router, &pool, &admin, registry_selector()).await;
    for rights in [
        // Directory synchronisation authority is not read authority here.
        vec!["runs.start", "access.manage", "sources.manage"],
        vec!["runs.start"],
    ] {
        let (cookie, actor) = actor_with_permissions(&router, &pool, &rights).await;
        let (status, _) = common::request(
            &router,
            "POST",
            "/api/runs",
            Some(&cookie),
            Some(json!({"template":name,"variables":{},"expected_revision":2})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{rights:?}");
        let count: i64 = sqlx::query_scalar(
            "select count(*) from template_run_request where requested_by_principal_id=$1",
        )
        .bind(actor)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 0);
    }
    let (cookie, actor) =
        actor_with_permissions(&router, &pool, &["runs.start", "access.manage", "people.read"])
            .await;
    let (status, response) = common::request(
        &router,
        "POST",
        "/api/runs",
        Some(&cookie),
        Some(json!({"template":name,"variables":{},"expected_revision":2})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{response}");
    let count: i64 = sqlx::query_scalar(
        "select count(*) from template_run_request where requested_by_principal_id=$1",
    )
    .bind(actor)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn schedule_creation_and_enabling_require_current_process_authority() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = resolution_process(&router, &pool, &admin, external_selector()).await;
    let (cookie, actor) =
        actor_with_permissions(&router, &pool, &["schedules.manage", "runs.start"]).await;
    let path = format!("/api/templates/{name}/schedules");
    let (status, _) = common::request(
        &router,
        "POST",
        &path,
        Some(&cookie),
        Some(json!({"every_seconds":3600,"variables":{},"expected_revision":2})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let count: i64 = sqlx::query_scalar(
        "select count(*) from template_schedule where created_by_principal_id=$1",
    )
    .bind(actor)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 0);
    let (status, created) = common::request(
        &router,
        "POST",
        &path,
        Some(&admin),
        Some(json!({"every_seconds":3600,"variables":{},"expected_revision":2,"enabled":false})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_str().unwrap();
    let update = format!("{path}/{id}");
    let (status, _) =
        common::request(&router, "PATCH", &update, Some(&cookie), Some(json!({"enabled":true})))
            .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let enabled: bool =
        sqlx::query_scalar("select enabled from template_schedule where id=$1::uuid")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!enabled);
    let (status, disabled) =
        common::request(&router, "PATCH", &update, Some(&cookie), Some(json!({"enabled":false})))
            .await;
    assert_eq!(status, StatusCode::OK, "safe disabling is not an access mutation: {disabled}");
}

#[tokio::test]
async fn incomplete_or_expression_bound_notice_policy_cannot_be_saved() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    common::register_action(&pool, "urm-access", "access.grant", json!({"type":"object"})).await;
    for inputs in
        [json!({"expires_at":null}), json!({"expires_at":null,"notice_policy":"{{ form.policy }}"})]
    {
        let name = format!("invalid-policy-{}", Uuid::new_v4());
        let body = json!({"schema_version":1,"launch_form":common::empty_launch_form(),"start":"grant",
            "nodes":[{"id":"grant","type":"action","action":"access.grant","inputs":inputs}],
            "edges":[{"from":"grant","to":null}]});
        let (status, _) = common::request(
            &router,
            "POST",
            "/api/templates",
            Some(&admin),
            Some(json!({"name":name,"body":body})),
        )
        .await;
        assert!(matches!(status, StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY));
        let count: i64 = sqlx::query_scalar("select count(*) from template where name=$1")
            .bind(&name)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
    }
}

// The unfiltered catalog total needs its own DB: sibling tests publish templates
// between the API's repeatable-read snapshot and the later expected-count query.
#[sqlx::test]
async fn launch_only_catalog_cannot_reveal_drafts_or_opt_out_of_published_filter(pool: PgPool) {
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let published_name = resolution_process(&router, &pool, &admin, external_selector()).await;
    let draft_name = format!("hidden-draft-{}", Uuid::new_v4());
    let body = json!({"schema_version":1,"start":"done","nodes":[{"id":"done","type":"condition"}],
        "edges":[{"from":"done","to":null}],"launch_form":common::empty_launch_form()});
    let (status, response) = common::request(
        &router,
        "POST",
        "/api/templates",
        Some(&admin),
        Some(json!({"name":draft_name,"body":body})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    let (cookie, _) = actor_with_permissions(&router, &pool, &["runs.start"]).await;
    let (status, catalog) = common::request(
        &router,
        "GET",
        "/api/templates?published_only=false&limit=100",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{catalog}");
    let choices = catalog["items"].as_array().unwrap();
    assert!(choices.iter().all(|row| row["published"] == true));
    assert!(!choices.iter().any(|row| row["name"] == draft_name));
    let visible = choices.iter().find(|row| row["name"] == published_name).unwrap();
    assert_eq!(visible["revision"], 2, "the current publication is launchable");
    let expected: i64 = sqlx::query_scalar("select count(*) from template where published")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(catalog["total"], expected);
    assert_eq!(
        common::request(
            &router,
            "GET",
            &format!("/api/templates/{published_name}"),
            Some(&cookie),
            None
        )
        .await
        .0,
        StatusCode::FORBIDDEN,
        "launch catalog access is not draft/body editing authority"
    );
    let (status, response) = common::request(
        &router,
        "PUT",
        &format!("/api/templates/{published_name}"),
        Some(&admin),
        Some(json!({"body":body,"expected_revision":2})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let (status, catalog) = common::request(
        &router,
        "GET",
        "/api/templates?published_only=false&limit=100",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{catalog}");
    assert!(
        !catalog["items"].as_array().unwrap().iter().any(|row| row["name"] == published_name),
        "replacing current content must hide the process, not keep an old publication launchable"
    );
}

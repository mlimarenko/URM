//! Integration coverage for custom role administration:
//! `POST /api/settings/roles`, `PUT/DELETE /api/settings/roles/{name}`.
//! Built-in roles stay fixed; custom roles can only narrow the caller's
//! permissions and cannot be deleted while a group still maps to them.

use axum::http::StatusCode;
use serde_json::json;

mod common;

fn role_name(prefix: &str) -> String {
    format!("test-{prefix}-{}", common::unique_suffix())
}

async fn permissions(pool: &sqlx::PgPool, name: &str) -> Vec<String> {
    sqlx::query_scalar(
        "select permission.name from role_permission \
         join permission on permission.id = role_permission.permission_id \
         join role on role.id = role_permission.role_id \
         where role.name = $1 order by permission.name",
    )
    .bind(name)
    .fetch_all(pool)
    .await
    .expect("role permissions are readable")
}

async fn cleanup_role(pool: &sqlx::PgPool, name: &str) {
    sqlx::query(
        "delete from group_role_mapping where role_id = (select id from role where name = $1)",
    )
    .bind(name)
    .execute(pool)
    .await
    .expect("test mappings are removable");
    sqlx::query("delete from role where name = $1")
        .bind(name)
        .execute(pool)
        .await
        .expect("test role is removable");
}

#[tokio::test]
async fn creates_updates_and_deletes_a_custom_role() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let name = role_name("crud");

    let (status, created) = common::request(
        &router,
        "POST",
        "/api/settings/roles",
        Some(&cookie),
        Some(json!({
            "name": name,
            "permissions": ["people.read", "runs.read", "people.read"],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["name"], name);
    assert_eq!(created["builtin"], json!(false));
    assert_eq!(created["permissions"], json!(["people.read", "runs.read"]));
    assert_eq!(
        permissions(&pool, &name).await,
        vec!["people.read".to_owned(), "runs.read".to_owned()]
    );
    assert!(common::audit_event_exists(&pool, "settings.role.create", &name).await);

    let (status, updated) = common::request(
        &router,
        "PUT",
        &format!("/api/settings/roles/{name}"),
        Some(&cookie),
        Some(json!({ "permissions": ["people.read", "people.approve"] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["permissions"], json!(["people.approve", "people.read"]));
    assert_eq!(
        permissions(&pool, &name).await,
        vec!["people.approve".to_owned(), "people.read".to_owned()]
    );
    assert!(common::audit_event_exists(&pool, "settings.role.update", &name).await);

    let (status, body) = common::request(
        &router,
        "DELETE",
        &format!("/api/settings/roles/{name}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(!common::role_exists(&pool, &name).await);
    assert!(common::audit_event_exists(&pool, "settings.role.delete", &name).await);
}

#[tokio::test]
async fn refuses_builtin_changes_invalid_names_and_unknown_permissions() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let duplicate = role_name("duplicate");
    cleanup_role(&pool, &duplicate).await;

    for (name, expected) in [
        ("urm-admin", StatusCode::CONFLICT),
        ("Bad Name", StatusCode::BAD_REQUEST),
        ("-leading", StatusCode::BAD_REQUEST),
        ("trailing-", StatusCode::BAD_REQUEST),
    ] {
        let (status, body) = common::request(
            &router,
            "POST",
            "/api/settings/roles",
            Some(&cookie),
            Some(json!({ "name": name, "permissions": ["people.read"] })),
        )
        .await;
        assert_eq!(status, expected, "{name}: {body}");
    }

    let (status, body) = common::request(
        &router,
        "POST",
        "/api/settings/roles",
        Some(&cookie),
        Some(json!({ "name": duplicate, "permissions": ["unknown.scope"] })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) = common::request(
        &router,
        "POST",
        "/api/settings/roles",
        Some(&cookie),
        Some(json!({ "name": duplicate, "permissions": ["people.read"] })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, body) = common::request(
        &router,
        "POST",
        "/api/settings/roles",
        Some(&cookie),
        Some(json!({ "name": duplicate, "permissions": ["runs.read"] })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    let (status, body) = common::request(
        &router,
        "PUT",
        "/api/settings/roles/urm-admin",
        Some(&cookie),
        Some(json!({ "permissions": ["people.read"] })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) =
        common::request(&router, "DELETE", "/api/settings/roles/urm-admin", Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = common::request(
        &router,
        "PUT",
        &format!("/api/settings/roles/{}", role_name("missing")),
        Some(&cookie),
        Some(json!({ "permissions": ["people.read"] })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    cleanup_role(&pool, &duplicate).await;
}

#[tokio::test]
async fn refuses_to_delete_a_role_used_by_a_group() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let name = role_name("mapped");
    let group = role_name("group");

    let (status, body) = common::request(
        &router,
        "POST",
        "/api/settings/roles",
        Some(&cookie),
        Some(json!({ "name": name, "permissions": ["people.read"] })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    sqlx::query("insert into group_role_mapping (group_name, role_id) select $1, id from role where name = $2")
        .bind(&group)
        .bind(&name)
        .execute(&pool)
        .await
        .expect("the test mapping is inserted");

    let (status, body) = common::request(
        &router,
        "DELETE",
        &format!("/api/settings/roles/{name}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    sqlx::query("delete from group_role_mapping where group_name = $1")
        .bind(&group)
        .execute(&pool)
        .await
        .expect("the test mapping is removable");
    let (status, body) = common::request(
        &router,
        "DELETE",
        &format!("/api/settings/roles/{name}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
}

#[tokio::test]
async fn refuses_to_delete_a_role_referenced_by_a_template() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let name = role_name("templated");
    let template_name = role_name("template");

    let (status, body) = common::request(
        &router,
        "POST",
        "/api/settings/roles",
        Some(&cookie),
        Some(json!({ "name": name, "permissions": ["people.read"] })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    sqlx::query(
        "insert into template (name, body) values ($1, \
         jsonb_build_object('nodes', jsonb_build_array( \
           jsonb_build_object('id', 'approve', 'type', 'approval', \
                              'assignees', ('role:' || $2)))))",
    )
    .bind(&template_name)
    .bind(&name)
    .execute(&pool)
    .await
    .expect("the test template is inserted");

    let (status, body) = common::request(
        &router,
        "DELETE",
        &format!("/api/settings/roles/{name}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    sqlx::query("delete from template where name = $1")
        .bind(&template_name)
        .execute(&pool)
        .await
        .expect("the test template is removable");
    cleanup_role(&pool, &name).await;
}

async fn insert_template_request(
    pool: &sqlx::PgPool,
    template_name: &str,
    role: &str,
    principal_id: sqlx::types::Uuid,
    status: &str,
) {
    sqlx::query(
        "insert into template_run_request \
         (template_id, template_name, template_revision, requested_by_principal_id, \
          body, execution_manifest, status) \
         select template.id, $2, 1, $3, $4, $5, $6 from template where template.name = $1",
    )
    .bind(template_name)
    .bind(template_name)
    .bind(principal_id)
    .bind(json!({"nodes": [{"id": "approve", "type": "approval", "assignees": format!("role:{role}")}]}))
    .bind(json!({
        "state": "pinned",
        "actions": [],
        "launch_form": {},
        "late_forms": {},
        "launch_form_origin": {},
        "late_form_origins": {},
        "subflows": {},
    }))
    .bind(status)
    .execute(pool)
    .await
    .expect("the template run request is inserted");
}

#[tokio::test]
async fn only_waiting_requests_block_role_deletion() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let name = role_name("requested");
    let template_name = role_name("request-template");

    let (status, body) = common::request(
        &router,
        "POST",
        "/api/settings/roles",
        Some(&cookie),
        Some(json!({ "name": name, "permissions": ["people.read"] })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    sqlx::query("insert into template (name, body) values ($1, '{\"nodes\":[]}'::jsonb)")
        .bind(&template_name)
        .execute(&pool)
        .await
        .expect("the request template is inserted");

    insert_template_request(&pool, &template_name, &name, principal_id, "succeeded").await;
    let (status, body) = common::request(
        &router,
        "DELETE",
        &format!("/api/settings/roles/{name}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    sqlx::query("delete from template_run_request where template_name = $1")
        .bind(&template_name)
        .execute(&pool)
        .await
        .expect("the finished request is removable");
    sqlx::query("delete from template where name = $1")
        .bind(&template_name)
        .execute(&pool)
        .await
        .expect("the request template is removable");

    let (status, body) = common::request(
        &router,
        "POST",
        "/api/settings/roles",
        Some(&cookie),
        Some(json!({ "name": name, "permissions": ["people.read"] })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    sqlx::query("insert into template (name, body) values ($1, '{\"nodes\":[]}'::jsonb)")
        .bind(&template_name)
        .execute(&pool)
        .await
        .expect("the request template is inserted again");
    insert_template_request(&pool, &template_name, &name, principal_id, "started").await;

    let (status, body) = common::request(
        &router,
        "DELETE",
        &format!("/api/settings/roles/{name}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    sqlx::query("update template_run_request set status = 'canceled' where template_name = $1")
        .bind(&template_name)
        .execute(&pool)
        .await
        .expect("the request is closed");
    let (status, body) = common::request(
        &router,
        "DELETE",
        &format!("/api/settings/roles/{name}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    sqlx::query("delete from template_run_request where template_name = $1")
        .bind(&template_name)
        .execute(&pool)
        .await
        .expect("the request is removable");
    sqlx::query("delete from template where name = $1")
        .bind(&template_name)
        .execute(&pool)
        .await
        .expect("the request template is removable");
}

#[tokio::test]
async fn a_limited_settings_manager_cannot_create_a_wider_role() {
    let (router, pool) = common::router_and_pool().await;
    let limited = role_name("limited");
    cleanup_role(&pool, &limited).await;
    sqlx::query("insert into role (name) values ($1)")
        .bind(&limited)
        .execute(&pool)
        .await
        .expect("the limited test role is inserted");
    sqlx::query(
        "insert into role_permission (role_id, permission_id) \
         select role.id, permission.id from role, permission \
         where role.name = $1 and permission.name = 'settings.manage'",
    )
    .bind(&limited)
    .execute(&pool)
    .await
    .expect("the limited test role gets settings.manage");
    let (cookie, principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, &limited).await;
    let created = role_name("escalation");

    let (status, body) = common::request(
        &router,
        "POST",
        "/api/settings/roles",
        Some(&cookie),
        Some(json!({ "name": created, "permissions": ["secrets.manage"] })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(!common::role_exists(&pool, &created).await);

    let (status, body) = common::request(
        &router,
        "POST",
        "/api/settings/roles",
        Some(&cookie),
        Some(json!({ "name": created, "permissions": ["settings.manage"] })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    sqlx::query("delete from group_role_mapping where group_name = $1")
        .bind(format!("test-live-{principal_id}"))
        .execute(&pool)
        .await
        .expect("the session mapping is removable");
    cleanup_role(&pool, &created).await;
    cleanup_role(&pool, &limited).await;
}

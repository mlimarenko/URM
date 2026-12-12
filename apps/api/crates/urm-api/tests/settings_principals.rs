//! `GET /api/settings/principals` — the settings-owned principal picker read.
//!
//! The grant administration surface needs only `settings.manage`; it must not
//! inherit `templates.publish` from the built-in admin role. The shared query
//! shape (`search`, `ids`, bounded `limit`) and the two-field projection are
//! covered here without touching the notification entrypoint's authority.

use axum::http::StatusCode;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

mod common;

async fn role_with_permission(pool: &PgPool, permission: &str) -> String {
    let role = format!("settings-principal-fixture-{}", common::unique_suffix());
    sqlx::query("insert into role (name) values ($1)")
        .bind(&role)
        .execute(pool)
        .await
        .expect("role insert succeeds");
    sqlx::query(
        "insert into role_permission (role_id, permission_id) \
         select r.id, p.id from role r join permission p on p.name = $2 where r.name = $1",
    )
    .bind(&role)
    .bind(permission)
    .execute(pool)
    .await
    .expect("role permission insert succeeds");
    role
}

async fn insert_principal(pool: &PgPool, display_name: &str) -> Uuid {
    sqlx::query_scalar("insert into principal (subject, display_name) values ($1, $2) returning id")
        .bind(format!("{display_name}-subject-{}", common::unique_suffix()))
        .bind(display_name)
        .fetch_one(pool)
        .await
        .expect("principal insert succeeds")
}

fn option_keys(item: &Value) -> Vec<String> {
    let mut keys =
        item.as_object().expect("each item is an object").keys().cloned().collect::<Vec<_>>();
    keys.sort();
    keys
}

#[tokio::test]
async fn settings_manage_alone_searches_and_hydrates_only_id_and_display_name() {
    let (router, pool) = common::router_and_pool().await;
    let role = role_with_permission(&pool, "settings.manage").await;
    let cookie = common::authenticated_cookie(&router, &pool, &role).await;

    let marker = format!("Grant-Principal-{}", common::unique_suffix());
    let principal = insert_principal(&pool, &marker).await;

    let body =
        common::get_ok(&router, &format!("/api/settings/principals?search={marker}"), &cookie)
            .await;
    assert_eq!(body["total"], 1, "{body}");
    let item = &body["items"][0];
    assert_eq!(item["id"], principal.to_string(), "{body}");
    assert_eq!(item["display_name"], marker, "{body}");
    assert_eq!(option_keys(item), vec!["display_name", "id"], "no subject or extra field: {body}");

    let ghost = Uuid::new_v4();
    let body = common::get_ok(
        &router,
        &format!("/api/settings/principals?ids={principal},{ghost}"),
        &cookie,
    )
    .await;
    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(body["items"].as_array().map(Vec::len), Some(1), "{body}");
    assert_eq!(body["items"][0]["id"], principal.to_string(), "{body}");

    let body = common::get_ok(
        &router,
        &format!("/api/settings/principals?search=missing-{}", common::unique_suffix()),
        &cookie,
    )
    .await;
    assert_eq!(body["total"], 0, "{body}");
    assert_eq!(body["items"], Value::Array(Vec::new()), "{body}");

    // The settings guard is independent: it neither borrows nor grants the
    // notification rule editor's `templates.publish`.
    common::assert_forbidden(&router, &cookie, "GET", "/api/notifications/recipients").await;
}

#[tokio::test]
async fn settings_principals_require_settings_manage_and_leak_no_list() {
    let (router, pool) = common::router_and_pool().await;
    let publish_role = role_with_permission(&pool, "templates.publish").await;
    let cookie = common::authenticated_cookie(&router, &pool, &publish_role).await;

    let marker = format!("Hidden-Principal-{}", common::unique_suffix());
    insert_principal(&pool, &marker).await;

    let (status, body) = common::request_text(
        &router,
        "GET",
        &format!("/api/settings/principals?search={marker}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(!body.contains(&marker), "a forbidden actor receives no principal list: {body}");
    assert!(!body.contains("display_name"), "a forbidden actor receives no option shape: {body}");
}

//! Integration coverage for `GET /api/settings/roles`: the role
//! catalogue the settings UI reads to populate its group→role mapping form,
//! instead of hardcoding role names client-side. Guarded by the same
//! `rbac::Guard<SettingsManage>` as `/api/settings/group-role-mappings`
//! (`settings.rs`).

use axum::http::StatusCode;

mod common;

fn roles_and_permissions_are_sorted(roles: &[serde_json::Value]) -> bool {
    roles.windows(2).all(|pair| pair[0]["name"].as_str() < pair[1]["name"].as_str())
        && roles.iter().all(|role| {
            role["permissions"].as_array().is_some_and(|permissions| {
                permissions.windows(2).all(|pair| pair[0].as_str() < pair[1].as_str())
            })
        })
}

#[tokio::test]
async fn get_without_a_session_is_unauthorized() {
    let (router, _pool) = common::router_and_pool().await;

    let (status, _body) = common::request(&router, "GET", "/api/settings/roles", None, None).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn get_with_a_session_lacking_the_permission_is_forbidden() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;

    let (status, _body) =
        common::request(&router, "GET", "/api/settings/roles", Some(&cookie), None).await;

    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// `migrations/0001_init.sql` seeds exactly `urm-admin`, `urm-readonly`, `urm-operator`
/// and their explicit permission edges. This pins the complete built-in shape,
/// including absence of reconciliation and implicit payload-cleanup grants.
/// Other integration tests may add custom roles to a reused database; the
/// endpoint must still return those roles in order (URM-137).
#[tokio::test]
async fn get_with_settings_manage_returns_the_seeded_roles_with_their_permissions() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    // The catalog deliberately includes user-defined roles, not just the
    // migration's built-ins. Seed one here so this remains true on a fresh DB
    // as well as after another test left custom roles behind (URM-137).
    let custom_name = format!("test-settings-role-{}", common::unique_suffix());
    sqlx::query("insert into role (name) values ($1)")
        .bind(&custom_name)
        .execute(&pool)
        .await
        .expect("custom role insert succeeds");
    sqlx::query(
        "insert into role_permission (role_id, permission_id) \
         select r.id, p.id from role r join permission p on p.name = 'schedules.manage' \
         where r.name = $1",
    )
    .bind(&custom_name)
    .execute(&pool)
    .await
    .expect("custom role permission insert succeeds");

    let (status, body) =
        common::request(&router, "GET", "/api/settings/roles", Some(&cookie), None).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    let expected_builtin_roles = serde_json::json!([
        {
            "name": "urm-admin",
            "builtin": true,
            "permissions": [
                "access.manage",
                "access.read",
                "audit.read",
                "mail.read",
                "notifications.read",
                "people.approve",
                "people.create",
                "people.manage",
                "people.read",
                "runs.cancel",
                "runs.decide",
                "runs.read",
                "runs.start",
                "runs.tools.cleanup",
                "schedules.manage",
                "secrets.manage",
                "settings.manage",
                "sources.manage",
                "templates.publish",
            ],
        },
        {
            "name": "urm-operator",
            "builtin": true,
            "permissions": [
                "access.read",
                "mail.read",
                "notifications.read",
                "people.read",
                "runs.cancel",
                "runs.decide",
                "runs.read",
                "sources.manage",
            ],
        },
        {
            "name": "urm-readonly",
            "builtin": true,
            "permissions": [
                "access.read",
                "audit.read",
                "notifications.read",
                "people.read",
                "runs.read",
            ],
        },
    ]);
    let roles = body.as_array().expect("the role catalogue is an array");
    assert!(
        roles_and_permissions_are_sorted(roles),
        "all roles and permissions, including custom ones, must be ordered: {body}"
    );
    let actual_builtin_roles = roles
        .iter()
        .filter(|role| {
            matches!(role["name"].as_str(), Some("urm-admin" | "urm-readonly" | "urm-operator"))
        })
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(
        serde_json::Value::Array(actual_builtin_roles),
        expected_builtin_roles,
        "the migration's built-in roles and permissions must keep their shape"
    );
    assert!(
        roles.iter().any(|role| {
            role["name"] == custom_name
                && role["builtin"] == serde_json::Value::Bool(false)
                && role["permissions"] == serde_json::json!(["schedules.manage"])
        }),
        "the catalog must include this test's custom role with its permissions"
    );
    sqlx::query("delete from role where name = $1")
        .bind(&custom_name)
        .execute(&pool)
        .await
        .expect("remove only this test's custom role");
}

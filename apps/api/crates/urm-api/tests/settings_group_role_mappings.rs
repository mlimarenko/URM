//! Integration tests for `GET`/`PUT /api/settings/group-role-mappings`
//! — the `rbac::Guard<SettingsManage>`-guarded settings CRUD.
//!
//! `callback` needs a live OIDC provider (see `tests/auth_flow.rs`'s own
//! header comment), so there is no HTTP path here to reach an authenticated
//! session. Instead: hit `/api/auth/login` for a legitimately signed session
//! cookie, locate that exact row by its (locally known) CSRF secret — same
//! technique as `tests/auth_flow.rs::session_rows_with_csrf` — then
//! overwrite that row's `data` column directly with a fabricated
//! authenticated identity. The cookie's signature never changes, only the
//! payload the id points at, which is the same effect `callback` has after
//! `session.cycle_id()` without needing a reachable issuer.
//!
//! `audit_event` has a trigger (`migrations/0001_init.sql`) that
//! rejects any `update`/`delete`, so nothing here can clean up an audit row
//! between runs. Every audit assertion is scoped to a `target` string a
//! random group name makes unique to this run, never to a `count(*)`.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::PgPool;

mod common;
static MAPPINGS_SUITE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn mapping_change_revokes_existing_session_without_relogin() {
    let _suite = MAPPINGS_SUITE.lock().await;
    let (router, pool) = common::router_and_pool().await;
    let (cookie, principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let group = format!("test-live-{principal_id}");
    sqlx::query("insert into group_role_mapping(group_name,role_id) select $1,id from role where name = 'urm-admin' on conflict(group_name) do nothing")
        .bind(&group).execute(&pool).await.expect("unique mapping");
    assert_eq!(
        common::request(&router, "GET", "/api/settings/group-role-mappings", Some(&cookie), None)
            .await
            .0,
        StatusCode::OK
    );
    sqlx::query("update group_role_mapping set role_id=(select id from role where name = 'urm-readonly') where group_name=$1")
        .bind(&group).execute(&pool).await.expect("mapping revoked");
    assert_eq!(
        common::request(&router, "GET", "/api/settings/group-role-mappings", Some(&cookie), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
}

/// Reads the current mapping collection so a test can PUT it back plus its
/// own delta, instead of a hardcoded small payload that would otherwise
/// silently delete every group a concurrently-running test (or a long-lived
/// local dev database) already has a row for.
async fn get_current_mappings(router: &Router, cookie: &str) -> Vec<Value> {
    let (status, body) =
        common::request(router, "GET", "/api/settings/group-role-mappings", Some(cookie), None)
            .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body.as_array().expect("the body is a JSON array").clone()
}

/// Ensures `mappings` grants `settings.manage` to at least one group, adding
/// a dedicated, uniquely-named admin mapping when none of the entries
/// already do. Without this, a test's read-modify-write PUT could trip the
/// lockout guard purely because of what `group_role_mapping` happened to
/// hold when the test started (empty on a fresh CI database; anything left
/// over by prior manual runs on a long-lived local one) — a concern
/// orthogonal to what each test actually means to exercise.
fn ensure_settings_manage_survives(mappings: &mut Vec<Value>) {
    let already_granted = mappings.iter().any(|mapping| mapping["role"] == "urm-admin");
    if !already_granted {
        mappings.push(json!({
            "group_name": format!("test-admin-safety-{}", common::unique_suffix()),
            "role": "urm-admin",
        }));
    }
}

/// A PUT the suite expects to be rejected without writing: the mapping's group
/// and role, the status the API must answer, and the assertion message.
/// Grouping them keeps [`assert_put_rejected_and_unwritten`] below clippy's
/// argument threshold.
struct RejectedPut<'a> {
    group: &'a str,
    role: &'a str,
    expected_status: StatusCode,
    message: &'a str,
}

/// PUTs a single `{group_name, role}` mapping and asserts both that the
/// response carries `expected_status` and that `group_role_mapping` was left
/// untouched — the shared shape of every "this PUT must be rejected and
/// write nothing" test below.
async fn assert_put_rejected_and_unwritten(
    router: &Router,
    pool: &PgPool,
    cookie: &str,
    rejected: RejectedPut<'_>,
) {
    let (status, _body) = common::request(
        router,
        "PUT",
        "/api/settings/group-role-mappings",
        Some(cookie),
        Some(json!([{ "group_name": rejected.group, "role": rejected.role }])),
    )
    .await;

    assert_eq!(status, rejected.expected_status);
    let row_exists: bool =
        sqlx::query_scalar("select exists(select 1 from group_role_mapping where group_name = $1)")
            .bind(rejected.group)
            .fetch_one(pool)
            .await
            .expect("group_role_mapping is readable");
    assert!(!row_exists, "{}", rejected.message);
}

#[tokio::test]
async fn get_without_a_session_is_unauthorized() {
    let _suite = MAPPINGS_SUITE.lock().await;
    let (router, _pool) = common::router_and_pool().await;

    let (status, _body) =
        common::request(&router, "GET", "/api/settings/group-role-mappings", None, None).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn get_with_a_session_lacking_the_permission_is_forbidden() {
    let _suite = MAPPINGS_SUITE.lock().await;
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;

    let (status, _body) =
        common::request(&router, "GET", "/api/settings/group-role-mappings", Some(&cookie), None)
            .await;

    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn get_with_settings_manage_returns_the_current_mapping() {
    let _suite = MAPPINGS_SUITE.lock().await;
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;

    let (status, body) =
        common::request(&router, "GET", "/api/settings/group-role-mappings", Some(&cookie), None)
            .await;

    assert_eq!(status, StatusCode::OK);
    assert!(body.is_array(), "{body}");
}

#[tokio::test]
async fn put_without_the_permission_is_forbidden_and_makes_no_change() {
    let _suite = MAPPINGS_SUITE.lock().await;
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-operator").await;
    let group = format!("test-mapping-group-{}", common::unique_suffix());

    assert_put_rejected_and_unwritten(
        &router,
        &pool,
        &cookie,
        RejectedPut {
            group: &group,
            role: "urm-operator",
            expected_status: StatusCode::FORBIDDEN,
            message: "a forbidden PUT must not write group_role_mapping",
        },
    )
    .await;
}

#[tokio::test]
async fn put_adds_a_mapping_and_records_an_audit_event() {
    let _suite = MAPPINGS_SUITE.lock().await;
    let (router, pool) = common::router_and_pool().await;
    let (cookie, principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let group = format!("test-mapping-group-{}", common::unique_suffix());

    let mut desired = get_current_mappings(&router, &cookie).await;
    ensure_settings_manage_survives(&mut desired);
    desired.push(json!({ "group_name": group, "role": "urm-operator" }));
    let (status, body) = common::request(
        &router,
        "PUT",
        "/api/settings/group-role-mappings",
        Some(&cookie),
        Some(json!(desired)),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    let row: (String,) =
        sqlx::query_as("select role.name from group_role_mapping join role on role.id = group_role_mapping.role_id where group_role_mapping.group_name = $1")
            .bind(&group)
            .fetch_one(&pool)
            .await
            .expect("the new mapping row exists");
    assert_eq!(row.0, "urm-operator");

    let target = format!("{group}=urm-operator");
    assert!(
        common::audit_event_exists(&pool, "settings.group_role_mapping.set", &target).await,
        "PUT must record an audit_event for the added mapping"
    );

    let _ = sqlx::query("delete from group_role_mapping where group_name = $1")
        .bind(&group)
        .execute(&pool)
        .await;
    let _ = principal_id;
}

#[tokio::test]
async fn put_removing_a_group_records_a_remove_audit_event() {
    let _suite = MAPPINGS_SUITE.lock().await;
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let group = format!("test-mapping-group-{}", common::unique_suffix());

    sqlx::query(
        "insert into group_role_mapping (group_name, role_id) select $1, id from role where name = 'urm-operator'",
    )
    .bind(&group)
    .execute(&pool)
    .await
    .expect("the seed mapping is inserted");

    let mut desired: Vec<Value> = get_current_mappings(&router, &cookie)
        .await
        .into_iter()
        .filter(|mapping| mapping["group_name"] != group)
        .collect();
    ensure_settings_manage_survives(&mut desired);
    let (status, body) = common::request(
        &router,
        "PUT",
        "/api/settings/group-role-mappings",
        Some(&cookie),
        Some(json!(desired)),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    let row_exists: bool =
        sqlx::query_scalar("select exists(select 1 from group_role_mapping where group_name = $1)")
            .bind(&group)
            .fetch_one(&pool)
            .await
            .expect("group_role_mapping is readable");
    assert!(!row_exists, "the omitted group must be removed");
    assert!(
        common::audit_event_exists(&pool, "settings.group_role_mapping.remove", &group).await,
        "PUT must record an audit_event for the removed mapping"
    );
}

#[tokio::test]
async fn put_rejects_an_unknown_role_name_and_writes_nothing() {
    let _suite = MAPPINGS_SUITE.lock().await;
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let group = format!("test-mapping-group-{}", common::unique_suffix());

    assert_put_rejected_and_unwritten(
        &router,
        &pool,
        &cookie,
        RejectedPut {
            group: &group,
            role: "not-a-real-role",
            expected_status: StatusCode::BAD_REQUEST,
            message: "an invalid PUT must not write group_role_mapping",
        },
    )
    .await;
}

#[tokio::test]
async fn put_rejects_duplicate_group_names_in_the_payload() {
    let _suite = MAPPINGS_SUITE.lock().await;
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let group = format!("test-mapping-group-{}", common::unique_suffix());

    let (status, _body) = common::request(
        &router,
        "PUT",
        "/api/settings/group-role-mappings",
        Some(&cookie),
        Some(json!([
            { "group_name": group, "role": "urm-operator" },
            { "group_name": group, "role": "urm-admin" },
        ])),
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn put_rejects_case_folded_duplicate_group_names() {
    let _suite = MAPPINGS_SUITE.lock().await;
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let (status, body) = common::request(
        &router,
        "PUT",
        "/api/settings/group-role-mappings",
        Some(&cookie),
        Some(json!([
            {"group_name": format!("test-Group-{suffix}"), "role":"urm-admin"},
            {"group_name": format!("test-group-{suffix}"), "role":"urm-admin"},
        ])),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn put_rejects_overlong_group_name_before_write() {
    let _suite = MAPPINGS_SUITE.lock().await;
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let (status, body) = common::request(
        &router,
        "PUT",
        "/api/settings/group-role-mappings",
        Some(&cookie),
        Some(json!([{"group_name": "X".repeat(256), "role": "urm-admin"}])),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn put_rejects_a_group_name_containing_the_audit_delimiter() {
    let _suite = MAPPINGS_SUITE.lock().await;
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let group = format!("test-mapping-group-{}=admin", common::unique_suffix());

    assert_put_rejected_and_unwritten(
        &router,
        &pool,
        &cookie,
        RejectedPut {
            group: &group,
            role: "urm-operator",
            expected_status: StatusCode::BAD_REQUEST,
            message: "a `=`-bearing group_name must not be written",
        },
    )
    .await;
}

#[tokio::test]
async fn put_refuses_a_change_that_would_lock_out_settings_manage() {
    let _suite = MAPPINGS_SUITE.lock().await;
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;

    let (status, body) = common::request(
        &router,
        "PUT",
        "/api/settings/group-role-mappings",
        Some(&cookie),
        Some(json!([{ "group_name": "test-lockout-probe", "role": "urm-readonly" }])),
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let row_exists: bool = sqlx::query_scalar(
        "select exists(select 1 from group_role_mapping where group_name = 'test-lockout-probe')",
    )
    .fetch_one(&pool)
    .await
    .expect("group_role_mapping is readable");
    assert!(!row_exists, "a lockout-causing PUT must roll back entirely, including its other rows");
}

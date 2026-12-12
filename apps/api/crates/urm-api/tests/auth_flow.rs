//! Integration tests for the `/api/auth/*` session mechanics that do
//! not require a live OIDC provider: `login` never talks to the issuer (PKCE,
//! CSRF and nonce are generated locally), so these run against
//! [`urm_api::auth::AuthState::stub`] plus a real, migrated Postgres.
//!
//! `callback` (token exchange, ID-token claim verification, role resolution
//! against a live `groups` claim) needs an actual issuer and is covered by
//! the end-to-end tests against a live identity provider instead.

use axum::{
    body::Body,
    http::{Request, StatusCode, header::LOCATION},
};
use sqlx::{PgPool, Row as _};
use tower::ServiceExt as _;

mod common;

#[tokio::test]
async fn live_custom_ambiguity_and_builtin_priority_apply_to_profile_and_any_of() {
    let (router, pool) = common::router_and_pool().await;
    let first = format!("test-role-first-{}", common::unique_suffix());
    let second = format!("test-role-second-{}", common::unique_suffix());
    for role in [&first, &second] {
        sqlx::query("insert into role(name) values($1)")
            .bind(role)
            .execute(&pool)
            .await
            .expect("custom role");
    }
    sqlx::query("insert into role_permission(role_id,permission_id) select r.id,p.id from role r join permission p on p.name='people.create' where r.name=$1")
        .bind(&first).execute(&pool).await.expect("any-of grant");
    let (cookie, id) = common::authenticated_cookie_and_principal(&router, &pool, &first).await;
    assert_eq!(
        common::request(&router, "GET", "/api/people/requests", Some(&cookie), None).await.0,
        StatusCode::OK
    );
    let extra = format!("test-exact-extra-{id}");
    sqlx::query(
        "insert into group_role_mapping(group_name,role_id) select $1,id from role where name=$2",
    )
    .bind(&extra)
    .bind(&second)
    .execute(&pool)
    .await
    .expect("second mapping");
    sqlx::query("update principal set oidc_groups=array[$2,$3] where id=$1")
        .bind(id)
        .bind(format!("test-live-{id}"))
        .bind(&extra)
        .execute(&pool)
        .await
        .expect("verified extra group fixture");
    let (status, profile) =
        common::request(&router, "GET", "/api/auth/me", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(profile["role"].is_null());
    assert_eq!(profile["permissions"], serde_json::json!([]));
    assert_eq!(
        common::request(&router, "GET", "/api/people/requests", Some(&cookie), None).await.0,
        StatusCode::FORBIDDEN
    );
    sqlx::query("update group_role_mapping set role_id=(select id from role where name = 'urm-admin') where group_name=$1")
        .bind(&extra).execute(&pool).await.expect("live built-in priority");
    assert_eq!(
        common::request(&router, "GET", "/api/auth/me", Some(&cookie), None).await.1["role"],
        "urm-admin"
    );
    assert_eq!(
        common::request(&router, "GET", "/api/people/requests", Some(&cookie), None).await.0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn unknown_basis_requires_reauthentication_but_verified_unmapped_has_nullable_profile() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    sqlx::query("delete from group_role_mapping where group_name=$1")
        .bind(format!("test-live-{id}"))
        .execute(&pool)
        .await
        .expect("unmap only this principal");
    let (status, profile) =
        common::request(&router, "GET", "/api/auth/me", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(profile["role"].is_null());
    assert_eq!(profile["permissions"], serde_json::json!([]));
    assert_eq!(
        common::request(&router, "GET", "/api/settings/group-role-mappings", Some(&cookie), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    sqlx::query("update principal set authorization_verified_at=null,oidc_groups=null,oidc_issued_at=null where id=$1")
        .bind(id).execute(&pool).await.expect("remove verified basis");
    assert_eq!(
        common::request(&router, "GET", "/api/auth/me", Some(&cookie), None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        common::request(&router, "GET", "/api/settings/group-role-mappings", Some(&cookie), None)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn custom_role_permissions_are_live_and_zero_permissions_preserve_the_role() {
    let (router, pool) = common::router_and_pool().await;
    let role = format!("test-snapshot-{}", common::unique_suffix());
    let role_id: uuid::Uuid = sqlx::query_scalar("insert into role(name) values($1) returning id")
        .bind(&role)
        .fetch_one(&pool)
        .await
        .expect("isolated custom role");
    sqlx::query("insert into role_permission(role_id,permission_id) select $1,id from permission where name='settings.manage'")
        .bind(role_id).execute(&pool).await.expect("permission");
    let (cookie, id) = common::authenticated_cookie_and_principal(&router, &pool, &role).await;
    // Capture a snapshot before editing the catalog. Its secondary checks must remain consistent.
    let auth = urm_api::auth::AuthState::stub();
    let snapshot = urm_api::auth::principal::resolve_principal_authorization(
        &pool,
        auth.authorization_context(),
        id,
    )
    .await
    .expect("resolver")
    .expect("basis");
    assert!(snapshot.holds("settings.manage"));
    assert_eq!(
        common::request(&router, "GET", "/api/settings/group-role-mappings", Some(&cookie), None)
            .await
            .0,
        StatusCode::OK
    );
    sqlx::query("delete from role_permission where role_id=$1")
        .bind(role_id)
        .execute(&pool)
        .await
        .expect("remove only custom permission");
    assert!(snapshot.holds("settings.manage"), "one snapshot cannot tear mid-request");
    let latest = urm_api::auth::principal::resolve_principal_authorization(
        &pool,
        auth.authorization_context(),
        id,
    )
    .await
    .expect("resolver")
    .expect("basis");
    assert_eq!(
        latest.evidence_revision, snapshot.evidence_revision,
        "RBAC edits are not evidence revisions"
    );
    assert_eq!(latest.role.as_deref(), Some(role.as_str()));
    assert_eq!(latest.permissions, [] as [std::string::String; 0]);
    let (status, profile) =
        common::request(&router, "GET", "/api/auth/me", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(profile["role"], role);
    assert_eq!(profile["permissions"], serde_json::json!([]));
    assert_eq!(
        common::request(&router, "GET", "/api/settings/group-role-mappings", Some(&cookie), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn profile_permissions_match_the_role_catalog_not_the_role_name() {
    let (router, pool) = common::router_and_pool().await;
    for (role, can_manage) in [("urm-operator", false), ("urm-admin", true)] {
        let (cookie, _) = common::authenticated_cookie_and_principal(&router, &pool, role).await;
        let (status, profile) =
            common::request(&router, "GET", "/api/auth/me", Some(&cookie), None).await;
        assert_eq!(status, StatusCode::OK, "{profile}");
        let permissions =
            profile["permissions"].as_array().expect("profile exposes effective permissions");
        assert!(permissions.contains(&serde_json::json!("access.read")));
        assert_eq!(permissions.contains(&serde_json::json!("access.manage")), can_manage);
    }
}

/// Counts `session` rows carrying a given `oidc_csrf` value — a stand-in for
/// "the exact row this response's login attempt created", collision-safe
/// against concurrently-running tests in this file because the CSRF secret
/// has 128+ bits of entropy.
async fn session_rows_with_csrf(pool: &PgPool, csrf: &str) -> i64 {
    sqlx::query("select count(*) as count from session where data ->> 'oidc_csrf' = $1")
        .bind(csrf)
        .fetch_one(pool)
        .await
        .expect("session rows are readable")
        .get("count")
}

#[tokio::test]
async fn login_redirects_to_the_configured_authorize_endpoint_and_starts_a_session() {
    let (router, pool) = common::router_and_pool().await;

    let response = router
        .oneshot(
            Request::builder()
                .uri("/api/auth/login")
                .body(Body::empty())
                .expect("the request is well formed"),
        )
        .await
        .expect("the router is infallible");

    assert!(response.status().is_redirection(), "{}", response.status());
    let location = response
        .headers()
        .get(LOCATION)
        .expect("a redirect carries a Location header")
        .to_str()
        .expect("Location is valid UTF-8");
    let authorize_url = url::Url::parse(location).expect("Location is a valid URL");
    assert_eq!(authorize_url.host_str(), Some("oidc.invalid"));
    assert_eq!(authorize_url.path(), "/authorize");

    let csrf = authorize_url
        .query_pairs()
        .find(|(key, _)| key == "state")
        .map(|(_, value)| value.into_owned())
        .expect("the authorize URL carries the CSRF token as `state`");

    assert_eq!(
        session_rows_with_csrf(&pool, &csrf).await,
        1,
        "login must persist exactly one session row carrying this CSRF token"
    );
}

#[tokio::test]
async fn logout_deletes_the_session_row_not_just_the_cookie() {
    let (router, pool) = common::router_and_pool().await;

    let login_response = common::start_login(&router).await;
    let (csrf, cookie) = common::csrf_and_cookie(&login_response);

    assert_eq!(
        session_rows_with_csrf(&pool, &csrf).await,
        1,
        "login must have persisted the pre-auth session row"
    );

    let (status, challenge) =
        common::request(&router, "GET", "/api/auth/csrf", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) =
        common::request(&router, "POST", "/api/auth/logout", Some(&cookie), Some(challenge)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    assert_eq!(
        session_rows_with_csrf(&pool, &csrf).await,
        0,
        "logout must delete the session row server-side, not just ask the client to forget it"
    );

    let me_response = router
        .oneshot(
            Request::builder()
                .uri("/api/auth/me")
                .header(axum::http::header::COOKIE, cookie)
                .body(Body::empty())
                .expect("the request is well formed"),
        )
        .await
        .expect("the router is infallible");
    assert_eq!(
        me_response.status(),
        StatusCode::UNAUTHORIZED,
        "the same cookie must be rejected once logout has revoked it server-side"
    );
}

/// The pre-fix unit test asserted "no Set-Cookie" on a bare
/// `AuthError::NoRoleMapped` response — trivially true with no session
/// layer, while the real flow has `login` persist an anonymous pre-auth
/// session (CSRF/nonce/PKCE) before the denied callback ever runs, and the
/// session layer issues its cookie. The real property to hold is: a denied
/// callback never turns that anonymous session into an authenticated one.
///
/// `callback`'s provider-error branch is the denial path reachable without
/// a live OIDC issuer (the `NoRoleMapped` branch needs a full token
/// exchange — live-provider e2e territory), and it runs before any
/// `principal`/role write, so the session row after it must still exist and
/// carry neither `principal_id` nor `role`.
#[tokio::test]
async fn after_a_denied_callback_the_session_has_no_principal_or_role() {
    let (router, pool) = common::router_and_pool().await;

    let login_response = common::start_login(&router).await;
    let (csrf, cookie) = common::csrf_and_cookie(&login_response);

    let denied_response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/auth/callback?error=access_denied&error_description=User%20canceled")
                .header(axum::http::header::COOKIE, cookie)
                .body(Body::empty())
                .expect("the request is well formed"),
        )
        .await
        .expect("the router is infallible");
    assert_eq!(
        denied_response.status(),
        StatusCode::BAD_REQUEST,
        "a provider decline is a 400 denial, not a redirect"
    );

    let row = sqlx::query(
        "select data ->> 'principal_id' as principal_id, data ->> 'role' as role \
         from session where data ->> 'oidc_csrf' = $1",
    )
    .bind(&csrf)
    .fetch_one(&pool)
    .await
    .expect("the anonymous session row created by login survives the denied callback");

    let principal_id: Option<String> = row.get("principal_id");
    let role: Option<String> = row.get("role");
    assert_eq!(
        principal_id, None,
        "a denied callback must not write a principal_id into the session"
    );
    assert_eq!(role, None, "a denied callback must not write a role into the session");
}

//! Real Postgres/session/RBAC proof for the operator-provisioned local method.
//! One ordered scenario owns the singleton; other integration binaries use OIDC.

use axum::{
    Router,
    body::Body,
    extract::ConnectInfo,
    http::{Request, StatusCode, header},
};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use sqlx::{PgPool, Row as _};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
};
use tower::ServiceExt as _;
use tower_sessions::cookie::Key;
use urm_api::auth::{AuthConfig, AuthState, LocalAdminConfig, provision_local_admin};

mod common;

const ROTATED_PASSWORD: &str = "synthetic-local-rotated-password";

struct Reply {
    status: StatusCode,
    cookie: Option<String>,
    json: Value,
}

async fn request(
    router: &Router,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    body: Option<Value>,
    peer: u8,
) -> Reply {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    if body.is_some() {
        request = request.header(header::CONTENT_TYPE, "application/json");
    }
    let mut request = request
        .body(body.map_or_else(Body::empty, |value| Body::from(value.to_string())))
        .expect("request");
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, peer)), 12000)));
    let response = router.clone().oneshot(request).await.expect("infallible router");
    let status = response.status();
    assert!(response.headers().get(header::CACHE_CONTROL).is_some_and(|value| value == "no-store"));
    let cookie = response.headers().get(header::SET_COOKIE).map(|value| {
        value.to_str().expect("cookie UTF8").split(';').next().expect("cookie pair").to_owned()
    });
    let bytes = response.into_body().collect().await.expect("body").to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Reply { status, cookie, json }
}

async fn challenge(router: &Router, cookie: Option<&str>, peer: u8) -> (String, String) {
    let reply = request(router, "GET", "/api/auth/csrf", cookie, None, peer).await;
    assert_eq!(reply.status, StatusCode::OK);
    let cookie = reply.cookie.or_else(|| cookie.map(str::to_owned)).expect("anonymous cookie");
    (cookie, reply.json["csrf_token"].as_str().expect("CSRF string").to_owned())
}

async fn login(router: &Router, username: &str, password: &str, peer: u8) -> String {
    let (cookie, token) = challenge(router, None, peer).await;
    let reply = request(
        router,
        "POST",
        "/api/auth/local/login",
        Some(&cookie),
        Some(json!({"username":username,"password":password,"csrf_token":token})),
        peer,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    let signed = reply.cookie.expect("authenticated cookie");
    assert!(signed != cookie, "successful login rotates the session ID");
    assert_eq!(
        request(router, "GET", "/api/auth/me", Some(&cookie), None, peer).await.status,
        StatusCode::UNAUTHORIZED
    );
    signed
}

async fn local_router(pool: &PgPool, config: &LocalAdminConfig, key: &Key) -> Router {
    let config =
        AuthConfig { oidc: None, local_admin: Some(config.clone()), session_key: key.clone() };
    let auth = AuthState::discover(&config).await.expect("local-only never discovers OIDC");
    urm_api::router(
        pool.clone(),
        "/data/tmp/urm151-unused-static",
        auth,
        key.clone(),
        true,
        Arc::new(common::test_keyring()),
    )
}

async fn profile(router: &Router, cookie: &str) -> Reply {
    request(router, "GET", "/api/auth/me", Some(cookie), None, 1).await
}

async fn durable_basis(pool: &PgPool, config: &LocalAdminConfig, id: uuid::Uuid) -> bool {
    let config =
        AuthConfig { oidc: None, local_admin: Some(config.clone()), session_key: Key::generate() };
    let auth = AuthState::discover(&config).await.expect("local context");
    urm_api::auth::principal::resolve_principal_authorization(
        pool,
        auth.authorization_context(),
        id,
    )
    .await
    .expect("durable resolver")
    .is_some()
}

#[tokio::test]
async fn local_admin_identity_session_csrf_rotation_and_limits() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrated test database");
    let username = format!("local-{}", uuid::Uuid::new_v4().simple());
    let password = "synthetic-local-password-with-space ";
    let config = LocalAdminConfig::new(username.clone(), password.into()).expect("operator config");
    let oidc_id: uuid::Uuid = sqlx::query_scalar(
        "insert into principal(subject,display_name) values($1,$1) returning id",
    )
    .bind(&username)
    .fetch_one(&pool)
    .await
    .expect("existing OIDC subject");
    provision_local_admin(&pool, Some(&config)).await.expect("bootstrap");
    let first =
        sqlx::query("select principal_id,password_hash,credential_version from local_admin")
            .fetch_one(&pool)
            .await
            .expect("singleton");
    let local_id: uuid::Uuid = first.get("principal_id");
    let first_hash: String = first.get("password_hash");
    let first_version: uuid::Uuid = first.get("credential_version");
    assert!(local_id != oidc_id, "provider and subject form distinct identities");
    assert!(first_hash.starts_with("$argon2id$v=19$"));
    assert!(!first_hash.contains(password));
    let key = Key::generate();
    let router = local_router(&pool, &config, &key).await;
    assert!(
        !durable_basis(&pool, &config, local_id).await,
        "provisioning is not verified authentication"
    );
    let methods = request(&router, "GET", "/api/auth/methods", None, None, 1).await;
    assert_eq!(methods.status, StatusCode::OK);
    assert_eq!(methods.json, json!({"oidc":false,"local":true}));
    assert_eq!(
        request(&router, "GET", "/api/auth/login", None, None, 1).await.status,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        request(&router, "GET", "/api/auth/callback?code=synthetic&state=synthetic", None, None, 1)
            .await
            .status,
        StatusCode::SERVICE_UNAVAILABLE
    );

    let (anonymous, token) = challenge(&router, None, 1).await;
    let credentials = json!({"username":username,"password":password,"csrf_token":token});
    assert_eq!(
        request(&router, "POST", "/api/auth/local/login", None, Some(credentials.clone()), 1)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    let invalid =
        json!({"username":username,"password":"synthetic-wrong-password","csrf_token":token});
    assert_eq!(
        request(&router, "POST", "/api/auth/local/login", Some(&anonymous), Some(invalid), 1)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(profile(&router, &anonymous).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        request(&router, "POST", "/api/auth/local/login", Some(&anonymous), Some(credentials), 1)
            .await
            .status,
        StatusCode::FORBIDDEN,
        "used challenge is rejected"
    );
    let cookie = login(&router, &username, password, 2).await;
    assert!(durable_basis(&pool, &config, local_id).await);
    let me = profile(&router, &cookie).await;
    assert_eq!(me.status, StatusCode::OK);
    assert_eq!(me.json["subject"], username);
    assert_eq!(me.json["role"], "urm-admin");
    assert!(
        me.json["permissions"].as_array().expect("permissions").contains(&json!("settings.manage"))
    );
    assert_eq!(
        request(&router, "GET", "/api/settings/roles", Some(&cookie), None, 2).await.status,
        StatusCode::OK
    );
    let login_events: i64 = sqlx::query_scalar(
        "select count(*) from audit_event where actor_principal_id=$1 and action='auth.login'",
    )
    .bind(local_id)
    .fetch_one(&pool)
    .await
    .expect("audit");
    assert_eq!(login_events, 1, "invalid logins never become successful audit events");

    verify_idempotent_restart(&pool, &config, &router, &cookie, &first_hash, first_version).await;
    verify_logout(&router, &cookie).await;
    assert!(durable_basis(&pool, &config, local_id).await, "logout retains durable verified basis");
    let (rotated_router, new_cookie) =
        verify_credential_rotation(&pool, &router, &key, &username, password, local_id).await;
    verify_rename_limits_and_disable(&pool, &rotated_router, &new_cookie, &key, local_id, oidc_id)
        .await;
    provision_local_admin(&pool, Some(&config)).await.expect("restore original configuration");
    assert!(
        !durable_basis(&pool, &config, local_id).await,
        "restoring configuration cannot resurrect old verified evidence"
    );
    provision_local_admin(&pool, None).await.expect("leave local method disabled");
}

async fn verify_idempotent_restart(
    pool: &PgPool,
    config: &LocalAdminConfig,
    router: &Router,
    cookie: &str,
    first_hash: &str,
    first_version: uuid::Uuid,
) {
    provision_local_admin(pool, Some(config)).await.expect("idempotent restart");
    let unchanged = sqlx::query("select password_hash,credential_version from local_admin")
        .fetch_one(pool)
        .await
        .expect("singleton");
    // Avoid printing password hashes in assertion diagnostics.
    let same_hash = unchanged.get::<String, _>("password_hash") == first_hash;
    assert!(same_hash);
    assert_eq!(unchanged.get::<uuid::Uuid, _>("credential_version"), first_version);
    assert_eq!(
        profile(router, cookie).await.status,
        StatusCode::OK,
        "idempotent startup preserves live sessions"
    );
}

async fn verify_logout(router: &Router, cookie: &str) {
    assert_eq!(
        request(
            router,
            "POST",
            "/api/auth/logout",
            Some(cookie),
            Some(json!({"csrf_token":"foreign"})),
            2
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(profile(router, cookie).await.status, StatusCode::OK);
    let (_, logout_token) = challenge(router, Some(cookie), 2).await;
    assert_eq!(
        request(
            router,
            "POST",
            "/api/auth/logout",
            Some(cookie),
            Some(json!({"csrf_token":logout_token})),
            2
        )
        .await
        .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(profile(router, cookie).await.status, StatusCode::UNAUTHORIZED);
}

async fn verify_credential_rotation(
    pool: &PgPool,
    router: &Router,
    key: &Key,
    username: &str,
    password: &str,
    local_id: uuid::Uuid,
) -> (Router, String) {
    let stale_cookie = login(router, username, password, 3).await;
    let stale_record =
        sqlx::query("select id,data,expiry_date from session where data->>'principal_id'=$1")
            .bind(local_id.to_string())
            .fetch_one(pool)
            .await
            .expect("local session");
    let new_password = ROTATED_PASSWORD;
    let rotated =
        LocalAdminConfig::new(username.into(), new_password.into()).expect("rotation config");
    provision_local_admin(pool, Some(&rotated)).await.expect("rotation");
    assert!(
        !durable_basis(pool, &rotated, local_id).await,
        "rotation invalidates durable evidence before another login"
    );
    assert_eq!(profile(router, &stale_cookie).await.status, StatusCode::UNAUTHORIZED);
    // Simulate an old in-flight session save that lands after bootstrap's deletion.
    sqlx::query("insert into session(id,data,expiry_date) values($1,$2,$3) on conflict(id) do update set data=excluded.data,expiry_date=excluded.expiry_date")
        .bind(stale_record.get::<String,_>("id")).bind(stale_record.get::<Value,_>("data")).bind(stale_record.get::<time::OffsetDateTime,_>("expiry_date"))
        .execute(pool).await.expect("late session persistence");
    assert_eq!(
        profile(router, &stale_cookie).await.status,
        StatusCode::UNAUTHORIZED,
        "credential version blocks resurrected sessions"
    );
    let rotated_router = local_router(pool, &rotated, key).await;
    let new_cookie =
        verify_rotated_password(&rotated_router, username, password, new_password).await;
    verify_browser_version_is_separate(pool, &rotated, local_id, &rotated_router, &stale_cookie)
        .await;
    (rotated_router, new_cookie)
}

async fn verify_browser_version_is_separate(
    pool: &PgPool,
    config: &LocalAdminConfig,
    id: uuid::Uuid,
    router: &Router,
    stale_cookie: &str,
) {
    assert!(durable_basis(pool, config, id).await);
    assert_eq!(
        profile(router, stale_cookie).await.status,
        StatusCode::UNAUTHORIZED,
        "another verified login cannot validate an old browser credential version"
    );
}

async fn verify_rotated_password(
    rotated_router: &Router,
    username: &str,
    password: &str,
    new_password: &str,
) -> String {
    let (cookie, token) = challenge(rotated_router, None, 4).await;
    assert_eq!(
        request(
            rotated_router,
            "POST",
            "/api/auth/local/login",
            Some(&cookie),
            Some(json!({"username":username,"password":password,"csrf_token":token})),
            4
        )
        .await
        .status,
        StatusCode::UNAUTHORIZED
    );
    let new_cookie = login(rotated_router, username, new_password, 5).await;
    assert_eq!(profile(rotated_router, &new_cookie).await.status, StatusCode::OK);
    new_cookie
}

async fn verify_rename_limits_and_disable(
    pool: &PgPool,
    rotated_router: &Router,
    new_cookie: &str,
    key: &Key,
    local_id: uuid::Uuid,
    oidc_id: uuid::Uuid,
) {
    let new_password = ROTATED_PASSWORD;
    let renamed_name = format!("other-{}", uuid::Uuid::new_v4().simple());
    let renamed =
        LocalAdminConfig::new(renamed_name.clone(), new_password.into()).expect("renamed admin");
    provision_local_admin(pool, Some(&renamed)).await.expect("rename");
    assert_eq!(profile(rotated_router, new_cookie).await.status, StatusCode::UNAUTHORIZED);
    let renamed_router = local_router(pool, &renamed, key).await;
    let renamed_cookie = login(&renamed_router, &renamed_name, new_password, 6).await;
    assert_eq!(profile(&renamed_router, &renamed_cookie).await.status, StatusCode::OK);
    let old_principals: i64 = sqlx::query_scalar("select count(*) from principal where id=any($1)")
        .bind(vec![local_id, oidc_id])
        .fetch_one(pool)
        .await
        .expect("historical identities");
    assert_eq!(old_principals, 2, "rename retains historical local and OIDC principals");

    let (cookie, token) =
        verify_local_rate_limit(&renamed_router, &renamed_name, new_password).await;
    verify_disabled_local_preserves_oidc(
        pool,
        &renamed_router,
        &renamed_name,
        &renamed_cookie,
        &cookie,
        &token,
    )
    .await;
}

async fn verify_local_rate_limit(
    renamed_router: &Router,
    renamed_name: &str,
    new_password: &str,
) -> (String, String) {
    // Exercise the burst without spending Argon2 time: token refill during slow
    // debug hashing must not make the limiter test depend on workstation speed.
    for _ in 0..5 {
        assert_eq!(request(renamed_router, "POST", "/api/auth/local/login", None, Some(json!({"username":"unknown-name","password":"synthetic-wrong-password","csrf_token":"invalid"})), 7).await.status, StatusCode::FORBIDDEN);
    }
    let (cookie, token) = challenge(renamed_router, None, 7).await;
    assert_eq!(
        request(
            renamed_router,
            "POST",
            "/api/auth/local/login",
            Some(&cookie),
            Some(json!({"username":renamed_name,"password":new_password,"csrf_token":token})),
            7
        )
        .await
        .status,
        StatusCode::TOO_MANY_REQUESTS
    );
    (cookie, token)
}

async fn verify_disabled_local_preserves_oidc(
    pool: &PgPool,
    renamed_router: &Router,
    renamed_name: &str,
    renamed_cookie: &str,
    cookie: &str,
    token: &str,
) {
    let oidc_router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let oidc_methods = request(&oidc_router, "GET", "/api/auth/methods", None, None, 8).await;
    assert_eq!(oidc_methods.json, json!({"oidc":true,"local":false}));
    assert_eq!(
        request(
            &oidc_router,
            "POST",
            "/api/auth/local/login",
            None,
            Some(
                json!({"username":renamed_name,"password":ROTATED_PASSWORD,"csrf_token":"unused"})
            ),
            8
        )
        .await
        .status,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let (oidc_cookie, _) =
        common::authenticated_cookie_and_principal(&oidc_router, pool, "urm-admin").await;
    provision_local_admin(pool, None).await.expect("disable local method");
    assert_eq!(profile(renamed_router, renamed_cookie).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        profile(&oidc_router, &oidc_cookie).await.status,
        StatusCode::OK,
        "local disable never revokes OIDC sessions"
    );
    assert_eq!(
        request(
            renamed_router,
            "POST",
            "/api/auth/local/login",
            Some(cookie),
            Some(json!({"username":renamed_name,"password":ROTATED_PASSWORD,"csrf_token":token})),
            9
        )
        .await
        .status,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let admin_count: i64 = sqlx::query_scalar("select count(*) from local_admin")
        .fetch_one(pool)
        .await
        .expect("disabled singleton");
    assert_eq!(admin_count, 0);
}

//! Verified callback proof against a private HTTP OIDC provider and real Postgres.
use axum::{
    Form, Json, Router,
    extract::State,
    http::{StatusCode, header::LOCATION},
    routing::{get, post},
};
use openidconnect::{
    IdToken,
    core::{CoreHmacKey, CoreJwsSigningAlgorithm},
};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};
use tokio::sync::Mutex;
use tower::ServiceExt as _;
use tower_sessions::cookie::Key;
use urm_api::auth::{AuthConfig, AuthState, OidcConfig, UrmIdTokenClaims};
mod common;

type Tokens = Arc<Mutex<HashMap<String, String>>>;

async fn exchange(
    State(tokens): State<Tokens>,
    Form(input): Form<HashMap<String, String>>,
) -> Json<Value> {
    let token = tokens.lock().await.remove(&input["code"]).expect("prepared code");
    Json(
        json!({"access_token":"synthetic-unused-access-token","token_type":"Bearer","id_token":token}),
    )
}

struct Provider {
    issuer: String,
    secret: String,
    tokens: Tokens,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Provider {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Provider {
    async fn start() -> Self {
        let listener =
            tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("private listener");
        let issuer = format!("http://{}", listener.local_addr().expect("bound address"));
        let metadata = json!({"issuer":issuer,"authorization_endpoint":format!("{issuer}/authorize"),"token_endpoint":format!("{issuer}/token"),"jwks_uri":format!("{issuer}/jwks"),"response_types_supported":["code"],"subject_types_supported":["public"],"id_token_signing_alg_values_supported":["HS256"]});
        let tokens = Tokens::default();
        let app = Router::new()
            .route(
                "/.well-known/openid-configuration",
                get(move || {
                    let metadata = metadata.clone();
                    async move { Json(metadata) }
                }),
            )
            .route("/jwks", get(|| async { Json(json!({"keys":[]})) }))
            .route("/token", post(exchange))
            .with_state(tokens.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("mock provider");
        });
        Self { issuer, secret: uuid::Uuid::new_v4().to_string(), tokens, task }
    }
    async fn router(&self, pool: &sqlx::PgPool) -> Router {
        let key = Key::generate();
        let config = AuthConfig {
            oidc: Some(OidcConfig {
                issuer: self.issuer.clone(),
                client_id: "test-client".into(),
                client_secret: Some(self.secret.clone()),
                redirect_uri: "http://api.invalid/api/auth/callback".into(),
                scopes: vec!["profile".into(), "email".into()],
                groups_claim: "groups".into(),
                display_name_claim: "preferred_username".into(),
            }),
            local_admin: None,
            session_key: key.clone(),
        };
        let auth = AuthState::discover(&config).await.expect("HTTP discovery + JWKS");
        urm_api::router(
            pool.clone(),
            "/data/tmp/urm120-unused-static",
            auth,
            key,
            true,
            Arc::new(common::test_keyring()),
        )
    }
    async fn callback(
        &self,
        router: &Router,
        subject: &str,
        groups: Vec<String>,
        epoch: i64,
        invalid: Option<&str>,
    ) -> (StatusCode, String) {
        let login = common::start_login(router).await;
        let (state, cookie) = common::csrf_and_cookie(&login);
        let url =
            url::Url::parse(login.headers()[LOCATION].to_str().expect("location")).expect("url");
        let nonce =
            url.query_pairs().find(|(key, _)| key == "nonce").expect("nonce").1.into_owned();
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let claims:UrmIdTokenClaims = serde_json::from_value(json!({
            "iss": if invalid==Some("issuer") {"http://foreign.invalid"}else{&self.issuer},
            "aud":if invalid==Some("audience") {"foreign-client"}else{"test-client"},
            "sub":subject,"preferred_username":"Verified display","groups":groups,"iat":epoch,"exp":now+3600,
            "nonce":if invalid==Some("nonce") {"foreign-nonce"}else{&nonce},
        })).expect("claims");
        let signing_key = CoreHmacKey::new(if invalid == Some("signature") {
            "invalid-signature-key"
        } else {
            &self.secret
        });
        let token: IdToken<
            urm_api::auth::UrmAdditionalClaims,
            openidconnect::core::CoreGenderClaim,
            openidconnect::core::CoreJweContentEncryptionAlgorithm,
            CoreJwsSigningAlgorithm,
        > = IdToken::new(claims, &signing_key, CoreJwsSigningAlgorithm::HmacSha256, None, None)
            .expect("signed token");
        let code = uuid::Uuid::new_v4().to_string();
        self.tokens.lock().await.insert(code.clone(), token.to_string());
        let response = router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri(format!("/api/auth/callback?code={code}&state={state}"))
                    .header(axum::http::header::COOKIE, &cookie)
                    .body(axum::body::Body::empty())
                    .expect("callback request"),
            )
            .await
            .expect("callback response");
        let cookie =
            response.headers().get(axum::http::header::SET_COOKIE).map_or(cookie, |value| {
                value.to_str().expect("cookie").split(';').next().expect("cookie pair").to_owned()
            });
        (response.status(), cookie)
    }
}

#[tokio::test]
async fn historical_identity_binds_once_and_foreign_issuer_cannot_take_it_over() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations");
    let provider = Provider::start().await;
    let router = provider.router(&pool).await;
    let subject = format!("test-continuity-{}", common::unique_suffix());
    let id: uuid::Uuid = sqlx::query_scalar(
        "insert into principal(subject,display_name) values($1,'Historical') returning id",
    )
    .bind(&subject)
    .fetch_one(&pool)
    .await
    .expect("historical identity");
    let group = format!("test-continuity-group-{id}");
    sqlx::query("insert into group_role_mapping(group_name,role_id) select $1,id from role where name = 'urm-admin'")
        .bind(&group).execute(&pool).await.expect("mapping");
    let epoch = time::OffsetDateTime::now_utc().unix_timestamp() - 10;
    let (_, cookie) = provider.callback(&router, &subject, vec![group.clone()], epoch, None).await;
    assert_eq!(
        common::request(&router, "GET", "/api/auth/me", Some(&cookie), None).await.0,
        StatusCode::OK
    );
    let after: Value = sqlx::query_scalar("select to_jsonb(p) from principal p where id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .expect("same UUID after reauthentication");
    assert_eq!(after["oidc_issuer"], provider.issuer);
    let foreign = Provider::start().await;
    let foreign_router = foreign.router(&pool).await;
    assert_eq!(
        foreign.callback(&foreign_router, &subject, vec![group], epoch + 1, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    let unchanged: Value = sqlx::query_scalar("select to_jsonb(p) from principal p where id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .expect("unchanged identity");
    assert_eq!(unchanged, after);
    let stranger = format!("test-denied-stranger-{}", common::unique_suffix());
    provider.callback(&router, &stranger, vec![], epoch, None).await;
    let exists: bool =
        sqlx::query_scalar("select exists(select 1 from principal where subject=$1)")
            .bind(stranger)
            .fetch_one(&pool)
            .await
            .expect("principal inventory");
    assert!(!exists, "denied strangers do not require a principal row");
}

#[tokio::test]
async fn concurrent_callbacks_cannot_replace_a_newer_verified_epoch() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations");
    let provider = Provider::start().await;
    let router = provider.router(&pool).await;
    let subject = format!("test-concurrent-{}", common::unique_suffix());
    let group = format!("test-concurrent-group-{}", common::unique_suffix());
    sqlx::query("insert into group_role_mapping(group_name,role_id) select $1,id from role where name = 'urm-admin'")
        .bind(&group).execute(&pool).await.expect("mapping");
    let epoch = time::OffsetDateTime::now_utc().unix_timestamp() - 100;
    provider.callback(&router, &subject, vec![group.clone()], epoch, None).await;
    let (older, newer) = tokio::join!(
        provider.callback(&router, &subject, vec![], epoch + 1, None),
        provider.callback(&router, &subject, vec![group.clone()], epoch + 2, None)
    );
    assert_eq!(older.0, StatusCode::SEE_OTHER);
    assert_eq!(newer.0, StatusCode::SEE_OTHER);
    let final_basis: Value = sqlx::query_scalar(
        "select to_jsonb(p) from principal p where subject=$1 and identity_provider='oidc'",
    )
    .bind(subject)
    .fetch_one(&pool)
    .await
    .expect("basis");
    assert_eq!(final_basis["oidc_issued_at"], epoch + 2);
    assert_eq!(final_basis["oidc_groups"], json!([group]));
    assert_eq!(final_basis["oidc_epoch_conflict"], false);
    assert_eq!(
        common::request(&router, "GET", "/api/auth/me", Some(&newer.1), None).await.1["role"],
        "urm-admin"
    );
}

#[tokio::test]
async fn verified_callbacks_persist_denial_and_enforce_monotonic_conflict_epochs() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations");
    let provider = Provider::start().await;
    let router = provider.router(&pool).await;
    let subject = format!("test-verified-{}", common::unique_suffix());
    let group = format!("test-verified-group-{}", common::unique_suffix());
    sqlx::query("insert into group_role_mapping(group_name,role_id) select $1,id from role where name = 'urm-admin'")
        .bind(&group).execute(&pool).await.expect("mapping");
    let epoch = time::OffsetDateTime::now_utc().unix_timestamp() - 100;
    let (status, browser) =
        provider.callback(&router, &subject, vec![group.clone(), group.clone()], epoch, None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        common::request(&router, "GET", "/api/auth/me", Some(&browser), None).await.1["role"],
        "urm-admin"
    );
    let id: uuid::Uuid = sqlx::query_scalar(
        "select id from principal where subject=$1 and identity_provider='oidc'",
    )
    .bind(&subject)
    .fetch_one(&pool)
    .await
    .expect("verified principal");
    let initial: Value = sqlx::query_scalar("select to_jsonb(p) from principal p where id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .expect("basis");
    assert_eq!(initial["oidc_groups"], json!([group]));
    assert_eq!(initial["evidence_revision"], 1);
    for invalid in ["signature", "issuer", "audience", "nonce"] {
        assert_eq!(
            provider.callback(&router, &subject, vec![], epoch + 1, Some(invalid)).await.0,
            StatusCode::BAD_GATEWAY
        );
        let after: Value = sqlx::query_scalar("select to_jsonb(p) from principal p where id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("basis");
        assert_eq!(after, initial, "invalid token must never mutate evidence");
    }
    // A newer verified denial changes known evidence, not login history or a new session.
    let (_, denied_cookie) = provider.callback(&router, &subject, vec![], epoch + 1, None).await;
    assert_eq!(
        common::request(&router, "GET", "/api/auth/me", Some(&denied_cookie), None).await.0,
        StatusCode::UNAUTHORIZED
    );
    let denied: Value = sqlx::query_scalar("select to_jsonb(p) from principal p where id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .expect("denied basis");
    assert_eq!(denied["oidc_groups"], json!([]));
    assert_eq!(denied["last_login_at"], initial["last_login_at"]);
    let (status, profile) =
        common::request(&router, "GET", "/api/auth/me", Some(&browser), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(profile["role"].is_null());
    assert_eq!(profile["permissions"], json!([]));
    assert_eq!(
        common::request(&router, "GET", "/api/settings/group-role-mappings", Some(&browser), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    provider.callback(&router, &subject, vec![group.clone()], epoch, None).await;
    let stale: Value = sqlx::query_scalar("select to_jsonb(p) from principal p where id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .expect("stale basis");
    assert_eq!(stale, denied, "an older callback cannot restore grants");
    provider.callback(&router, &subject, vec![group.clone()], epoch + 1, None).await;
    let conflicted: bool =
        sqlx::query_scalar("select oidc_epoch_conflict from principal where id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("conflict");
    assert!(conflicted, "equal iat and distinct groups fails closed");
    provider.callback(&router, &subject, vec![group.clone()], epoch + 1, None).await;
    assert!(
        sqlx::query_scalar::<_, bool>("select oidc_epoch_conflict from principal where id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("sticky conflict")
    );
    provider.callback(&router, &subject, vec![group], epoch + 2, None).await;
    assert!(
        !sqlx::query_scalar::<_, bool>("select oidc_epoch_conflict from principal where id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("new epoch resolves conflict")
    );
}

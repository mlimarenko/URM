//! A save from an already-authorized in-flight request cannot undo logout.

use axum::http::StatusCode;
use sqlx::Row as _;
use tower_sessions::{SessionStore as _, session::Id};

mod common;

#[tokio::test]
async fn an_in_flight_save_cannot_extend_an_expired_session() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, principal) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let id: String = sqlx::query("select id from session where data->>'principal_id'=$1")
        .bind(principal.to_string())
        .fetch_one(&pool)
        .await
        .expect("authenticated row")
        .get("id");
    let id: Id = id.parse().expect("session ID");
    let store = urm_api::auth::PgSessionStore::new(pool.clone());
    let mut in_flight = store.load(&id).await.expect("load").expect("live session");
    sqlx::query(
        "update principal set authorization_verified_at=now()-interval '2 days' where id=$1",
    )
    .bind(principal)
    .execute(&pool)
    .await
    .expect("evidence predates browser idle timeout");
    sqlx::query("update session set expiry_date=now()-interval '1 second' where id=$1")
        .bind(id.to_string())
        .execute(&pool)
        .await
        .expect("expiry boundary");
    in_flight.expiry_date = time::OffsetDateTime::now_utc() + time::Duration::hours(1);
    store.save(&in_flight).await.expect("finish previously authorized request");
    assert!(store.load(&id).await.expect("load after late save").is_none());
    let (status, _) = common::request(&router, "GET", "/api/auth/me", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let auth = urm_api::auth::AuthState::stub();
    assert!(
        urm_api::auth::principal::resolve_principal_authorization(
            &pool,
            auth.authorization_context(),
            principal
        )
        .await
        .expect("durable resolver")
        .is_some(),
        "expiry does not revoke verified evidence"
    );
}

#[tokio::test]
async fn an_in_flight_session_save_cannot_resurrect_a_logged_out_cookie() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, principal) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let (status, challenge) =
        common::request(&router, "GET", "/api/auth/csrf", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK);
    let id: String = sqlx::query("select id from session where data->>'principal_id'=$1")
        .bind(principal.to_string())
        .fetch_one(&pool)
        .await
        .expect("authenticated row")
        .get("id");
    let id: Id = id.parse().expect("session ID");
    let store = urm_api::auth::PgSessionStore::new(pool.clone());
    let in_flight = store.load(&id).await.expect("load").expect("session was live before logout");
    let (status, _) =
        common::request(&router, "POST", "/api/auth/logout", Some(&cookie), Some(challenge)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(store.load(&id).await.expect("load after logout").is_none());
    store.save(&in_flight).await.expect("finish previously authorized request");
    assert!(
        store.load(&id).await.expect("load after late save").is_none(),
        "a late save must not recreate a revoked session row"
    );
    let (status, _) = common::request(&router, "GET", "/api/auth/me", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let auth = urm_api::auth::AuthState::stub();
    assert!(
        urm_api::auth::principal::resolve_principal_authorization(
            &pool,
            auth.authorization_context(),
            principal
        )
        .await
        .expect("durable resolver")
        .is_some(),
        "logout does not revoke verified evidence"
    );
}

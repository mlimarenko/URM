//! `/api/auth/login` must reject a per-IP flood with `429` instead of
//! accumulating unbounded `session` rows or hammering the OIDC provider.
//!
//! Requests carry a manually attached `ConnectInfo` extension to exercise the
//! real per-IP key-extraction path (`src/auth/rate_limit.rs::peer_ip`) —
//! production populates this via `main.rs`'s
//! `into_make_service_with_connect_info`, which this `oneshot`-based harness
//! does not run.
//!
//! Session-row assertions are scoped to the exact `oidc_csrf` values this
//! test's own successful logins mint (same technique as
//! `auth_flow.rs::session_rows_with_csrf`), not to a bare `count(*)` — the
//! `session` table is shared with every other test and, locally, with a
//! long-lived dev database, so an absolute count would be flaky by
//! construction rather than by a real defect.
//!
//! `BURST` below must track `rate_limit.rs::login_quota`'s burst — it is not
//! reachable from here (that function is `pub(crate)` to `urm_api`, not
//! exported to this separately-compiled integration-test binary).

use std::net::SocketAddr;

/// Mirrors `rate_limit.rs::login_quota`'s burst.
const BURST: usize = 30;

use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Request, StatusCode, header::LOCATION},
    response::Response,
};
use sqlx::{PgPool, Row as _};
use tower::ServiceExt as _;

mod common;

async fn session_rows_with_csrf(pool: &PgPool, csrf: &str) -> i64 {
    sqlx::query("select count(*) as count from session where data ->> 'oidc_csrf' = $1")
        .bind(csrf)
        .fetch_one(pool)
        .await
        .expect("session rows are readable")
        .get("count")
}

fn csrf_of(response: &Response) -> String {
    let location = response
        .headers()
        .get(LOCATION)
        .expect("a successful login redirect carries a Location header")
        .to_str()
        .expect("Location is valid UTF-8");
    url::Url::parse(location)
        .expect("Location is a valid URL")
        .query_pairs()
        .find(|(key, _)| key == "state")
        .map(|(_, value)| value.into_owned())
        .expect("the authorize URL carries the CSRF token as `state`")
}

async fn login_from(router: &axum::Router, peer: SocketAddr) -> Response {
    router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/auth/login")
                .extension(ConnectInfo(peer))
                .body(Body::empty())
                .expect("the request is well formed"),
        )
        .await
        .expect("the router is infallible")
}

#[tokio::test]
async fn a_flood_from_one_ip_is_capped_at_burst_and_creates_no_session_row_past_it() {
    let (router, pool) = common::router_and_pool().await;
    let peer: SocketAddr = "203.0.113.7:0".parse().expect("a static literal parses");

    let mut statuses = Vec::new();
    let mut csrf_tokens = Vec::new();
    for _ in 0..=BURST {
        let response = login_from(&router, peer).await;
        statuses.push(response.status());
        if response.status() == StatusCode::SEE_OTHER {
            csrf_tokens.push(csrf_of(&response));
        }
    }

    let mut expected = vec![StatusCode::SEE_OTHER; BURST];
    expected.push(StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        statuses, expected,
        "burst={BURST} should let the first {BURST} logins through and reject the next"
    );
    assert_eq!(csrf_tokens.len(), BURST, "exactly the accepted attempts mint a CSRF token");
    for csrf in &csrf_tokens {
        assert_eq!(
            session_rows_with_csrf(&pool, csrf).await,
            1,
            "each accepted login persisted exactly one session row"
        );
    }
}

#[tokio::test]
async fn a_flood_from_a_different_ip_is_not_affected_by_another_ips_bucket() {
    let (router, pool) = common::router_and_pool().await;
    let exhausted: SocketAddr = "203.0.113.8:0".parse().expect("a static literal parses");
    let fresh: SocketAddr = "203.0.113.9:0".parse().expect("a static literal parses");

    for _ in 0..BURST {
        assert_eq!(login_from(&router, exhausted).await.status(), StatusCode::SEE_OTHER);
    }
    assert_eq!(login_from(&router, exhausted).await.status(), StatusCode::TOO_MANY_REQUESTS);

    let fresh_response = login_from(&router, fresh).await;
    assert_eq!(
        fresh_response.status(),
        StatusCode::SEE_OTHER,
        "a different peer IP must have its own, unexhausted bucket"
    );
    let csrf = csrf_of(&fresh_response);
    assert_eq!(session_rows_with_csrf(&pool, &csrf).await, 1);
}

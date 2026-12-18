//! TCP-peer rate limits for OIDC, local login and CSRF challenge creation: an unauthenticated
//! flood of login attempts otherwise accumulates unbounded `session` rows
//! (see [`super::PgSessionStore::create`]'s doc comment) and hammers the
//! OIDC provider on every request.
//!
//! Keyed on [`ConnectInfo`]'s real TCP peer address, never on
//! `X-Forwarded-For`/`X-Real-IP`: nothing in this deployment strips those
//! headers before they reach the process, so trusting them would make the
//! limit trivially bypassable. When `ConnectInfo` is absent — every request
//! in this crate's `oneshot`-based integration test harness, which never
//! serves over real TCP — requests fall back to one shared bucket rather
//! than failing, since the harness itself never sends enough requests per
//! test to trip [`login_quota`]'s burst.
//!
//! The burst is deliberately generous, not tight: every client behind a
//! shared egress IP — a NAT, a corporate VPN, or (as measured directly) this
//! crate's own `e2e` CI job, whose Playwright browser and the `urm-api`
//! process it drives share one pod network — presents as a single peer here,
//! and a strict per-IP threshold blocks all of them at once. A first attempt
//! at burst=5/20-per-minute did exactly that: it 429'd the `e2e` job itself
//! (multiple Playwright projects logging in concurrently, plus CI's
//! `retries: 1`), which is the "легитимные операторы за общим NAT/VPN
//! получают 429" risk the rate-limit design named. The threshold here
//! still caps an actual flood — thousands of unauthenticated requests per
//! minute — many orders of magnitude above any measured legitimate burst.

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    num::NonZeroU32,
    sync::Arc,
};

use axum::{
    body::Body,
    extract::{ConnectInfo, State},
    http::{Request, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use governor::{DefaultKeyedRateLimiter, Quota};

use super::TrustedProxies;

/// `axum-0.8`'s `Option<T>` extractor requires `T: OptionalFromRequestParts`,
/// which `ConnectInfo` does not implement — so `ConnectInfo` cannot be an
/// `Option<...>`-wrapped handler argument here. Read it out of the request's
/// extensions directly instead, which degrades the same way `Option<T>`
/// would: `None` when the router was never served through
/// `into_make_service_with_connect_info`, as in this crate's oneshot-based
/// integration test harness.
pub(crate) fn peer_ip(request: &Request<Body>) -> IpAddr {
    request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |ConnectInfo(addr)| addr.ip())
}

/// Resolves the client IP for rate limiting, consulting `X-Forwarded-For` only
/// when the TCP peer IP belongs to `URM_TRUSTED_PROXY_CIDRS`.
pub(crate) fn client_ip(request: &Request<Body>, trusted_proxies: &TrustedProxies) -> IpAddr {
    let peer = peer_ip(request);
    let forwarded_for =
        request.headers().get("x-forwarded-for").and_then(|value| value.to_str().ok());
    trusted_proxies.client_ip(peer, forwarded_for)
}

fn login_quota() -> Quota {
    let burst = NonZeroU32::new(30).expect("30 is nonzero");
    Quota::per_minute(NonZeroU32::new(60).expect("60 is nonzero")).allow_burst(burst)
}

/// Shared, cloneable handle to the `/api/auth/login` limiter state. One
/// instance is built per [`super::router`] call, so each test's fresh router
/// (see `tests/common/mod.rs::router_and_pool`) gets fresh limiter state too.
#[derive(Clone)]
pub(crate) struct LoginRateLimiter {
    limiter: Arc<DefaultKeyedRateLimiter<IpAddr>>,
    trusted_proxies: TrustedProxies,
}

impl LoginRateLimiter {
    pub(crate) fn new(trusted_proxies: TrustedProxies) -> Self {
        Self { limiter: Arc::new(DefaultKeyedRateLimiter::keyed(login_quota())), trusted_proxies }
    }

    pub(crate) fn local(trusted_proxies: TrustedProxies) -> Self {
        let quota = Quota::per_minute(NonZeroU32::new(10).expect("nonzero"))
            .allow_burst(NonZeroU32::new(5).expect("nonzero"));
        Self { limiter: Arc::new(DefaultKeyedRateLimiter::keyed(quota)), trusted_proxies }
    }
}

/// `axum::middleware::from_fn_with_state` handler enforcing [`LoginRateLimiter`]
/// on the route it is layered onto.
pub(crate) async fn enforce(
    State(limiter): State<LoginRateLimiter>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let key = client_ip(&request, &limiter.trusted_proxies);

    match limiter.limiter.check_key(&key) {
        Ok(()) => next.run(request).await,
        Err(_not_until) => {
            (StatusCode::TOO_MANY_REQUESTS, "too many login attempts").into_response()
        }
    }
}

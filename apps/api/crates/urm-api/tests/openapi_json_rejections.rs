//! Router-backed checks for Axum's JSON extractor failures on public writes.

use axum::{
    Router,
    body::Body,
    http::{
        Request, StatusCode,
        header::{CONTENT_TYPE, COOKIE},
    },
};
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;

mod common;

/// One JSON request under test: the four fields that vary across the routes
/// this suite probes. Grouping them keeps both helpers below clippy's
/// argument threshold and names the request shape once.
struct JsonRequest<'a> {
    method: &'a str,
    path: &'a str,
    content_type: Option<&'a str>,
    body: Body,
}

async fn request_status_and_content_type(
    router: &Router,
    cookie: &str,
    request: JsonRequest<'_>,
) -> (StatusCode, String) {
    let JsonRequest { method, path, content_type, body } = request;
    let mut builder = Request::builder().method(method).uri(path).header(COOKIE, cookie);
    if let Some(content_type) = content_type {
        builder = builder.header(CONTENT_TYPE, content_type);
    }
    let response = router
        .clone()
        .oneshot(builder.body(body).expect("the request is well formed"))
        .await
        .expect("the router is infallible");
    let status = response.status();
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let _body = response.into_body().collect().await.expect("the response body is readable");
    (status, content_type)
}

async fn assert_json_rejection(
    router: &Router,
    cookie: &str,
    request: JsonRequest<'_>,
    expected_status: StatusCode,
) {
    let label = format!("{} {}", request.method, request.path);
    let (status, actual_content_type) =
        request_status_and_content_type(router, cookie, request).await;
    assert_eq!(status, expected_status, "{label}");
    assert_eq!(actual_content_type, "text/plain; charset=utf-8", "{label}");
}

#[tokio::test]
async fn mutating_public_routes_match_documented_json_rejections() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let mutating_routes = [
        ("PUT", "/api/settings/group-role-mappings", b"[]".as_slice()),
        ("POST", "/api/secrets", br#"{"name":"test","value":"value"}"#.as_slice()),
        ("POST", "/api/sources", br#"{"name":"test","kind":"ldap"}"#.as_slice()),
        ("PUT", "/api/sources/test", br#"{"name":"test","kind":"ldap"}"#.as_slice()),
        ("POST", "/api/people", br#"{"source_id":"test","login":"test"}"#.as_slice()),
        (
            "POST",
            "/api/templates/test-extractor/schedules",
            br#"{"every_seconds":3600}"#.as_slice(),
        ),
        (
            "PATCH",
            "/api/templates/test-extractor/schedules/11111111-1111-4111-8111-111111111111",
            br#"{"enabled":true}"#.as_slice(),
        ),
    ];

    for (method, path, valid_json) in mutating_routes {
        assert_json_rejection(
            &router,
            &cookie,
            JsonRequest { method, path, content_type: None, body: Body::from(valid_json.to_vec()) },
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        )
        .await;
        assert_json_rejection(
            &router,
            &cookie,
            JsonRequest {
                method,
                path,
                content_type: Some("application/json"),
                body: Body::from("{}"),
            },
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
        assert_json_rejection(
            &router,
            &cookie,
            JsonRequest {
                method,
                path,
                content_type: Some("application/json"),
                body: Body::from(vec![b'x'; 2 * 1024 * 1024 + 1]),
            },
            StatusCode::PAYLOAD_TOO_LARGE,
        )
        .await;
    }
}

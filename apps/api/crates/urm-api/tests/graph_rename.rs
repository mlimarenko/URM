//! Authenticated pure draft rename: immutable caller input, no business writes.
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt as _;

mod common;

const ENDPOINT: &str = "/api/templates/graph/rename-node";

fn draft() -> Value {
    json!({"nodes":[{"id":"a-b","type":"action","action":"not-in-catalog","inputs":{"self":"{{ steps['a-b'].output.value }}"}},
        {"id":"approve","type":"approval","assignees":"{{ steps['a-b'].output.items }}"}],"start":"a-b","edges":[{"from":"a-b","to":null}]})
}

async fn counts(pool: &PgPool) -> (i64, i64, i64, i64, i64) {
    sqlx::query_as("select (select count(*) from template), (select count(*) from form), (select count(*) from audit_event), (select count(*) from run), (select count(*) from template_run_request)")
        .fetch_one(pool).await.unwrap()
}

#[tokio::test]
async fn admin_renames_incomplete_draft_without_catalog_or_business_writes() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let before = counts(&pool).await;
    let response = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(ENDPOINT)
                .header("cookie", cookie)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"body":draft(),"node_id":"a-b","next_id":"renamed"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let result: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(result["body"]["start"], "renamed");
    assert_eq!(result["body"]["nodes"][0]["id"], "renamed");
    assert_eq!(
        result["body"]["nodes"][0]["inputs"]["self"],
        "{{ steps[\"renamed\"].output.value }}"
    );
    assert_eq!(result["body"]["nodes"][1]["assignees"], "{{ steps[\"renamed\"].output.items }}");
    assert_eq!(result["body"]["edges"][0]["to"], Value::Null);
    assert_eq!(counts(&pool).await, before);
}

#[tokio::test]
async fn authentication_and_publish_permission_are_required_without_writes() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, principal) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let before = counts(&pool).await;
    let input = json!({"body":draft(),"node_id":"a-b","next_id":"renamed"});
    let (status, _) = common::request(&router, "POST", ENDPOINT, None, Some(input.clone())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) =
        common::request(&router, "POST", ENDPOINT, Some(&cookie), Some(input.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let other: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into principal (subject, display_name, last_login_at, oidc_issuer, oidc_groups, oidc_issued_at, authorization_verified_at, evidence_revision) \
         select subject || '-other-realm', display_name, now(), 'http://rename-other-realm.invalid', oidc_groups, 1, now(), 1 from principal where id = $1 returning id",
    )
    .bind(principal)
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query("update session set data = jsonb_build_object('principal_id', $1::text) where data ->> 'principal_id' = $2")
        .bind(other.to_string())
        .bind(principal.to_string())
        .execute(&pool).await.unwrap();
    let (status, _) = common::request(&router, "POST", ENDPOINT, Some(&cookie), Some(input)).await;
    // An issuer outside configured authentication is not an authenticated
    // non-publisher; canonical identity validation rejects it before RBAC.
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(counts(&pool).await, before);
}

#[tokio::test]
async fn collision_and_expression_errors_are_atomic_and_value_free() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let before = counts(&pool).await;
    let input = draft();
    let (status, response) = common::request(
        &router,
        "POST",
        ENDPOINT,
        Some(&cookie),
        Some(json!({"body":input,"node_id":"a-b","next_id":"approve"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(response["violations"], json!([]));
    let mut invalid = input.clone();
    invalid["nodes"][0]["inputs"]["x/~"] =
        json!(["{{ steps['do-not-print-test-value' + vars.key].output.value }}"]);
    invalid["nodes"][1]["assignees"] = json!("{{ steps['a-b'].output.value() }}");
    let (status, response) = common::request(
        &router,
        "POST",
        ENDPOINT,
        Some(&cookie),
        Some(json!({"body":invalid,"node_id":"a-b","next_id":"renamed"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let violations = response["violations"].as_array().unwrap();
    assert_eq!(violations.len(), 2);
    assert_eq!(violations[0]["code"], "rename_expression");
    assert_eq!(violations[0]["path"], "/nodes/0/inputs/x~1~0/0");
    assert_eq!(violations[0]["node_id"], "a-b");
    assert_eq!(violations[1]["path"], "/nodes/1/assignees");
    assert_eq!(response["message"], violations[0]["message"]);
    assert!(response.get("body").is_none());
    assert!(!response.to_string().contains("do-not-print-test-value"));
    assert_eq!(counts(&pool).await, before);
}

#[tokio::test]
async fn parser_failure_and_request_extraction_keep_canonical_error_boundaries() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let before = counts(&pool).await;
    let mut body = draft();
    body["nodes"][0]["inputs"] = json!({"x":"{{ steps['a-b'].output.value( }}"});
    let (status, response) = common::request(
        &router,
        "POST",
        ENDPOINT,
        Some(&cookie),
        Some(json!({"body":body,"node_id":"a-b","next_id":"renamed"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(response["violations"][0]["path"], "/nodes/0/inputs/x");
    assert_eq!(response["violations"][0]["code"], "rename_expression");
    let (status, _) = common::request(
        &router,
        "POST",
        ENDPOINT,
        Some(&cookie),
        Some(json!({"body":draft(),"node_id":"a-b"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let response = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(ENDPOINT)
                .header("cookie", cookie)
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(counts(&pool).await, before);
}

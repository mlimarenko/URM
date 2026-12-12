//! Explicit command fixtures for domain tests; execution-only tests do not
//! compile this transport helper.
use crate::process_execution::{Start, open};
use axum::{
    Router,
    body::Body,
    http::{
        Request, StatusCode,
        header::{AUTHORIZATION, CONTENT_TYPE},
    },
};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use sqlx::{PgPool, types::Uuid};
use tower::ServiceExt as _;

pub(crate) async fn accept(
    pool: &PgPool,
    internal: &Router,
    token: &str,
    actor: Uuid,
    action: &str,
    inputs: Value,
) -> (StatusCode, Value) {
    let execution =
        open(pool, internal, token, Start { actor, action, inputs, dry_run: false }).await;
    let retained_run: Uuid = sqlx::query_scalar("select id from run where temporal_run_id=$1")
        .bind(&execution.temporal)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(retained_run, execution.run);
    let payload =
        json!({"step_id":execution.step,"attempt":1,"pin":execution.pin,"inputs":execution.inputs});
    let response = internal
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/internal/runs/{}/access-actions", execution.temporal))
                .header(AUTHORIZATION, format!("Bearer {token}"))
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&payload).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let json_response =
        response.headers().get(CONTENT_TYPE).is_some_and(|value| value == "application/json");
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = if json_response {
        serde_json::from_slice(&bytes).unwrap()
    } else {
        Value::String(String::from_utf8(bytes.to_vec()).unwrap())
    };
    (status, body)
}

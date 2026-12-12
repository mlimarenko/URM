//! Integration tests for `POST/GET/DELETE /api/secrets` — the
//! `rbac::Guard<SecretsManage>`-guarded secret CRUD.
//!
//! Session fabrication follows `tests/settings_group_role_mappings.rs`'s own
//! technique (see its header comment): a legitimately signed session cookie
//! from `/api/auth/login`, its row overwritten with a fabricated identity.
//!
//! `audit_event` is append-only (`migrations/0001_init.sql`'s
//! trigger), so every audit assertion is scoped to a `target` a random
//! secret name makes unique to this run, never to a `count(*)`.

use axum::http::StatusCode;
use serde_json::json;

mod common;

#[tokio::test]
async fn post_without_a_session_is_unauthorized_and_writes_nothing() {
    let (router, pool) = common::router_and_pool().await;
    let name = format!("test-secret-{}", common::unique_suffix());

    let (status, _body) = common::request(
        &router,
        "POST",
        "/api/secrets",
        None,
        Some(json!({ "name": name, "value": "hunter2" })),
    )
    .await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(
        !common::secret_row_exists(&pool, &name).await,
        "an unauthorized POST must not create a secret"
    );
}

#[tokio::test]
async fn post_without_secrets_manage_is_forbidden_and_writes_nothing() {
    let (router, pool) = common::router_and_pool().await;
    // `urm-operator` carries `sources.manage` but not `secrets.manage` (seed:
    // `migrations/0001_init.sql`) — a permission-specific 403, not
    // merely "any authenticated session is forbidden".
    let cookie = common::authenticated_cookie(&router, &pool, "urm-operator").await;
    let name = format!("test-secret-{}", common::unique_suffix());

    let (status, _body) = common::request(
        &router,
        "POST",
        "/api/secrets",
        Some(&cookie),
        Some(json!({ "name": name, "value": "hunter2" })),
    )
    .await;

    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        !common::secret_row_exists(&pool, &name).await,
        "a forbidden POST must not create a secret"
    );
}

#[tokio::test]
async fn post_creates_a_secret_and_never_returns_the_value_or_ciphertext() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-secret-{}", common::unique_suffix());
    let value = common::leak_canary("secrets-crud-post");

    let (status, body) = common::request(
        &router,
        "POST",
        "/api/secrets",
        Some(&cookie),
        Some(json!({ "name": name, "value": value })),
    )
    .await;

    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["name"], name);
    assert_eq!(body["key_version"], 1);
    assert!(
        body["created_at"].as_str().is_some_and(|timestamp| timestamp.ends_with('Z')),
        "created_at must be an RFC3339 UTC string: {body}"
    );
    assert!(body.get("ciphertext").is_none(), "{body}");
    assert!(body.get("value").is_none(), "{body}");
    let response_text = body.to_string();
    assert!(
        !response_text.contains(value.as_str()),
        "the plaintext value must never appear in the response"
    );

    let row: (Vec<u8>, Vec<u8>) =
        sqlx::query_as("select ciphertext, nonce from secret where name = $1")
            .bind(&name)
            .fetch_one(&pool)
            .await
            .expect("the secret row exists");
    assert!(!row.0.is_empty(), "ciphertext must not be empty");
    assert!(!row.1.is_empty(), "nonce must not be empty");
    assert_ne!(row.0, value.as_bytes(), "ciphertext must not equal the plaintext value");
    let stored_as_utf8 = String::from_utf8_lossy(&row.0);
    assert!(
        !stored_as_utf8.contains(value.as_str()),
        "the stored ciphertext must not contain the plaintext"
    );

    assert!(
        common::audit_event_exists(&pool, "secret.create", &name).await,
        "POST must record an audit_event naming the secret by name"
    );
}

#[tokio::test]
async fn post_rejects_a_duplicate_name_and_writes_nothing_new() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-secret-{}", common::unique_suffix());

    let (first_status, _) = common::request(
        &router,
        "POST",
        "/api/secrets",
        Some(&cookie),
        Some(json!({ "name": name, "value": "first-value" })),
    )
    .await;
    assert_eq!(first_status, StatusCode::CREATED);

    let (second_status, _) = common::request(
        &router,
        "POST",
        "/api/secrets",
        Some(&cookie),
        Some(json!({ "name": name, "value": "second-value" })),
    )
    .await;
    assert_eq!(second_status, StatusCode::CONFLICT);

    let count: i64 = sqlx::query_scalar("select count(*) from secret where name = $1")
        .bind(&name)
        .fetch_one(&pool)
        .await
        .expect("secret is readable");
    assert_eq!(count, 1, "a rejected duplicate POST must not add a second row");
}

#[tokio::test]
async fn get_lists_secrets_by_name_and_never_by_value() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-secret-{}", common::unique_suffix());
    let value = common::leak_canary("secrets-crud-get");

    common::request(
        &router,
        "POST",
        "/api/secrets",
        Some(&cookie),
        Some(json!({ "name": name, "value": value })),
    )
    .await;

    let (status, body) = common::request(&router, "GET", "/api/secrets", Some(&cookie), None).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    let entries = body.as_array().expect("the body is a JSON array");
    let entry =
        entries.iter().find(|entry| entry["name"] == name).expect("the created secret is listed");
    assert!(entry.get("ciphertext").is_none(), "{entry}");
    assert!(entry.get("value").is_none(), "{entry}");
    assert!(
        !body.to_string().contains(value.as_str()),
        "GET must never return the plaintext value"
    );
}

#[tokio::test]
async fn delete_without_secrets_manage_is_forbidden_and_writes_nothing() {
    let (router, pool) = common::router_and_pool().await;
    let admin_cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-secret-{}", common::unique_suffix());
    common::request(
        &router,
        "POST",
        "/api/secrets",
        Some(&admin_cookie),
        Some(json!({ "name": name, "value": "value" })),
    )
    .await;

    let auditor_cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let (status, _body) = common::request(
        &router,
        "DELETE",
        &format!("/api/secrets/{name}"),
        Some(&auditor_cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        common::secret_row_exists(&pool, &name).await,
        "a forbidden DELETE must not remove the secret"
    );
}

#[tokio::test]
async fn delete_removes_the_secret_and_records_an_audit_event() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-secret-{}", common::unique_suffix());
    common::request(
        &router,
        "POST",
        "/api/secrets",
        Some(&cookie),
        Some(json!({ "name": name, "value": "value" })),
    )
    .await;

    let (status, _body) =
        common::request(&router, "DELETE", &format!("/api/secrets/{name}"), Some(&cookie), None)
            .await;

    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!common::secret_row_exists(&pool, &name).await, "DELETE must remove the row");
    assert!(
        common::audit_event_exists(&pool, "secret.delete", &name).await,
        "DELETE must record an audit_event naming the secret by name"
    );
}

#[tokio::test]
async fn delete_of_an_unknown_secret_is_not_found() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-secret-{}-never-created", common::unique_suffix());

    let (status, _body) =
        common::request(&router, "DELETE", &format!("/api/secrets/{name}"), Some(&cookie), None)
            .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

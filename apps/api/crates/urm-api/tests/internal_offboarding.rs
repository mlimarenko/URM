//! Integration tests for the worker-facing offboarding endpoints under
//! `/internal/offboarding/*` (`internal.rs`, internal listener). The bearer
//! guard, request shapes and idempotency the offboarding workflow relies on
//! are pinned here. Fixtures are seeded directly, the way
//! `internal_grant_lifecycle.rs` seeds its grants.

use axum::http::StatusCode;
use serde_json::{Value, json};
use sqlx::{PgPool, Row as _};

mod common;

const TOKEN: &str = "test-internal-offboarding-token-0123456789";

async fn insert_person(
    pool: &PgPool,
    source_id: sqlx::types::Uuid,
    name: &str,
) -> sqlx::types::Uuid {
    sqlx::query("insert into person (primary_source_id, display_name) values ($1, $2) returning id")
        .bind(source_id)
        .bind(name)
        .fetch_one(pool)
        .await
        .expect("inserting a person succeeds")
        .get("id")
}

async fn insert_principal(pool: &PgPool) -> sqlx::types::Uuid {
    let subject = format!("test-offboarding-{}", common::unique_suffix());
    sqlx::query_scalar(
        "insert into principal (subject, display_name, last_login_at) values ($1, $1, now()) \
         returning id",
    )
    .bind(&subject)
    .fetch_one(pool)
    .await
    .expect("inserting a principal succeeds")
}

async fn insert_request(
    pool: &PgPool,
    person_id: sqlx::types::Uuid,
    requested_by: Option<sqlx::types::Uuid>,
    reason: Option<&str>,
    state: &str,
    seconds_ago: i64,
) -> sqlx::types::Uuid {
    let created_at = time::OffsetDateTime::now_utc() - time::Duration::seconds(seconds_ago);
    sqlx::query(
        "insert into person_offboarding_request \
         (person_id, requested_by_principal_id, reason, state, created_at) \
         values ($1, $2, $3, $4, $5) returning id",
    )
    .bind(person_id)
    .bind(requested_by)
    .bind(reason)
    .bind(state)
    .bind(created_at)
    .fetch_one(pool)
    .await
    .expect("inserting an offboarding request succeeds")
    .get("id")
}

#[tokio::test]
async fn pending_list_returns_only_pending_requests_oldest_first() {
    let (_router, pool) = common::router_and_pool().await;
    let router = common::internal_router(pool.clone(), TOKEN);
    // The endpoint returns only the oldest 50 pending requests globally. On a
    // reused database, requests from previous test runs can fill that page;
    // put this run's two rows before the current oldest instead of assuming a
    // fresh database or changing the production scan limit (URM-137).
    let earliest: Option<time::OffsetDateTime> = sqlx::query_scalar(
        "select min(created_at) from person_offboarding_request where state = 'pending'",
    )
    .fetch_one(&pool)
    .await
    .expect("pending requests are readable");
    let earliest = earliest.unwrap_or_else(time::OffsetDateTime::now_utc);
    let suffix = common::unique_suffix();
    let source_id =
        common::insert_source(&pool, &format!("test.offboarding.pending.{suffix}")).await;
    let older = insert_person(&pool, source_id, &format!("Older {suffix}")).await;
    let newer = insert_person(&pool, source_id, &format!("Newer {suffix}")).await;
    let done = insert_person(&pool, source_id, &format!("Done {suffix}")).await;

    let older_request = insert_request(&pool, older, None, Some("retiring"), "pending", 60).await;
    let newer_request = insert_request(&pool, newer, None, None, "pending", 0).await;
    let completed_request = insert_request(&pool, done, None, None, "completed", 120).await;
    for (request_id, created_at) in [
        (older_request, earliest - time::Duration::seconds(2)),
        (newer_request, earliest - time::Duration::seconds(1)),
    ] {
        sqlx::query("update person_offboarding_request set created_at = $2 where id = $1")
            .bind(request_id)
            .bind(created_at)
            .execute(&pool)
            .await
            .expect("test request is placed before existing pending rows");
    }

    let (status, body) =
        common::request_with_bearer(&router, "/internal/offboarding/pending", Some(TOKEN)).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items is an array");
    // Other test binaries share this database and may have queued requests of
    // their own, so only this test's requests are asserted on.
    let position = |request_id: sqlx::types::Uuid| {
        let raw = request_id.to_string();
        items.iter().position(|item| item["request_id"].as_str() == Some(raw.as_str()))
    };
    let older_position = position(older_request).expect("the older pending request is listed");
    let newer_position = position(newer_request).expect("the newer pending request is listed");
    assert!(older_position < newer_position, "pending requests are oldest first: {body}");
    assert!(position(completed_request).is_none(), "a completed request is not listed: {body}");

    let older_item = &items[older_position];
    assert_eq!(older_item["person_id"], older.to_string(), "{body}");
    assert_eq!(older_item["source_id"], source_id.to_string(), "{body}");
    assert_eq!(older_item["reason"], "retiring", "{body}");
    assert!(older_item["display_name"].is_string(), "{body}");
    assert_eq!(items[newer_position]["reason"], Value::Null, "{body}");
}

#[tokio::test]
async fn started_moves_the_request_to_running_and_is_idempotent() {
    let (_router, pool) = common::router_and_pool().await;
    let router = common::internal_router(pool.clone(), TOKEN);
    let suffix = common::unique_suffix();
    let source_id =
        common::insert_source(&pool, &format!("test.offboarding.started.{suffix}")).await;
    let person_id = insert_person(&pool, source_id, &format!("Started {suffix}")).await;
    let request_id = insert_request(&pool, person_id, None, None, "pending", 0).await;
    let temporal_run_id = format!("offboarding-{suffix}");

    let body = json!({ "temporal_run_id": temporal_run_id });
    let (status, response) = common::request_with_bearer_and_body(
        &router,
        "POST",
        &format!("/internal/offboarding/{request_id}/started"),
        Some(TOKEN),
        body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{response}");

    let row =
        sqlx::query("select state, temporal_run_id from person_offboarding_request where id = $1")
            .bind(request_id)
            .fetch_one(&pool)
            .await
            .expect("the request is readable");
    assert_eq!(row.get::<String, _>("state"), "running");
    assert_eq!(
        row.get::<Option<String>, _>("temporal_run_id").as_deref(),
        Some(temporal_run_id.as_str())
    );

    // A retry after a dropped response is a no-op, not an error.
    let (status, response) = common::request_with_bearer_and_body(
        &router,
        "POST",
        &format!("/internal/offboarding/{request_id}/started"),
        Some(TOKEN),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{response}");
}

#[tokio::test]
async fn started_on_an_unknown_request_is_not_found() {
    let (_router, pool) = common::router_and_pool().await;
    let router = common::internal_router(pool, TOKEN);
    let unknown = sqlx::types::Uuid::parse_str("00000000-0000-0000-0000-000000000000")
        .expect("the nil UUID parses");

    let (status, _body) = common::request_with_bearer_and_body(
        &router,
        "POST",
        &format!("/internal/offboarding/{unknown}/started"),
        Some(TOKEN),
        json!({ "temporal_run_id": "workflow-1" }),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// A group of the fixture source. Each live obligation keeps its own
/// `(account, group)` pair, so every seeded grant takes a group of its own.
async fn insert_group(
    pool: &PgPool,
    source_id: sqlx::types::Uuid,
    external_id: &str,
) -> sqlx::types::Uuid {
    sqlx::query_scalar(
        "insert into directory_group (source_id, external_id, attributes) \
         values ($1, $2, '{\"membership_support\":\"member_dn\"}') returning id",
    )
    .bind(source_id)
    .bind(external_id)
    .fetch_one(pool)
    .await
    .expect("inserting the group succeeds")
}

/// Seeds one person with an account and two live obligations plus one revoked
/// obligation, each grant on a group of its own, and returns the person id plus
/// the ids of the active grants.
async fn seed_grants(pool: &PgPool, suffix: &str) -> (sqlx::types::Uuid, Vec<sqlx::types::Uuid>) {
    let source_id = common::insert_source_with_config(
        pool,
        &format!("test.offboarding.grants.{suffix}"),
        json!({}),
    )
    .await;
    let person_id = insert_person(pool, source_id, &format!("Grants {suffix}")).await;
    let account_id: sqlx::types::Uuid = sqlx::query(
        "insert into account (source_id, external_id, person_id) values ($1, $2, $3) returning id",
    )
    .bind(source_id)
    .bind(format!("offboard-account-{suffix}"))
    .bind(person_id)
    .fetch_one(pool)
    .await
    .expect("inserting the account succeeds")
    .get("id");

    let mut active = Vec::new();
    for index in 0..2 {
        let group_id =
            insert_group(pool, source_id, &format!("offboard-group-{index}-{suffix}")).await;
        let grant_id: sqlx::types::Uuid = sqlx::query(
            "with g as (insert into access_grant (person_id, account_id, group_id, provider_receipt, expires_at, apply_state) \
             values ($1, $2, $3, '{}'::jsonb, now() + interval '1 day', 'recorded') returning id,expires_at) \
             insert into grant_notice_window(grant_id,expires_at,policy) \
             select id,expires_at,'{\"stages\":[]}'::jsonb from g returning grant_id as id",
        )
        .bind(person_id)
        .bind(account_id)
        .bind(group_id)
        .fetch_one(pool)
        .await
        .expect("inserting an active grant succeeds")
        .get("id");
        active.push(grant_id);
    }
    // An already-revoked grant must not be touched by the sweep.
    let revoked_group =
        insert_group(pool, source_id, &format!("offboard-group-revoked-{suffix}")).await;
    sqlx::query(
        "with g as (insert into access_grant \
         (person_id, account_id, group_id, provider_receipt, expires_at, apply_state, revoked_at, revoke_reason) \
          values ($1, $2, $3, '{}'::jsonb, now() + interval '1 day', 'recorded', now(), 'manual') returning id,expires_at) \
          insert into grant_notice_window(grant_id,expires_at,policy) \
          select id,expires_at,'{\"stages\":[]}'::jsonb from g",
    )
    .bind(person_id)
    .bind(account_id)
    .bind(revoked_group)
    .execute(pool)
    .await
    .expect("inserting a revoked grant succeeds");

    (person_id, active)
}

/// The closure endpoint only reads grants and the offboarding request. Grants
/// are seeded as current rows, so each carries the accepted provider receipt the
/// schema requires and its own `(account, group)` pair.
#[sqlx::test]
async fn access_closure_reads_every_active_grant_without_revocation(pool: PgPool) {
    let suffix = common::unique_suffix();
    let (person_id, active) = seed_grants(&pool, &suffix).await;
    let router = common::internal_router(pool.clone(), TOKEN);
    let requester = insert_principal(&pool).await;
    let request_id = insert_request(&pool, person_id, Some(requester), None, "pending", 0).await;

    let (status, body) = common::request_with_bearer_and_body(
        &router,
        "GET",
        &format!("/internal/offboarding/{request_id}/access-closure"),
        Some(TOKEN),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"closed":false}));

    let revoked_by: Vec<Option<sqlx::types::Uuid>> = sqlx::query_scalar(
        "select revoked_by_principal_id from access_grant where id = any($1) order by id",
    )
    .bind(&active)
    .fetch_all(&pool)
    .await
    .expect("the grants are readable");
    assert!(
        revoked_by.iter().all(Option::is_none),
        "closure reads must never name a revoking principal: {revoked_by:?}"
    );
    let still_active: i64 = sqlx::query_scalar(
        "select count(*) from access_grant where id = any($1) and revoked_at is null",
    )
    .bind(&active)
    .fetch_one(&pool)
    .await
    .expect("the count query succeeds");
    assert_eq!(still_active, 2, "every active grant is unchanged: {body}");

    // Retrying the check is still read-only.
    let (status, body) = common::request_with_bearer_and_body(
        &router,
        "GET",
        &format!("/internal/offboarding/{request_id}/access-closure"),
        Some(TOKEN),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"closed":false}));
    // Historical closure is seeded independently; the checker itself may not
    // change grants. Process revocation is covered by access_retirement_closure.
    sqlx::query("update access_grant set revoked_at=now(),revoke_reason='manual' where id=any($1)")
        .bind(active)
        .execute(&pool)
        .await
        .unwrap();
    let (status, body) = common::request_with_bearer_and_body(
        &router,
        "GET",
        &format!("/internal/offboarding/{request_id}/access-closure"),
        Some(TOKEN),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"closed":true}));
}

#[tokio::test]
async fn access_closure_on_an_unknown_request_is_not_found() {
    let (_router, pool) = common::router_and_pool().await;
    let router = common::internal_router(pool, TOKEN);
    let unknown = sqlx::types::Uuid::parse_str("00000000-0000-0000-0000-000000000000")
        .expect("the nil UUID parses");

    let (status, _body) = common::request_with_bearer_and_body(
        &router,
        "GET",
        &format!("/internal/offboarding/{unknown}/access-closure"),
        Some(TOKEN),
        json!({}),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn mailboxes_payload_lists_the_persons_live_mailboxes() {
    let (_router, pool) = common::router_and_pool().await;
    let router = common::internal_router(pool.clone(), TOKEN);
    let suffix = common::unique_suffix();
    let source_id: sqlx::types::Uuid = sqlx::query(
        "insert into source (name, kind, config) values ($1, 'mail.stalwart', $2::jsonb) returning id",
    )
    .bind(format!("test.offboarding.mail.{suffix}"))
    .bind(json!({ "host": "mail.example.test" }).to_string())
    .fetch_one(&pool)
    .await
    .expect("inserting the mail source succeeds")
    .get("id");
    let person_id = insert_person(&pool, source_id, &format!("Mail {suffix}")).await;
    let address = format!("offboard-{suffix}@example.test");
    let disabled_address = format!("b-{suffix}@example.test");
    // One account per linked mailbox: the person↔mailbox rule matches on the
    // account's `mail` attribute, so a second address needs a second account.
    for (index, mail) in [address.clone(), disabled_address.clone()].into_iter().enumerate() {
        sqlx::query(
            "insert into account (source_id, external_id, person_id, attributes) \
             values ($1, $2, $3, $4::jsonb)",
        )
        .bind(source_id)
        .bind(format!("offboard-mail-{index}-{suffix}"))
        .bind(person_id)
        .bind(json!({ "mail": mail }).to_string())
        .execute(&pool)
        .await
        .expect("inserting an account succeeds");
    }

    for (external_id, mailbox_address, enabled, absent) in [
        (format!("live-{suffix}"), address.clone(), true, false),
        (format!("disabled-{suffix}"), disabled_address.clone(), false, false),
        (format!("absent-{suffix}"), format!("c-{suffix}@example.test"), true, true),
        (format!("unlinked-{suffix}"), format!("d-{suffix}@example.test"), true, false),
    ] {
        sqlx::query(
            "insert into mailbox (source_id, external_id, address, enabled, absent_since) \
             values ($1, $2, $3, $4, case when $5 then now() else null end)",
        )
        .bind(source_id)
        .bind(&external_id)
        .bind(&mailbox_address)
        .bind(enabled)
        .bind(absent)
        .execute(&pool)
        .await
        .expect("inserting a mailbox succeeds");
    }

    let request_id = insert_request(&pool, person_id, None, None, "pending", 0).await;
    let (status, body) = common::request_with_bearer(
        &router,
        &format!("/internal/offboarding/{request_id}/mailboxes"),
        Some(TOKEN),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items is an array");
    assert_eq!(items.len(), 2, "only live, linked mailboxes are listed: {body}");
    let live = items
        .iter()
        .find(|item| item["address"].as_str() == Some(address.as_str()))
        .expect("the linked mailbox is listed");
    assert_eq!(live["enabled"], true, "{body}");
    assert_eq!(live["source_id"], source_id.to_string(), "{body}");
    assert_eq!(live["source_kind"], "mail.stalwart", "{body}");
    assert_eq!(live["source_config"]["host"], "mail.example.test", "{body}");
    assert!(
        items.iter().any(|item| item["address"].as_str() == Some(disabled_address.as_str())),
        "a disabled but live mailbox is still listed: {body}"
    );
}

#[tokio::test]
async fn result_records_a_terminal_state() {
    let (_router, pool) = common::router_and_pool().await;
    let router = common::internal_router(pool.clone(), TOKEN);
    let suffix = common::unique_suffix();
    let source_id =
        common::insert_source(&pool, &format!("test.offboarding.result.{suffix}")).await;
    let person_id = insert_person(&pool, source_id, &format!("Result {suffix}")).await;
    let request_id = insert_request(&pool, person_id, None, None, "pending", 0).await;

    let (status, body) = common::request_with_bearer_and_body(
        &router,
        "POST",
        &format!("/internal/offboarding/{request_id}/result"),
        Some(TOKEN),
        json!({ "ok": true }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "completed", "{body}");

    let failed_id = insert_request(&pool, person_id, None, None, "pending", 0).await;
    let (status, body) = common::request_with_bearer_and_body(
        &router,
        "POST",
        &format!("/internal/offboarding/{failed_id}/result"),
        Some(TOKEN),
        json!({ "ok": false, "error": "mailbox host unreachable" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "failed", "{body}");

    let stored: (String, Option<String>) =
        sqlx::query_as("select state, error from person_offboarding_request where id = $1")
            .bind(failed_id)
            .fetch_one(&pool)
            .await
            .expect("the request is readable");
    assert_eq!(stored.0, "failed");
    assert_eq!(stored.1.as_deref(), Some("mailbox host unreachable"));
}

#[tokio::test]
async fn an_unauthenticated_request_is_rejected() {
    let (_router, pool) = common::router_and_pool().await;
    let router = common::internal_router(pool, TOKEN);

    let (status, _body) =
        common::request_with_bearer(&router, "/internal/offboarding/pending", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _body) = common::request_with_bearer(
        &router,
        "/internal/offboarding/pending",
        Some("wrong-token-wrong-token-wrong-token-00"),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

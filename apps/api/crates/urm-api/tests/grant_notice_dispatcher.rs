//! Grant delivery semantics and SMTP proof through the canonical dispatcher.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, Row as _};
use uuid::Uuid;

mod common;

const INTERNAL_TOKEN: &str = "grant-dispatcher-test-token-0123456789abcdef";

/// The dispatcher never writes a grant, so the grant/window/stage rows are
/// seeded directly on the current schema. Every stored grant carries an accepted
/// provider receipt; the dispatcher only reads the notice window around it.
async fn current_router(pool: &PgPool) -> Router {
    common::internal_router(pool.clone(), INTERNAL_TOKEN)
}

struct Delivery {
    grant: Uuid,
    window: Uuid,
    id: Uuid,
}

async fn delivery(pool: &PgPool, semantics: &str) -> Delivery {
    let directory = common::insert_source(pool, &common::unique_suffix()).await;
    let smtp = common::insert_notify_source(pool, &common::unique_suffix()).await;
    let row = sqlx::query("with p as (insert into person (primary_source_id, display_name) \
        values ($1, 'Person') returning id), a as (insert into account \
        (source_id, external_id, person_id, attributes) select $1, 'holder', id, \
        '{\"mail\":\"holder@example.test\"}'::jsonb from p returning id, person_id), \
        dg as (insert into directory_group (source_id, external_id) \
        values ($1, 'Group') returning id), g as (insert into access_grant \
        (person_id, account_id, group_id, expires_at, provider_receipt) select a.person_id, a.id, dg.id, \
        now() + interval '1 hour', '{}'::jsonb from a, dg returning id, expires_at), \
        w as (insert into grant_notice_window (grant_id, expires_at, policy, delivery_semantics) \
        select id, expires_at, '{\"stages\":[]}'::jsonb, $3 from g returning id, grant_id), \
        s as (insert into grant_notice_stage (window_id, stage_id, position, timing_kind, \
        offset_seconds, source_id, recipients, subject, body) select id, 'notice', 0, \
        'before_expiry', 7200, $2, '{\"kind\":\"holder\"}'::jsonb, '{person_display_name}', 'Body' \
        from w returning window_id, stage_id), d as (insert into notification_delivery \
        (window_id, stage_id, recipient_key, source_id, mail_to, subject, body, delivery_semantics) \
        select window_id, stage_id, 'holder', $2, 'holder@example.test', 'Subject', 'Body', $3 \
        from s returning id) select w.grant_id, w.id as window_id, d.id from w, d")
        .bind(directory).bind(smtp).bind(semantics).fetch_one(pool).await.expect("grant intent");
    Delivery { grant: row.get("grant_id"), window: row.get("window_id"), id: row.get("id") }
}

async fn claim(router: &Router) -> Value {
    claim_batch(router, json!({})).await
}

async fn claim_batch(router: &Router, input: Value) -> Value {
    let (status, body) = common::request_with_bearer_and_body(
        router,
        "POST",
        "/internal/notification-deliveries/claim",
        Some(INTERNAL_TOKEN),
        input,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn ack(router: &Router, item: &Value, outcome: &str, accepted: Value) -> StatusCode {
    common::request_with_bearer_and_body(
        router,
        "POST",
        &format!("/internal/notification-deliveries/{}/ack", item["id"].as_str().unwrap()),
        Some(INTERNAL_TOKEN),
        json!({"token": item["claim_token"], "outcome": outcome,
            "accepted_recipients": accepted}),
    )
    .await
    .0
}

async fn state(pool: &PgPool, id: Uuid) -> String {
    sqlx::query_scalar("select last_state from notification_delivery where id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[sqlx::test]
async fn sent_requires_the_exact_scalar_recipient_acceptance(pool: PgPool) {
    let fixture = delivery(&pool, "safe_retry").await;
    let router = current_router(&pool).await;
    let claimed = claim(&router).await;
    let item = &claimed["deliveries"][0];
    assert_eq!(item["delivery_semantics"], "safe_retry");
    for proof in [
        json!([]),
        json!(["other@example.test"]),
        json!(["holder@example.test", "other@example.test"]),
    ] {
        assert_eq!(ack(&router, item, "sent", proof).await, StatusCode::BAD_REQUEST);
        assert_eq!(state(&pool, fixture.id).await, "sending");
    }
    assert_eq!(ack(&router, item, "sent", json!(["holder@example.test"])).await, StatusCode::OK);
    assert_eq!(state(&pool, fixture.id).await, "sent");
}

#[sqlx::test]
async fn contradictory_acceptance_never_releases_the_owned_attempt(pool: PgPool) {
    let fixture = delivery(&pool, "safe_retry").await;
    let router = current_router(&pool).await;
    let claimed = claim(&router).await;
    let item = &claimed["deliveries"][0];
    for outcome in ["failed", "uncertain"] {
        for accepted in [json!(["holder@example.test"]), json!(["other@example.test"])] {
            assert_eq!(ack(&router, item, outcome, accepted).await, StatusCode::BAD_REQUEST);
            assert_eq!(state(&pool, fixture.id).await, "sending");
            assert!(claim(&router).await["deliveries"].as_array().unwrap().is_empty());
        }
    }
    assert_eq!(ack(&router, item, "sent", json!(["holder@example.test"])).await, StatusCode::OK);
    assert_eq!(state(&pool, fixture.id).await, "sent");
}

#[sqlx::test]
async fn explicit_failure_rotates_bounded_grant_selection(pool: PgPool) {
    let one = delivery(&pool, "safe_retry").await;
    let two = delivery(&pool, "safe_retry").await;
    let (failing, deliverable) = if one.grant < two.grant { (one, two) } else { (two, one) };
    sqlx::query("update notification_delivery set next_attempt_at = '2000-01-01'::timestamptz where id = any($1)")
        .bind(vec![failing.id, deliverable.id]).execute(&pool).await.unwrap();
    let router = current_router(&pool).await;
    let first = claim_batch(&router, json!({"batch":1})).await;
    assert_eq!(first["deliveries"][0]["id"], failing.id.to_string());
    assert_eq!(ack(&router, &first["deliveries"][0], "failed", json!([])).await, StatusCode::OK);
    let next = claim_batch(&router, json!({"batch":1})).await;
    assert_eq!(next["deliveries"].as_array().unwrap().len(), 1);
    assert_eq!(
        next["deliveries"][0]["id"],
        deliverable.id.to_string(),
        "failed UUID prefix must not starve other grants"
    );
    assert_eq!(
        ack(&router, &next["deliveries"][0], "sent", json!(["holder@example.test"])).await,
        StatusCode::OK
    );
    sqlx::query("update notification_delivery set next_attempt_at=now() where id=$1")
        .bind(failing.id)
        .execute(&pool)
        .await
        .unwrap();
    let retry = claim_batch(&router, json!({"batch":1})).await;
    assert_eq!(retry["deliveries"][0]["id"], failing.id.to_string());
    assert_eq!(retry["deliveries"][0]["attempt"], 2);
}

#[sqlx::test]
async fn explicit_failure_rotates_delivery_selection_after_ordered_first_attempts(pool: PgPool) {
    let fixture = delivery(&pool, "safe_retry").await;
    let later: Uuid = sqlx::query_scalar("with stage as (insert into grant_notice_stage \
        (window_id, stage_id, position, timing_kind, offset_seconds, source_id, recipients, subject, body) \
        select window_id, 'later', 1, timing_kind, 3600, source_id, recipients, subject, body \
        from grant_notice_stage where window_id=$1 and stage_id='notice' returning window_id, stage_id, source_id), \
        delivery as (insert into notification_delivery (window_id, stage_id, recipient_key, source_id, \
        mail_to, subject, body, delivery_semantics) select window_id, stage_id, 'holder', source_id, \
        'holder@example.test', 'Later', 'Body', 'safe_retry' from stage returning id) select id from delivery")
        .bind(fixture.window).fetch_one(&pool).await.unwrap();
    sqlx::query("update notification_delivery set next_attempt_at='2000-01-01'::timestamptz where window_id=$1")
        .bind(fixture.window).execute(&pool).await.unwrap();
    let router = current_router(&pool).await;
    let first = claim_batch(&router, json!({"batch":1})).await;
    assert_eq!(
        first["deliveries"][0]["id"],
        fixture.id.to_string(),
        "earlier stage wins equal queue priority"
    );
    assert_eq!(ack(&router, &first["deliveries"][0], "failed", json!([])).await, StatusCode::OK);
    let next = claim_batch(&router, json!({"batch":1})).await;
    assert_eq!(
        next["deliveries"][0]["id"],
        later.to_string(),
        "failed stage must rotate behind other due delivery"
    );
    assert_eq!(
        ack(&router, &next["deliveries"][0], "sent", json!(["holder@example.test"])).await,
        StatusCode::OK
    );
    sqlx::query("update notification_delivery set next_attempt_at=now() where id=$1")
        .bind(fixture.id)
        .execute(&pool)
        .await
        .unwrap();
    let retry = claim_batch(&router, json!({"batch":1})).await;
    assert_eq!(retry["deliveries"][0]["id"], fixture.id.to_string());
    assert_eq!(retry["deliveries"][0]["attempt"], 2);
}

#[sqlx::test]
async fn safe_retry_lost_lease_never_resends_but_late_acceptance_records_the_owned_attempt(
    pool: PgPool,
) {
    let fixture = delivery(&pool, "safe_retry").await;
    let router = current_router(&pool).await;
    let claimed = claim(&router).await;
    sqlx::query("update notification_delivery set lease_expires_at = now() - interval '1 second' where id = $1")
        .bind(fixture.id).execute(&pool).await.unwrap();
    assert!(claim(&router).await["deliveries"].as_array().unwrap().is_empty());
    assert_eq!(state(&pool, fixture.id).await, "uncertain");
    assert!(claim(&router).await["deliveries"].as_array().unwrap().is_empty());
    let mut stale = claimed["deliveries"][0].clone();
    stale["claim_token"] = json!(Uuid::new_v4());
    assert_eq!(
        ack(&router, &stale, "sent", json!(["holder@example.test"])).await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        ack(&router, &claimed["deliveries"][0], "failed", json!([])).await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        ack(&router, &claimed["deliveries"][0], "sent", json!(["holder@example.test"])).await,
        StatusCode::OK
    );
    assert_eq!(state(&pool, fixture.id).await, "sent");
}

#[sqlx::test]
async fn late_acceptance_before_the_uncertainty_sweep_is_recorded(pool: PgPool) {
    let fixture = delivery(&pool, "safe_retry").await;
    let router = current_router(&pool).await;
    let claimed = claim(&router).await;
    sqlx::query("update notification_delivery set lease_expires_at = now() - interval '1 second' where id = $1")
        .bind(fixture.id).execute(&pool).await.unwrap();
    assert_eq!(
        ack(&router, &claimed["deliveries"][0], "failed", json!([])).await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        ack(&router, &claimed["deliveries"][0], "sent", json!(["holder@example.test"])).await,
        StatusCode::OK
    );
    assert_eq!(state(&pool, fixture.id).await, "sent");
}

#[sqlx::test]
async fn archived_authorized_failure_is_invalidated_not_left_retryable(pool: PgPool) {
    let fixture = delivery(&pool, "safe_retry").await;
    let router = current_router(&pool).await;
    let claimed = claim(&router).await;
    let item = &claimed["deliveries"][0];
    sqlx::query("update grant_notice_window set current = false where id = $1")
        .bind(fixture.window)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(ack(&router, item, "failed", json!([])).await, StatusCode::OK);
    assert_eq!(state(&pool, fixture.id).await, "invalidated");
    assert!(claim(&router).await["deliveries"].as_array().unwrap().is_empty());
}

#[sqlx::test]
async fn a_replaced_attempt_token_cannot_claim_later_positive_acceptance(pool: PgPool) {
    let fixture = delivery(&pool, "safe_retry").await;
    let router = current_router(&pool).await;
    let original = claim(&router).await;
    assert_eq!(ack(&router, &original["deliveries"][0], "failed", json!([])).await, StatusCode::OK);
    sqlx::query("update notification_delivery set next_attempt_at = now() where id = $1")
        .bind(fixture.id)
        .execute(&pool)
        .await
        .unwrap();
    let retry = claim(&router).await;
    assert_ne!(retry["deliveries"][0]["claim_token"], original["deliveries"][0]["claim_token"]);
    assert_eq!(
        ack(&router, &original["deliveries"][0], "sent", json!(["holder@example.test"])).await,
        StatusCode::CONFLICT
    );
    assert_eq!(state(&pool, fixture.id).await, "sending");
}

#[sqlx::test]
async fn unsafe_dynamic_headers_and_expansion_record_failure_without_blocking_preparation(
    pool: PgPool,
) {
    let cases = ["Person\r\nBcc: injected@example.test".to_owned(), "x".repeat(161)];
    let mut fixtures = Vec::new();
    for _ in &cases {
        fixtures.push(delivery(&pool, "safe_retry").await);
    }
    // Both windows are seeded before either case runs, and the untouched case
    // stays deferred out of this case's preparation and claim: one case must
    // never see the other's queue.
    sqlx::query(
        "update notification_delivery set next_attempt_at = now() + interval '1 day' where id = any($1)",
    )
    .bind(fixtures.iter().map(|fixture| fixture.id).collect::<Vec<_>>())
    .execute(&pool)
    .await
    .unwrap();
    let router = current_router(&pool).await;
    for (fixture, name) in fixtures.iter().zip(cases) {
        sqlx::query("delete from notification_delivery where id = $1")
            .bind(fixture.id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("update person p set display_name = $2 from access_grant g where g.person_id = p.id and g.id = $1")
            .bind(fixture.grant).bind(name).execute(&pool).await.unwrap();
        let (status, result) = common::request_with_bearer_and_body(
            &router,
            "POST",
            "/internal/grants/notices/prepare",
            Some(INTERNAL_TOKEN),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result, json!({"queued": 0, "skipped": 1}));
        let row = sqlx::query("select last_state, last_reason, subject from notification_delivery where window_id = $1")
            .bind(fixture.window).fetch_one(&pool).await.unwrap();
        assert_eq!(row.get::<String, _>("last_state"), "failed");
        assert_eq!(row.get::<String, _>("last_reason"), "unsafe_rendered_text");
        assert_eq!(row.get::<String, _>("subject"), "{person_display_name}");
        assert!(claim(&router).await["deliveries"].as_array().unwrap().is_empty());
    }
}

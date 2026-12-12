//! The durable SMTP delivery outbox: atomic claim, lease recovery, attempt cap
//! and token-guarded acknowledgement (URM-163).
//!
//! Rows are seeded directly: these cases own the queue protocol, not the
//! terminal-run enqueue path (`tests/notifications.rs` owns that). The route is
//! the worker's only handle on the queue, so every case drives it over HTTP.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, Row as _};
use uuid::Uuid;

mod common;

const INTERNAL_TOKEN: &str = "notification-delivery-test-token-0123456789abcdef";

// Each SQLx test receives its own migrated database: claiming the entire queue
// must not consume another test's rows or require deleting shared fixtures.

async fn insert_run(pool: &PgPool) -> Uuid {
    let suffix = common::unique_suffix();
    sqlx::query(
        "insert into run (temporal_workflow_id, temporal_run_id, workflow_type, status, started_at, finished_at) \
         values ($1, $2, 'test', 'succeeded', now(), now()) returning id",
    )
    .bind(format!("wf-{suffix}"))
    .bind(format!("run-{suffix}"))
    .fetch_one(pool)
    .await
    .expect("run insert succeeds")
    .get("id")
}

/// A pending delivery row due now.
async fn insert_pending(pool: &PgPool, run_id: Uuid, mail_to: &str) -> Uuid {
    sqlx::query_scalar(
        "insert into notification_delivery \
         (run_id, rule_id, event, source_id, mail_to, subject, body) \
         values ($1, 'rule', 'run.succeeded', gen_random_uuid(), $2, 'Subject', 'Body') returning id",
    )
    .bind(run_id)
    .bind(mail_to)
    .fetch_one(pool)
    .await
    .expect("delivery insert succeeds")
}

/// A row in a caller-chosen state, for lease/attempt cases.
#[allow(clippy::too_many_arguments)]
async fn insert_state(
    pool: &PgPool,
    run_id: Uuid,
    mail_to: &str,
    state: &str,
    attempt: i32,
    lease_offset_seconds: Option<i64>,
) -> Uuid {
    sqlx::query_scalar(
        "insert into notification_delivery \
         (run_id, rule_id, event, source_id, mail_to, subject, body, last_state, attempt_count, \
          claim_token, lease_expires_at) \
         values ($1, 'rule', 'run.succeeded', gen_random_uuid(), $2, 'Subject', 'Body', $3, $4, \
                 case when $5::bigint is null then null else gen_random_uuid() end, \
                 case when $5::bigint is null then null else now() + make_interval(secs => $5) end) \
         returning id",
    )
    .bind(run_id)
    .bind(mail_to)
    .bind(state)
    .bind(attempt)
    .bind(lease_offset_seconds)
    .fetch_one(pool)
    .await
    .expect("delivery insert succeeds")
}

async fn claim(internal: &Router, batch: i64, lease: i64) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(
        internal,
        "POST",
        "/internal/notification-deliveries/claim",
        Some(INTERNAL_TOKEN),
        json!({ "batch": batch, "lease_seconds": lease }),
    )
    .await
}

async fn ack(
    internal: &Router,
    id: Uuid,
    token: Uuid,
    outcome: &str,
    reason: Option<&str>,
) -> (StatusCode, Value) {
    let mut body = json!({ "token": token, "outcome": outcome });
    if outcome == "sent" {
        body["accepted_recipients"] = json!(["a@example.com"]);
    }
    if let Some(reason) = reason {
        body["reason"] = json!(reason);
    }
    common::request_with_bearer_and_body(
        internal,
        "POST",
        &format!("/internal/notification-deliveries/{id}/ack"),
        Some(INTERNAL_TOKEN),
        body,
    )
    .await
}

fn first_delivery(response: &Value) -> &Value {
    &response["deliveries"][0]
}

async fn state_of(pool: &PgPool, id: Uuid) -> (String, Option<String>, i32) {
    let row = sqlx::query(
        "select last_state, last_reason, attempt_count from notification_delivery where id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .expect("row reads");
    (row.get("last_state"), row.get("last_reason"), row.get("attempt_count"))
}

#[sqlx::test]
async fn claim_requires_the_internal_token(pool: PgPool) {
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (status, _) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/notification-deliveries/claim",
        None,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[sqlx::test]
async fn process_ack_rejects_positive_evidence_with_a_non_sent_outcome(pool: PgPool) {
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let run_id = insert_run(&pool).await;
    let id = insert_pending(&pool, run_id, "a@example.com").await;
    let (_, claimed) = claim(&internal, 1, 600).await;
    let token: Uuid = first_delivery(&claimed)["claim_token"].as_str().unwrap().parse().unwrap();
    for outcome in ["failed", "uncertain"] {
        let (status, _) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &format!("/internal/notification-deliveries/{id}/ack"),
            Some(INTERNAL_TOKEN),
            json!({"token":token,"outcome":outcome,
                "accepted_recipients":["a@example.com"]}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(state_of(&pool, id).await, ("sending".to_owned(), None, 1));
    }
    assert_eq!(ack(&internal, id, token, "sent", None).await.0, StatusCode::OK);
    assert_eq!(state_of(&pool, id).await.0, "sent");
}

#[sqlx::test]
async fn claim_bounds_its_input(pool: PgPool) {
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    for (batch, lease) in [(0, 600), (101, 600), (10, 1), (10, 10_000)] {
        let (status, body) = claim(&internal, batch, lease).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "batch={batch} lease={lease}: {body}");
    }
}

#[sqlx::test]
async fn claim_returns_each_due_row_once_with_its_pinned_fields(pool: PgPool) {
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let run_id = insert_run(&pool).await;
    let first = insert_pending(&pool, run_id, "a@example.com").await;
    let second = insert_pending(&pool, run_id, "b@example.com").await;

    let (status, body) = claim(&internal, 10, 600).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let deliveries = body["deliveries"].as_array().expect("deliveries");
    assert_eq!(deliveries.len(), 2, "{body}");
    let ids: Vec<Uuid> =
        deliveries.iter().map(|item| item["id"].as_str().unwrap().parse().unwrap()).collect();
    assert!(ids.contains(&first) && ids.contains(&second));
    let item = &deliveries[0];
    assert_eq!(item["mail_to"], json!("a@example.com"));
    assert_eq!(item["subject"], json!("Subject"));
    assert_eq!(item["body"], json!("Body"));
    assert_eq!(item["attempt"], json!(1));
    assert_eq!(item["delivery_semantics"], json!("at_least_once"));
    assert!(Uuid::parse_str(item["claim_token"].as_str().unwrap()).is_ok());

    // A second claim finds nothing: the first lease is still live.
    let (status, body) = claim(&internal, 10, 600).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["deliveries"].as_array().unwrap().len(), 0, "{body}");
}

#[sqlx::test]
async fn a_stale_token_ack_is_a_terminal_conflict(pool: PgPool) {
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let run_id = insert_run(&pool).await;
    let id = insert_pending(&pool, run_id, "a@example.com").await;
    let (_, body) = claim(&internal, 1, 600).await;
    let token: Uuid = first_delivery(&body)["claim_token"].as_str().unwrap().parse().unwrap();

    let (status, body) = ack(&internal, id, Uuid::new_v4(), "sent", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(state_of(&pool, id).await.0, "sending", "a stale ack changes nothing");

    let (status, body) = ack(&internal, id, token, "sent", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["terminal"], json!(true));
    assert_eq!(state_of(&pool, id).await.0, "sent");

    // Replaying the same ack after the claim closed is a conflict, not a rewrite.
    let (status, _) = ack(&internal, id, token, "sent", None).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[sqlx::test]
async fn an_expired_lease_is_reclaimed_and_counts_another_attempt(pool: PgPool) {
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let run_id = insert_run(&pool).await;
    let id = insert_state(&pool, run_id, "a@example.com", "sending", 1, Some(-60)).await;

    let (status, body) = claim(&internal, 10, 600).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(first_delivery(&body)["id"].as_str().unwrap().parse::<Uuid>().unwrap(), id);
    assert_eq!(first_delivery(&body)["attempt"], json!(2));
}

#[sqlx::test]
async fn an_expired_lease_cannot_ack_even_before_reclaim(pool: PgPool) {
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let run_id = insert_run(&pool).await;
    let id = insert_state(&pool, run_id, "qa@example.invalid", "sending", 1, Some(-60)).await;
    let token: Uuid =
        sqlx::query_scalar("select claim_token from notification_delivery where id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let (status, _) = ack(&internal, id, token, "sent", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "an expired lease no longer owns the delivery");
    assert_eq!(state_of(&pool, id).await.0, "sending");
}

#[sqlx::test]
async fn a_crashed_claim_at_the_attempt_cap_becomes_terminal_failed(pool: PgPool) {
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let run_id = insert_run(&pool).await;
    let id = insert_state(&pool, run_id, "a@example.com", "sending", 5, Some(-60)).await;

    let (status, body) = claim(&internal, 10, 600).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["deliveries"].as_array().unwrap().len(), 0, "{body}");
    let (state, reason, _) = state_of(&pool, id).await;
    assert_eq!((state.as_str(), reason.as_deref()), ("failed", Some("attempts_exhausted")));
}

#[sqlx::test]
async fn a_failed_ack_schedules_bounded_backoff_and_reaches_a_terminal_cap(pool: PgPool) {
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let run_id = insert_run(&pool).await;
    let id = insert_pending(&pool, run_id, "a@example.com").await;
    let (_, body) = claim(&internal, 1, 600).await;
    let token: Uuid = first_delivery(&body)["claim_token"].as_str().unwrap().parse().unwrap();

    let (status, body) = ack(&internal, id, token, "failed", Some("transport_error")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["terminal"], json!(false));
    let (state, reason, attempt) = state_of(&pool, id).await;
    assert_eq!((state.as_str(), reason.as_deref()), ("pending", Some("transport_error")));
    assert_eq!(attempt, 1);
    let due_in: f64 = sqlx::query_scalar(
        "select extract(epoch from (next_attempt_at - now()))::double precision from notification_delivery where id = $1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!((1.0..=3600.0).contains(&due_in), "backoff must be bounded, got {due_in}");

    // Drive the row to the cap with an unexpired claim, then fail once more.
    sqlx::query(
        "update notification_delivery set last_state='sending', attempt_count=5, \
         claim_token=$2, lease_expires_at=now() + interval '10 minutes' where id=$1",
    )
    .bind(id)
    .bind(token)
    .execute(&pool)
    .await
    .unwrap();
    let (status, body) = ack(&internal, id, token, "failed", Some("transport_error")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["terminal"], json!(true));
    assert_eq!(state_of(&pool, id).await.0, "failed");
}

#[sqlx::test]
async fn ack_rejects_an_unsanitized_reason(pool: PgPool) {
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let run_id = insert_run(&pool).await;
    let id = insert_pending(&pool, run_id, "a@example.com").await;
    let (_, body) = claim(&internal, 1, 600).await;
    let token: Uuid = first_delivery(&body)["claim_token"].as_str().unwrap().parse().unwrap();

    let long = "a".repeat(200);
    for reason in ["SMTP refused ops@example.com", "line\nbreak", long.as_str()] {
        let (status, body) = ack(&internal, id, token, "failed", Some(reason)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{reason}: {body}");
    }
}

#[sqlx::test]
async fn a_sent_ack_requires_positive_acceptance_of_the_claimed_recipient(pool: PgPool) {
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let run_id = insert_run(&pool).await;
    let id = insert_pending(&pool, run_id, "a@example.com").await;
    let (_, claimed) = claim(&internal, 1, 600).await;
    let token = &first_delivery(&claimed)["claim_token"];
    for accepted in [json!([]), json!(["other@example.com"])] {
        let (status, body) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &format!("/internal/notification-deliveries/{id}/ack"),
            Some(INTERNAL_TOKEN),
            json!({"token":token,"outcome":"sent","accepted_recipients":accepted}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(state_of(&pool, id).await.0, "sending");
    }
}

#[sqlx::test]
async fn the_outbox_enforces_identity_and_lease_invariants(pool: PgPool) {
    let run_id = insert_run(&pool).await;
    insert_pending(&pool, run_id, "a@example.com").await;
    let duplicate = sqlx::query(
        "insert into notification_delivery \
         (run_id, rule_id, event, source_id, mail_to, subject, body) \
         values ($1, 'rule', 'run.succeeded', gen_random_uuid(), 'a@example.com', 'Subject', 'Body')",
    )
    .bind(run_id)
    .execute(&pool)
    .await;
    assert!(duplicate.is_err(), "the (run, rule, mail_to) identity is unique");

    let missing_lease = sqlx::query(
        "insert into notification_delivery \
         (run_id, rule_id, event, source_id, mail_to, subject, body, last_state) \
         values ($1, 'rule', 'run.succeeded', gen_random_uuid(), 'b@example.com', 'Subject', 'Body', 'sending')",
    )
    .bind(run_id)
    .execute(&pool)
    .await;
    assert!(missing_lease.is_err(), "a sending row must carry a token and a lease");
}

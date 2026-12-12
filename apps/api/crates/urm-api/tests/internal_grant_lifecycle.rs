//! Grant stage preparation and recipient identities through the canonical queue.
//! Each case creates its own notice window on the current schema.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, Row as _};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

#[path = "common/access_commands.rs"]
mod access_commands;
mod common;
#[path = "common/process_execution.rs"]
mod process_execution;

const INTERNAL_TOKEN: &str = "test-internal-grant-token-long-enough";

struct GrantIds {
    source: Uuid,
    person: Uuid,
    grant: Uuid,
    window: Uuid,
    actor: Uuid,
}

struct AccessSubject {
    source: sqlx::types::Uuid,
    person: sqlx::types::Uuid,
    account: sqlx::types::Uuid,
    group: sqlx::types::Uuid,
}

async fn seed_subject(pool: &sqlx::PgPool, mail: Option<&str>) -> AccessSubject {
    let suffix = common::unique_suffix();
    let source_id = common::insert_source_with_config(
        pool,
        &format!("test.grant_lifecycle.{suffix}"),
        json!({"allow_writes": true}),
    )
    .await;

    let person_id: sqlx::types::Uuid = sqlx::query(
        "insert into person (primary_source_id, display_name) values ($1, $2) returning id",
    )
    .bind(source_id)
    .bind(format!("Lifecycle Person {suffix}"))
    .fetch_one(pool)
    .await
    .expect("inserting the person succeeds")
    .get("id");

    let attributes = match mail {
        Some(mail) => json!({ "mail": mail }),
        None => json!({}),
    };
    let account_id: sqlx::types::Uuid = sqlx::query(
        "insert into account (source_id, external_id, person_id, attributes, locator_dn) \
         values ($1, $2, $3, $4::jsonb, $5) returning id",
    )
    .bind(source_id)
    .bind(Uuid::new_v4().to_string())
    .bind(person_id)
    .bind(serde_json::to_string(&attributes).expect("attributes serialize"))
    .bind(format!("cn=lifecycle-{suffix},dc=example"))
    .fetch_one(pool)
    .await
    .expect("inserting the account succeeds")
    .get("id");

    let group_id: sqlx::types::Uuid = sqlx::query(
        "insert into directory_group (source_id, external_id, locator_dn, attributes) values ($1, $2, $3, '{\"membership_support\":\"member_dn\"}') returning id",
    )
    .bind(source_id)
    .bind(Uuid::new_v4().to_string())
    .bind(format!("cn=lifecycle-group-{suffix},dc=example"))
    .fetch_one(pool)
    .await
    .expect("inserting the group succeeds")
    .get("id");

    AccessSubject { source: source_id, person: person_id, account: account_id, group: group_id }
}

fn stage(id: &str, source: Uuid, timing: Value, recipients: Value) -> Value {
    let mut value = json!({"id": id, "source_id": source,
        "subject": "Access {group_external_id}",
        "body": "{person_display_name}: {expiry} ({days})"});
    value["timing"] = timing;
    value["recipients"] = recipients;
    value
}

/// Creates the grant through the canonical internal writer, then shapes the
/// scenario's notice window and revocation.
///
/// The writer refuses a non-future expiry, and an inserted notice window admits
/// only the current -> retired transition, so a scenario with a passed or an
/// absent expiry retires the writer's live window and inserts the window it
/// describes. `access_grant.expires_at` follows the same value, and revocation
/// is the state a later manual revoke records.
async fn seed_grant(
    pool: &PgPool,
    expires_in: Option<Duration>,
    mail: Option<&str>,
    revoked: bool,
    stage_specs: Vec<(&str, Value, Value)>,
) -> GrantIds {
    let AccessSubject { source, person, account, group } = seed_subject(pool, mail).await;
    let notice_source = common::insert_notify_source(
        pool,
        &format!("test.grant_lifecycle.notify.{}", common::unique_suffix()),
    )
    .await;
    let public = common::router_with_fixture_pool(pool.clone()).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&public, pool, "urm-admin").await;
    process_execution::managed_directory(pool, &public, &cookie, actor, source, account, group)
        .await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let live_expiry = (OffsetDateTime::now_utc() + Duration::hours(1))
        .format(&Rfc3339)
        .expect("the live expiry is an RFC 3339 instant");
    let (status, command) = access_commands::accept(
        pool,
        &internal,
        INTERNAL_TOKEN,
        actor,
        "access.grant",
        json!({
            "person_id": person,
            "account_id": account.to_string(),
            "group_id": group.to_string(),
            "expires_at": live_expiry,
            "notice_policy": {"stages": []},
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{command}");
    let grant: Uuid =
        command["grant_ids"][0].as_str().expect("the writer returns one grant").parse().unwrap();
    let expires_at = expires_in.map(|offset| OffsetDateTime::now_utc() + offset);
    sqlx::query("update grant_notice_window set current=false where grant_id=$1")
        .bind(grant)
        .execute(pool)
        .await
        .expect("the writer's live window is retired");
    sqlx::query(
        "update access_grant set expires_at=$2, revoked_at=case when $3 then now() else null end \
         where id=$1",
    )
    .bind(grant)
    .bind(expires_at)
    .bind(revoked)
    .execute(pool)
    .await
    .expect("the scenario expiry and revocation apply");
    let stages: Vec<_> = stage_specs
        .into_iter()
        .map(|(id, timing, recipients)| stage(id, notice_source, timing, recipients))
        .collect();
    let window: Uuid = sqlx::query_scalar(
        "insert into grant_notice_window (grant_id, expires_at, policy) values ($1,$2,$3) returning id",
    ).bind(grant).bind(expires_at).bind(json!({"stages": stages}))
        .fetch_one(pool).await.expect("window insert");
    insert_stages(pool, window, notice_source, &stages).await;
    GrantIds { source, person, grant, window, actor }
}

async fn insert_stages(pool: &PgPool, window: Uuid, source: Uuid, stages: &[Value]) {
    for (position, stage) in stages.iter().enumerate() {
        sqlx::query(
            "insert into grant_notice_stage (window_id,stage_id,position,timing_kind,offset_seconds, \
             source_id,recipients,subject,body) values ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
        ).bind(window).bind(stage["id"].as_str().unwrap()).bind(i32::try_from(position).unwrap())
            .bind(stage["timing"]["kind"].as_str().unwrap())
            .bind(stage["timing"]["offset_seconds"].as_i64()).bind(source)
            .bind(&stage["recipients"]).bind(stage["subject"].as_str().unwrap())
            .bind(stage["body"].as_str().unwrap()).execute(pool).await.expect("stage insert");
    }
}

fn before(seconds: i64) -> Value {
    json!({"kind":"before_expiry", "offset_seconds": seconds})
}
fn expired() -> Value {
    json!({"kind":"expired"})
}
fn holder() -> Value {
    json!({"kind":"holder"})
}
fn manager() -> Value {
    json!({"kind":"manager"})
}

async fn prepare(router: &Router) -> Value {
    let (status, body) = common::request_with_bearer_and_body(
        router,
        "POST",
        "/internal/grants/notices/prepare",
        Some(INTERNAL_TOKEN),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["queued"].is_u64() && body["skipped"].is_u64(), "{body}");
    assert_eq!(body.as_object().unwrap().len(), 2, "no recipient payload enters Temporal");
    body
}

async fn deliveries(pool: &PgPool, window: Uuid) -> Vec<Value> {
    sqlx::query_scalar(
        "select jsonb_build_object('id',id,'stage_id',stage_id,'recipient_key',recipient_key, \
         'mail_to',mail_to,'state',last_state,'reason',last_reason,'sent_at',sent_at, \
          'subject',subject,'body',body) \
         from notification_delivery where window_id=$1 order by stage_id,recipient_key",
    )
    .bind(window)
    .fetch_all(pool)
    .await
    .expect("identities read")
}

async fn claim(router: &Router) -> Value {
    let (status, body) = common::request_with_bearer_and_body(
        router,
        "POST",
        "/internal/notification-deliveries/claim",
        Some(INTERNAL_TOKEN),
        json!({"batch":100,"lease_seconds":600}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn ack(router: &Router, delivery: &Value, outcome: &str) -> (StatusCode, Value) {
    let mut body = json!({"token":delivery["claim_token"],"outcome":outcome});
    if outcome == "sent" {
        body["accepted_recipients"] = json!([delivery["mail_to"]]);
    }
    if outcome == "failed" {
        body["reason"] = json!("transport_error");
    }
    common::request_with_bearer_and_body(
        router,
        "POST",
        &format!("/internal/notification-deliveries/{}/ack", delivery["id"].as_str().unwrap()),
        Some(INTERNAL_TOKEN),
        body,
    )
    .await
}

#[sqlx::test]
async fn a_grant_inside_the_reminder_window_is_due_for_reminder(pool: PgPool) {
    let fixture = seed_grant(
        &pool,
        Some(Duration::days(2)),
        Some("reminder@example.org"),
        false,
        vec![("reminder", before(259_200), holder())],
    )
    .await;
    let router = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    assert_eq!(prepare(&router).await["queued"], 1);
    let rows = deliveries(&pool, fixture.window).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["mail_to"], "reminder@example.org");
    assert_eq!(rows[0]["stage_id"], "reminder");
    assert!(
        rows[0]["body"].as_str().unwrap().ends_with("(3)"),
        "days retains the configured lead, not a shorter countdown"
    );
    let (person, expiry): (String, OffsetDateTime) = sqlx::query_as(
        "select p.display_name,w.expires_at from person p join access_grant g on g.person_id=p.id join grant_notice_window w on w.grant_id=g.id where w.id=$1",
    ).bind(fixture.window).fetch_one(&pool).await.unwrap();
    assert_eq!(
        rows[0]["body"],
        format!("{person}: {} (3)", expiry.date()),
        "expiry preserves the original date-only letter value"
    );
    assert!(!rows[0]["body"].as_str().unwrap().contains('{'), "fixed placeholders render");
}

#[sqlx::test]
async fn a_grant_past_expiry_is_due_for_expired(pool: PgPool) {
    let fixture = seed_grant(
        &pool,
        Some(Duration::hours(-1)),
        Some("late@example.org"),
        false,
        vec![("expired", expired(), holder())],
    )
    .await;
    let router = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    assert_eq!(prepare(&router).await["queued"], 1);
    assert_eq!(deliveries(&pool, fixture.window).await[0]["stage_id"], "expired");
}

#[sqlx::test]
async fn an_indefinite_grant_is_not_due_for_a_notice(pool: PgPool) {
    let fixture = seed_grant(
        &pool,
        None,
        Some("indefinite@example.org"),
        false,
        vec![("reminder", before(259_200), holder()), ("expired", expired(), holder())],
    )
    .await;
    let router = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    assert_eq!(prepare(&router).await["queued"], 0);
    assert!(deliveries(&pool, fixture.window).await.is_empty());
}

#[sqlx::test]
async fn a_revoked_grant_inside_its_window_is_not_due_for_a_reminder(pool: PgPool) {
    let fixture = seed_grant(
        &pool,
        Some(Duration::days(2)),
        Some("revoked@example.org"),
        true,
        vec![("reminder", before(259_200), holder())],
    )
    .await;
    let router = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    assert_eq!(prepare(&router).await["queued"], 0);
    assert!(deliveries(&pool, fixture.window).await.is_empty());
}

#[sqlx::test]
async fn an_expired_revoked_grant_is_still_due_for_its_expiry_notice(pool: PgPool) {
    let fixture = seed_grant(
        &pool,
        Some(Duration::hours(-1)),
        Some("revoked-expired@example.org"),
        true,
        vec![("expired", expired(), holder())],
    )
    .await;
    let router = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    assert_eq!(prepare(&router).await["queued"], 1);
    let claimed = claim(&router).await;
    assert_eq!(ack(&router, &claimed["deliveries"][0], "sent").await.0, StatusCode::OK);
    assert_eq!(prepare(&router).await["queued"], 0);
    assert_eq!(deliveries(&pool, fixture.window).await[0]["state"], "sent");
}

#[sqlx::test]
async fn a_late_expiry_yields_one_expired_notice_not_a_stale_reminder(pool: PgPool) {
    let fixture = seed_grant(
        &pool,
        Some(Duration::hours(-1)),
        Some("late@example.org"),
        false,
        vec![("reminder", before(259_200), holder()), ("expired", expired(), holder())],
    )
    .await;
    let router = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    assert_eq!(prepare(&router).await["queued"], 1);
    let rows = deliveries(&pool, fixture.window).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["stage_id"], "expired");
}

#[sqlx::test]
async fn sent_notices_are_not_due_again_and_stale_ack_is_conflict(pool: PgPool) {
    let fixture = seed_grant(
        &pool,
        Some(Duration::days(2)),
        Some("person@example.org"),
        false,
        vec![("reminder", before(259_200), holder())],
    )
    .await;
    let router = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    prepare(&router).await;
    let claimed = claim(&router).await;
    let delivery = &claimed["deliveries"][0];
    assert_eq!(delivery["delivery_semantics"], "safe_retry");
    assert_eq!(ack(&router, delivery, "sent").await.0, StatusCode::OK);
    assert_eq!(ack(&router, delivery, "sent").await.0, StatusCode::CONFLICT);
    assert_eq!(prepare(&router).await["queued"], 0);
    assert_eq!(deliveries(&pool, fixture.window).await[0]["state"], "sent");
}

#[sqlx::test]
async fn repeated_concurrent_preparation_and_claim_keep_one_recipient_identity(pool: PgPool) {
    let fixture = seed_grant(
        &pool,
        Some(Duration::hours(1)),
        Some("person@example.org"),
        false,
        vec![("reminder", before(7200), holder())],
    )
    .await;
    let router = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (first, second) = tokio::join!(prepare(&router), prepare(&router));
    assert_eq!(first["queued"].as_u64().unwrap() + second["queued"].as_u64().unwrap(), 1);
    assert_eq!(deliveries(&pool, fixture.window).await.len(), 1);
    let (first, second) = tokio::join!(claim(&router), claim(&router));
    assert_eq!(
        first["deliveries"].as_array().unwrap().len()
            + second["deliveries"].as_array().unwrap().len(),
        1
    );
}

#[sqlx::test]
async fn no_address_stays_visible_pending_without_being_claimed(pool: PgPool) {
    let fixture = seed_grant(
        &pool,
        Some(Duration::hours(1)),
        None,
        false,
        vec![("reminder", before(7200), holder())],
    )
    .await;
    let router = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    assert_eq!(prepare(&router).await["queued"], 0);
    let rows = deliveries(&pool, fixture.window).await;
    assert_eq!(rows.len(), 1, "an unresolved recipient remains visible");
    assert_eq!(rows[0]["mail_to"], Value::Null);
    assert_eq!(rows[0]["state"], "pending");
    assert!(claim(&router).await["deliveries"].as_array().unwrap().is_empty());
}

#[sqlx::test]
async fn unresolved_batch_cannot_starve_a_later_deliverable_identity(pool: PgPool) {
    for _ in 0..100 {
        seed_grant(
            &pool,
            Some(Duration::hours(-2)),
            None,
            false,
            vec![("expired", expired(), holder())],
        )
        .await;
    }
    let deliverable = seed_grant(
        &pool,
        Some(Duration::hours(-1)),
        Some("deliverable@example.org"),
        false,
        vec![("expired", expired(), holder())],
    )
    .await;
    let router = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    assert_eq!(prepare(&router).await["queued"], 0);
    assert_eq!(
        prepare(&router).await["queued"],
        1,
        "fresh work progresses beyond a full unresolved batch"
    );
    assert_eq!(
        deliveries(&pool, deliverable.window).await[0]["mail_to"],
        "deliverable@example.org"
    );
    let claimed = claim(&router).await;
    assert_eq!(claimed["deliveries"].as_array().unwrap().len(), 1);
}

#[sqlx::test]
async fn unresolved_batches_rotate_after_an_existing_recipient_is_repaired(pool: PgPool) {
    let mut last = None;
    for _ in 0..200 {
        last = Some(
            seed_grant(
                &pool,
                Some(Duration::hours(-1)),
                None,
                false,
                vec![("expired", expired(), holder())],
            )
            .await,
        );
    }
    let fixture = last.unwrap();
    let router = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    assert_eq!(prepare(&router).await["skipped"], 100);
    assert_eq!(prepare(&router).await["skipped"], 100);
    sqlx::query(
        "update account set attributes='{\"mail\":\"repaired@example.test\"}' where person_id=$1",
    )
    .bind(fixture.person)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(prepare(&router).await["queued"], 0);
    assert_eq!(
        prepare(&router).await["queued"],
        1,
        "oldest-update rotation reaches repaired existing work in the second batch"
    );
    assert_eq!(deliveries(&pool, fixture.window).await[0]["mail_to"], "repaired@example.test");
}

#[sqlx::test]
async fn non_day_offset_renders_fractional_configured_days(pool: PgPool) {
    let fixture = seed_grant(
        &pool,
        Some(Duration::hours(1)),
        Some("holder@example.test"),
        false,
        vec![("hours", before(7200), holder())],
    )
    .await;
    let router = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    assert_eq!(prepare(&router).await["queued"], 1);
    let rows = deliveries(&pool, fixture.window).await;
    assert!(
        rows[0]["body"].as_str().unwrap().ends_with("(0.08333333333333333)"),
        "a two-hour offset is one twelfth of a day, not a truncated countdown"
    );
}

#[sqlx::test]
async fn a_missing_address_can_resolve_later_and_is_pinned_at_authorization(pool: PgPool) {
    let fixture = seed_grant(
        &pool,
        Some(Duration::hours(1)),
        None,
        false,
        vec![("reminder", before(7200), holder())],
    )
    .await;
    let router = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    prepare(&router).await;
    sqlx::query(
        "update account set attributes='{\"mail\":\"resolved@example.org\"}' where person_id=$1",
    )
    .bind(fixture.person)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("update notification_delivery set next_attempt_at=now() where window_id=$1")
        .bind(fixture.window)
        .execute(&pool)
        .await
        .unwrap();
    prepare(&router).await;
    let claimed = claim(&router).await;
    assert_eq!(claimed["deliveries"][0]["mail_to"], "resolved@example.org");
    sqlx::query(
        "update account set attributes='{\"mail\":\"changed@example.org\"}' where person_id=$1",
    )
    .bind(fixture.person)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(ack(&router, &claimed["deliveries"][0], "sent").await.0, StatusCode::OK);
    assert_eq!(deliveries(&pool, fixture.window).await[0]["mail_to"], "resolved@example.org");
}

#[sqlx::test]
async fn definite_failure_retries_with_same_identity_but_uncertain_never_resends(pool: PgPool) {
    let fixture = seed_grant(
        &pool,
        Some(Duration::hours(1)),
        Some("person@example.org"),
        false,
        vec![("reminder", before(7200), holder())],
    )
    .await;
    let router = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    prepare(&router).await;
    let claimed = claim(&router).await;
    let delivery = &claimed["deliveries"][0];
    assert_eq!(ack(&router, delivery, "failed").await.0, StatusCode::OK);
    sqlx::query("update notification_delivery set next_attempt_at=now() where window_id=$1")
        .bind(fixture.window)
        .execute(&pool)
        .await
        .unwrap();
    let retry = claim(&router).await;
    let retried = &retry["deliveries"][0];
    assert_eq!(retried["id"], delivery["id"]);
    assert_ne!(retried["claim_token"], delivery["claim_token"]);
    assert_eq!(ack(&router, delivery, "sent").await.0, StatusCode::CONFLICT);
    assert_eq!(ack(&router, retried, "uncertain").await.0, StatusCode::OK);
    assert_eq!(prepare(&router).await["queued"], 0);
    assert!(claim(&router).await["deliveries"].as_array().unwrap().is_empty());
    assert_eq!(deliveries(&pool, fixture.window).await[0]["state"], "uncertain");
}

#[sqlx::test]
async fn lost_safe_retry_lease_becomes_uncertain_not_reclaimed(pool: PgPool) {
    let fixture = seed_grant(
        &pool,
        Some(Duration::hours(1)),
        Some("person@example.org"),
        false,
        vec![("reminder", before(7200), holder())],
    )
    .await;
    let router = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    prepare(&router).await;
    claim(&router).await;
    sqlx::query("update notification_delivery set lease_expires_at=now()-interval '1 second' where window_id=$1")
        .bind(fixture.window).execute(&pool).await.unwrap();
    assert!(claim(&router).await["deliveries"].as_array().unwrap().is_empty());
    assert_eq!(deliveries(&pool, fixture.window).await[0]["state"], "uncertain");
}

#[sqlx::test]
async fn all_old_notice_resources_are_removed_and_prepare_requires_token(pool: PgPool) {
    let router = common::internal_router(pool, INTERNAL_TOKEN);
    for path in ["/internal/grants/due", "/internal/grants/notices/prepare"] {
        if path.ends_with("prepare") {
            let (status, _) =
                common::request_with_bearer_and_body(&router, "POST", path, None, json!({})).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        } else {
            let (status, _) =
                common::request_with_bearer(&router, path, Some(INTERNAL_TOKEN)).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
        }
    }
    for action in ["reminded", "expiry-notified", "release-reminder", "release-expiry"] {
        let (status, _) = common::request_with_bearer_and_body(
            &router,
            "POST",
            &format!("/internal/grants/{}/{action}", Uuid::new_v4()),
            Some(INTERNAL_TOKEN),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    let (status, _) = common::request_with_bearer_and_body(
        &router,
        "POST",
        "/internal/grants/notices/prepare",
        Some(INTERNAL_TOKEN),
        json!({"address":"not-input@example.org"}),
    )
    .await;
    assert!(status.is_client_error());
}

async fn link_manager(pool: &PgPool, fixture: &GrantIds, mail: Option<&str>) {
    let manager: Uuid = sqlx::query_scalar(
        "insert into person(primary_source_id,display_name) values($1,'Manager') returning id",
    )
    .bind(fixture.source)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into account(source_id,external_id,person_id,attributes,locator_dn) values($1,$2,$3,$4,$5)",
    )
    .bind(fixture.source)
    .bind(Uuid::new_v4().to_string())
    .bind(manager)
    .bind(mail.map_or_else(|| json!({}), |mail| json!({"mail":mail})))
    .bind(format!("cn=manager-{},dc=example", common::unique_suffix()))
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("insert into person_manager(person_id,manager_person_id) values($1,$2)")
        .bind(fixture.person)
        .bind(manager)
        .execute(pool)
        .await
        .unwrap();
}

#[sqlx::test]
async fn person_and_manager_notices_have_their_own_leads_and_addresses(pool: PgPool) {
    let fixture = seed_grant(
        &pool,
        Some(Duration::hours(1)),
        Some("holder@example.org"),
        false,
        vec![
            ("holder", before(7200), holder()),
            ("manager", before(10800), manager()),
            ("later", before(60), holder()),
        ],
    )
    .await;
    link_manager(&pool, &fixture, Some("manager@example.org")).await;
    let router = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    assert_eq!(prepare(&router).await["queued"], 2);
    let rows = deliveries(&pool, fixture.window).await;
    assert_eq!(rows[0]["stage_id"], "holder");
    assert_eq!(rows[0]["mail_to"], "holder@example.org");
    assert_eq!(rows[1]["stage_id"], "manager");
    assert_eq!(rows[1]["mail_to"], "manager@example.org");
}

#[sqlx::test]
async fn manager_without_address_or_link_stays_visible_without_invented_mail(pool: PgPool) {
    for linked in [false, true] {
        let fixture = seed_grant(
            &pool,
            Some(Duration::hours(1)),
            None,
            false,
            vec![("manager", before(7200), manager())],
        )
        .await;
        if linked {
            link_manager(&pool, &fixture, None).await;
        }
        let router = common::internal_router(pool.clone(), INTERNAL_TOKEN);
        assert_eq!(prepare(&router).await["queued"], 0);
        let rows = deliveries(&pool, fixture.window).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["mail_to"], Value::Null);
        assert_eq!(rows[0]["state"], "pending");
    }
}

#[sqlx::test]
async fn zero_offset_has_no_before_expiry_interval_and_empty_policy_has_no_mail(pool: PgPool) {
    let zero = seed_grant(
        &pool,
        Some(Duration::seconds(1)),
        Some("person@example.org"),
        false,
        vec![("zero", before(0), holder())],
    )
    .await;
    let empty =
        seed_grant(&pool, Some(Duration::hours(-1)), Some("person@example.org"), false, vec![])
            .await;
    let router = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    assert_eq!(prepare(&router).await["queued"], 0);
    assert!(deliveries(&pool, zero.window).await.is_empty());
    assert!(deliveries(&pool, empty.window).await.is_empty());
}

#[sqlx::test]
async fn explicit_recipient_partial_outcomes_have_independent_tokens(pool: PgPool) {
    let fixture = seed_grant(
        &pool,
        Some(Duration::hours(1)),
        None,
        false,
        vec![(
            "list",
            before(7200),
            json!({"kind":"addresses","addresses":["one@example.org","two@example.org"]}),
        )],
    )
    .await;
    let router = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    assert_eq!(prepare(&router).await["queued"], 2);
    let claimed = claim(&router).await;
    let items = claimed["deliveries"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_ne!(items[0]["claim_token"], items[1]["claim_token"]);
    assert_eq!(ack(&router, &items[0], "sent").await.0, StatusCode::OK);
    assert_eq!(ack(&router, &items[1], "uncertain").await.0, StatusCode::OK);
    let rows = deliveries(&pool, fixture.window).await;
    assert_eq!(rows.iter().filter(|row| row["state"] == "sent").count(), 1);
    assert_eq!(rows.iter().filter(|row| row["state"] == "uncertain").count(), 1);
    assert_eq!(prepare(&router).await["queued"], 0);
}

#[sqlx::test]
async fn manual_revoke_invalidates_unclaimed_reminder_without_cancelling_authorized_send(
    pool: PgPool,
) {
    let fixture = seed_grant(
        &pool,
        Some(Duration::hours(1)),
        Some("holder@example.org"),
        false,
        vec![("reminder", before(7200), holder()), ("manager", before(7200), manager())],
    )
    .await;
    link_manager(&pool, &fixture, Some("manager@example.org")).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    prepare(&internal).await;
    let (status, claimed) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/notification-deliveries/claim",
        Some(INTERNAL_TOKEN),
        json!({"batch":1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = access_commands::accept(
        &pool,
        &internal,
        INTERNAL_TOKEN,
        fixture.actor,
        "access.revoke",
        json!({"person_id":fixture.person,"scope":"grant","grant_id":fixture.grant}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(ack(&internal, &claimed["deliveries"][0], "sent").await.0, StatusCode::OK);
    let rows = deliveries(&pool, fixture.window).await;
    assert_eq!(rows.iter().filter(|row| row["state"] == "sent").count(), 1);
    assert_eq!(rows.iter().filter(|row| row["state"] == "invalidated").count(), 1);
}

#[sqlx::test]
async fn renewal_invalidates_unclaimed_old_work_and_old_ack_never_rewrites_new_window(
    pool: PgPool,
) {
    let fixture = seed_grant(
        &pool,
        Some(Duration::hours(1)),
        None,
        false,
        vec![(
            "list",
            before(7200),
            json!({"kind":"addresses","addresses":["one@example.org","two@example.org"]}),
        )],
    )
    .await;
    sqlx::query("update access_grant set apply_state='recorded' where id=$1")
        .bind(fixture.grant)
        .execute(&pool)
        .await
        .unwrap();
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    prepare(&internal).await;
    let (status, claimed) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/notification-deliveries/claim",
        Some(INTERNAL_TOKEN),
        json!({"batch":1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let new_expiry = (OffsetDateTime::now_utc() + Duration::hours(2))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let policy: Value = sqlx::query_scalar("select policy from grant_notice_window where id=$1")
        .bind(fixture.window)
        .fetch_one(&pool)
        .await
        .unwrap();
    let (status, renewed) = access_commands::accept(
        &pool,
        &internal,
        INTERNAL_TOKEN,
        fixture.actor,
        "access.renew",
        json!({"person_id":fixture.person,"grant_id":fixture.grant,
               "expires_at":new_expiry,"notice_policy":policy}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{renewed}");
    let new_window: Uuid =
        sqlx::query_scalar("select id from grant_notice_window where grant_id=$1 and current")
            .bind(fixture.grant)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_ne!(new_window, fixture.window);
    let policy_before: Value =
        sqlx::query_scalar("select policy from grant_notice_window where id=$1")
            .bind(new_window)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(ack(&internal, &claimed["deliveries"][0], "sent").await.0, StatusCode::OK);
    assert_eq!(ack(&internal, &claimed["deliveries"][0], "sent").await.0, StatusCode::CONFLICT);
    let old_rows = deliveries(&pool, fixture.window).await;
    assert_eq!(old_rows.iter().filter(|row| row["state"] == "sent").count(), 1);
    assert_eq!(old_rows.iter().filter(|row| row["state"] == "invalidated").count(), 1);
    let policy_after: Value =
        sqlx::query_scalar("select policy from grant_notice_window where id=$1")
            .bind(new_window)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(policy_after, policy_before);
    assert!(
        deliveries(&pool, new_window).await.is_empty(),
        "old acknowledgement cannot stamp new identities"
    );
}

#[sqlx::test]
async fn public_notices_share_grant_read_rbac_and_exclude_delivery_secrets(pool: PgPool) {
    let fixture = seed_grant(
        &pool,
        Some(Duration::hours(1)),
        None,
        false,
        vec![("holder", before(7200), holder())],
    )
    .await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    prepare(&internal).await;
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let path = format!("/api/people/{}/grants/{}/notices", fixture.person, fixture.grant);
    common::assert_unauthorized(&router, "GET", &path).await;
    for role in ["urm-admin", "urm-operator", "urm-readonly"] {
        let cookie = common::authenticated_cookie(&router, &pool, role).await;
        let page = common::get_ok(&router, &path, &cookie).await;
        let items = page["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        let item = &items[0];
        assert_eq!(item["current"], true);
        assert_eq!(item["mail_to"], Value::Null);
        assert_eq!(item["state"], "pending");
        for name in ["claim_token", "body", "subject", "source_id", "last_error"] {
            assert!(item.get(name).is_none(), "public evidence excludes {name}");
        }
        let other = format!("/api/people/{}/grants/{}/notices", Uuid::new_v4(), fixture.grant);
        let (status, _) = common::request(&router, "GET", &other, Some(&cookie), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}

#[sqlx::test]
async fn notice_cursor_keeps_current_outcomes_first_without_truncating_archive(pool: PgPool) {
    let ids: Vec<_> = (0..20).map(|index| format!("stage-{index}")).collect();
    let recipients = json!({"kind":"addresses","addresses":
        (0..100).map(|index|format!("recipient-{index}@example.test")).collect::<Vec<_>>()});
    let fixture = seed_grant(
        &pool,
        Some(Duration::hours(-1)),
        None,
        false,
        ids.iter().map(|id| (id.as_str(), expired(), recipients.clone())).collect(),
    )
    .await;
    sqlx::query("insert into notification_delivery(window_id,stage_id,recipient_key,source_id,mail_to,subject,body,delivery_semantics) select s.window_id,s.stage_id,'address:'||lower(address),s.source_id,address,s.subject,s.body,'safe_retry' from grant_notice_stage s cross join lateral jsonb_array_elements_text(s.recipients->'addresses') address where s.window_id=$1")
        .bind(fixture.window).execute(&pool).await.unwrap();
    let source: Uuid =
        sqlx::query_scalar("select source_id from grant_notice_stage where window_id=$1 limit 1")
            .bind(fixture.window)
            .fetch_one(&pool)
            .await
            .unwrap();
    sqlx::query("update grant_notice_window set current=false where id=$1")
        .bind(fixture.window)
        .execute(&pool)
        .await
        .unwrap();
    let policy = json!({"stages":[stage("current",source,expired(),
        json!({"kind":"addresses","addresses":["current@example.test"]}))]});
    let current: Uuid = sqlx::query_scalar("insert into grant_notice_window(grant_id,expires_at,policy) select grant_id,expires_at,$2 from grant_notice_window where id=$1 returning id")
        .bind(fixture.window).bind(policy).fetch_one(&pool).await.unwrap();
    sqlx::query("insert into grant_notice_stage(window_id,stage_id,position,timing_kind,source_id,recipients,subject,body) values($1,'current',0,'expired',$2,'{\"kind\":\"addresses\",\"addresses\":[\"current@example.test\"]}','Subject','Body')")
        .bind(current).bind(source).execute(&pool).await.unwrap();
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    assert_eq!(prepare(&internal).await["queued"], 1);
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let path = format!("/api/people/{}/grants/{}/notices", fixture.person, fixture.grant);
    let first = common::get_ok(&router, &path, &cookie).await;
    let items = first["items"].as_array().unwrap();
    assert_eq!(items.len(), 2000);
    assert_eq!(items[0]["window_id"], current.to_string());
    assert_eq!(items[0]["current"], true);
    let after = items.last().unwrap()["id"].as_str().unwrap();
    let second = common::get_ok(&router, &format!("{path}?after={after}"), &cookie).await;
    let tail = second["items"].as_array().unwrap();
    assert_eq!(tail.len(), 1, "the final archived identity remains accessible");
    assert_eq!(tail[0]["current"], false);
    assert!(!items.iter().any(|item| item["id"] == tail[0]["id"]));
}

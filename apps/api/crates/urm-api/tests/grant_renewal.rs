//! Renewal moves a live grant strictly forward and archives its immutable
//! notice window. Recorded evidence remains in the old window; the replacement
//! starts without delivery results. Renewal history stays append-only.
//! Expired, revoked, failed and retired-person grants cannot renew.
//! Tests cover no-op time precision, explicit policy retention/disable/null, FK pin release,
//! and recipient/window fencing before and after delivery authorization.

use std::time::Duration as StdDuration;

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, Row as _};
use time::{Duration, OffsetDateTime, UtcOffset};

#[path = "common/access_commands.rs"]
mod access_commands;
mod common;
#[path = "common/process_execution.rs"]
mod process_execution;

/// The worker's internal bearer; the tests call the lifecycle endpoints with it
/// directly, the same way `internal_grant_lifecycle.rs` does.
const INTERNAL_TOKEN: &str = "test-grant-renewal-internal-token-long-enough";

/// The ids one scenario threads through: the person, the grant and the pinned
/// notice transport. All three end in `_id` because that is what they are; the
/// shared suffix is the point, not a naming accident.
#[allow(clippy::struct_field_names)]
struct Fixture {
    person_id: sqlx::types::Uuid,
    grant_id: sqlx::types::Uuid,
    notice_source_id: sqlx::types::Uuid,
}

struct GrantTarget {
    person: uuid::Uuid,
    account: uuid::Uuid,
    group: uuid::Uuid,
    source: uuid::Uuid,
}

/// Pending apply is an accepted live command, unlike retained historical notice
/// evidence. Its grant and notice window must carry the same immutable origin.
async fn seed_pending_grant(
    pool: &PgPool,
    public: &Router,
    actor: uuid::Uuid,
    cookie: &str,
    target: GrantTarget,
    expires_at: OffsetDateTime,
    notice_policy: Value,
) -> uuid::Uuid {
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    process_execution::managed_directory(
        pool,
        public,
        cookie,
        actor,
        target.source,
        target.account,
        target.group,
    )
    .await;
    let (status, command) = access_commands::accept(
        pool,
        &internal,
        INTERNAL_TOKEN,
        actor,
        "access.grant",
        json!({"person_id":target.person,"account_id":target.account,"group_id":target.group,
        "expires_at":expiry(expires_at),"notice_policy":notice_policy}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{command}");
    let grant_id = command["grant_ids"][0].as_str().unwrap().parse().unwrap();
    let origin: uuid::Uuid = sqlx::query_scalar("select g.process_command_id from access_grant g join grant_notice_window w on w.grant_id=g.id and w.current where g.id=$1 and w.process_command_id=g.process_command_id and g.apply_state='pending'")
        .bind(grant_id).fetch_one(pool).await.unwrap();
    assert_eq!(
        json!(origin),
        command["command_id"],
        "pending grant and window belong to the accepted live command"
    );
    grant_id
}

/// The provider capabilities are retained for the domain writer, not exposed as
/// raw membership actions to a process author.
async fn seed_directory(pool: &PgPool, suffix: &str) -> uuid::Uuid {
    common::register_provider(pool, "directory.ldap", json!({"type":"object"})).await;
    for action in ["directory.add_to_groups", "directory.remove_from_groups"] {
        common::register_action(pool, "test-source-fixture", action, json!({"type":"object"}))
            .await;
    }
    common::insert_source_with_config(
        pool,
        &format!("test.grant_renewal.{suffix}"),
        json!({"allow_writes":true}),
    )
    .await
}

/// A person with one account and one group, plus one grant whose window,
/// threshold, directory state, revocation and retirement are all caller-chosen.
async fn seed(
    pool: &PgPool,
    public: &Router,
    actor: uuid::Uuid,
    cookie: &str,
    expires_in: Duration,
    holder_lead_days: i32,
    apply_state: &str,
    revoked: bool,
    retired: bool,
) -> Fixture {
    let suffix = common::unique_suffix();
    let source_id = seed_directory(pool, &suffix).await;
    let notice_source_id =
        common::insert_notify_source(pool, &format!("test.grant_renewal.notify.{suffix}")).await;

    let person_id: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into person (primary_source_id, display_name) values ($1, $2) returning id",
    )
    .bind(source_id)
    .bind(format!("Renewal Person {suffix}"))
    .fetch_one(pool)
    .await
    .expect("inserting the person succeeds");

    let account_id: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into account (source_id, external_id, person_id, attributes) \
         values ($1, $2, $3, '{}'::jsonb) returning id",
    )
    .bind(source_id)
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(person_id)
    .fetch_one(pool)
    .await
    .expect("inserting the account succeeds");

    let group_id: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into directory_group (source_id, external_id, attributes) values ($1, $2, '{\"membership_support\":\"member_dn\"}') returning id",
    )
    .bind(source_id)
    .bind(uuid::Uuid::new_v4().to_string())
    .fetch_one(pool)
    .await
    .expect("inserting the group succeeds");

    let expires_at = OffsetDateTime::now_utc() + expires_in;
    let accepted_expiry = if expires_in <= Duration::ZERO { future(5) } else { expires_at };
    let grant_id = seed_pending_grant(
        pool,
        public,
        actor,
        cookie,
        GrantTarget { person: person_id, account: account_id, group: group_id, source: source_id },
        accepted_expiry,
        policy(notice_source_id, holder_lead_days),
    )
    .await;
    sqlx::query("update access_grant set expires_at = $2, apply_state = $3, revoked_at = case when $4 then now() else null end where id = $1")
        .bind(grant_id).bind(expires_at).bind(apply_state).bind(revoked)
        .execute(pool).await.expect("the grant reaches the requested state");
    if retired {
        sqlx::query("update person set retired_at = now() where id = $1")
            .bind(person_id)
            .execute(pool)
            .await
            .expect("the person is retired");
    }
    let fixture = Fixture { person_id, grant_id, notice_source_id };
    record_reminder(pool, fixture.grant_id).await;
    fixture
}

async fn seed_unstamped(
    pool: &PgPool,
    public: &Router,
    actor: uuid::Uuid,
    cookie: &str,
    expires_in: Duration,
) -> Fixture {
    let fixture = seed(pool, public, actor, cookie, expires_in, 3, "recorded", false, false).await;
    sqlx::query("delete from notification_delivery where window_id in (select id from grant_notice_window where grant_id = $1)")
        .bind(fixture.grant_id).execute(pool).await.unwrap();
    sqlx::query("update account set attributes = '{\"mail\":\"holder@example.test\"}' where id = (select account_id from access_grant where id = $1)")
        .bind(fixture.grant_id).execute(pool).await.unwrap();
    fixture
}

async fn renew(
    pool: &PgPool,
    actor: uuid::Uuid,
    router: &Router,
    cookie: &str,
    fixture: &Fixture,
    mut body: Value,
) -> (StatusCode, Value) {
    body["person_id"] = json!(fixture.person_id);
    body["grant_id"] = json!(fixture.grant_id);
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (status, command) =
        access_commands::accept(pool, &internal, INTERNAL_TOKEN, actor, "access.renew", body).await;
    if status != StatusCode::OK {
        return (status, command);
    }
    assert_eq!(command["grant_ids"], json!([fixture.grant_id]));
    let (status, listed) = common::request(
        router,
        "GET",
        &format!("/api/people/{}/grants", fixture.person_id),
        Some(cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    (
        status,
        listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|grant| grant["id"] == fixture.grant_id.to_string())
            .unwrap()
            .clone(),
    )
}

fn future(days: i64) -> OffsetDateTime {
    OffsetDateTime::now_utc() + Duration::days(days)
}

fn expiry(value: OffsetDateTime) -> String {
    value.format(&time::format_description::well_known::Rfc3339).expect("expiry is RFC3339")
}

async fn window(pool: &PgPool, grant_id: uuid::Uuid) -> (OffsetDateTime, Value, String) {
    let row = sqlx::query("select g.expires_at, w.policy, g.apply_state from access_grant g join grant_notice_window w on w.grant_id = g.id and w.current where g.id = $1")
        .bind(grant_id).fetch_one(pool).await.unwrap();
    (row.get("expires_at"), row.get("policy"), row.get("apply_state"))
}

async fn window_id(pool: &PgPool, grant_id: uuid::Uuid) -> uuid::Uuid {
    sqlx::query_scalar("select id from grant_notice_window where grant_id = $1 and current")
        .bind(grant_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn stamps(
    pool: &PgPool,
    grant_id: uuid::Uuid,
) -> (Option<OffsetDateTime>, Option<OffsetDateTime>) {
    let row = sqlx::query("select max(d.sent_at) filter (where d.stage_id = 'holder') as reminder, max(d.sent_at) filter (where d.stage_id = 'expired') as expired from grant_notice_window w left join notification_delivery d on d.window_id = w.id where w.grant_id = $1 and w.current")
        .bind(grant_id).fetch_one(pool).await.unwrap();
    (row.get("reminder"), row.get("expired"))
}

async fn record_reminder(pool: &PgPool, grant_id: uuid::Uuid) {
    sqlx::query("insert into notification_delivery (window_id, stage_id, recipient_key, source_id, subject, body, last_state, last_reason, sent_at, delivery_semantics) select w.id, 'holder', 'holder', s.source_id, s.subject, s.body, 'sent', null, now(), w.delivery_semantics from grant_notice_window w join grant_notice_stage s on s.window_id = w.id and s.stage_id = 'holder' where w.grant_id = $1 and w.current")
        .bind(grant_id).execute(pool).await.unwrap();
}

fn policy(source: uuid::Uuid, days: i32) -> Value {
    json!({"stages": [
        {"id": "holder", "timing": {"kind": "before_expiry", "offset_seconds": i64::from(days) * 86400}, "source_id": source, "recipients": {"kind": "holder"}, "subject": "Reminder", "body": "{expiry}"},
        {"id": "expired", "timing": {"kind": "expired"}, "source_id": source, "recipients": {"kind": "holder"}, "subject": "Reminder", "body": "{expiry}"},
        {"id": "manager", "timing": {"kind": "before_expiry", "offset_seconds": 345_600}, "source_id": source, "recipients": {"kind": "manager"}, "subject": "Reminder", "body": "{expiry}"}
        ,{"id": "manager-expired", "timing": {"kind": "expired"}, "source_id": source, "recipients": {"kind": "manager"}, "subject": "Reminder", "body": "{expiry}"}
    ]})
}

async fn history_count(pool: &PgPool, grant_id: sqlx::types::Uuid) -> i64 {
    sqlx::query_scalar("select count(*) from access_grant_renewal where grant_id = $1")
        .bind(grant_id)
        .fetch_one(pool)
        .await
        .expect("the renewal history is countable")
}

async fn renewal_audit_count(pool: &PgPool, grant_id: sqlx::types::Uuid) -> i64 {
    sqlx::query_scalar(
        "select count(*) from audit_event where action = 'access.grant.renew' and target = $1",
    )
    .bind(grant_id.to_string())
    .fetch_one(pool)
    .await
    .expect("the renewal audit is countable")
}

#[sqlx::test]
async fn public_renewal_is_removed_and_process_requires_manage_permission(pool: PgPool) {
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let (admin_cookie, admin_actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed(
        &pool,
        &router,
        admin_actor,
        &admin_cookie,
        Duration::days(5),
        3,
        "recorded",
        false,
        false,
    )
    .await;
    let body = json!({"expires_at": expiry(future(30)), "notice_policy": policy(fixture.notice_source_id, 3)});

    let path = format!("/api/people/{}/grants/{}/renew", fixture.person_id, fixture.grant_id);
    let (status, _) = common::request(&router, "POST", &path, None, Some(body.clone())).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "public renewal no longer exists");

    // `urm-operator` has `access.read` but not `access.manage` (0009): the pinned
    // renewal tree is refused at admission, before any journal step exists.
    let (_, operator) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-operator").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let status = process_execution::open_status(
        &pool,
        &internal,
        INTERNAL_TOKEN,
        process_execution::Start {
            actor: operator,
            action: "access.renew",
            inputs: json!({
                "person_id": fixture.person_id,
                "grant_id": fixture.grant_id,
                "expires_at": expiry(future(30)),
                "notice_policy": policy(fixture.notice_source_id, 3),
            }),
            dry_run: false,
        },
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "current process authority refuses renewal"
    );
    assert_eq!(history_count(&pool, fixture.grant_id).await, 0);
}

#[sqlx::test]
async fn renewal_moves_the_window_preserves_evidence_and_records_history_and_audit(pool: PgPool) {
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let (cookie, principal) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let actor = principal;
    let fixture =
        seed(&pool, &router, actor, &cookie, Duration::days(5), 3, "pending", false, false).await;
    let old_window = window_id(&pool, fixture.grant_id).await;
    let (old_expiry, old_policy, _) = window(&pool, fixture.grant_id).await;
    let reminder_before =
        stamps(&pool, fixture.grant_id).await.0.expect("seed has recorded evidence");
    let manager_records: Vec<OffsetDateTime> = sqlx::query_scalar("insert into notification_delivery (window_id, stage_id, recipient_key, source_id, subject, body, last_state, last_reason, sent_at, delivery_semantics) select w.id, s.stage_id, 'manager', s.source_id, s.subject, s.body, 'sent', null, now(), w.delivery_semantics from grant_notice_window w join grant_notice_stage s on s.window_id = w.id where w.id = $1 and s.stage_id in ('manager', 'manager-expired') returning sent_at")
        .bind(old_window).fetch_all(&pool).await.unwrap();
    assert_eq!(manager_records.len(), 2);
    let new_source = common::insert_notify_source(
        &pool,
        &format!("test.renewal.changed.{}", common::unique_suffix()),
    )
    .await;
    let new_policy = policy(new_source, 7);
    let new_expiry = future(30).replace_nanosecond(0).unwrap();
    let (status, body) = renew(
        &pool,
        actor,
        &router,
        &cookie,
        &fixture,
        json!({"expires_at": expiry(new_expiry), "notice_policy": new_policy}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["notice_policy"], new_policy, "{body}");
    assert_eq!(body["state"], "active");
    assert_eq!(body["apply_state"], "pending");
    let (persisted_expiry, persisted_policy, apply_state) = window(&pool, fixture.grant_id).await;
    assert_eq!(persisted_expiry, new_expiry);
    assert_eq!(persisted_policy, new_policy);
    assert_eq!(apply_state, "pending");
    assert_eq!(stamps(&pool, fixture.grant_id).await, (None, None));
    let new_window = window_id(&pool, fixture.grant_id).await;
    assert_ne!(new_window, old_window);
    let recorded: OffsetDateTime = sqlx::query_scalar(
        "select sent_at from notification_delivery where window_id = $1 and stage_id = 'holder'",
    )
    .bind(old_window)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(recorded, reminder_before, "renewal preserves historic evidence exactly");
    let archived_manager_records: Vec<OffsetDateTime> = sqlx::query_scalar("select sent_at from notification_delivery where window_id = $1 and stage_id in ('manager', 'manager-expired')")
        .bind(old_window).fetch_all(&pool).await.unwrap();
    assert_eq!(
        archived_manager_records, manager_records,
        "both manager evidence timestamps survive renewal"
    );
    let history = sqlx::query("select previous_expires_at, new_expires_at, previous_notice_policy, new_notice_policy, previous_notice_window_id, new_notice_window_id, renewed_by_principal_id, row_to_json(access_grant_renewal) as history_json from access_grant_renewal where grant_id = $1")
        .bind(fixture.grant_id).fetch_one(&pool).await.unwrap();
    assert_eq!(history.get::<OffsetDateTime, _>("previous_expires_at"), old_expiry);
    assert_eq!(history.get::<OffsetDateTime, _>("new_expires_at"), new_expiry);
    assert_eq!(history.get::<Value, _>("previous_notice_policy"), old_policy);
    assert_eq!(history.get::<Value, _>("new_notice_policy"), new_policy);
    assert_eq!(history.get::<uuid::Uuid, _>("previous_notice_window_id"), old_window);
    assert_eq!(history.get::<uuid::Uuid, _>("new_notice_window_id"), new_window);
    assert_eq!(history.get::<Option<uuid::Uuid>, _>("renewed_by_principal_id"), Some(principal));
    assert!(
        common::audit_event_exists(&pool, "access.grant.renew", &fixture.grant_id.to_string())
            .await
    );
    assert!(
        !history.get::<Value, _>("history_json").to_string().contains(common::LEAK_CANARY_PREFIX)
    );
    let pins: i64 = sqlx::query_scalar("select count(*) from grant_notice_stage where window_id = $1 and current_source_id is not null")
        .bind(old_window).fetch_one(&pool).await.unwrap();
    assert_eq!(pins, 0, "archived identities do not block source deletion");
    sqlx::query("delete from source where id = $1")
        .bind(fixture.notice_source_id)
        .execute(&pool)
        .await
        .expect("archived source UUID remains non-blocking");
}

#[sqlx::test]
async fn an_identical_request_is_a_no_op_without_history_audit_or_stamp_change(pool: PgPool) {
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture =
        seed(&pool, &router, actor, &cookie, Duration::days(5), 3, "recorded", false, false).await;
    let target = future(30);
    let body =
        json!({"expires_at": expiry(target), "notice_policy": policy(fixture.notice_source_id, 5)});

    let (status, first) = renew(&pool, actor, &router, &cookie, &fixture, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let history_after_first = history_count(&pool, fixture.grant_id).await;
    assert_eq!(history_after_first, 1);
    assert_eq!(renewal_audit_count(&pool, fixture.grant_id).await, 1);
    record_reminder(&pool, fixture.grant_id).await;
    let stamps_after_first = stamps(&pool, fixture.grant_id).await;

    let (status, second) = renew(&pool, actor, &router, &cookie, &fixture, body).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["expires_at"], first["expires_at"], "{second}");
    assert_eq!(
        history_count(&pool, fixture.grant_id).await,
        history_after_first,
        "the identical repeat must not add a second history row"
    );
    assert_eq!(
        stamps(&pool, fixture.grant_id).await,
        stamps_after_first,
        "the identical repeat must not touch the stamps"
    );
    assert_eq!(renewal_audit_count(&pool, fixture.grant_id).await, 1);
}

#[sqlx::test]
async fn repeated_fractional_expiry_with_an_offset_does_not_move_a_persisted_window(pool: PgPool) {
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture =
        seed(&pool, &router, actor, &cookie, Duration::days(5), 3, "recorded", false, false).await;
    let target = future(30).replace_nanosecond(123_456_789).expect("valid fraction");
    let body =
        json!({"expires_at": expiry(target), "notice_policy": policy(fixture.notice_source_id, 5)});
    let (status, first) = renew(&pool, actor, &router, &cookie, &fixture, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let persisted = window(&pool, fixture.grant_id).await.0;
    assert_eq!(persisted.nanosecond(), 123_456_000);
    record_reminder(&pool, fixture.grant_id).await;
    let stamped = stamps(&pool, fixture.grant_id).await;
    let equivalent = target.to_offset(UtcOffset::from_hms(-5, 0, 0).expect("valid offset"));
    for repeat in [
        body,
        json!({"expires_at": expiry(equivalent), "notice_policy": policy(fixture.notice_source_id, 5)}),
    ] {
        let (status, response) = renew(&pool, actor, &router, &cookie, &fixture, repeat).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert_eq!(window(&pool, fixture.grant_id).await.0, persisted);
        assert_eq!(stamps(&pool, fixture.grant_id).await, stamped);
        assert_eq!(history_count(&pool, fixture.grant_id).await, 1);
        assert_eq!(renewal_audit_count(&pool, fixture.grant_id).await, 1);
    }
}

#[sqlx::test]
async fn a_changed_threshold_on_the_same_expiry_is_rejected(pool: PgPool) {
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture =
        seed(&pool, &router, actor, &cookie, Duration::days(5), 3, "recorded", false, false).await;
    let (current, _, _) = window(&pool, fixture.grant_id).await;

    let (status, _body) = renew(&pool, actor, &router,
        &cookie,
        &fixture,
        json!({"expires_at": expiry(current), "notice_policy": policy(fixture.notice_source_id, 9)}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "a kept expiry keeps its policy");
    assert_eq!(history_count(&pool, fixture.grant_id).await, 0);
}

#[sqlx::test]
async fn a_non_later_or_past_expiry_is_rejected(pool: PgPool) {
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture =
        seed(&pool, &router, actor, &cookie, Duration::days(5), 3, "recorded", false, false).await;
    let (current, _, _) = window(&pool, fixture.grant_id).await;

    let (status, _body) = renew(&pool, actor, &router,
        &cookie,
        &fixture,
        json!({"expires_at": expiry(current - Duration::hours(1)), "notice_policy": policy(fixture.notice_source_id, 3)}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "a renewal must move later");

    let (status, _body) = renew(&pool, actor, &router,
        &cookie,
        &fixture,
        json!({"expires_at": expiry(OffsetDateTime::now_utc() - Duration::hours(1)), "notice_policy": policy(fixture.notice_source_id, 3)}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "a window in the past is invalid");
    assert_eq!(history_count(&pool, fixture.grant_id).await, 0);
}

#[sqlx::test]
async fn a_revoked_grant_cannot_be_renewed(pool: PgPool) {
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture =
        seed(&pool, &router, actor, &cookie, Duration::days(5), 3, "recorded", true, false).await;
    let (before, _, _) = window(&pool, fixture.grant_id).await;

    let (status, _body) =
        renew(&pool, actor, &router, &cookie, &fixture, json!({"expires_at": expiry(future(30)), "notice_policy": policy(fixture.notice_source_id, 3)})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(window(&pool, fixture.grant_id).await.0, before, "the window must not move");
    assert_eq!(history_count(&pool, fixture.grant_id).await, 0);
}

#[sqlx::test]
async fn an_indefinite_grant_can_receive_an_explicit_future_expiry(pool: PgPool) {
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    for ownership in ["adopted", "urm"] {
        let fixture =
            seed(&pool, &router, actor, &cookie, Duration::days(5), 0, "recorded", false, false)
                .await;
        sqlx::query("update access_grant set expires_at = null, ownership = $2, apply_state = 'applied', applied_at = now() where id = $1")
            .bind(fixture.grant_id)
            .bind(ownership)
            .execute(&pool)
            .await
            .unwrap();
        let policy = json!({"stages":[]});
        for invalid in [Value::Null, json!(expiry(future(-1)))] {
            let (status, body) = renew(
                &pool,
                actor,
                &router,
                &cookie,
                &fixture,
                json!({"expires_at":invalid,"notice_policy":policy}),
            )
            .await;
            assert_ne!(status, StatusCode::OK, "{body}");
            assert_eq!(history_count(&pool, fixture.grant_id).await, 0);
        }
        let target = future(30);
        let (status, body) = renew(
            &pool,
            actor,
            &router,
            &cookie,
            &fixture,
            json!({"expires_at":expiry(target),"notice_policy":policy}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let row = sqlx::query("select previous_expires_at, new_expires_at from access_grant_renewal where grant_id = $1")
            .bind(fixture.grant_id).fetch_one(&pool).await.unwrap();
        assert_eq!(row.get::<Option<OffsetDateTime>, _>("previous_expires_at"), None);
        assert_eq!(
            row.get::<OffsetDateTime, _>("new_expires_at"),
            window(&pool, fixture.grant_id).await.0
        );
        assert_eq!(history_count(&pool, fixture.grant_id).await, 1);
        assert_eq!(renewal_audit_count(&pool, fixture.grant_id).await, 1);
    }
}

#[sqlx::test]
async fn an_expired_or_directory_failed_or_retired_grant_cannot_be_renewed(pool: PgPool) {
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;

    let expired =
        seed(&pool, &router, actor, &cookie, Duration::hours(-1), 3, "recorded", false, false)
            .await;
    let (status, _body) =
        renew(&pool, actor, &router, &cookie, &expired, json!({"expires_at": expiry(future(30)), "notice_policy": policy(expired.notice_source_id, 3)})).await;
    assert_eq!(status, StatusCode::CONFLICT, "an expired grant is closed");

    let failed =
        seed(&pool, &router, actor, &cookie, Duration::days(5), 3, "failed", false, false).await;
    let (status, _body) =
        renew(&pool, actor, &router, &cookie, &failed, json!({"expires_at": expiry(future(30)), "notice_policy": policy(failed.notice_source_id, 3)})).await;
    assert_eq!(status, StatusCode::CONFLICT, "a failed directory write is not renewable");

    let retired =
        seed(&pool, &router, actor, &cookie, Duration::days(5), 3, "recorded", false, true).await;
    let (status, _body) =
        renew(&pool, actor, &router, &cookie, &retired, json!({"expires_at": expiry(future(30)), "notice_policy": policy(retired.notice_source_id, 3)})).await;
    assert_eq!(status, StatusCode::CONFLICT, "a retired person's grant is not renewable");

    assert_eq!(history_count(&pool, expired.grant_id).await, 0);
    assert_eq!(history_count(&pool, failed.grant_id).await, 0);
    assert_eq!(history_count(&pool, retired.grant_id).await, 0);
}

#[sqlx::test]
async fn an_unknown_or_foreign_grant_is_refused(pool: PgPool) {
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture =
        seed(&pool, &router, actor, &cookie, Duration::days(5), 3, "recorded", false, false).await;
    let other =
        seed(&pool, &router, actor, &cookie, Duration::days(5), 3, "recorded", false, false).await;

    let unknown = Fixture {
        person_id: fixture.person_id,
        grant_id: uuid::Uuid::nil(),
        notice_source_id: fixture.notice_source_id,
    };
    let (status, _body) = renew(
        &pool,
        actor,
        &router,
        &cookie,
        &unknown,
        json!({"expires_at":expiry(future(30)),"notice_policy":policy(fixture.notice_source_id,3)}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "an unknown grant is refused");

    // The grant exists, but not under this person: the same precise refusal,
    // never a renamed or moved grant.
    let mismatch = Fixture {
        person_id: fixture.person_id,
        grant_id: other.grant_id,
        notice_source_id: other.notice_source_id,
    };
    let before = window(&pool, other.grant_id).await;
    let (status, _body) = renew(
        &pool,
        actor,
        &router,
        &cookie,
        &mismatch,
        json!({"expires_at":expiry(future(40)),"notice_policy":policy(other.notice_source_id,3)}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "a foreign grant id must not be renewed");
    assert_eq!(window(&pool, other.grant_id).await, before);
}

#[sqlx::test]
async fn the_renewal_history_is_append_only(pool: PgPool) {
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture =
        seed(&pool, &router, actor, &cookie, Duration::days(5), 3, "recorded", false, false).await;
    let (status, _body) =
        renew(&pool, actor, &router, &cookie, &fixture, json!({"expires_at": expiry(future(30)), "notice_policy": policy(fixture.notice_source_id, 3)})).await;
    assert_eq!(status, StatusCode::OK);

    let renewal_id: sqlx::types::Uuid =
        sqlx::query_scalar("select id from access_grant_renewal where grant_id = $1")
            .bind(fixture.grant_id)
            .fetch_one(&pool)
            .await
            .expect("the history row is readable");

    let update =
        sqlx::query("update access_grant_renewal set new_expires_at = now() where id = $1")
            .bind(renewal_id)
            .execute(&pool)
            .await
            .expect_err("append-only refuses UPDATE");
    assert!(update.to_string().contains("append-only"), "{update}");

    let delete = sqlx::query("delete from access_grant_renewal where id = $1")
        .bind(renewal_id)
        .execute(&pool)
        .await
        .expect_err("append-only refuses DELETE");
    assert!(delete.to_string().contains("append-only"), "{delete}");
    assert_eq!(history_count(&pool, fixture.grant_id).await, 1);
}

#[sqlx::test]
async fn a_retained_grant_and_its_renewal_history_cannot_be_deleted(pool: PgPool) {
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture =
        seed(&pool, &router, actor, &cookie, Duration::days(5), 3, "recorded", false, false).await;
    let (status, body) =
        renew(&pool, actor, &router, &cookie, &fixture, json!({"expires_at": expiry(future(30)), "notice_policy": policy(fixture.notice_source_id, 3)})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(history_count(&pool, fixture.grant_id).await, 1);

    let delete = sqlx::query("delete from access_grant where id = $1")
        .bind(fixture.grant_id)
        .execute(&pool)
        .await
        .expect_err("an accepted grant is retained");
    assert!(delete.to_string().contains("history is retained"), "{delete}");
    let delete = sqlx::query("delete from access_grant_renewal where grant_id = $1")
        .bind(fixture.grant_id)
        .execute(&pool)
        .await
        .expect_err("renewal history is append-only");
    assert!(delete.to_string().contains("append-only"), "{delete}");
    assert_eq!(history_count(&pool, fixture.grant_id).await, 1);
}

/// A revoke in progress holds the grant row's lock (`REVOKE_ACTIVE_GRANTS_QUERY`
/// targets the same row). A renewal must wait for it, then see the committed
/// revocation and refuse — never resurrect the grant.
#[sqlx::test]
async fn a_concurrent_revoke_blocks_the_renewal_and_then_wins(pool: PgPool) {
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture =
        seed(&pool, &router, actor, &cookie, Duration::days(5), 3, "recorded", false, false).await;

    let mut revoke_tx = pool.begin().await.expect("the revoke transaction opens");
    sqlx::query("select id from access_grant where id = $1 for update")
        .bind(fixture.grant_id)
        .fetch_one(&mut *revoke_tx)
        .await
        .expect("the revoke takes the row lock");
    sqlx::query(
        "update access_grant set revoked_at = now(), revoke_reason = 'manual' where id = $1",
    )
    .bind(fixture.grant_id)
    .execute(&mut *revoke_tx)
    .await
    .expect("the revoke is staged");

    let router_for_task = router.clone();
    let cookie_for_task = cookie.clone();
    let pool_for_task = pool.clone();
    let notice_source = fixture.notice_source_id;
    let fixture_person = fixture.person_id;
    let fixture_grant = fixture.grant_id;
    let mut task = tokio::spawn(async move {
        let subject = Fixture {
            person_id: fixture_person,
            grant_id: fixture_grant,
            notice_source_id: notice_source,
        };
        renew(
            &pool_for_task,
            actor,
            &router_for_task,
            &cookie_for_task,
            &subject,
            json!({"expires_at":expiry(future(30)),"notice_policy":policy(notice_source,3)}),
        )
        .await
    });

    assert!(
        tokio::time::timeout(StdDuration::from_millis(300), &mut task).await.is_err(),
        "the renewal must block on the revoke's row lock"
    );

    revoke_tx.commit().await.expect("the revoke commits");
    let (status, body) = task.await.expect("the renewal task completes");
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let revoked: bool =
        sqlx::query_scalar("select revoked_at is not null from access_grant where id = $1")
            .bind(fixture.grant_id)
            .fetch_one(&pool)
            .await
            .expect("the revocation is readable");
    assert!(revoked, "the concurrent revoke must stand");
    assert_eq!(history_count(&pool, fixture.grant_id).await, 0, "no resurrection");
}

/// A claim authorizes only its immutable recipient/window. Renewal invalidates
/// pending work, while an already-authorized send may finish in the old window.
#[sqlx::test]
async fn reminder_claim_and_renewal_linearize_in_both_orders(pool: PgPool) {
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    for claim_first in [false, true] {
        let fixture = seed_unstamped(&pool, &router, actor, &cookie, Duration::days(2)).await;
        let old_window = window_id(&pool, fixture.grant_id).await;
        let delivery = enqueue(&pool, &fixture, "holder").await;
        let claimed =
            if claim_first { Some(claim_delivery(&internal, delivery).await) } else { None };
        let (status, body) = renew(&pool, actor, &router, &cookie, &fixture, json!({"expires_at": expiry(future(4)), "notice_policy": policy(fixture.notice_source_id, 7)})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let new_window = window_id(&pool, fixture.grant_id).await;
        assert_ne!(old_window, new_window);
        if let Some(claim) = claimed {
            let (status, ack) = acknowledge(&internal, &claim, "sent").await;
            assert_eq!(status, StatusCode::OK, "{ack}");
            assert_eq!(delivery_state(&pool, delivery).await, "sent");
        } else {
            assert_eq!(delivery_state(&pool, delivery).await, "invalidated");
        }
        assert_eq!(
            current_delivery_count(&pool, fixture.grant_id).await,
            0,
            "old work does not become new-window evidence"
        );
    }
}

#[sqlx::test]
async fn a_renewal_invalidates_pending_notices_and_the_new_window_is_due(pool: PgPool) {
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let fixture = seed_unstamped(&pool, &router, actor, &cookie, Duration::days(2)).await;
    let old_delivery = enqueue(&pool, &fixture, "holder").await;
    let (status, body) = renew(&pool, actor, &router, &cookie, &fixture, json!({"expires_at": expiry(future(4)), "notice_policy": policy(fixture.notice_source_id, 7)})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(delivery_state(&pool, old_delivery).await, "invalidated");
    let (status, prepared) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/grants/notices/prepare",
        Some(INTERNAL_TOKEN),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{prepared}");
    let count = current_delivery_count(&pool, fixture.grant_id).await;
    assert_eq!(count, 2, "both explicitly configured stages have independent evidence");
    let missing_manager: i64 = sqlx::query_scalar("select count(*) from notification_delivery d join grant_notice_window w on w.id = d.window_id where w.grant_id = $1 and w.current and d.stage_id = 'manager' and d.mail_to is null and d.last_reason = 'recipient_unavailable'")
        .bind(fixture.grant_id).fetch_one(&pool).await.unwrap();
    assert_eq!(
        missing_manager, 1,
        "a missing manager stays unresolved without inventing an address"
    );
    let (status, repeated) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/grants/notices/prepare",
        Some(INTERNAL_TOKEN),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{repeated}");
    assert_eq!(current_delivery_count(&pool, fixture.grant_id).await, count);
}

#[sqlx::test]
async fn a_manager_old_window_ack_does_not_stamp_the_renewed_grant(pool: PgPool) {
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let fixture = seed_unstamped(&pool, &router, actor, &cookie, Duration::days(2)).await;
    let old_policy = window(&pool, fixture.grant_id).await.1;
    let old_delivery = enqueue(&pool, &fixture, "manager").await;
    let claimed = claim_delivery(&internal, old_delivery).await;
    let (status, body) = renew(
        &pool,
        actor,
        &router,
        &cookie,
        &fixture,
        json!({"expires_at": expiry(future(3)), "notice_policy": old_policy}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["notice_policy"], old_policy, "explicit complete policy retains all stages");
    let (status, ack) = acknowledge(&internal, &claimed, "sent").await;
    assert_eq!(status, StatusCode::OK, "{ack}");
    assert_eq!(delivery_state(&pool, old_delivery).await, "sent");
    assert_eq!(current_delivery_count(&pool, fixture.grant_id).await, 0);
}

#[sqlx::test]
async fn a_stale_failure_ack_does_not_clear_a_new_reminder_claim(pool: PgPool) {
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let fixture = seed_unstamped(&pool, &router, actor, &cookie, Duration::days(2)).await;
    let old_delivery = enqueue(&pool, &fixture, "holder").await;
    let old_claim = claim_delivery(&internal, old_delivery).await;
    let (status, body) = renew(&pool, actor, &router, &cookie, &fixture, json!({"expires_at": expiry(future(4)), "notice_policy": policy(fixture.notice_source_id, 7)})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let new_delivery = enqueue(&pool, &fixture, "holder").await;
    let new_claim = claim_delivery(&internal, new_delivery).await;
    let (status, ack) = acknowledge(&internal, &old_claim, "failed").await;
    assert_eq!(status, StatusCode::OK, "{ack}");
    assert_eq!(delivery_state(&pool, new_delivery).await, "sending");
    let token: uuid::Uuid =
        sqlx::query_scalar("select claim_token from notification_delivery where id = $1")
            .bind(new_delivery)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(token.to_string(), new_claim["claim_token"].as_str().unwrap());
}

#[sqlx::test]
async fn both_notice_stages_fence_old_windows_within_the_same_second(pool: PgPool) {
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    for stage in ["holder", "manager"] {
        let fixture = seed_unstamped(&pool, &router, actor, &cookie, Duration::days(2)).await;
        let old_expiry = window(&pool, fixture.grant_id).await.0;
        let old_window = window_id(&pool, fixture.grant_id).await;
        let delivery = enqueue(&pool, &fixture, stage).await;
        let new_expiry = old_expiry + Duration::microseconds(1);
        let (status, body) =
            renew(&pool, actor, &router, &cookie, &fixture, json!({"expires_at": expiry(new_expiry), "notice_policy": policy(fixture.notice_source_id, 3)})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_ne!(window_id(&pool, fixture.grant_id).await, old_window);
        assert_eq!(window(&pool, fixture.grant_id).await.0, new_expiry);
        assert_eq!(delivery_state(&pool, delivery).await, "invalidated");
        let (status, _) = common::request_with_bearer_and_body(&internal, "POST", &format!("/internal/notification-deliveries/{delivery}/ack"), Some(INTERNAL_TOKEN),
            json!({"token": uuid::Uuid::new_v4(), "outcome": "failed", "reason": "source_unavailable"})).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(current_delivery_count(&pool, fixture.grant_id).await, 0);
    }
}

async fn enqueue(pool: &PgPool, fixture: &Fixture, stage: &str) -> uuid::Uuid {
    sqlx::query_scalar("insert into notification_delivery (window_id, stage_id, recipient_key, source_id, mail_to, subject, body, delivery_semantics) select w.id, s.stage_id, $2, s.source_id, $3, s.subject, s.body, w.delivery_semantics from grant_notice_window w join grant_notice_stage s on s.window_id = w.id and s.stage_id = $2 where w.grant_id = $1 and w.current returning id")
        .bind(fixture.grant_id).bind(stage).bind(format!("{stage}-{}@example.test", fixture.grant_id)).fetch_one(pool).await.unwrap()
}

async fn claim_delivery(internal: &Router, id: uuid::Uuid) -> Value {
    let (status, body) = common::request_with_bearer_and_body(
        internal,
        "POST",
        "/internal/notification-deliveries/claim",
        Some(INTERNAL_TOKEN),
        json!({"batch": 100}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == id.to_string())
        .expect("own pending recipient was claimed")
        .clone()
}

async fn acknowledge(internal: &Router, claim: &Value, outcome: &str) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(internal, "POST", &format!("/internal/notification-deliveries/{}/ack", claim["id"].as_str().unwrap()), Some(INTERNAL_TOKEN),
        json!({"token": claim["claim_token"], "outcome": outcome, "reason": "source_unavailable",
            "accepted_recipients": if outcome == "sent" {vec![claim["mail_to"].clone()]} else {vec![]}})).await
}

async fn delivery_state(pool: &PgPool, id: uuid::Uuid) -> String {
    sqlx::query_scalar("select last_state from notification_delivery where id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn current_delivery_count(pool: &PgPool, grant_id: uuid::Uuid) -> i64 {
    sqlx::query_scalar("select count(*) from notification_delivery d join grant_notice_window w on w.id = d.window_id where w.grant_id = $1 and w.current")
        .bind(grant_id).fetch_one(pool).await.unwrap()
}

#[sqlx::test]
async fn renewal_explicit_policy_retains_empty_disables_and_null_is_rejected(pool: PgPool) {
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture =
        seed(&pool, &router, actor, &cookie, Duration::days(5), 3, "recorded", false, false).await;
    let original = window(&pool, fixture.grant_id).await.1;
    let original_window = window_id(&pool, fixture.grant_id).await;
    for (invalid, expected) in [
        (json!({"expires_at":expiry(future(10))}), StatusCode::CONFLICT),
        (json!({"expires_at":null,"notice_policy":original}), StatusCode::BAD_REQUEST),
    ] {
        let (status, body) = renew(&pool, actor, &router, &cookie, &fixture, invalid).await;
        assert_eq!(status, expected, "renewal requires a finite term and complete policy: {body}");
        assert_eq!(window_id(&pool, fixture.grant_id).await, original_window);
        assert_eq!(history_count(&pool, fixture.grant_id).await, 0);
    }
    let (status, body) = renew(
        &pool,
        actor,
        &router,
        &cookie,
        &fixture,
        json!({"expires_at": expiry(future(10)), "notice_policy": original}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["notice_policy"], original);
    let window_before = window_id(&pool, fixture.grant_id).await;
    let (status, body) = renew(
        &pool,
        actor,
        &router,
        &cookie,
        &fixture,
        json!({"expires_at": expiry(future(20)), "notice_policy": null}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body, "process notice_policy is not a complete literal setting");
    assert_eq!(window_id(&pool, fixture.grant_id).await, window_before);
    assert_eq!(history_count(&pool, fixture.grant_id).await, 1);
    let (status, body) = renew(
        &pool,
        actor,
        &router,
        &cookie,
        &fixture,
        json!({"expires_at": expiry(future(20)), "notice_policy": {"stages": []}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["notice_policy"], json!({"stages": []}));
    assert_eq!(history_count(&pool, fixture.grant_id).await, 2);
    let pinned: i64 = sqlx::query_scalar("select count(*) from grant_notice_stage s join grant_notice_window w on w.id = s.window_id where w.grant_id = $1 and s.current_source_id is not null")
        .bind(fixture.grant_id).fetch_one(&pool).await.unwrap();
    assert_eq!(pinned, 0);
}

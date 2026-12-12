//! Integration tests for `GET /api/reports/access-grants` — the read-only
//! access-grant report behind `rbac::Guard<AuditRead>`.
//!
//! The report mirrors three mutually exclusive states derived from policy, not
//! send-state: `approaching` (inside the notify window, still live),
//! `overdue` (live past expiry) and `expired_revoked` (the lifecycle closed the
//! window, kept as audit evidence). Manual or unknown revokes and live grants
//! outside their window are excluded.
//!
//! Data queries are scoped with `?source_id=<own source>`; the unfiltered RBAC
//! check owns a `SQLx` database, so foreign fixtures cannot enter either path.
//! The fixture inserts `person`/`account` directly and one `directory_group`
//! per seeded grant, then derives timestamps from a single DB `now()` so the
//! notify-window boundary is deterministic.
//!
//! Grants are seeded as current rows: `migrations/0001_init.sql` requires an
//! accepted provider receipt on every stored grant, and the current writer keeps
//! one live obligation per `(account, group)` pair. Each seeded grant therefore
//! carries the empty accepted receipt object that current fixtures use and takes
//! a group of its own, so a scenario with several live grants models reachable
//! state. The report observes the stored policy, never a provider write.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::PgPool;
use time::{Duration, OffsetDateTime};

mod common;

const NO_PERMISSIONS_ROLE: &str = "test-role-with-no-permissions";
const PATH: &str = "/api/reports/access-grants";

#[sqlx::test]
async fn overdue_history_preserves_missing_and_existing_notice_policies(pool: PgPool) {
    let fixture = seed_fixture(&pool).await;
    let expiry = db_now(&pool).await - Duration::days(1);
    let missing_group = insert_group(&pool, &fixture).await;
    let missing: uuid::Uuid = sqlx::query_scalar("insert into access_grant(person_id,account_id,group_id,provider_receipt,expires_at) values($1,$2,$3,'{}'::jsonb,$4) returning id")
        .bind(fixture.person_id).bind(fixture.account_id).bind(missing_group).bind(expiry)
        .fetch_one(&pool).await.unwrap();
    let present = insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: expiry,
            offset_seconds: 86400,
            revoked_at: None,
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;
    let (router, cookie) = report_router(&pool).await;
    let (status, body) = common::request(
        &router,
        "GET",
        &format!("{PATH}?source_id={}&state=overdue", fixture.source_id),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 2, "{body}");
    let items = body["items"].as_array().unwrap();
    let missing_item = items.iter().find(|item| item["id"] == missing.to_string()).unwrap();
    assert_eq!(missing_item["state"], "overdue");
    assert!(missing_item.get("notice_policy").unwrap().is_null());
    let present_item = items.iter().find(|item| item["id"] == present.to_string()).unwrap();
    assert_eq!(present_item["state"], "overdue");
    assert_eq!(present_item["notice_policy"], policy(&fixture, 86400));
}

struct Fixture {
    source_id: sqlx::types::Uuid,
    notice_source_id: sqlx::types::Uuid,
    person_id: sqlx::types::Uuid,
    account_id: sqlx::types::Uuid,
    account_external_id: String,
    login: String,
}

async fn seed_fixture(pool: &PgPool) -> Fixture {
    let suffix = common::unique_suffix();
    let notice_source_id =
        common::insert_notify_source(pool, &format!("test.reports.grants.notify.{suffix}")).await;
    let source_id = common::insert_source_with_config(
        pool,
        &format!("test.reports.grants.{suffix}"),
        json!({}),
    )
    .await;

    let person_id: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into person (primary_source_id, display_name) values ($1, $2) returning id",
    )
    .bind(source_id)
    .bind(format!("Grant Person {suffix}"))
    .fetch_one(pool)
    .await
    .expect("inserting the person succeeds");

    let account_external_id = sqlx::types::Uuid::new_v4().to_string();
    let login = format!("grant-login-{suffix}");
    let account_id: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into account (source_id, external_id, person_id, attributes) \
         values ($1, $2, $3, $4) returning id",
    )
    .bind(source_id)
    .bind(&account_external_id)
    .bind(person_id)
    .bind(json!({ "login": login.as_str() }))
    .fetch_one(pool)
    .await
    .expect("inserting the account succeeds");

    Fixture { source_id, notice_source_id, person_id, account_id, account_external_id, login }
}

/// A group in the fixture source, so one grant gets a `(account, group)` pair
/// of its own: the current writer keeps at most one live obligation per pair.
async fn insert_group(pool: &PgPool, fixture: &Fixture) -> sqlx::types::Uuid {
    sqlx::query_scalar(
        "insert into directory_group (source_id, external_id) values ($1, $2) returning id",
    )
    .bind(fixture.source_id)
    .bind(sqlx::types::Uuid::new_v4().to_string())
    .fetch_one(pool)
    .await
    .expect("inserting the group succeeds")
}

/// Reads the database clock once. Every seeded timestamp is `now + offset`, so
/// the report's classify-at-query-time boundary is deterministic.
async fn db_now(pool: &PgPool) -> OffsetDateTime {
    sqlx::query_scalar("select now()")
        .fetch_one(pool)
        .await
        .expect("the database clock is readable")
}

/// The per-grant columns a report scenario varies; person and account come from
/// the shared [`Fixture`], while each grant takes a fresh group so its
/// `(account, group)` pair is live only once.
struct GrantRow<'a> {
    expires_at: OffsetDateTime,
    offset_seconds: i32,
    revoked_at: Option<OffsetDateTime>,
    revoke_reason: Option<&'a str>,
    sent_at: Option<OffsetDateTime>,
}

async fn insert_grant(pool: &PgPool, fixture: &Fixture, row: GrantRow<'_>) -> sqlx::types::Uuid {
    let GrantRow { expires_at, offset_seconds, revoked_at, revoke_reason, sent_at } = row;
    let group_id = insert_group(pool, fixture).await;
    let id = sqlx::query_scalar(
        "insert into access_grant \
         (person_id, account_id, group_id, provider_receipt, expires_at, revoked_at, revoke_reason) \
           values ($1, $2, $3, '{}'::jsonb, $4, $5, $6) returning id",
    )
    .bind(fixture.person_id)
    .bind(fixture.account_id)
    .bind(group_id)
    .bind(expires_at)
    .bind(revoked_at)
    .bind(revoke_reason)
    .fetch_one(pool)
    .await
    .expect("inserting the grant succeeds");
    let window = insert_policy(pool, fixture, id, expires_at, offset_seconds).await;
    if let Some(recorded) = sent_at {
        sqlx::query("insert into notification_delivery (window_id, stage_id, recipient_key, source_id, subject, body, last_state, last_reason, sent_at, delivery_semantics) values ($1, 'holder', 'holder', $2, 'Reminder', '{expiry}', 'sent', null, $3, 'safe_retry')")
            .bind(window).bind(fixture.notice_source_id).bind(recorded).execute(pool).await.unwrap();
    }
    id
}

fn policy(fixture: &Fixture, offset_seconds: i32) -> Value {
    json!({"stages": [{"id": "holder", "timing": {"kind": "before_expiry", "offset_seconds": offset_seconds},
        "source_id": fixture.notice_source_id, "recipients": {"kind": "holder"},
        "subject": "Reminder", "body": "{expiry}"}]})
}

async fn insert_policy(
    pool: &PgPool,
    fixture: &Fixture,
    grant_id: uuid::Uuid,
    expires_at: OffsetDateTime,
    offset_seconds: i32,
) -> uuid::Uuid {
    let window: uuid::Uuid = sqlx::query_scalar("insert into grant_notice_window (grant_id, expires_at, policy) values ($1, $2, $3) returning id")
        .bind(grant_id).bind(expires_at).bind(policy(fixture, offset_seconds)).fetch_one(pool).await.unwrap();
    sqlx::query("insert into grant_notice_stage (window_id, stage_id, position, timing_kind, offset_seconds, source_id, recipients, subject, body) values ($1, 'holder', 0, 'before_expiry', $2, $3, '{\"kind\":\"holder\"}', 'Reminder', '{expiry}')")
        .bind(window).bind(offset_seconds).bind(fixture.notice_source_id).execute(pool).await.unwrap();
    window
}

/// Two grants sharing one `expires_at` in a single statement — the ordering
/// tiebreaker (`id asc`) needs two rows whose expiry is provably equal, and one
/// statement has one `now()`. Each row takes its own group, since a live
/// obligation is unique per `(account, group)` pair.
async fn insert_grant_pair(
    pool: &PgPool,
    fixture: &Fixture,
    expires_at: OffsetDateTime,
    offset_seconds: i32,
) -> Vec<sqlx::types::Uuid> {
    let first_group = insert_group(pool, fixture).await;
    let second_group = insert_group(pool, fixture).await;
    let ids = sqlx::query_scalar(
        "insert into access_grant (person_id, account_id, group_id, provider_receipt, expires_at) \
          values ($1, $2, $3, '{}'::jsonb, $4), ($1, $2, $5, '{}'::jsonb, $4) returning id",
    )
    .bind(fixture.person_id)
    .bind(fixture.account_id)
    .bind(first_group)
    .bind(expires_at)
    .bind(second_group)
    .fetch_all(pool)
    .await
    .expect("inserting the grant pair succeeds");
    for id in &ids {
        insert_policy(pool, fixture, *id, expires_at, offset_seconds * 86400).await;
    }
    ids
}

/// Bulk-inserts `count` grants that all classify as `approaching` — live,
/// `now() + 1 day`, inside an explicit three-day person notify window — in one
/// statement each for the groups and the grants. One group per grant keeps every
/// `(account, group)` pair's single live obligation, and the row count is enough
/// to exercise the `1..=100` page-size clamp rather than the state filter.
async fn insert_approaching_grants(pool: &PgPool, fixture: &Fixture, count: i32) {
    let groups: Vec<uuid::Uuid> = sqlx::query_scalar(
        "insert into directory_group (source_id, external_id) \
          select $1, gen_random_uuid()::text from generate_series(1, $2) returning id",
    )
    .bind(fixture.source_id)
    .bind(count)
    .fetch_all(pool)
    .await
    .expect("bulk inserting the groups succeeds");
    let ids: Vec<uuid::Uuid> = sqlx::query_scalar(
        "insert into access_grant (person_id, account_id, group_id, provider_receipt, expires_at) \
          select $1, $2, pair.group_id, '{}'::jsonb, now() + interval '1 day' \
          from unnest($3::uuid[]) as pair(group_id) returning id",
    )
    .bind(fixture.person_id)
    .bind(fixture.account_id)
    .bind(&groups)
    .fetch_all(pool)
    .await
    .expect("bulk inserting the grants succeeds");
    for id in ids {
        let expires_at = sqlx::query_scalar("select expires_at from access_grant where id = $1")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap();
        insert_policy(pool, fixture, id, expires_at, 259_200).await;
    }
}

/// Builds the router a report scenario calls, after its grants are seeded.
async fn report_router(pool: &PgPool) -> (Router, String) {
    let router = common::router_with_pool(pool.clone());
    let cookie = common::authenticated_cookie(&router, pool, "urm-readonly").await;
    (router, cookie)
}

async fn fetch(
    router: &Router,
    cookie: &str,
    source_id: sqlx::types::Uuid,
    extra: &str,
) -> (StatusCode, Value) {
    common::request(
        router,
        "GET",
        &format!("{PATH}?source_id={source_id}{extra}"),
        Some(cookie),
        None,
    )
    .await
}

fn items(body: &Value) -> &Vec<Value> {
    body["items"].as_array().expect("items is an array")
}

fn total(body: &Value) -> i64 {
    body["total"].as_i64().expect("total is an integer")
}

fn ids(body: &Value) -> Vec<String> {
    items(body).iter().map(|item| item["id"].as_str().expect("id is a string").to_owned()).collect()
}

fn states(body: &Value) -> Vec<String> {
    items(body)
        .iter()
        .map(|item| item["state"].as_str().expect("state is a string").to_owned())
        .collect()
}

#[tokio::test]
async fn access_grants_report_requires_permission() {
    let (router, pool) = common::router_and_pool().await;

    let (status, _) = common::request(&router, "GET", PATH, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let cookie = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;
    let (status, _) = common::request(&router, "GET", PATH, Some(&cookie), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[sqlx::test]
async fn access_grants_report_allows_auditor_and_admin(pool: PgPool) {
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    for role in ["urm-readonly", "urm-admin"] {
        let cookie = common::authenticated_cookie(&router, &pool, role).await;
        let (status, body) = common::request(&router, "GET", PATH, Some(&cookie), None).await;
        assert_eq!(status, StatusCode::OK, "{role}: {body}");
    }
}

#[sqlx::test]
async fn access_grants_report_classifies_one_row_per_state(pool: PgPool) {
    let fixture = seed_fixture(&pool).await;
    let now = db_now(&pool).await;

    insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now + Duration::days(1),
            offset_seconds: 3 * 86400,
            revoked_at: None,
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;
    insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now - Duration::days(1),
            offset_seconds: 3 * 86400,
            revoked_at: None,
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;
    insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now + Duration::days(1),
            offset_seconds: 3 * 86400,
            revoked_at: Some(now),
            revoke_reason: Some("expired"),
            sent_at: None,
        },
    )
    .await;

    let (router, cookie) = report_router(&pool).await;
    let (status, body) = fetch(&router, &cookie, fixture.source_id, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(total(&body), 3);
    let mut got = states(&body);
    got.sort();
    assert_eq!(got, vec!["approaching", "expired_revoked", "overdue"]);
}

#[sqlx::test]
async fn access_grants_report_notify_window_boundary(pool: PgPool) {
    let fixture = seed_fixture(&pool).await;
    let now = db_now(&pool).await;

    let not_yet = insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now + Duration::days(3) + Duration::hours(1),
            offset_seconds: 3 * 86400,
            revoked_at: None,
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;
    let just_opened = insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now + Duration::days(3),
            offset_seconds: 3 * 86400,
            revoked_at: None,
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;
    let open = insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now + Duration::days(1),
            offset_seconds: 3 * 86400,
            revoked_at: None,
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;

    let (router, cookie) = report_router(&pool).await;
    let (status, body) = fetch(&router, &cookie, fixture.source_id, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(total(&body), 2);
    let got = ids(&body);
    assert!(!got.contains(&not_yet.to_string()), "{body}");
    assert!(got.contains(&just_opened.to_string()), "{body}");
    assert!(got.contains(&open.to_string()), "{body}");
    assert_eq!(states(&body), vec!["approaching", "approaching"]);
}

/// The window is the union over roles, not the person's alone: a grant whose
/// person notice opens at three days and manager notice at seven is already
/// approaching at five, because the manager's notice is due.
#[sqlx::test]
async fn approaching_covers_the_wider_manager_window(pool: PgPool) {
    let fixture = seed_fixture(&pool).await;
    let now = db_now(&pool).await;

    let group_id = insert_group(&pool, &fixture).await;
    let grant: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into access_grant (person_id, account_id, group_id, provider_receipt, \
           expires_at, apply_state) \
         values ($1, $2, $3, '{}'::jsonb, $4, 'recorded') returning id",
    )
    .bind(fixture.person_id)
    .bind(fixture.account_id)
    .bind(group_id)
    .bind(now + Duration::days(5))
    .fetch_one(&pool)
    .await
    .expect("the grant inserts");
    let mut notice_policy = policy(&fixture, 259_200);
    notice_policy["stages"].as_array_mut().unwrap().push(json!({"id": "manager", "timing": {"kind": "before_expiry", "offset_seconds": 604_800}, "source_id": fixture.notice_source_id, "recipients": {"kind": "manager"}, "subject": "Reminder", "body": "{expiry}"}));
    let window: uuid::Uuid = sqlx::query_scalar("insert into grant_notice_window (grant_id, expires_at, policy) values ($1, $2, $3) returning id")
        .bind(grant).bind(now + Duration::days(5)).bind(&notice_policy).fetch_one(&pool).await.unwrap();
    for (position, id, seconds, recipient) in
        [(0, "holder", 259_200, "holder"), (1, "manager", 604_800, "manager")]
    {
        sqlx::query("insert into grant_notice_stage (window_id, stage_id, position, timing_kind, offset_seconds, source_id, recipients, subject, body) values ($1, $2, $3, 'before_expiry', $4, $5, $6, 'Reminder', '{expiry}')")
            .bind(window).bind(id).bind(position).bind(seconds).bind(fixture.notice_source_id).bind(json!({"kind": recipient})).execute(&pool).await.unwrap();
    }

    let (router, cookie) = report_router(&pool).await;
    let (status, body) = fetch(&router, &cookie, fixture.source_id, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(ids(&body), vec![grant.to_string()]);
    assert_eq!(states(&body), vec!["approaching"]);
    assert_eq!(body["items"][0]["notice_policy"], notice_policy, "{body}");
}

#[sqlx::test]
async fn access_grants_report_zero_notify_days(pool: PgPool) {
    let fixture = seed_fixture(&pool).await;
    let now = db_now(&pool).await;

    let live = insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now + Duration::days(1),
            offset_seconds: 0,
            revoked_at: None,
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;
    let overdue = insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now - Duration::hours(1),
            offset_seconds: 0,
            revoked_at: None,
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;

    let (router, cookie) = report_router(&pool).await;
    let (status, body) = fetch(&router, &cookie, fixture.source_id, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(total(&body), 1);
    assert_eq!(ids(&body), vec![overdue.to_string()]);
    assert!(!ids(&body).contains(&live.to_string()), "{body}");
    assert_eq!(states(&body), vec!["overdue"]);
}

#[sqlx::test]
async fn access_grants_report_live_expired_is_overdue(pool: PgPool) {
    let fixture = seed_fixture(&pool).await;
    let now = db_now(&pool).await;

    let id = insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now - Duration::days(1),
            offset_seconds: 3 * 86400,
            revoked_at: None,
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;

    let (router, cookie) = report_router(&pool).await;
    let (status, body) = fetch(&router, &cookie, fixture.source_id, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(total(&body), 1);
    assert_eq!(ids(&body), vec![id.to_string()]);
    let item = &items(&body)[0];
    assert_eq!(item["state"].as_str(), Some("overdue"));
    assert!(item["revoked_at"].is_null(), "{body}");
    assert!(item["revoke_reason"].is_null(), "{body}");
}

#[sqlx::test]
async fn access_grants_report_expired_revoke_is_retained(pool: PgPool) {
    let fixture = seed_fixture(&pool).await;
    let now = db_now(&pool).await;

    let id = insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now + Duration::days(1),
            offset_seconds: 3 * 86400,
            revoked_at: Some(now - Duration::days(1)),
            revoke_reason: Some("expired"),
            sent_at: None,
        },
    )
    .await;

    let (router, cookie) = report_router(&pool).await;
    let (status, body) = fetch(&router, &cookie, fixture.source_id, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(total(&body), 1);
    let item = &items(&body)[0];
    assert_eq!(item["id"].as_str(), Some(id.to_string().as_str()));
    assert_eq!(item["state"].as_str(), Some("expired_revoked"));
    assert!(item["revoked_at"].is_string(), "{body}");
    assert_eq!(item["revoke_reason"].as_str(), Some("expired"));
}

#[sqlx::test]
async fn access_grants_report_ignores_sent_at(pool: PgPool) {
    let fixture = seed_fixture(&pool).await;
    let now = db_now(&pool).await;

    let grant = insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now + Duration::days(1),
            offset_seconds: 3 * 86400,
            revoked_at: None,
            revoke_reason: None,
            sent_at: Some(now),
        },
    )
    .await;

    let (router, cookie) = report_router(&pool).await;
    let (status, body) = fetch(&router, &cookie, fixture.source_id, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(total(&body), 1);
    assert_eq!(states(&body), vec!["approaching"]);
    let sent: i64 = sqlx::query_scalar("select count(*) from notification_delivery d join grant_notice_window w on w.id = d.window_id where w.grant_id = $1 and d.last_state = 'sent'")
        .bind(grant).fetch_one(&pool).await.unwrap();
    assert_eq!(sent, 1, "sent evidence does not hide approaching policy");
}

#[sqlx::test]
async fn access_grants_report_excludes_manual_and_unknown_revokes(pool: PgPool) {
    let fixture = seed_fixture(&pool).await;
    let now = db_now(&pool).await;

    insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now + Duration::days(1),
            offset_seconds: 3 * 86400,
            revoked_at: Some(now),
            revoke_reason: Some("manual"),
            sent_at: None,
        },
    )
    .await;
    insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now + Duration::days(1),
            offset_seconds: 3 * 86400,
            revoked_at: Some(now),
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;

    let (router, cookie) = report_router(&pool).await;
    let (status, body) = fetch(&router, &cookie, fixture.source_id, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(total(&body), 0);
    assert!(items(&body).is_empty(), "{body}");
}

#[sqlx::test]
async fn access_grants_report_filters_by_state(pool: PgPool) {
    let fixture = seed_fixture(&pool).await;
    let now = db_now(&pool).await;

    insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now + Duration::days(1),
            offset_seconds: 3 * 86400,
            revoked_at: None,
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;
    insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now - Duration::days(1),
            offset_seconds: 3 * 86400,
            revoked_at: None,
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;
    insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now + Duration::days(1),
            offset_seconds: 3 * 86400,
            revoked_at: Some(now),
            revoke_reason: Some("expired"),
            sent_at: None,
        },
    )
    .await;

    let (router, cookie) = report_router(&pool).await;
    for expected in ["approaching", "overdue", "expired_revoked"] {
        let (status, body) =
            fetch(&router, &cookie, fixture.source_id, &format!("&state={expected}")).await;
        assert_eq!(status, StatusCode::OK, "{expected}: {body}");
        assert_eq!(total(&body), 1, "{expected}: {body}");
        assert_eq!(states(&body), vec![expected.to_owned()]);
    }
}

#[sqlx::test]
async fn access_grants_report_filters_by_source(pool: PgPool) {
    let source_a = seed_fixture(&pool).await;
    let source_b = seed_fixture(&pool).await;
    let now = db_now(&pool).await;

    insert_grant(
        &pool,
        &source_a,
        GrantRow {
            expires_at: now + Duration::days(1),
            offset_seconds: 3 * 86400,
            revoked_at: None,
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;
    insert_grant(
        &pool,
        &source_b,
        GrantRow {
            expires_at: now + Duration::days(1),
            offset_seconds: 3 * 86400,
            revoked_at: None,
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;

    let (router, cookie) = report_router(&pool).await;
    let (status, body) = fetch(&router, &cookie, source_a.source_id, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(total(&body), 1);
    let item = &items(&body)[0];
    assert_eq!(item["source_id"].as_str(), Some(source_a.source_id.to_string().as_str()));
    assert_eq!(item["account_external_id"].as_str(), Some(source_a.account_external_id.as_str()));
    assert_eq!(item["login"].as_str(), Some(source_a.login.as_str()));
    assert!(item["person_name"].is_string(), "{body}");
    assert!(item["group_external_id"].is_string(), "{body}");
    assert_eq!(item["notice_policy"], policy(&source_a, 259_200));
}

#[sqlx::test]
async fn access_grants_report_orders_by_expiry_then_id(pool: PgPool) {
    let fixture = seed_fixture(&pool).await;
    let now = db_now(&pool).await;

    let early = insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now + Duration::days(1),
            offset_seconds: 5 * 86400,
            revoked_at: None,
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;
    let pair = insert_grant_pair(&pool, &fixture, now + Duration::days(2), 5).await;
    let late = insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now + Duration::days(4),
            offset_seconds: 5 * 86400,
            revoked_at: None,
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;

    let (router, cookie) = report_router(&pool).await;
    let (status, body) = fetch(&router, &cookie, fixture.source_id, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(total(&body), 4);
    let page = items(&body);
    assert_eq!(page.len(), 4);
    for window in page.windows(2) {
        assert!(
            window[0]["expires_at"].as_str() <= window[1]["expires_at"].as_str(),
            "expires_at must ascend: {body}"
        );
    }
    let early_id = early.to_string();
    let late_id = late.to_string();
    assert_eq!(page[0]["id"].as_str(), Some(early_id.as_str()));
    assert_eq!(page[3]["id"].as_str(), Some(late_id.as_str()));

    let mut pair_ids = pair.iter().map(std::string::ToString::to_string).collect::<Vec<_>>();
    pair_ids.sort();
    assert_eq!(page[1]["id"].as_str(), Some(pair_ids[0].as_str()));
    assert_eq!(page[2]["id"].as_str(), Some(pair_ids[1].as_str()));
}

#[sqlx::test]
async fn access_grants_report_paginates_with_a_stable_total(pool: PgPool) {
    let fixture = seed_fixture(&pool).await;
    let now = db_now(&pool).await;

    insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now + Duration::days(1),
            offset_seconds: 5 * 86400,
            revoked_at: None,
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;
    insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now + Duration::days(2),
            offset_seconds: 5 * 86400,
            revoked_at: None,
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;
    insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now + Duration::days(3),
            offset_seconds: 5 * 86400,
            revoked_at: None,
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;

    let (router, cookie) = report_router(&pool).await;
    let (status, full) = fetch(&router, &cookie, fixture.source_id, "").await;
    assert_eq!(status, StatusCode::OK, "{full}");
    let ordered = ids(&full);
    assert_eq!(ordered.len(), 3);

    let (status, page) = fetch(&router, &cookie, fixture.source_id, "&limit=1&offset=1").await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(total(&page), 3);
    assert_eq!(ids(&page), vec![ordered[1].clone()]);
}

#[sqlx::test]
async fn access_grants_report_clamps_page_parameters(pool: PgPool) {
    let fixture = seed_fixture(&pool).await;
    let now = db_now(&pool).await;

    insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now + Duration::days(1),
            offset_seconds: 5 * 86400,
            revoked_at: None,
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;
    insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now + Duration::days(2),
            offset_seconds: 5 * 86400,
            revoked_at: None,
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;
    insert_grant(
        &pool,
        &fixture,
        GrantRow {
            expires_at: now + Duration::days(3),
            offset_seconds: 5 * 86400,
            revoked_at: None,
            revoke_reason: None,
            sent_at: None,
        },
    )
    .await;

    let (router, cookie) = report_router(&pool).await;
    for extra in ["&limit=1000", "&limit=0", "&limit=-5", "&offset=-1"] {
        let (status, body) = fetch(&router, &cookie, fixture.source_id, extra).await;
        assert_eq!(status, StatusCode::OK, "{extra}: {body}");
        assert!(items(&body).len() <= 100, "{extra}: {body}");
        assert_eq!(total(&body), 3, "{extra}: {body}");
    }
}

#[sqlx::test]
async fn access_grants_report_clamps_limit_to_the_declared_range(pool: PgPool) {
    let fixture = seed_fixture(&pool).await;
    insert_approaching_grants(&pool, &fixture, 120).await;

    let (router, cookie) = report_router(&pool).await;
    let (status, body) = fetch(&router, &cookie, fixture.source_id, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(items(&body).len(), 50, "{body}");
    assert_eq!(total(&body), 120, "{body}");

    let (status, body) = fetch(&router, &cookie, fixture.source_id, "&limit=1000").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(items(&body).len(), 100, "{body}");

    let (status, body) = fetch(&router, &cookie, fixture.source_id, "&limit=0").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(items(&body).len(), 1, "{body}");

    let (status, body) = fetch(&router, &cookie, fixture.source_id, "&limit=-5").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(items(&body).len(), 1, "{body}");
}

#[tokio::test]
async fn access_grants_report_rejects_invalid_filters() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let fixture = seed_fixture(&pool).await;
    let source_id = fixture.source_id;

    let (status, body) = common::request_text(
        &router,
        "GET",
        &format!("{PATH}?source_id={source_id}&state=bogus"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("state"), "{body}");

    let (status, body) =
        common::request_text(&router, "GET", &format!("{PATH}?source_id=x"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("source_id"), "{body}");

    let (status, body) = common::request_text(
        &router,
        "GET",
        &format!("{PATH}?source_id={source_id}&offset=10001"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("10000"), "{body}");
}

#[tokio::test]
async fn access_grants_report_empty_source_returns_empty_page() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let fixture = seed_fixture(&pool).await;

    let (status, body) = fetch(&router, &cookie, fixture.source_id, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(total(&body), 0);
    assert!(items(&body).is_empty(), "{body}");
}

#[sqlx::test]
async fn access_grants_report_exposes_apply_and_remove_fields(pool: PgPool) {
    let fixture = seed_fixture(&pool).await;
    let now = db_now(&pool).await;

    let group_id = insert_group(&pool, &fixture).await;
    let id: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into access_grant \
         (person_id, account_id, group_id, provider_receipt, expires_at, \
           apply_state, applied_at, apply_error, membership_removed_at, remove_error) \
          values ($1, $2, $3, '{}'::jsonb, $4, 'failed', now(), 'write boom', now(), 'remove boom') \
         returning id",
    )
    .bind(fixture.person_id)
    .bind(fixture.account_id)
    .bind(group_id)
    .bind(now - Duration::days(1))
    .fetch_one(&pool)
    .await
    .expect("inserting the rich grant succeeds");
    insert_policy(&pool, &fixture, id, now - Duration::days(1), 259_200).await;

    let (router, cookie) = report_router(&pool).await;
    let (status, body) = fetch(&router, &cookie, fixture.source_id, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(total(&body), 1);
    let item = &items(&body)[0];
    assert_eq!(item["id"].as_str(), Some(id.to_string().as_str()));
    assert_eq!(item["state"].as_str(), Some("overdue"));
    assert_eq!(item["apply_state"].as_str(), Some("failed"));
    assert!(item["applied_at"].is_string(), "{body}");
    assert_eq!(item["apply_error"].as_str(), Some("write boom"));
    assert!(item["membership_removed_at"].is_string(), "{body}");
    assert_eq!(item["remove_error"].as_str(), Some("remove boom"));
}

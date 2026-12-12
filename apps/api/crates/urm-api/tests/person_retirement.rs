//! Integration tests for `POST /api/people/{id}/retire` and its read model —
//! the person card's `retirement` field and the directory list's `retired_at`.
//! The action is behind `rbac::Guard<PeopleManage>` (`people.manage`,
//! `migrations/0001_init.sql`); the schema it writes is
//! `migrations/0001_init.sql`. Session fabrication and fixtures
//! follow `people_manager.rs` and `access_grants.rs`.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, Row as _};

#[path = "common/access_commands.rs"]
mod access_commands;
mod common;
#[path = "common/process_execution.rs"]
mod process_execution;

const INTERNAL_TOKEN: &str = "test-retirement-process-worker-token";

#[tokio::test]
async fn public_grant_mutations_are_removed_and_process_requires_current_authority() {
    let (router, pool) = common::router_and_pool().await;
    let (admin_cookie, _) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let (operator_cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-operator").await;
    let fixture = seed_fixture(&pool, "process-only").await;
    let unknown_grant = sqlx::types::Uuid::new_v4();
    for cookie in [None, Some(admin_cookie.as_str()), Some(operator_cookie.as_str())] {
        for (path, body) in [
            (
                format!("/api/people/{}/grants", fixture.person),
                json!({
                "account_id":fixture.account,"group_id":fixture.group,"expires_at":rfc3339_in(24)}),
            ),
            (
                format!("/api/people/{}/grants", fixture.person),
                json!({
                "account_id":fixture.account,"group_id":fixture.group,"mode":"adopt"}),
            ),
            (
                format!("/api/people/{}/grants/{unknown_grant}/renew", fixture.person),
                json!({"expires_at":rfc3339_in(48)}),
            ),
            (format!("/api/people/{}/grants/{unknown_grant}/revoke", fixture.person), json!({})),
        ] {
            let (status, _) = common::request(&router, "POST", &path, cookie, Some(body)).await;
            assert!(
                matches!(status, StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED),
                "{path}: {status}"
            );
        }
    }
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let status = process_execution::open_status(
        &pool,
        &internal,
        INTERNAL_TOKEN,
        process_execution::Start {
            actor,
            action: "access.grant",
            inputs: json!({"person_id":fixture.person,"account_id":fixture.account,
                "group_id":fixture.group,"expires_at":rfc3339_in(24),"notice_policy":{"stages":[]}}),
            dry_run: false,
        },
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "internal process authority denies missing access.manage"
    );
    let count: i64 = sqlx::query_scalar("select count(*) from access_grant where person_id=$1")
        .bind(fixture.person)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0, "neither removed public writes nor an unauthorised process can grant");
}

struct Fixture {
    source: sqlx::types::Uuid,
    person: sqlx::types::Uuid,
    account: sqlx::types::Uuid,
    group: sqlx::types::Uuid,
}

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

/// One person with an account and a group in a source of their own, so the
/// directory list sees them and a grant can be created against them.
async fn seed_fixture(pool: &PgPool, label: &str) -> Fixture {
    let suffix = common::unique_suffix();
    let source_id = common::insert_source_with_config(
        pool,
        &format!("test.retire.{label}.{suffix}"),
        json!({"allow_writes": true}),
    )
    .await;
    let person_id = insert_person(pool, source_id, &format!("Retirement {label} {suffix}")).await;
    let account_id: sqlx::types::Uuid = sqlx::query(
        "insert into account (source_id, external_id, person_id) values ($1, $2, $3) returning id",
    )
    .bind(source_id)
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(person_id)
    .fetch_one(pool)
    .await
    .expect("inserting the account succeeds")
    .get("id");
    let group_id: sqlx::types::Uuid = sqlx::query(
        "insert into directory_group (source_id, external_id, attributes) values ($1, $2, '{\"membership_support\":\"member_dn\"}') returning id",
    )
    .bind(source_id)
    .bind(uuid::Uuid::new_v4().to_string())
    .fetch_one(pool)
    .await
    .expect("inserting the group succeeds")
    .get("id");

    Fixture { source: source_id, person: person_id, account: account_id, group: group_id }
}

fn rfc3339_in(hours: i64) -> String {
    (time::OffsetDateTime::now_utc() + time::Duration::hours(hours))
        .replace_nanosecond(0)
        .expect("zero nanoseconds is a valid time")
        .format(&time::format_description::well_known::Rfc3339)
        .expect("RFC 3339 formats")
}

async fn retire(
    router: &Router,
    cookie: &str,
    person_id: sqlx::types::Uuid,
    reason: Option<&str>,
) -> (StatusCode, Value) {
    let body = match reason {
        Some(reason) => json!({ "reason": reason }),
        None => json!({}),
    };
    common::request(
        router,
        "POST",
        &format!("/api/people/{person_id}/retire"),
        Some(cookie),
        Some(body),
    )
    .await
}

async fn request_count(pool: &PgPool, person_id: sqlx::types::Uuid) -> i64 {
    sqlx::query_scalar("select count(*) from person_offboarding_request where person_id = $1")
        .bind(person_id)
        .fetch_one(pool)
        .await
        .expect("the count query succeeds")
}

#[tokio::test]
async fn retiring_a_person_records_who_when_and_why() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_fixture(&pool, "record").await;

    let (status, body) =
        retire(&router, &cookie, fixture.person, Some("  left the company  ")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["retired_at"].is_string(), "the action returns the retirement moment: {body}");
    assert_eq!(body["retired_by_principal_id"], principal_id.to_string(), "{body}");
    assert_eq!(body["reason"], "left the company", "the reason must be trimmed: {body}");
    assert_eq!(body["offboarding"]["state"], "pending", "{body}");

    let row = sqlx::query(
        "select retired_at, retired_by_principal_id, retire_reason from person where id = $1",
    )
    .bind(fixture.person)
    .fetch_one(&pool)
    .await
    .expect("the person is readable");
    assert!(row.get::<Option<time::OffsetDateTime>, _>("retired_at").is_some());
    assert_eq!(
        row.get::<Option<sqlx::types::Uuid>, _>("retired_by_principal_id"),
        Some(principal_id)
    );
    assert_eq!(row.get::<Option<String>, _>("retire_reason").as_deref(), Some("left the company"));

    assert!(
        common::audit_event_exists(&pool, "person.retire", &fixture.person.to_string()).await,
        "retiring a person must be audited"
    );
    assert_eq!(request_count(&pool, fixture.person).await, 1, "one pending request is created");
}

#[tokio::test]
async fn retiring_without_a_reason_stores_a_null_reason() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let fixture = seed_fixture(&pool, "noreason").await;

    let (status, body) = retire(&router, &cookie, fixture.person, None).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["reason"], Value::Null, "an omitted reason stays null: {body}");
}

#[tokio::test]
async fn an_overlong_reason_is_rejected() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let fixture = seed_fixture(&pool, "longreason").await;
    let reason = "x".repeat(501);

    let (status, body) = common::request_text(
        &router,
        "POST",
        &format!("/api/people/{}/retire", fixture.person),
        Some(&cookie),
        Some(json!({ "reason": reason })),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("500"), "the refusal must bound the length: {body}");
}

#[tokio::test]
async fn a_session_without_people_manage_is_forbidden() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-operator").await;
    let fixture = seed_fixture(&pool, "forbidden").await;

    let (status, body) = retire(&router, &cookie, fixture.person, None).await;

    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(request_count(&pool, fixture.person).await, 0);
}

#[tokio::test]
async fn an_unknown_person_is_not_found() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let unknown = sqlx::types::Uuid::parse_str("00000000-0000-0000-0000-000000000000")
        .expect("the nil UUID parses");

    let (status, body) = common::request_text(
        &router,
        "POST",
        &format!("/api/people/{unknown}/retire"),
        Some(&cookie),
        Some(json!({})),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body, "no person with this id", "{body}");
}

/// The person is retired the moment the action returns, so a grant created
/// after that must be refused — before it, the same request succeeds.
#[sqlx::test]
async fn a_retired_person_cannot_receive_a_new_grant(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let fixture = seed_fixture(&pool, "grants").await;
    process_execution::managed_directory(
        &pool,
        &router,
        &cookie,
        actor,
        fixture.source,
        fixture.account,
        fixture.group,
    )
    .await;
    let expires_at = rfc3339_in(24);
    let grant_body = json!({
        "person_id": fixture.person,
        "account_id": fixture.account.to_string(),
        "group_id": fixture.group.to_string(),
        "expires_at": expires_at,
        "notice_policy": {"stages":[]},
    });

    let (status, body) = access_commands::accept(
        &pool,
        &internal,
        INTERNAL_TOKEN,
        actor,
        "access.grant",
        grant_body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "a live person may still receive a grant: {body}");
    assert_eq!(body["grant_ids"].as_array().unwrap().len(), 1);

    let (status, body) = retire(&router, &cookie, fixture.person, None).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "retirement cannot bypass process-owned access revocation: {body}"
    );
    let retired_at: Option<time::OffsetDateTime> =
        sqlx::query_scalar("select retired_at from person where id=$1")
            .bind(fixture.person)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(retired_at, None, "refused retirement cannot mark the person retired");
    let (status, revoked) = access_commands::accept(
        &pool,
        &internal,
        INTERNAL_TOKEN,
        actor,
        "access.revoke",
        json!({"person_id":fixture.person,"scope":"person"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{revoked}");
    assert_eq!(revoked["grant_ids"].as_array().unwrap().len(), 1);
    let (status, body) = retire(&router, &cookie, fixture.person, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = access_commands::accept(
        &pool,
        &internal,
        INTERNAL_TOKEN,
        actor,
        "access.grant",
        grant_body,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let count: i64 = sqlx::query_scalar("select count(*) from access_grant where person_id=$1")
        .bind(fixture.person)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1, "retirement refusal cannot create another grant");
}

/// Once the offboarding request completed, the person is fully offboarded and
/// a second «Отключить» must say so instead of queueing another run.
#[tokio::test]
async fn retiring_again_after_completion_is_a_conflict() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let fixture = seed_fixture(&pool, "completed").await;
    let (status, body) = retire(&router, &cookie, fixture.person, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    sqlx::query("update person_offboarding_request set state = 'completed' where person_id = $1")
        .bind(fixture.person)
        .execute(&pool)
        .await
        .expect("marking the request completed succeeds");

    let (status, body) = common::request_text(
        &router,
        "POST",
        &format!("/api/people/{}/retire", fixture.person),
        Some(&cookie),
        Some(json!({})),
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body, "person is already retired and offboarding is complete", "{body}");
    assert_eq!(request_count(&pool, fixture.person).await, 1, "the conflict changes nothing");
}

/// While the first offboarding is still queued or running, a second
/// «Отключить» must not queue a duplicate run; it says the work is already in
/// progress instead of starting the same revocation twice.
#[tokio::test]
async fn retiring_again_while_in_progress_is_a_conflict() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let fixture = seed_fixture(&pool, "in-progress").await;
    // The first action leaves the request `pending`; the worker has not started
    // it yet, so this is exactly the window a second click lands in.
    let (status, body) = retire(&router, &cookie, fixture.person, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = common::request_text(
        &router,
        "POST",
        &format!("/api/people/{}/retire", fixture.person),
        Some(&cookie),
        Some(json!({ "reason": "again" })),
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body, "person is already retired and offboarding is in progress", "{body}");
    assert_eq!(request_count(&pool, fixture.person).await, 1, "the conflict changes nothing");
}

/// A failed offboarding is retryable: the same action queues a second attempt
/// and does not rewrite who retired the person or when.
#[tokio::test]
async fn retiring_again_after_a_failure_creates_a_new_request() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let fixture = seed_fixture(&pool, "retry").await;
    let (status, body) = retire(&router, &cookie, fixture.person, Some("first")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first_retired_at: time::OffsetDateTime =
        sqlx::query_scalar("select retired_at from person where id = $1")
            .bind(fixture.person)
            .fetch_one(&pool)
            .await
            .expect("the retirement moment is readable");
    sqlx::query("update person_offboarding_request set state = 'failed' where person_id = $1")
        .bind(fixture.person)
        .execute(&pool)
        .await
        .expect("marking the request failed succeeds");

    let (status, body) = retire(&router, &cookie, fixture.person, Some("second try")).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(request_count(&pool, fixture.person).await, 2, "a retry queues a new request");
    let second_retired_at: time::OffsetDateTime =
        sqlx::query_scalar("select retired_at from person where id = $1")
            .bind(fixture.person)
            .fetch_one(&pool)
            .await
            .expect("the retirement moment is still readable");
    assert_eq!(first_retired_at, second_retired_at, "a retry must not re-date the retirement");
    assert!(
        common::audit_event_exists(&pool, "person.offboarding.retry", &fixture.person.to_string())
            .await,
        "a retry must be audited as such"
    );
}

#[tokio::test]
async fn the_person_card_resolves_the_latest_offboarding_run() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let fixture = seed_fixture(&pool, "run").await;

    let (status, body) = retire(&router, &cookie, fixture.person, Some("bye")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["offboarding"]["run_id"], Value::Null, "no run started yet: {body}");

    let temporal_run_id = format!("offboarding-{}", common::unique_suffix());
    let run_id: sqlx::types::Uuid = sqlx::query(
        "insert into run (temporal_workflow_id, temporal_run_id, workflow_type, status, started_at) \
         values ($1, $2, 'urm.person-offboarding', 'running', now()) returning id",
    )
    .bind(&temporal_run_id)
    .bind(&temporal_run_id)
    .fetch_one(&pool)
    .await
    .expect("inserting a run succeeds")
    .get("id");
    sqlx::query(
        "update person_offboarding_request set state = 'running', temporal_run_id = $2 \
         where person_id = $1",
    )
    .bind(fixture.person)
    .bind(&temporal_run_id)
    .execute(&pool)
    .await
    .expect("linking the request to its run succeeds");

    let (status, person) = common::request(
        &router,
        "GET",
        &format!("/api/people/{}", fixture.person),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{person}");
    assert_eq!(person["retirement"]["reason"], "bye", "{person}");
    assert_eq!(person["retirement"]["offboarding"]["state"], "running", "{person}");
    assert_eq!(person["retirement"]["offboarding"]["run_id"], run_id.to_string(), "{person}");
}

#[tokio::test]
async fn a_person_who_was_never_retired_has_a_null_retirement() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let fixture = seed_fixture(&pool, "fresh").await;

    let (status, person) = common::request(
        &router,
        "GET",
        &format!("/api/people/{}", fixture.person),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{person}");
    assert_eq!(person["retirement"], Value::Null, "no retirement is null, not absent: {person}");
}

#[tokio::test]
async fn the_people_list_marks_a_retired_person() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let fixture = seed_fixture(&pool, "list").await;
    let display_name: String = sqlx::query_scalar("select display_name from person where id = $1")
        .bind(fixture.person)
        .fetch_one(&pool)
        .await
        .expect("the display name is readable");
    // The name carries spaces; search by the unique suffix token so the query
    // string needs no escaping.
    let query = display_name.rsplit(' ').next().expect("the name ends with its suffix");

    let before = common::get_ok(&router, &format!("/api/people?q={query}"), &cookie).await;
    assert_eq!(before["items"][0]["retired_at"], Value::Null, "{before}");

    let (status, body) = retire(&router, &cookie, fixture.person, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let after = common::get_ok(&router, &format!("/api/people?q={query}"), &cookie).await;
    assert!(
        after["items"][0]["retired_at"].is_string(),
        "a retired person must be marked in the list: {after}"
    );
}

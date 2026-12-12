//! Integration tests for process-only access commands and their public read model
//! `/api/people/{id}/grants` — `GET` behind `rbac::Guard<AccessRead>`
//! (`migrations/0001_init.sql`).
//!
//! Session fabrication follows `tests/people_crud.rs`; the person/account/
//! group fixture is inserted directly so a test can state exactly which
//! account belongs to the person and which source a group comes from.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, Row as _};

#[path = "common/access_commands.rs"]
mod access_commands;
mod common;
#[path = "common/process_execution.rs"]
mod process_execution;

const INTERNAL_TOKEN: &str = "test-access-grants-process-worker-token";

const NO_PERMISSIONS_ROLE: &str = "test-role-with-no-permissions";

async fn grant_text(
    pool: &PgPool,
    actor: uuid::Uuid,
    router: &Router,
    cookie: &str,
    person: uuid::Uuid,
    body: Value,
) -> (StatusCode, String) {
    let (status, result) = accept_grant(pool, actor, router, cookie, person, body).await;
    let evidence = match result.as_str() {
        Some(text) => text.to_owned(),
        None => result.to_string(),
    };
    (status, evidence)
}

/// Install the provider's managed-access operations and the actor's exact
/// target/reference scopes, as the product's grant settings do before a command.
async fn managed(
    pool: &PgPool,
    router: &Router,
    cookie: &str,
    actor: uuid::Uuid,
    fixture: &Fixture,
) {
    process_execution::managed_directory(
        pool,
        router,
        cookie,
        actor,
        fixture.source_id,
        fixture.account_id,
        fixture.group_id,
    )
    .await;
}

async fn accept_grant(
    pool: &PgPool,
    actor: uuid::Uuid,
    router: &Router,
    cookie: &str,
    person: uuid::Uuid,
    mut inputs: Value,
) -> (StatusCode, Value) {
    inputs["person_id"] = json!(person);
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let before: i64 = sqlx::query_scalar("select count(*) from access_grant where person_id=$1")
        .bind(person)
        .fetch_one(pool)
        .await
        .unwrap();
    let (status, command) =
        access_commands::accept(pool, &internal, INTERNAL_TOKEN, actor, "access.grant", inputs)
            .await;
    if status != StatusCode::OK {
        let after: i64 = sqlx::query_scalar("select count(*) from access_grant where person_id=$1")
            .bind(person)
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(after, before, "refused command cannot persist a grant");
        return (status, command);
    }
    assert_eq!(command["grant_ids"].as_array().unwrap().len(), 1);
    read_grant(router, cookie, person, command["grant_ids"][0].as_str().unwrap()).await
}

async fn read_grant(
    router: &Router,
    cookie: &str,
    person: uuid::Uuid,
    grant: &str,
) -> (StatusCode, Value) {
    let (status, listed) =
        common::request(router, "GET", &format!("/api/people/{person}/grants"), Some(cookie), None)
            .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    (
        status,
        listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == grant)
            .unwrap()
            .clone(),
    )
}

async fn revoke(
    pool: &PgPool,
    actor: uuid::Uuid,
    router: &Router,
    cookie: &str,
    person: uuid::Uuid,
    grant: &str,
) -> (StatusCode, Value) {
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (status, command) = access_commands::accept(
        pool,
        &internal,
        INTERNAL_TOKEN,
        actor,
        "access.revoke",
        json!({"person_id":person,"scope":"grant","grant_id":grant}),
    )
    .await;
    if status != StatusCode::OK {
        return (status, command);
    }
    assert_eq!(command["grant_ids"], json!([grant]));
    read_grant(router, cookie, person, grant).await
}

/// One whole-person fixture: a person with one account and one group in
/// `source`, plus a second source with its own account and group — the
/// "foreign" objects the ownership/source checks must reject.
struct Fixture {
    source_id: sqlx::types::Uuid,
    source_name: String,
    person_id: sqlx::types::Uuid,
    account_id: sqlx::types::Uuid,
    group_id: sqlx::types::Uuid,
    group_external_id: String,
    other_person_id: sqlx::types::Uuid,
    foreign_account_id: sqlx::types::Uuid,
    foreign_group_id: sqlx::types::Uuid,
}

async fn seed_fixture(pool: &PgPool) -> Fixture {
    let suffix = common::unique_suffix();
    let source_name = format!("test.access_grants.{suffix}");
    let source_id =
        common::insert_source_with_config(pool, &source_name, json!({"allow_writes": true})).await;
    let other_source_id = common::insert_source_with_config(
        pool,
        &format!("test.access_grants.other.{suffix}"),
        json!({}),
    )
    .await;

    let person_id: sqlx::types::Uuid = sqlx::query(
        "insert into person (primary_source_id, display_name) values ($1, $2) returning id",
    )
    .bind(source_id)
    .bind(format!("Access Person {suffix}"))
    .fetch_one(pool)
    .await
    .expect("inserting the person succeeds")
    .get("id");
    let other_person_id: sqlx::types::Uuid = sqlx::query(
        "insert into person (primary_source_id, display_name) values ($1, $2) returning id",
    )
    .bind(other_source_id)
    .bind(format!("Other Person {suffix}"))
    .fetch_one(pool)
    .await
    .expect("inserting the other person succeeds")
    .get("id");

    let account_id: sqlx::types::Uuid = sqlx::query(
        "insert into account (source_id, external_id, person_id) values ($1, $2, $3) returning id",
    )
    .bind(source_id)
    .bind(sqlx::types::Uuid::new_v4().to_string())
    .bind(person_id)
    .fetch_one(pool)
    .await
    .expect("inserting the account succeeds")
    .get("id");
    let foreign_account_id: sqlx::types::Uuid = sqlx::query(
        "insert into account (source_id, external_id, person_id) values ($1, $2, $3) returning id",
    )
    .bind(other_source_id)
    .bind(sqlx::types::Uuid::new_v4().to_string())
    .bind(other_person_id)
    .fetch_one(pool)
    .await
    .expect("inserting the foreign account succeeds")
    .get("id");

    let group_external_id = sqlx::types::Uuid::new_v4().to_string();
    let group_id: sqlx::types::Uuid = sqlx::query(
        "insert into directory_group (source_id, external_id, attributes) values ($1, $2, '{\"membership_support\":\"member_dn\"}') returning id",
    )
    .bind(source_id)
    .bind(&group_external_id)
    .fetch_one(pool)
    .await
    .expect("inserting the group succeeds")
    .get("id");
    let foreign_group_id: sqlx::types::Uuid = sqlx::query(
        "insert into directory_group (source_id, external_id, attributes) values ($1, $2, '{\"membership_support\":\"member_dn\"}') returning id",
    )
    .bind(other_source_id)
    .bind(sqlx::types::Uuid::new_v4().to_string())
    .fetch_one(pool)
    .await
    .expect("inserting the foreign group succeeds")
    .get("id");

    Fixture {
        source_id,
        source_name,
        person_id,
        account_id,
        group_id,
        group_external_id,
        other_person_id,
        foreign_account_id,
        foreign_group_id,
    }
}

/// Whole-second RFC 3339 timestamp `hours` from now — fractional seconds are
/// stripped so a value survives the Postgres microsecond round trip byte for
/// byte when compared to what the API returned.
fn rfc3339_in(hours: i64) -> String {
    (time::OffsetDateTime::now_utc() + time::Duration::hours(hours))
        .replace_nanosecond(0)
        .expect("zero nanoseconds is a valid time")
        .format(&time::format_description::well_known::Rfc3339)
        .expect("RFC 3339 formats")
}

async fn create_grant(
    pool: &PgPool,
    actor: uuid::Uuid,
    router: &Router,
    cookie: &str,
    fixture: &Fixture,
    expires_at: &str,
) -> (StatusCode, Value) {
    process_execution::managed_directory(
        pool,
        router,
        cookie,
        actor,
        fixture.source_id,
        fixture.account_id,
        fixture.group_id,
    )
    .await;
    accept_grant(
        pool,
        actor,
        router,
        cookie,
        fixture.person_id,
        json!({
            "account_id": fixture.account_id,
            "group_id": fixture.group_id,
            "expires_at": expires_at,
            "notice_policy":{"stages":[]},
        }),
    )
    .await
}

#[tokio::test]
async fn list_without_a_session_is_unauthorized() {
    let (router, _pool) = common::router_and_pool().await;

    let (status, _body) = common::request(
        &router,
        "GET",
        "/api/people/00000000-0000-0000-0000-000000000000/grants",
        None,
        None,
    )
    .await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn public_creation_is_removed_and_process_requires_access_manage() {
    let (router, pool) = common::router_and_pool().await;
    let fixture = seed_fixture(&pool).await;
    // `urm-readonly` has `access.read` but not `access.manage`.
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let (status, _) = common::request(
        &router,
        "POST",
        &format!("/api/people/{}/grants", fixture.person_id),
        Some(&cookie),
        Some(json!({"account_id":fixture.account_id,"group_id":fixture.group_id})),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "public grant mutation is removed");

    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let status = process_execution::open_status(
        &pool,
        &internal,
        INTERNAL_TOKEN,
        process_execution::Start {
            actor,
            action: "access.grant",
            inputs: json!({
                "person_id": fixture.person_id,
                "account_id": fixture.account_id,
                "group_id": fixture.group_id,
                "expires_at": rfc3339_in(1),
                "notice_policy": {"stages": []},
            }),
            dry_run: false,
        },
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "current process authority refuses access mutation"
    );
}

#[tokio::test]
async fn list_without_access_read_is_forbidden() {
    let (router, pool) = common::router_and_pool().await;
    let fixture = seed_fixture(&pool).await;
    let cookie = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;

    let (status, body) = common::request(
        &router,
        "GET",
        &format!("/api/people/{}/grants", fixture.person_id),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

#[tokio::test]
async fn list_of_an_unknown_person_is_not_found() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;

    let (status, body) = common::request(
        &router,
        "GET",
        "/api/people/00000000-0000-0000-0000-000000000000/grants",
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn create_then_list_round_trips_the_grant() {
    let (router, pool) = common::router_and_pool().await;
    let fixture = seed_fixture(&pool).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let expires_at = rfc3339_in(2);

    let (status, created) =
        create_grant(&pool, actor, &router, &cookie, &fixture, &expires_at).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["person_id"], fixture.person_id.to_string(), "{created}");
    assert_eq!(created["account_id"], fixture.account_id.to_string(), "{created}");
    assert_eq!(created["group_id"], fixture.group_id.to_string(), "{created}");
    assert_eq!(created["source_id"], fixture.source_id.to_string(), "{created}");
    assert_eq!(created["source_name"], fixture.source_name, "{created}");
    assert_eq!(created["group_external_id"], fixture.group_external_id, "{created}");
    assert_eq!(created["state"], "active", "{created}");
    assert_eq!(created["revoked_at"], Value::Null, "{created}");
    assert!(
        created["granted_by"]["display_name"].is_string(),
        "the granting principal is recorded: {created}"
    );

    let (status, listed) = common::request(
        &router,
        "GET",
        &format!("/api/people/{}/grants", fixture.person_id),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["total"], 1, "{listed}");
    assert_eq!(listed["limit"], 50, "{listed}");
    assert_eq!(listed["offset"], 0, "{listed}");
    assert_eq!(listed["items"][0]["id"], created["id"], "{listed}");
    assert_eq!(listed["items"][0]["state"], "active", "{listed}");
}

#[tokio::test]
async fn create_persists_the_exact_expiry() {
    let (router, pool) = common::router_and_pool().await;
    let fixture = seed_fixture(&pool).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let expires_at = rfc3339_in(3);

    let (status, created) =
        create_grant(&pool, actor, &router, &cookie, &fixture, &expires_at).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(
        created["expires_at"], expires_at,
        "the wire expiry must be the stored one, not reformatted to a different instant"
    );

    let stored: String = sqlx::query_scalar(
        "select to_char(expires_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') \
         from access_grant where id = $1::uuid",
    )
    .bind(created["id"].as_str().expect("id is a string"))
    .fetch_one(&pool)
    .await
    .expect("the grant row is readable");
    assert_eq!(stored, expires_at, "expires_at must be persisted verbatim");
}

#[tokio::test]
async fn an_expiry_in_the_past_is_rejected() {
    let (router, pool) = common::router_and_pool().await;
    let fixture = seed_fixture(&pool).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    managed(&pool, &router, &cookie, actor, &fixture).await;

    let (status, body) = grant_text(
        &pool,
        actor,
        &router,
        &cookie,
        fixture.person_id,
        json!({
            "account_id": fixture.account_id.to_string(),
            "group_id": fixture.group_id.to_string(),
            "expires_at": rfc3339_in(-1),
            "notice_policy":{"stages":[]},
        }),
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.contains("access_admission_rejected"), "{body}");
}

#[tokio::test]
async fn a_foreign_account_is_rejected() {
    let (router, pool) = common::router_and_pool().await;
    let fixture = seed_fixture(&pool).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    // The other person's account, in a different source.
    assert_ne!(fixture.other_person_id, fixture.person_id);

    let (status, body) = grant_text(
        &pool,
        actor,
        &router,
        &cookie,
        fixture.person_id,
        json!({
            "account_id": fixture.foreign_account_id.to_string(),
            "group_id": fixture.foreign_group_id.to_string(),
            "expires_at": rfc3339_in(1),
            "notice_policy":{"stages":[]},
        }),
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body, "access target identity unavailable", "{body}");
}

#[tokio::test]
async fn a_group_from_another_source_is_rejected() {
    let (router, pool) = common::router_and_pool().await;
    let fixture = seed_fixture(&pool).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;

    let (status, body) = grant_text(
        &pool,
        actor,
        &router,
        &cookie,
        fixture.person_id,
        json!({
            "account_id": fixture.account_id.to_string(),
            "group_id": fixture.foreign_group_id.to_string(),
            "expires_at": rfc3339_in(1),
            "notice_policy":{"stages":[]},
        }),
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body, "access target identity unavailable", "{body}");
}

#[tokio::test]
async fn create_writes_the_audit_event() {
    let (router, pool) = common::router_and_pool().await;
    let fixture = seed_fixture(&pool).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;

    let (status, created) =
        create_grant(&pool, actor, &router, &cookie, &fixture, &rfc3339_in(1)).await;
    assert_eq!(status, StatusCode::OK, "{created}");

    let grant_id = created["id"].as_str().expect("id is a string").to_owned();
    assert!(
        common::audit_event_exists(&pool, "access.grant.create", &grant_id).await,
        "grant.create must be recorded against the grant it created"
    );
}

#[tokio::test]
async fn revoke_sets_the_fields_and_the_list_reports_it() {
    let (router, pool) = common::router_and_pool().await;
    let fixture = seed_fixture(&pool).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;

    let (status, created) =
        create_grant(&pool, actor, &router, &cookie, &fixture, &rfc3339_in(1)).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let grant_id = created["id"].as_str().expect("id is a string").to_owned();

    let (status, revoked) =
        revoke(&pool, actor, &router, &cookie, fixture.person_id, &grant_id).await;
    assert_eq!(status, StatusCode::OK, "{revoked}");
    assert_eq!(revoked["state"], "revoked", "{revoked}");
    assert!(revoked["revoked_at"].is_string(), "{revoked}");
    assert!(
        common::audit_event_exists(&pool, "access.grant.revoke", &grant_id).await,
        "grant.revoke must be recorded"
    );

    let (status, listed) = common::request(
        &router,
        "GET",
        &format!("/api/people/{}/grants", fixture.person_id),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["items"][0]["state"], "revoked", "{listed}");
    assert!(listed["items"][0]["revoked_at"].is_string(), "{listed}");
}

#[tokio::test]
async fn a_second_revoke_is_a_conflict() {
    let (router, pool) = common::router_and_pool().await;
    let fixture = seed_fixture(&pool).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;

    let (status, created) =
        create_grant(&pool, actor, &router, &cookie, &fixture, &rfc3339_in(1)).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let grant_id = created["id"].as_str().expect("id is a string").to_owned();

    let (status, _body) =
        revoke(&pool, actor, &router, &cookie, fixture.person_id, &grant_id).await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = revoke(&pool, actor, &router, &cookie, fixture.person_id, &grant_id).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn revoking_an_unknown_grant_is_refused() {
    let (router, pool) = common::router_and_pool().await;
    let fixture = seed_fixture(&pool).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;

    let (status, body) = revoke(
        &pool,
        actor,
        &router,
        &cookie,
        fixture.person_id,
        "00000000-0000-0000-0000-000000000000",
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn list_clamps_limit_to_its_maximum() {
    let (router, pool) = common::router_and_pool().await;
    let fixture = seed_fixture(&pool).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;

    let (status, body) = common::request(
        &router,
        "GET",
        &format!("/api/people/{}/grants?limit=999999", fixture.person_id),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["limit"], 100, "a caller must never request a full dump: {body}");
}

#[tokio::test]
async fn list_rejects_an_offset_above_the_cap() {
    let (router, pool) = common::router_and_pool().await;
    let fixture = seed_fixture(&pool).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;

    let (status, body) = common::request(
        &router,
        "GET",
        &format!("/api/people/{}/grants?offset=10001", fixture.person_id),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

/// An explicit null `expires_at` makes the grant indefinite: the window is stored
/// null, the derived state stays `active`, and the list returns the null
/// window rather than an invented date.
#[tokio::test]
async fn create_with_null_expiry_records_an_indefinite_grant() {
    let (router, pool) = common::router_and_pool().await;
    let fixture = seed_fixture(&pool).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    managed(&pool, &router, &cookie, actor, &fixture).await;

    let (status, created) = accept_grant(
        &pool,
        actor,
        &router,
        &cookie,
        fixture.person_id,
        json!({
            "account_id": fixture.account_id.to_string(),
            "group_id": fixture.group_id.to_string(),
            "expires_at":null,
            "notice_policy":{"stages":[]},
        }),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["expires_at"], Value::Null, "{created}");
    assert_eq!(created["state"], "active", "{created}");
    assert_eq!(created["notice_policy"], json!({"stages": []}), "{created}");

    let (status, body) = common::request(
        &router,
        "GET",
        &format!("/api/people/{}/grants", fixture.person_id),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let listed = body["items"].as_array().expect("items is an array");
    let entry = listed
        .iter()
        .find(|item| item["id"] == created["id"])
        .expect("the indefinite grant is listed");
    assert_eq!(entry["expires_at"], Value::Null, "{entry}");
    assert_eq!(entry["state"], "active", "{entry}");
}

/// A notice policy belongs to a term. Asking for one on an indefinite grant is
/// refused with 400 rather than silently stored and never used.
#[tokio::test]
async fn a_notice_policy_without_a_term_is_rejected() {
    let (router, pool) = common::router_and_pool().await;
    let fixture = seed_fixture(&pool).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let source_id = common::insert_notify_source(
        &pool,
        &format!("test.policy.noterm.{}", common::unique_suffix()),
    )
    .await;

    let (status, body) = grant_text(
        &pool,
        actor,
        &router,
        &cookie,
        fixture.person_id,
        json!({
            "account_id": fixture.account_id.to_string(),
            "group_id": fixture.group_id.to_string(),
            "notice_policy": notice_policy(source_id),
            "expires_at":null,
        }),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body, "invalid process access command payload", "{body}");
}

/// A notified role without a pinned transport can never be sent: the boundary
/// refuses the half-configured policy instead of leaving it inert by accident.
#[tokio::test]
async fn a_notified_role_requires_a_pinned_source() {
    let (router, pool) = common::router_and_pool().await;
    let fixture = seed_fixture(&pool).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;

    let (status, body) = grant_text(&pool, actor, &router, &cookie, fixture.person_id, json!({
            "account_id": fixture.account_id.to_string(),
            "group_id": fixture.group_id.to_string(),
            "expires_at": (time::OffsetDateTime::now_utc() + time::Duration::days(30))
                .format(&time::format_description::well_known::Rfc3339)
                .expect("the deadline formats"),
             "notice_policy": {"stages": [{"id": "manager", "timing": {"kind": "before_expiry", "offset_seconds": 432_000},
                 "recipients": {"kind": "manager"}, "subject": "Reminder", "body": "{expiry}"}]},
        }),
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body, "process notice_policy is not a complete literal setting", "{body}");
}

/// A pinned transport with both roles disabled is a policy nobody can use: the
/// boundary refuses it, so an operator cannot store a source that would never
/// send and later believe reminders are configured.
#[tokio::test]
async fn a_source_without_a_notified_role_is_rejected() {
    let (router, pool) = common::router_and_pool().await;
    let fixture = seed_fixture(&pool).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let source_id = common::insert_notify_source(
        &pool,
        &format!("test.policy.roleless.{}", common::unique_suffix()),
    )
    .await;

    let (status, body) = grant_text(
        &pool,
        actor,
        &router,
        &cookie,
        fixture.person_id,
        json!({
            "account_id": fixture.account_id.to_string(),
            "group_id": fixture.group_id.to_string(),
            "expires_at": (time::OffsetDateTime::now_utc() + time::Duration::days(30))
                .format(&time::format_description::well_known::Rfc3339)
                .expect("the deadline formats"),
            "notice_policy": {"stages": [{"id": "roleless", "timing": {"kind": "expired"},
                "source_id": source_id, "subject": "Expired", "body": "{expiry}"}]},
        }),
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body, "process notice_policy is not a complete literal setting", "{body}");
}

/// The pinned transport must exist and be a `notify.smtp` source: neither a
/// dangling id nor a directory source may be written into the policy.
#[tokio::test]
async fn an_unknown_or_wrong_kind_notice_source_is_rejected() {
    let (router, pool) = common::router_and_pool().await;
    let fixture = seed_fixture(&pool).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    managed(&pool, &router, &cookie, actor, &fixture).await;
    let expires_at = (time::OffsetDateTime::now_utc() + time::Duration::days(30))
        .format(&time::format_description::well_known::Rfc3339)
        .expect("the deadline formats");

    for source_id in [
        uuid::Uuid::new_v4().to_string(),
        common::insert_source(&pool, &format!("test.policy.directory.{}", common::unique_suffix()))
            .await
            .to_string(),
    ] {
        let (status, body) = grant_text(
            &pool,
            actor,
            &router,
            &cookie,
            fixture.person_id,
            json!({
                "account_id": fixture.account_id.to_string(),
                "group_id": fixture.group_id.to_string(),
                "expires_at": expires_at,
                "notice_policy": notice_policy(uuid::Uuid::parse_str(&source_id).unwrap()),
            }),
        )
        .await;

        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(body.contains("access_admission_rejected"), "{body}");
    }
}

/// Three independent stages round-trip without turning seconds into days or
/// adding recipients, an SMTP source, or an expired message implicitly.
#[tokio::test]
async fn create_round_trips_the_notice_policy() {
    let (router, pool) = common::router_and_pool().await;
    let fixture = seed_fixture(&pool).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    managed(&pool, &router, &cookie, actor, &fixture).await;
    let source_id = common::insert_notify_source(
        &pool,
        &format!("test.policy.roundtrip.{}", common::unique_suffix()),
    )
    .await;

    let (status, created) = accept_grant(
        &pool,
        actor,
        &router,
        &cookie,
        fixture.person_id,
        json!({
            "account_id": fixture.account_id.to_string(),
            "group_id": fixture.group_id.to_string(),
            "expires_at": (time::OffsetDateTime::now_utc() + time::Duration::days(30))
                .format(&time::format_description::well_known::Rfc3339)
                .expect("the deadline formats"),
            "notice_policy": notice_policy(source_id),
        }),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["notice_policy"], notice_policy(source_id), "{created}");
    for removed in [
        "notify_person_before_days",
        "notify_manager_before_days",
        "notice_source_id",
        "person_reminder_sent_at",
    ] {
        assert!(created.get(removed).is_none(), "flat field {removed} remains: {created}");
    }

    let (status, body) = common::request(
        &router,
        "GET",
        &format!("/api/people/{}/grants", fixture.person_id),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let entry = body["items"]
        .as_array()
        .expect("items is an array")
        .iter()
        .find(|item| item["id"] == created["id"])
        .expect("the new grant is listed");
    assert_eq!(entry["notice_policy"], notice_policy(source_id), "{entry}");
}

/// Leads are bounded on both ends at the boundary; the schema repeats the same
/// bounds, but the command must fail before persisting a grant.
#[tokio::test]
async fn a_notice_lead_outside_the_bounds_is_rejected() {
    let (router, pool) = common::router_and_pool().await;
    let fixture = seed_fixture(&pool).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let source_id = common::insert_notify_source(
        &pool,
        &format!("test.policy.bounds.{}", common::unique_suffix()),
    )
    .await;
    let expires_at = (time::OffsetDateTime::now_utc() + time::Duration::days(30))
        .format(&time::format_description::well_known::Rfc3339)
        .expect("the deadline formats");

    for seconds in [json!(-1), json!(315_360_001), json!(1.5), json!("60"), Value::Null] {
        let mut policy = notice_policy(source_id);
        policy["stages"][0]["timing"]["offset_seconds"] = seconds;
        let (status, body) = grant_text(
            &pool,
            actor,
            &router,
            &cookie,
            fixture.person_id,
            json!({
                "account_id": fixture.account_id.to_string(),
                "group_id": fixture.group_id.to_string(),
                "expires_at": expires_at,
                "notice_policy": policy,
            }),
        )
        .await;

        assert!(status.is_client_error(), "{status}: {body}");
        assert!(!body.is_empty(), "invalid duration returns a diagnostic");
    }
}

fn notice_policy(source_id: uuid::Uuid) -> Value {
    json!({"stages": [
        {"id": "holder-first", "timing": {"kind": "before_expiry", "offset_seconds": 604_800},
         "source_id": source_id, "recipients": {"kind": "holder"},
         "subject": "Access for {person_display_name}", "body": "{group_external_id}: {expiry}"},
        {"id": "manager-later", "timing": {"kind": "before_expiry", "offset_seconds": 3661},
         "source_id": source_id, "recipients": {"kind": "manager"},
         "subject": "Reminder", "body": "{days}"},
        {"id": "expired-explicit", "timing": {"kind": "expired"},
         "source_id": source_id, "recipients": {"kind": "addresses", "addresses": ["audit@example.test"]},
         "subject": "Expired", "body": ""}
    ]})
}

#[tokio::test]
async fn omitted_policy_is_refused_and_explicit_empty_creates_no_notices() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    for explicit in [false, true] {
        let fixture = seed_fixture(&pool).await;
        managed(&pool, &router, &cookie, actor, &fixture).await;
        let mut payload = json!({"account_id": fixture.account_id, "group_id": fixture.group_id,
            "expires_at": rfc3339_in(24)});
        if explicit {
            payload["notice_policy"] = json!({"stages": []});
        }
        let (status, created) =
            accept_grant(&pool, actor, &router, &cookie, fixture.person_id, payload).await;
        if !explicit {
            assert_eq!(
                status,
                StatusCode::CONFLICT,
                "missing complete policy is refused: {created}"
            );
            assert_eq!(created, "process notice_policy is not a complete literal setting");
            let stages: i64 = sqlx::query_scalar("select count(*) from grant_notice_stage s join grant_notice_window w on w.id=s.window_id join access_grant g on g.id=w.grant_id where g.person_id=$1")
                .bind(fixture.person_id).fetch_one(&pool).await.unwrap();
            assert_eq!(stages, 0, "omitted policy cannot invent stages or a window");
            continue;
        }
        assert_eq!(status, StatusCode::OK, "{created}");
        assert_eq!(created["notice_policy"], json!({"stages": []}), "{created}");
        let stages: i64 = sqlx::query_scalar("select count(*) from grant_notice_stage s join grant_notice_window w on w.id = s.window_id where w.grant_id = $1")
            .bind(uuid::Uuid::parse_str(created["id"].as_str().unwrap()).unwrap()).fetch_one(&pool).await.unwrap();
        assert_eq!(stages, 0, "omitted/empty policy creates no implicit reminder or expired stage");
    }
}

#[tokio::test]
async fn malformed_policy_fields_and_unsafe_messages_are_rejected() {
    let (router, pool) = common::router_and_pool().await;
    let fixture = seed_fixture(&pool).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let source = common::insert_notify_source(
        &pool,
        &format!("test.policy.invalid.{}", common::unique_suffix()),
    )
    .await;
    let valid = notice_policy(source);
    let mut invalid = vec![Value::Null, json!({"stages": [], "unknown": true})];
    for (field, value) in [
        ("id", json!("bad id")),
        ("subject", json!("Bad\r\nBcc: leak@example.test")),
        ("body", json!("{secret}")),
        ("unknown", json!(true)),
    ] {
        let mut policy = valid.clone();
        policy["stages"][0][field] = value;
        invalid.push(policy);
    }
    let mut duplicate = valid.clone();
    duplicate["stages"][1]["id"] = duplicate["stages"][0]["id"].clone();
    invalid.push(duplicate);
    for (field, value) in [("subject", json!("Ж".repeat(161))), ("body", json!("Ж".repeat(4001)))]
    {
        let mut policy = valid.clone();
        policy["stages"][0][field] = value;
        invalid.push(policy);
    }
    for field in ["timing", "recipients"] {
        let mut policy = valid.clone();
        policy["stages"][0][field]["unknown"] = json!(true);
        invalid.push(policy);
    }
    let mut excessive_stages = valid.clone();
    excessive_stages["stages"] = Value::Array(
        (0..21)
            .map(|index| {
                let mut stage = valid["stages"][0].clone();
                stage["id"] = json!(format!("stage-{index}"));
                stage
            })
            .collect(),
    );
    invalid.push(excessive_stages);
    for addresses in [
        json!([]),
        json!(["bad-address"]),
        json!(["A@example.test", "a@example.test"]),
        json!(["a@example.test\nBcc: b@example.test"]),
        json!((0..101).map(|index| format!("recipient-{index}@example.test")).collect::<Vec<_>>()),
    ] {
        let mut policy = valid.clone();
        policy["stages"][0]["recipients"] = json!({"kind": "addresses", "addresses": addresses});
        invalid.push(policy);
    }
    for policy in invalid {
        let (status, body) = grant_text(
            &pool,
            actor,
            &router,
            &cookie,
            fixture.person_id,
            json!({"account_id": fixture.account_id, "group_id": fixture.group_id,
                "expires_at": rfc3339_in(24), "notice_policy": policy}),
        )
        .await;
        assert!(status.is_client_error(), "{status}: {body}");
        let count: i64 =
            sqlx::query_scalar("select count(*) from access_grant where person_id = $1")
                .bind(fixture.person_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count, 0, "rejected policy must not create a grant");
    }
}

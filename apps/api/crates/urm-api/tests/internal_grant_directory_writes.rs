//! Integration tests for the directory-write side of time-limited access
//! grants: the internal `/internal/grants/*` endpoints the worker polls to
//! add or remove a membership in a directory (`migrations/0001_init.sql`), and the
//! `apply_state`/`revoke_reason`/`source_allows_writes` fields the public
//! grant API exposes.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, Row as _};
use time::{Duration, OffsetDateTime};

#[path = "common/access_commands.rs"]
mod access_commands;
mod common;
#[path = "common/process_execution.rs"]
mod process_execution;

const INTERNAL_TOKEN: &str = "test-internal-directory-writes-token-long-enough";

/// Identifiers of a person with one account and one group in a source
/// configured by the caller.
struct GrantIds {
    person: sqlx::types::Uuid,
    account: sqlx::types::Uuid,
    group: sqlx::types::Uuid,
}

/// Seeds the person/account/group trio; `allow_writes` decides whether the
/// source's config carries `allow_writes: true`, which is what makes a grant
/// `pending` instead of `recorded`.
async fn seed_person(pool: &PgPool, allow_writes: bool) -> GrantIds {
    let config = if allow_writes { json!({ "allow_writes": true }) } else { json!({}) };
    seed_person_with_config(pool, config).await
}

async fn seed_person_with_config(pool: &PgPool, config: Value) -> GrantIds {
    let suffix = common::unique_suffix();
    let source_id =
        common::insert_source_with_config(pool, &format!("test.dirwrites.{suffix}"), config).await;

    let person_id: sqlx::types::Uuid = sqlx::query(
        "insert into person (primary_source_id, display_name) values ($1, $2) returning id",
    )
    .bind(source_id)
    .bind(format!("Directory Write Person {suffix}"))
    .fetch_one(pool)
    .await
    .expect("inserting the person succeeds")
    .get("id");
    let account_id: sqlx::types::Uuid = sqlx::query(
        "insert into account (source_id, external_id, person_id, locator_dn) values ($1, $2, $3, $4) returning id",
    )
    .bind(source_id)
    .bind(sqlx::types::Uuid::new_v4().to_string())
    .bind(person_id)
    .bind(format!("cn=member-{suffix},dc=example"))
    .fetch_one(pool)
    .await
    .expect("inserting the account succeeds")
    .get("id");
    let group_id: sqlx::types::Uuid = sqlx::query(
        "insert into directory_group (source_id, external_id, locator_dn, attributes) values ($1, $2, $3, '{\"membership_support\":\"member_dn\"}') returning id",
    )
    .bind(source_id)
    .bind(sqlx::types::Uuid::new_v4().to_string())
    .bind(format!("cn=group-{suffix},dc=example"))
    .fetch_one(pool)
    .await
    .expect("inserting the group succeeds")
    .get("id");

    GrantIds { person: person_id, account: account_id, group: group_id }
}

#[sqlx::test]
async fn legacy_string_true_never_enables_grant_writes_on_create_list_or_revoke(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_person_with_config(&pool, json!({ "allow_writes": "true" })).await;

    assert_creation_refused(&pool, actor, &fixture).await;
    let created = historical_grant(&router, &pool, &cookie, actor, &fixture).await;
    let grant_id = created["id"].as_str().expect("grant id");

    let listed = list_grants(&router, &cookie, &fixture).await;
    let item = listed["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["id"] == grant_id)
        .expect("listed grant");
    assert_eq!(item["source_allows_writes"], false, "list: {item}");

    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (status, _) = access_commands::accept(
        &pool,
        &internal,
        INTERNAL_TOKEN,
        actor,
        "access.revoke",
        json!({"person_id":fixture.person,"scope":"grant","grant_id":grant_id}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "string true cannot authorise a process mutation");
    let retained = list_grants(&router, &cookie, &fixture).await["items"][0].clone();
    assert_eq!(retained["source_allows_writes"], false);
    assert_eq!(retained["apply_state"], "recorded");
    assert_eq!(retained["revoked_at"], Value::Null);
}

/// Creates a grant through the public API, the path that derives
/// `apply_state` from the source config.
async fn create_grant(
    pool: &PgPool,
    actor: sqlx::types::Uuid,
    router: &Router,
    cookie: &str,
    fixture: &GrantIds,
    expires_in: Duration,
) -> Value {
    let source: sqlx::types::Uuid = sqlx::query_scalar("select source_id from account where id=$1")
        .bind(fixture.account)
        .fetch_one(pool)
        .await
        .unwrap();
    process_execution::managed_directory(
        pool,
        router,
        cookie,
        actor,
        source,
        fixture.account,
        fixture.group,
    )
    .await;
    let expires_at = (OffsetDateTime::now_utc() + expires_in)
        .replace_nanosecond(0)
        .expect("zero nanoseconds is a valid time")
        .format(&time::format_description::well_known::Rfc3339)
        .expect("RFC 3339 formats");
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (status, command) = access_commands::accept(
        pool,
        &internal,
        INTERNAL_TOKEN,
        actor,
        "access.grant",
        json!({
            "person_id":fixture.person,
            "account_id": fixture.account.to_string(),
            "group_id": fixture.group.to_string(),
            "expires_at": expires_at,
            "notice_policy":{"stages":[]},
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{command}");
    let id = command["grant_ids"][0].as_str().unwrap();
    list_grants(router, cookie, fixture).await["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|grant| grant["id"] == id)
        .unwrap()
        .clone()
}

async fn list_grants(router: &Router, cookie: &str, fixture: &GrantIds) -> Value {
    let (status, listed) = common::request(
        router,
        "GET",
        &format!("/api/people/{}/grants", fixture.person),
        Some(cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    listed
}

async fn assert_creation_refused(pool: &PgPool, actor: sqlx::types::Uuid, fixture: &GrantIds) {
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (status, _) = access_commands::accept(
        pool,
        &internal,
        INTERNAL_TOKEN,
        actor,
        "access.grant",
        json!({"person_id":fixture.person,"account_id":fixture.account,
        "group_id":fixture.group,"expires_at":null,"notice_policy":{"stages":[]}}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

async fn historical_grant(
    router: &Router,
    pool: &PgPool,
    cookie: &str,
    actor: sqlx::types::Uuid,
    fixture: &GrantIds,
) -> Value {
    let (source, original): (sqlx::types::Uuid, Value) = sqlx::query_as(
        "select s.id,s.config from source s join account a on a.source_id=s.id where a.id=$1",
    )
    .bind(fixture.account)
    .fetch_one(pool)
    .await
    .unwrap();
    let changed_config = original.get("allow_writes").and_then(Value::as_bool) != Some(true);
    if changed_config {
        sqlx::query(
            "update source set config=jsonb_set(config,'{allow_writes}','true'::jsonb) where id=$1",
        )
        .bind(source)
        .execute(pool)
        .await
        .unwrap();
    }
    let created = create_grant(pool, actor, router, cookie, fixture, Duration::days(5)).await;
    let id = created["id"].as_str().unwrap();
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let claim = claim_write(&internal, id, "apply").await;
    assert_eq!(claim["claimed"], true);
    let (status, _) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/grants/{id}/apply-result"),
        Some(INTERNAL_TOKEN),
        json!({"ok":true,"owned":false,"operation_id":claim["operation_id"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    if changed_config {
        sqlx::query("update source set config=$2 where id=$1")
            .bind(source)
            .bind(original)
            .execute(pool)
            .await
            .unwrap();
    }
    list_grants(router, cookie, fixture).await["items"][0].clone()
}

#[sqlx::test]
async fn preexisting_membership_is_never_owned_or_removed(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_person(&pool, true).await;
    let created = create_grant(&pool, actor, &router, &cookie, &fixture, Duration::days(5)).await;
    let id = created["id"].as_str().expect("grant id");
    let claim = claim_write(&internal, id, "apply").await;
    assert_eq!(claim["claimed"], true);
    let (status, result) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/grants/{id}/apply-result"),
        Some(INTERNAL_TOKEN),
        json!({"ok": true, "owned": false, "operation_id": claim["operation_id"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["apply_state"], "recorded");
    assert_eq!(list_grants(&router, &cookie, &fixture).await["items"][0]["ownership"], "unknown");
    manual_revoke(&pool, actor, &router, &cookie, &fixture, id).await;
    assert!(find(&pending_remove(&internal).await, id).is_none());
}

#[sqlx::test]
async fn a_replayed_noop_cannot_erase_creation_evidence(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_person(&pool, true).await;
    let created = create_grant(&pool, actor, &router, &cookie, &fixture, Duration::days(5)).await;
    let id = created["id"].as_str().expect("grant id");
    apply_result(&pool, &internal, id, true, None).await;
    let operation = claimed_operation(&pool, &internal, id, "apply").await;
    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/grants/{id}/apply-result"),
        Some(INTERNAL_TOKEN),
        json!({"ok": true, "owned": false, "operation_id": operation}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(list_grants(&router, &cookie, &fixture).await["items"][0]["ownership"], "urm");
    manual_revoke(&pool, actor, &router, &cookie, &fixture, id).await;
    assert!(find(&pending_remove(&internal).await, id).is_some());
}

#[sqlx::test]
async fn active_or_pending_removal_blocks_regrant_until_proved_ack(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_person(&pool, true).await;
    let created = create_grant(&pool, actor, &router, &cookie, &fixture, Duration::days(5)).await;
    let id = created["id"].as_str().expect("grant id");
    apply_result(&pool, &internal, id, true, None).await;
    let (status, _) = access_commands::accept(
        &pool,
        &internal,
        INTERNAL_TOKEN,
        actor,
        "access.grant",
        json!({"person_id":fixture.person,"account_id":fixture.account,
        "group_id":fixture.group,"expires_at":null,"notice_policy":{"stages":[]}}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "an active grant excludes another obligation");
    manual_revoke(&pool, actor, &router, &cookie, &fixture, id).await;
    assert!(find(&pending_remove(&internal).await, id).is_some());
    let (status, _) = access_commands::accept(&pool, &internal, INTERNAL_TOKEN, actor, "access.grant", json!({"person_id":fixture.person,"account_id":fixture.account,"group_id":fixture.group,"expires_at":null,"notice_policy":{"stages":[]}})).await;
    assert_eq!(status, StatusCode::CONFLICT, "a pending removal excludes another obligation");
    assert_eq!(remove_result(&pool, &internal, id, true, None).await.0, StatusCode::OK);
    let (status, _) = access_commands::accept(&pool, &internal, INTERNAL_TOKEN, actor, "access.grant", json!({"person_id":fixture.person,"account_id":fixture.account,"group_id":fixture.group,"expires_at":null,"notice_policy":{"stages":[]}})).await;
    assert_eq!(status, StatusCode::OK);
}

#[sqlx::test]
async fn an_unfinished_apply_blocks_regrant_after_revocation_and_never_times_out(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_person(&pool, true).await;
    let created = create_grant(&pool, actor, &router, &cookie, &fixture, Duration::days(5)).await;
    let id = created["id"].as_str().expect("grant id");
    assert_eq!(claim_write(&internal, id, "apply").await["claimed"], true);
    manual_revoke(&pool, actor, &router, &cookie, &fixture, id).await;
    // An unfinished claim's start is written once and retained: no supported
    // path backdates it, so an elapsed-time reopen cannot be manufactured and
    // the claim below stays refused however long the write has been open.
    let aged = sqlx::query(
        "update access_grant set write_started_at = now() - interval '1 year' where id = $1",
    )
    .bind(id.parse::<sqlx::types::Uuid>().unwrap())
    .execute(&pool)
    .await;
    assert!(aged.is_err(), "the obligation guard retains an unfinished write's start");
    assert_eq!(claim_write(&internal, id, "apply").await["claimed"], false);
    assert_eq!(list_grants(&router, &cookie, &fixture).await["items"][0]["write_in_flight"], true);
    let (status, _) = access_commands::accept(
        &pool,
        &internal,
        INTERNAL_TOKEN,
        actor,
        "access.grant",
        json!({"person_id":fixture.person,"account_id":fixture.account,
        "group_id":fixture.group,"expires_at":null,"notice_policy":{"stages":[]}}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/grants/{id}/apply-result"),
        Some(INTERNAL_TOKEN),
        json!({"operation_id": sqlx::types::Uuid::new_v4(), "ok": true, "owned": true}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "another attempt cannot acknowledge the claim");
    assert_eq!(apply_result(&pool, &internal, id, true, None).await.0, StatusCode::OK);
    assert!(find(&pending_remove(&internal).await, id).is_some());
}

#[sqlx::test]
async fn a_remove_claim_is_single_use_even_after_pair_reuse(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_person(&pool, true).await;
    let created = create_grant(&pool, actor, &router, &cookie, &fixture, Duration::days(5)).await;
    let id = created["id"].as_str().expect("grant id");
    apply_result(&pool, &internal, id, true, None).await;
    manual_revoke(&pool, actor, &router, &cookie, &fixture, id).await;
    let (first, second) =
        tokio::join!(claim_write(&internal, id, "remove"), claim_write(&internal, id, "remove"));
    assert_ne!(first["claimed"], second["claimed"], "exactly one concurrent claim wins");
    assert_eq!(remove_result(&pool, &internal, id, true, None).await.0, StatusCode::OK);
    // External operator restores the membership; a stale candidate must not delete it.
    sqlx::query("insert into group_membership (account_id, group_id) values ($1, $2)")
        .bind(fixture.account)
        .bind(fixture.group)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(claim_write(&internal, id, "remove").await["claimed"], false);
    let (status, command) = access_commands::accept(&pool, &internal, INTERNAL_TOKEN, actor,
        "access.adopt", json!({"person_id":fixture.person,"account_id":fixture.account,
        "group_id":fixture.group,"expires_at":null,"notice_policy":{"stages":[]},"accept_management":true})).await;
    assert_eq!(status, StatusCode::OK, "{command}");
    let adopted = list_grants(&router, &cookie, &fixture).await["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|grant| grant["id"] == command["grant_ids"][0])
        .unwrap()
        .clone();
    assert_eq!(claim_write(&internal, id, "remove").await["claimed"], false);
    assert!(find(&pending_apply(&internal).await, adopted["id"].as_str().unwrap()).is_none());
    let adopted_id = adopted["id"].as_str().unwrap();
    manual_revoke(&pool, actor, &router, &cookie, &fixture, adopted_id).await;
    assert_eq!(claim_write(&internal, adopted_id, "remove").await["claimed"], true);
}

#[sqlx::test]
async fn omitted_ownership_never_authorizes_removal(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_person(&pool, true).await;
    let created = create_grant(&pool, actor, &router, &cookie, &fixture, Duration::days(5)).await;
    let id = created["id"].as_str().unwrap();
    let claim = claim_write(&internal, id, "apply").await;
    assert_eq!(claim["claimed"], true);
    let (status, _) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/grants/{id}/apply-result"),
        Some(INTERNAL_TOKEN),
        json!({"operation_id": claim["operation_id"], "ok": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    manual_revoke(&pool, actor, &router, &cookie, &fixture, id).await;
    assert_eq!(claim_write(&internal, id, "remove").await["claimed"], false);
}

#[sqlx::test]
async fn acquired_membership_claim_preserves_provider_binding_for_actor_independent_cleanup(
    pool: PgPool,
) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_person(&pool, true).await;
    let created = create_grant(&pool, actor, &router, &cookie, &fixture, Duration::days(5)).await;
    let id = created["id"].as_str().unwrap();
    let accepted: Value =
        sqlx::query_scalar("select provider_receipt->'provider' from access_grant where id=$1")
            .bind(id.parse::<sqlx::types::Uuid>().unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    let apply = claim_write(&internal, id, "apply").await;
    assert_eq!(apply["claimed"], true, "{apply}");
    assert_eq!(apply_result(&pool, &internal, id, true, None).await.0, StatusCode::OK);
    manual_revoke(&pool, actor, &router, &cookie, &fixture, id).await;
    sqlx::query("delete from group_role_mapping where group_name in (select unnest(oidc_groups) from principal where id=$1)")
        .bind(actor).execute(&pool).await.unwrap();
    let remove = claim_write(&internal, id, "remove").await;
    assert_eq!(remove["claimed"], true, "{remove}");
    assert_ne!(apply["operation_id"], remove["operation_id"]);
    for claim in [&apply, &remove] {
        let record = &claim["record"];
        assert_eq!(record["package"], accepted["package"], "{claim}");
        assert_eq!(record["source_kind"], accepted["kind"], "{claim}");
        assert_eq!(record["content_digest"], accepted["digest"], "{claim}");
        assert_eq!(record["resource_spec"], accepted["spec"], "{claim}");
        assert_eq!(record["member_ref"]["source_id"], accepted["source_id"], "{claim}");
        assert_eq!(record["group_ref"]["source_id"], accepted["source_id"], "{claim}");
    }
}

async fn manual_revoke(
    pool: &PgPool,
    actor: sqlx::types::Uuid,
    router: &Router,
    cookie: &str,
    fixture: &GrantIds,
    grant_id: &str,
) -> Value {
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (status, command) = access_commands::accept(
        pool,
        &internal,
        INTERNAL_TOKEN,
        actor,
        "access.revoke",
        json!({"person_id":fixture.person,"scope":"grant","grant_id":grant_id}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{command}");
    list_grants(router, cookie, fixture).await["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|grant| grant["id"] == grant_id)
        .unwrap()
        .clone()
}

async fn pending_apply(internal: &Router) -> Vec<Value> {
    let (status, body) = common::request_with_bearer(
        internal,
        "/internal/grants/pending-apply",
        Some(INTERNAL_TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body.as_array().cloned().expect("the pending-apply list is an array")
}

async fn pending_remove(internal: &Router) -> Vec<Value> {
    let (status, body) = common::request_with_bearer(
        internal,
        "/internal/grants/pending-remove",
        Some(INTERNAL_TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body.as_array().cloned().expect("the pending-remove list is an array")
}

async fn expired_unrevoked(internal: &Router) -> Vec<Value> {
    let (status, body) = common::request_with_bearer(
        internal,
        "/internal/grants/expired-unrevoked",
        Some(INTERNAL_TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body.as_array().cloned().expect("the expired-unrevoked list is an array")
}

fn find<'a>(records: &'a [Value], grant_id: &str) -> Option<&'a Value> {
    records.iter().find(|entry| entry["grant_id"] == grant_id)
}

/// Сколько событий аудита `access.grant.applied` называют этот грант.
/// `target` — идентификатор гранта, уникальный внутри одного теста, поэтому
/// `count` здесь не зависит от других строк append-only-таблицы.
async fn applied_audit_count(pool: &PgPool, grant_id: &str) -> i64 {
    sqlx::query_scalar(
        "select count(*) from audit_event where action = 'access.grant.applied' and target = $1",
    )
    .bind(grant_id)
    .fetch_one(pool)
    .await
    .expect("audit_event is readable")
}

async fn claim_write(internal: &Router, grant_id: &str, kind: &str) -> Value {
    let operation = sqlx::types::Uuid::new_v4();
    let (status, mut body) = common::request_with_bearer_and_body(
        internal,
        "POST",
        &format!("/internal/grants/{grant_id}/write-claim"),
        Some(INTERNAL_TOKEN),
        json!({"operation_id": operation, "kind": kind}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{status}: {body}");
    body["operation_id"] = json!(operation);
    body
}

async fn claimed_operation(
    pool: &PgPool,
    internal: &Router,
    grant_id: &str,
    kind: &str,
) -> sqlx::types::Uuid {
    let id: sqlx::types::Uuid = grant_id.parse().unwrap();
    let current: (Option<sqlx::types::Uuid>, Option<String>) =
        sqlx::query_as("select write_operation_id,write_kind from access_grant where id=$1")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap();
    if current.1.as_deref() == Some(kind) {
        return current.0.expect("acquired write has an operation");
    }
    let claim = claim_write(internal, grant_id, kind).await;
    assert_eq!(claim["claimed"], true, "{claim}");
    claim["operation_id"].as_str().unwrap().parse().unwrap()
}

async fn assert_identity_claim_refused(internal: &Router, pool: &PgPool, id: &str, kind: &str) {
    let before: Value = sqlx::query_scalar("select jsonb_build_array(person_id,account_id,group_id,provider_receipt,write_operation_id,write_kind,write_started_at,write_finished_at) from access_grant where id=$1")
        .bind(id.parse::<sqlx::types::Uuid>().unwrap()).fetch_one(pool).await.unwrap();
    let (status, body) = common::request_with_bearer_and_body(
        internal,
        "POST",
        &format!("/internal/grants/{id}/write-claim"),
        Some(INTERNAL_TOKEN),
        json!({"operation_id": sqlx::types::Uuid::new_v4(), "kind": kind}),
    )
    .await;
    assert!(
        status == StatusCode::CONFLICT || (status == StatusCode::OK && body["claimed"] == false),
        "{id}/{kind}: {status} {body}"
    );
    let after: Value = sqlx::query_scalar("select jsonb_build_array(person_id,account_id,group_id,provider_receipt,write_operation_id,write_kind,write_started_at,write_finished_at) from access_grant where id=$1")
        .bind(id.parse::<sqlx::types::Uuid>().unwrap()).fetch_one(pool).await.unwrap();
    assert_eq!(after, before, "{id}/{kind}: refusal must preserve the accepted identity and write");
}

#[sqlx::test]
async fn identity_claims_refuse_absent_targets(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    for kind in ["apply", "remove"] {
        for unsafe_identity in ["absent_account", "absent_group"] {
            let fixture = seed_person(&pool, true).await;
            let created =
                create_grant(&pool, actor, &router, &cookie, &fixture, Duration::days(5)).await;
            let id = created["id"].as_str().unwrap();
            if kind == "remove" {
                assert_eq!(apply_result(&pool, &internal, id, true, None).await.0, StatusCode::OK);
                manual_revoke(&pool, actor, &router, &cookie, &fixture, id).await;
            }
            match unsafe_identity {
                "absent_account" => {
                    sqlx::query("update account set absent_since=now() where id=$1")
                        .bind(fixture.account)
                        .execute(&pool)
                        .await
                        .unwrap();
                }
                "absent_group" => {
                    sqlx::query("update directory_group set absent_since=now() where id=$1")
                        .bind(fixture.group)
                        .execute(&pool)
                        .await
                        .unwrap();
                }
                _ => unreachable!("the fixture enumerates the target and readiness cases"),
            }
            assert_identity_claim_refused(&internal, &pool, id, kind).await;
            let pending = if kind == "apply" {
                pending_apply(&internal).await
            } else {
                pending_remove(&internal).await
            };
            assert!(find(&pending, id).is_none());
        }
    }
}

#[sqlx::test]
async fn identity_claims_reject_rebound_person_and_wrong_source(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    for kind in ["apply", "remove"] {
        for mutation in ["rebound_person", "wrong_source"] {
            let fixture = seed_person(&pool, true).await;
            let created =
                create_grant(&pool, actor, &router, &cookie, &fixture, Duration::days(5)).await;
            let id = created["id"].as_str().unwrap();
            if kind == "remove" {
                assert_eq!(apply_result(&pool, &internal, id, true, None).await.0, StatusCode::OK);
                manual_revoke(&pool, actor, &router, &cookie, &fixture, id).await;
            }
            match mutation {
                "rebound_person" => {
                    let other: sqlx::types::Uuid = sqlx::query_scalar(
                        "insert into person(primary_source_id,display_name) select source_id,'Rebound person' from account where id=$1 returning id",
                    ).bind(fixture.account).fetch_one(&pool).await.unwrap();
                    sqlx::query("update account set person_id=$2 where id=$1")
                        .bind(fixture.account)
                        .bind(other)
                        .execute(&pool)
                        .await
                        .unwrap();
                }
                "wrong_source" => {
                    let other = seed_person(&pool, true).await;
                    sqlx::query("update directory_group set source_id=(select source_id from account where id=$2) where id=$1")
                        .bind(fixture.group).bind(other.account).execute(&pool).await.unwrap();
                }
                _ => unreachable!("the fixture enumerates the two target mutations"),
            }
            assert_identity_claim_refused(&internal, &pool, id, kind).await;
        }
    }
}

async fn apply_result(
    pool: &PgPool,
    internal: &Router,
    grant_id: &str,
    ok: bool,
    error: Option<&str>,
) -> (StatusCode, Value) {
    let operation = claimed_operation(pool, internal, grant_id, "apply").await;
    // A successful apply reports `owned` when the write actually created the
    // membership; a failed apply never owns it. Tests that need to exercise a
    // pre-existing (not owned) success call the endpoint with a raw body.
    common::request_with_bearer_and_body(
        internal,
        "POST",
        &format!("/internal/grants/{grant_id}/apply-result"),
        Some(INTERNAL_TOKEN),
        json!({ "ok": ok, "error": error, "owned": ok, "operation_id": operation }),
    )
    .await
}

async fn remove_result(
    pool: &PgPool,
    internal: &Router,
    grant_id: &str,
    ok: bool,
    error: Option<&str>,
) -> (StatusCode, Value) {
    let operation = claimed_operation(pool, internal, grant_id, "remove").await;
    common::request_with_bearer_and_body(
        internal,
        "POST",
        &format!("/internal/grants/{grant_id}/remove-result"),
        Some(INTERNAL_TOKEN),
        json!({ "ok": ok, "error": error, "operation_id": operation }),
    )
    .await
}

/// Moves a grant's window into the past without touching `revoked_at`, the
/// only way to build a closed-window grant through SQL the API would reject.
async fn expire_now(pool: &PgPool, grant_id: &str) {
    let id = grant_id.parse::<sqlx::types::Uuid>().expect("grant id is a UUID");
    sqlx::query("update access_grant set expires_at = now() - interval '1 hour' where id = $1")
        .bind(id)
        .execute(pool)
        .await
        .expect("the grant window is moved into the past");
}

async fn stored_reason_and_state(pool: &PgPool, grant_id: &str) -> (String, Option<String>, bool) {
    let id = grant_id.parse::<sqlx::types::Uuid>().expect("grant id is a UUID");
    let row = sqlx::query(
        "select apply_state, revoke_reason, revoked_at from access_grant where id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .expect("the grant row is readable");
    let apply_state: String = row.get("apply_state");
    let revoke_reason: Option<String> = row.get("revoke_reason");
    let revoked_at: Option<OffsetDateTime> = row.get("revoked_at");
    (apply_state, revoke_reason, revoked_at.is_some())
}

#[sqlx::test]
async fn a_write_enabled_grant_is_pending_and_offered_for_apply(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_person(&pool, true).await;

    let created = create_grant(&pool, actor, &router, &cookie, &fixture, Duration::days(5)).await;
    assert_eq!(created["apply_state"], "pending", "{created}");
    assert_eq!(created["source_allows_writes"], true, "{created}");
    let grant_id = created["id"].as_str().expect("id is a string");

    let records = pending_apply(&internal).await;
    let entry = find(&records, grant_id).expect("the pending grant is offered for apply");
    assert_eq!(entry["source_kind"], "directory.ldap", "{entry}");
    assert_eq!(entry["source_config"]["allow_writes"], true, "{entry}");
    assert_eq!(entry["member_ref"]["resource_type"], "user");
    assert_eq!(entry["group_ref"]["resource_type"], "group");
    assert!(
        sqlx::types::Uuid::parse_str(entry["member_ref"]["external_id"].as_str().unwrap()).is_ok()
    );
    assert!(
        sqlx::types::Uuid::parse_str(entry["group_ref"]["external_id"].as_str().unwrap()).is_ok()
    );
    let (source, member, group): (sqlx::types::Uuid, String, String) = sqlx::query_as(
        "select a.source_id,a.external_id,d.external_id from account a join directory_group d on d.id=$2 where a.id=$1",
    ).bind(fixture.account).bind(fixture.group).fetch_one(&pool).await.unwrap();
    assert_eq!(entry["member_ref"]["source_id"], source.to_string());
    assert_eq!(entry["group_ref"]["source_id"], source.to_string());
    assert_eq!(entry["member_ref"]["external_id"], member);
    assert_eq!(entry["group_ref"]["external_id"], group);
}

#[sqlx::test]
async fn a_source_without_write_permission_refuses_new_management(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_person(&pool, false).await;
    assert_creation_refused(&pool, actor, &fixture).await;
    assert_eq!(list_grants(&router, &cookie, &fixture).await["total"], 0);
}

#[sqlx::test]
async fn source_allows_writes_is_exposed_on_the_grant_list(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let writable = seed_person(&pool, true).await;
    let readonly = seed_person(&pool, false).await;

    let writable_grant =
        create_grant(&pool, actor, &router, &cookie, &writable, Duration::days(5)).await;
    let readonly_grant = historical_grant(&router, &pool, &cookie, actor, &readonly).await;

    let listed = list_grants(&router, &cookie, &writable).await;
    let items = listed["items"].as_array().expect("items is an array");
    let item = items
        .iter()
        .find(|item| item["id"] == writable_grant["id"])
        .expect("the writable grant is listed");
    assert_eq!(item["source_allows_writes"], true, "{listed}");

    let listed = list_grants(&router, &cookie, &readonly).await;
    let items = listed["items"].as_array().expect("items is an array");
    let item = items
        .iter()
        .find(|item| item["id"] == readonly_grant["id"])
        .expect("the read-only grant is listed");
    assert_eq!(item["source_allows_writes"], false, "{listed}");
}

#[sqlx::test]
async fn apply_result_moves_to_applied_and_pending_remove_waits_for_revocation(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_person(&pool, true).await;

    let created = create_grant(&pool, actor, &router, &cookie, &fixture, Duration::days(5)).await;
    let grant_id = created["id"].as_str().expect("id is a string").to_owned();

    let (status, body) = apply_result(&pool, &internal, &grant_id, true, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["grant_id"], grant_id, "{body}");
    assert_eq!(body["apply_state"], "applied", "{body}");
    assert!(
        find(&pending_apply(&internal).await, &grant_id).is_none(),
        "an applied grant is no longer pending"
    );
    assert!(
        find(&pending_remove(&internal).await, &grant_id).is_none(),
        "a live grant must not be offered for removal"
    );

    manual_revoke(&pool, actor, &router, &cookie, &fixture, &grant_id).await;
    let records = pending_remove(&internal).await;
    let entry = find(&records, &grant_id).expect("a revoked applied grant is offered for removal");
    assert_eq!(entry["member_ref"]["resource_type"], "user");
}

/// Оператор отзывает грант, пока воркер ещё внутри записи в LDAP, поэтому грант
/// понижается до `recorded`; участие при этом всё равно приземляется. Отчёт об
/// успехе должен записать эту приземлившуюся запись — иначе участие остаётся
/// неизвестным URM и сканирование удаления его никогда не удалит.
#[sqlx::test]
async fn apply_result_lands_on_a_grant_revoked_while_pending_and_enters_removal(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_person(&pool, true).await;

    let created = create_grant(&pool, actor, &router, &cookie, &fixture, Duration::days(5)).await;
    let grant_id = created["id"].as_str().expect("id is a string").to_owned();

    assert_eq!(claim_write(&internal, &grant_id, "apply").await["claimed"], true);
    manual_revoke(&pool, actor, &router, &cookie, &fixture, &grant_id).await;
    let (state, _, _) = stored_reason_and_state(&pool, &grant_id).await;
    assert_eq!(state, "recorded", "revoking a pending grant downgrades it");

    let (status, body) = apply_result(&pool, &internal, &grant_id, true, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["apply_state"], "applied",
        "a landed write must be recorded even after a revoke: {body}"
    );
    assert!(
        common::audit_event_exists(&pool, "access.grant.applied", &grant_id).await,
        "the landed write leaves its audit event"
    );
    let records = pending_remove(&internal).await;
    let entry =
        find(&records, &grant_id).expect("the landed membership must be offered for removal");
    assert_eq!(entry["member_ref"]["resource_type"], "user");
}

#[sqlx::test]
async fn a_repeat_apply_success_does_not_audit_twice(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_person(&pool, true).await;

    let created = create_grant(&pool, actor, &router, &cookie, &fixture, Duration::days(5)).await;
    let grant_id = created["id"].as_str().expect("id is a string").to_owned();
    assert_eq!(claim_write(&internal, &grant_id, "apply").await["claimed"], true);
    manual_revoke(&pool, actor, &router, &cookie, &fixture, &grant_id).await;

    let (status, body) = apply_result(&pool, &internal, &grant_id, true, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["apply_state"], "applied", "{body}");

    let (status, body) = apply_result(&pool, &internal, &grant_id, true, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["apply_state"], "applied", "{body}");

    assert_eq!(
        applied_audit_count(&pool, &grant_id).await,
        1,
        "a repeated success reports the same state without a second audit event"
    );
}

/// Неудача, пришедшая после того, как участие уже приземлилось, не должна его
/// откатывать: сканирование удаления зависит от того, что `applied` остаётся на
/// месте.
#[sqlx::test]
async fn a_late_apply_failure_does_not_undo_a_landed_apply(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_person(&pool, true).await;

    let created = create_grant(&pool, actor, &router, &cookie, &fixture, Duration::days(5)).await;
    let grant_id = created["id"].as_str().expect("id is a string").to_owned();
    assert_eq!(claim_write(&internal, &grant_id, "apply").await["claimed"], true);
    manual_revoke(&pool, actor, &router, &cookie, &fixture, &grant_id).await;

    let (status, body) = apply_result(&pool, &internal, &grant_id, true, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["apply_state"], "applied", "{body}");

    let (status, body) =
        apply_result(&pool, &internal, &grant_id, false, Some("late bind failure")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["apply_state"], "applied",
        "a late failure must not move an applied grant back to failed: {body}"
    );
    let (state, _, _) = stored_reason_and_state(&pool, &grant_id).await;
    assert_eq!(state, "applied", "the stored state stays applied");
    assert!(
        !common::audit_event_exists(&pool, "access.grant.apply_failed", &grant_id).await,
        "a failure that changed nothing must not leave a failure audit event"
    );
}

#[sqlx::test]
async fn apply_result_failure_stores_the_error_text(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_person(&pool, true).await;

    let created = create_grant(&pool, actor, &router, &cookie, &fixture, Duration::days(5)).await;
    let grant_id = created["id"].as_str().expect("id is a string").to_owned();

    let (status, body) =
        apply_result(&pool, &internal, &grant_id, false, Some("bind failed")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["apply_state"], "failed", "{body}");

    let (state, reason, revoked) = stored_reason_and_state(&pool, &grant_id).await;
    assert_eq!(state, "failed");
    assert!(reason.is_none());
    assert!(!revoked);

    let listed = list_grants(&router, &cookie, &fixture).await;
    let item = listed["items"]
        .as_array()
        .expect("items is an array")
        .iter()
        .find(|item| item["id"] == created["id"])
        .expect("the failed grant is listed");
    assert_eq!(item["apply_error"], "bind failed", "{listed}");
    assert!(item["applied_at"].is_string(), "{listed}");
}

#[sqlx::test]
async fn revoke_expired_only_touches_a_closed_window_and_downgrades_pending(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_person(&pool, true).await;

    let created = create_grant(&pool, actor, &router, &cookie, &fixture, Duration::days(5)).await;
    let grant_id = created["id"].as_str().expect("id is a string").to_owned();

    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/grants/{grant_id}/revoke-expired"),
        Some(INTERNAL_TOKEN),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "a live grant is not expired: {body}");
    let (state, reason, revoked) = stored_reason_and_state(&pool, &grant_id).await;
    assert_eq!(state, "pending");
    assert!(reason.is_none());
    assert!(!revoked);

    expire_now(&pool, &grant_id).await;
    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/grants/{grant_id}/revoke-expired"),
        Some(INTERNAL_TOKEN),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["grant_id"], grant_id, "{body}");
    assert!(body["revoked_at"].is_string(), "{body}");

    let (state, reason, revoked) = stored_reason_and_state(&pool, &grant_id).await;
    assert_eq!(state, "recorded", "a never-applied pending grant is downgraded");
    assert_eq!(reason.as_deref(), Some("expired"));
    assert!(revoked, "the closed window is revoked");
    assert!(
        common::audit_event_exists(&pool, "access.grant.expired", &grant_id).await,
        "the system records the expiry revocation"
    );
}

#[sqlx::test]
async fn manual_revoke_records_the_reason_and_downgrades_pending(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_person(&pool, true).await;

    let created = create_grant(&pool, actor, &router, &cookie, &fixture, Duration::days(5)).await;
    let grant_id = created["id"].as_str().expect("id is a string").to_owned();

    let revoked = manual_revoke(&pool, actor, &router, &cookie, &fixture, &grant_id).await;
    assert_eq!(revoked["revoke_reason"], "manual", "{revoked}");
    assert_eq!(revoked["apply_state"], "recorded", "{revoked}");
    assert!(
        find(&pending_remove(&internal).await, &grant_id).is_none(),
        "a grant downgraded to recorded must never enter the removal scan"
    );
}

#[sqlx::test]
async fn remove_result_stamps_the_removal_and_drops_it_from_pending_remove(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_person(&pool, true).await;

    let created = create_grant(&pool, actor, &router, &cookie, &fixture, Duration::days(5)).await;
    let grant_id = created["id"].as_str().expect("id is a string").to_owned();
    let (status, body) = apply_result(&pool, &internal, &grant_id, true, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    manual_revoke(&pool, actor, &router, &cookie, &fixture, &grant_id).await;
    assert!(find(&pending_remove(&internal).await, &grant_id).is_some());

    let (status, body) = remove_result(&pool, &internal, &grant_id, true, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["grant_id"], grant_id, "{body}");
    assert!(body["membership_removed_at"].is_string(), "{body}");
    assert!(
        find(&pending_remove(&internal).await, &grant_id).is_none(),
        "a removed membership leaves the scan"
    );
    assert!(
        common::audit_event_exists(&pool, "access.grant.membership_removed", &grant_id).await,
        "the system records the completed removal"
    );
}

#[sqlx::test]
async fn a_failed_write_that_is_revoked_is_not_offered_for_removal(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_person(&pool, true).await;

    let created = create_grant(&pool, actor, &router, &cookie, &fixture, Duration::days(5)).await;
    let grant_id = created["id"].as_str().expect("id is a string").to_owned();

    let (status, body) =
        apply_result(&pool, &internal, &grant_id, false, Some("modify refused")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["apply_state"], "failed", "{body}");

    manual_revoke(&pool, actor, &router, &cookie, &fixture, &grant_id).await;

    assert!(
        find(&pending_remove(&internal).await, &grant_id).is_none(),
        "a write that never landed has no membership to remove"
    );
    let (state, reason, revoked) = stored_reason_and_state(&pool, &grant_id).await;
    assert_eq!(state, "failed", "a failed write is not downgraded");
    assert_eq!(reason.as_deref(), Some("manual"));
    assert!(revoked);
}

#[sqlx::test]
async fn expired_unrevoked_lists_a_closed_window_until_it_is_revoked(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_person(&pool, true).await;

    let created = create_grant(&pool, actor, &router, &cookie, &fixture, Duration::days(5)).await;
    let grant_id = created["id"].as_str().expect("id is a string").to_owned();

    assert!(
        find(&expired_unrevoked(&internal).await, &grant_id).is_none(),
        "a window still open is not expired"
    );

    expire_now(&pool, &grant_id).await;
    let records = expired_unrevoked(&internal).await;
    let entry = find(&records, &grant_id).expect("a closed live window is listed");
    assert!(entry["grant_id"].is_string(), "{entry}");

    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/grants/{grant_id}/revoke-expired"),
        Some(INTERNAL_TOKEN),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        find(&expired_unrevoked(&internal).await, &grant_id).is_none(),
        "a revoked grant leaves the expired scan"
    );
}

#[sqlx::test]
async fn directory_write_endpoints_reject_unknown_and_malformed_grants(pool: PgPool) {
    let _router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool, INTERNAL_TOKEN);
    let unknown = "00000000-0000-0000-0000-000000000000";

    for path in [
        format!("/internal/grants/{unknown}/apply-result"),
        format!("/internal/grants/{unknown}/remove-result"),
        format!("/internal/grants/{unknown}/revoke-expired"),
    ] {
        let (status, body) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &path,
            Some(INTERNAL_TOKEN),
            json!({ "ok": true, "error": null, "operation_id": unknown }),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
    }

    for path in
        ["/internal/grants/not-a-uuid/apply-result", "/internal/grants/not-a-uuid/remove-result"]
    {
        let (status, body) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            path,
            Some(INTERNAL_TOKEN),
            json!({ "ok": true, "error": null, "operation_id": unknown }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
    }

    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/grants/not-a-uuid/revoke-expired",
        Some(INTERNAL_TOKEN),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[sqlx::test]
async fn openldap_pending_directory_writes_follow_live_transactional_opt_in(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed_person(&pool, true).await;
    let transactional = json!({"allow_writes":true,"dialect":"openldap","mode":"ldaps",
        "openldap_transactional_memberships":true,
        "user_parent_dn":"ou=People,dc=test","group_parent_dn":"ou=Groups,dc=test"});
    let mut plain = transactional.clone();
    plain["mode"] = json!("plain");
    let source: sqlx::types::Uuid = sqlx::query_scalar("select source_id from account where id=$1")
        .bind(fixture.account)
        .fetch_one(&pool)
        .await
        .unwrap();
    sqlx::query("update source set config=$2 where id=$1")
        .bind(source)
        .bind(&transactional)
        .execute(&pool)
        .await
        .unwrap();
    let created = create_grant(&pool, actor, &router, &cookie, &fixture, Duration::days(5)).await;
    let grant_id = created["id"].as_str().expect("id is a string");
    assert!(find(&pending_apply(&internal).await, grant_id).is_some());
    sqlx::query("update source set config=$2 where id=$1")
        .bind(source)
        .bind(&plain)
        .execute(&pool)
        .await
        .unwrap();
    assert!(find(&pending_apply(&internal).await, grant_id).is_none());
    sqlx::query("update source set config=$2 where id=$1")
        .bind(source)
        .bind(&transactional)
        .execute(&pool)
        .await
        .unwrap();
    assert!(find(&pending_apply(&internal).await, grant_id).is_some());
    assert_eq!(apply_result(&pool, &internal, grant_id, true, None).await.0, StatusCode::OK);
    manual_revoke(&pool, actor, &router, &cookie, &fixture, grant_id).await;
    assert!(find(&pending_remove(&internal).await, grant_id).is_some());
    sqlx::query("update source set config=$2 where id=$1")
        .bind(source)
        .bind(&plain)
        .execute(&pool)
        .await
        .unwrap();
    assert!(find(&pending_remove(&internal).await, grant_id).is_none());
}

#[tokio::test]
async fn provider_config_schema_accepts_and_validates_allow_writes() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;

    let accepted = format!("test-source-{}", common::unique_suffix());
    let (status, body) = common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({
            "name": accepted,
            "kind": "directory.ldap",
            "config": { "allow_writes": false },
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["config"]["allow_writes"], false, "{body}");

    let rejected = format!("test-source-{}", common::unique_suffix());
    let (status, body) = common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({
            "name": rejected,
            "kind": "directory.ldap",
            "config": { "allow_writes": "yes" },
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "allow_writes must be boolean: {body}");
}

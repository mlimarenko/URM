//! Integration tests for `GET /api/access` (the canonical inventory) and the
//! process-only managed-membership command boundary.
//!
//! The fixture inserts the observed facts directly so a test states exactly
//! which account belongs to the person, which source a group comes from and
//! whether the membership is observed. Session fabrication follows
//! `tests/access_grants.rs`.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, Row as _};
use time::macros::datetime;

#[path = "common/access_commands.rs"]
mod access_commands;
mod common;
#[path = "common/process_execution.rs"]
mod process_execution;

const INTERNAL_TOKEN: &str = "test-inventory-process-worker-token";

const NO_PERMISSIONS_ROLE: &str = "test-role-with-no-permissions";

async fn get_access(router: &Router, cookie: &str, query: &str) -> (StatusCode, Value) {
    let path =
        if query.is_empty() { "/api/access".to_owned() } else { format!("/api/access?{query}") };
    common::request(router, "GET", &path, Some(cookie), None).await
}

/// Builds one inventory path: `filters` is a single JSON document, so its `{`,
/// `"` and `,` have to be percent-encoded before they can ride in a request URI.
fn access_path(filters: &Value, extra: &[(&str, &str)]) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("filters", &filters.to_string());
    for (key, value) in extra {
        query.append_pair(key, value);
    }
    format!("/api/access?{}", query.finish())
}

#[tokio::test]
async fn display_label_projection_preserves_the_directory_contract() {
    let (_, pool) = common::router_and_pool().await;
    for (name, external, locator, expected) in [
        (
            Some("Cloud administrators"),
            Some("cn=cloud,ou=Group,dc=example"),
            None,
            "Cloud administrators",
        ),
        (None, Some("cn=cloud,ou=Group,dc=example"), None, "cloud"),
        (None, Some("uid=a.example,ou=People,dc=example"), None, "a.example"),
        (None, Some(r"CN=Readers\, west,OU=Groups,DC=example"), None, "Readers, west"),
        (None, Some(r"cn=50%\2c west,dc=example"), None, "50%, west"),
        (None, Some(r"cn=\d0\9b\d0\b5\d1\81,dc=example"), None, "Лес"),
        (None, Some("mail@example.org"), None, "mail@example.org"),
        (None, Some("cn=Readers+uid=123,dc=example"), None, "cn=Readers+uid=123,dc=example"),
        (None, Some("cn=#04024869,dc=example"), None, "cn=#04024869,dc=example"),
        (None, Some(r"cn=bad\ff,dc=example"), None, r"cn=bad\ff,dc=example"),
        (None, Some("1.2.840.113556=Readers,dc=example"), None, "Readers"),
        (None, Some("1=Readers,dc=example"), None, "1=Readers,dc=example"),
        (None, Some(r"cn=bad\q,dc=example"), None, r"cn=bad\q,dc=example"),
        (None, Some("cn=,dc=example"), None, "cn=,dc=example"),
        (
            Some("cn=admins,ou=Group,dc=example"),
            Some("stable-id"),
            Some("cn=admins,ou=Group,dc=example"),
            "admins",
        ),
        (
            Some("Administrators"),
            Some("stable-id"),
            Some("cn=admins,ou=Group,dc=example"),
            "Administrators",
        ),
        (None, None, Some("cn=admins,dc=example"), "admins"),
        (None, None, None, "—"),
    ] {
        let actual: String = sqlx::query_scalar("select directory_display_label($1,$2,$3)")
            .bind(name)
            .bind(external)
            .bind(locator)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(actual, expected, "{name:?}/{external:?}/{locator:?}");
    }
}

#[sqlx::test]
async fn display_label_filters_match_returned_values_across_pages(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let fixture = seed(&pool, json!({})).await;
    let group_dn = r"CN=Readers\2C west,OU=hidden-only,DC=example";
    sqlx::query("update account set locator_dn=$2 where id=$1")
        .bind(fixture.account_id)
        .bind(r"cn=\d0\9b\d0\b5\d1\81,ou=accounts-hidden,dc=example")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("update directory_group set locator_dn=$2 where id=$1")
        .bind(fixture.group_id)
        .bind(group_dn)
        .execute(&pool)
        .await
        .unwrap();
    observe_membership(&pool, &fixture).await;
    sqlx::query(
        "with groups as (insert into directory_group(source_id,external_id,locator_dn) \
         select $1, gen_random_uuid()::text, $2 from generate_series(1,25) returning id) \
         insert into group_membership(account_id,group_id) select $3,id from groups",
    )
    .bind(fixture.source_id)
    .bind(group_dn)
    .bind(fixture.account_id)
    .execute(&pool)
    .await
    .unwrap();
    let filters = json!({
        "access": {"text": "rEaDeRs, WeSt"},
        "account": {"text": "лЕС"},
        "source": {"values": [fixture.source_id.to_string()]},
        "status": {"values": ["present"]}
    });
    let mut seen = std::collections::HashSet::new();
    for (offset, expected) in [("0", 25), ("25", 1), ("50", 0)] {
        let path =
            access_path(&filters, &[("limit", "25"), ("offset", offset), ("q", "hidden-only")]);
        let (status, body) = common::request(&router, "GET", &path, Some(&cookie), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["total"], 26, "{body}");
        let items = body["items"].as_array().unwrap();
        assert_eq!(items.len(), expected);
        for item in items {
            assert_eq!(item["group_name"], "Readers, west");
            assert_eq!(item["account_name"], "Лес");
            assert_eq!(item["group_locator_dn"], group_dn);
            assert!(seen.insert(item["id"].as_str().unwrap().to_owned()));
        }
    }
    for column in ["access", "account"] {
        let mut hidden = filters.clone();
        hidden[column] =
            json!({"text": if column == "access" { "hidden-only" } else { "accounts-hidden" }});
        let (status, body) =
            common::request(&router, "GET", &access_path(&hidden, &[]), Some(&cookie), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["total"], 0, "hidden DN suffix is not a displayed label: {body}");
    }
}

#[expect(
    clippy::struct_field_names,
    reason = "fixture fields name the four foreign keys supplied to the public access API"
)]
struct Fixture {
    source_id: sqlx::types::Uuid,
    person_id: sqlx::types::Uuid,
    account_id: sqlx::types::Uuid,
    group_id: sqlx::types::Uuid,
    group_external_id: String,
}

async fn seed(pool: &PgPool, config: Value) -> Fixture {
    let suffix = common::unique_suffix();
    let source_id =
        common::insert_source_with_config(pool, &format!("test.access.inventory.{suffix}"), config)
            .await;
    let person_id: sqlx::types::Uuid = sqlx::query(
        "insert into person (primary_source_id, display_name) values ($1, $2) returning id",
    )
    .bind(source_id)
    .bind(format!("Inventory Person {suffix}"))
    .fetch_one(pool)
    .await
    .expect("the person inserts")
    .get("id");
    let account_id: sqlx::types::Uuid = sqlx::query(
        "insert into account (source_id, external_id, person_id) values ($1, $2, $3) returning id",
    )
    .bind(source_id)
    .bind(sqlx::types::Uuid::new_v4().to_string())
    .bind(person_id)
    .fetch_one(pool)
    .await
    .expect("the account inserts")
    .get("id");
    let group_external_id = sqlx::types::Uuid::new_v4().to_string();
    let group_id: sqlx::types::Uuid = sqlx::query(
        "insert into directory_group (source_id, external_id, attributes) values ($1, $2, '{\"membership_support\":\"member_dn\"}') returning id",
    )
    .bind(source_id)
    .bind(&group_external_id)
    .fetch_one(pool)
    .await
    .expect("the group inserts")
    .get("id");
    Fixture { source_id, person_id, account_id, group_id, group_external_id }
}

/// A membership observed by a sync, the state the inventory must show without
/// inventing a grant.
async fn observe_membership(pool: &PgPool, fixture: &Fixture) {
    sqlx::query("insert into group_membership (account_id, group_id) values ($1, $2)")
        .bind(fixture.account_id)
        .bind(fixture.group_id)
        .execute(pool)
        .await
        .expect("the membership inserts");
    sqlx::query("update source set memberships_observed_at = now() where id = $1")
        .bind(fixture.source_id)
        .execute(pool)
        .await
        .expect("the snapshot is recorded");
}

/// One grant row inserted directly, so a test can pin `apply_state`,
/// `ownership`, `revoked_at` and `membership_removed_at`.
struct GrantRow<'a> {
    apply_state: &'a str,
    ownership: &'a str,
    revoked: bool,
    membership_removed: bool,
}

async fn insert_grant(pool: &PgPool, fixture: &Fixture, row: &GrantRow<'_>) -> sqlx::types::Uuid {
    assert!(row.apply_state == "pending" || row.apply_state == "applied");
    assert_eq!(row.ownership, if row.apply_state == "pending" { "unknown" } else { "urm" });
    let public = common::router_with_pool(pool.clone());
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&public, pool, "urm-admin").await;
    let original_config: Value = sqlx::query_scalar("select config from source where id=$1")
        .bind(fixture.source_id)
        .fetch_one(pool)
        .await
        .unwrap();
    let original_attributes: Value =
        sqlx::query_scalar("select attributes from directory_group where id=$1")
            .bind(fixture.group_id)
            .fetch_one(pool)
            .await
            .unwrap();
    let observed: bool = sqlx::query_scalar(
        "select exists(select 1 from group_membership where account_id=$1 and group_id=$2)",
    )
    .bind(fixture.account_id)
    .bind(fixture.group_id)
    .fetch_one(pool)
    .await
    .unwrap();
    let change_config = original_config.get("allow_writes").and_then(Value::as_bool) != Some(true)
        || original_config.get("dialect").and_then(Value::as_str) == Some("openldap");
    if change_config {
        sqlx::query("update source set config=$2 where id=$1")
            .bind(fixture.source_id)
            .bind(json!({"allow_writes":true,"dialect":"active_directory"}))
            .execute(pool)
            .await
            .unwrap();
    }
    sqlx::query("update directory_group set attributes=jsonb_set(attributes,'{membership_support}','\"member_dn\"') where id=$1").bind(fixture.group_id).execute(pool).await.unwrap();
    if observed {
        sqlx::query("delete from group_membership where account_id=$1 and group_id=$2")
            .bind(fixture.account_id)
            .bind(fixture.group_id)
            .execute(pool)
            .await
            .unwrap();
    }
    process_execution::managed_directory(
        pool,
        &public,
        &cookie,
        actor,
        fixture.source_id,
        fixture.account_id,
        fixture.group_id,
    )
    .await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (status, result) = access_commands::accept(pool, &internal, INTERNAL_TOKEN, actor, "access.grant", json!({"person_id":fixture.person_id,"account_id":fixture.account_id,"group_id":fixture.group_id,"expires_at":"2099-01-01T00:00:00Z","notice_policy":{"stages":[]}})).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let id: sqlx::types::Uuid = result["grant_ids"][0].as_str().unwrap().parse().unwrap();
    if row.apply_state == "applied" {
        let operation = sqlx::types::Uuid::new_v4();
        let (status, claim) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &format!("/internal/grants/{id}/write-claim"),
            Some(INTERNAL_TOKEN),
            json!({"operation_id":operation,"kind":"apply"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{claim}");
        assert_eq!(claim["claimed"], true);
        let (status, _) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &format!("/internal/grants/{id}/apply-result"),
            Some(INTERNAL_TOKEN),
            json!({"operation_id":operation,"ok":true,"owned":true}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    if row.revoked {
        let (status, response) = access_commands::accept(
            pool,
            &internal,
            INTERNAL_TOKEN,
            actor,
            "access.revoke",
            json!({"person_id":fixture.person_id,"scope":"grant","grant_id":id}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{response}");
    }
    if row.membership_removed {
        let operation = sqlx::types::Uuid::new_v4();
        let (status, claim) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &format!("/internal/grants/{id}/write-claim"),
            Some(INTERNAL_TOKEN),
            json!({"operation_id":operation,"kind":"remove"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{claim}");
        assert_eq!(claim["claimed"], true);
        let (status, _) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &format!("/internal/grants/{id}/remove-result"),
            Some(INTERNAL_TOKEN),
            json!({"operation_id":operation,"ok":true}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    if observed {
        sqlx::query("insert into group_membership(account_id,group_id) values($1,$2)")
            .bind(fixture.account_id)
            .bind(fixture.group_id)
            .execute(pool)
            .await
            .unwrap();
    }
    if change_config {
        sqlx::query("update source set config=$2 where id=$1")
            .bind(fixture.source_id)
            .bind(original_config)
            .execute(pool)
            .await
            .unwrap();
    }
    if original_attributes.get("membership_support") != Some(&json!("member_dn")) {
        sqlx::query("update directory_group set attributes=$2 where id=$1")
            .bind(fixture.group_id)
            .bind(original_attributes)
            .execute(pool)
            .await
            .unwrap();
    }
    id
}

async fn insert_historical_grant(
    pool: &PgPool,
    fixture: &Fixture,
    row: &GrantRow<'_>,
) -> sqlx::types::Uuid {
    sqlx::query_scalar("insert into access_grant(person_id,account_id,group_id,provider_receipt,apply_state,ownership,revoked_at,revoke_reason,membership_removed_at) values($1,$2,$3,'{}',$4,$5,case when $6 then now() else null end,case when $6 then 'manual' else null end,case when $7 then now() else null end) returning id")
        .bind(fixture.person_id).bind(fixture.account_id).bind(fixture.group_id).bind(row.apply_state).bind(row.ownership).bind(row.revoked).bind(row.membership_removed).fetch_one(pool).await.unwrap()
}

#[sqlx::test]
async fn observed_only_membership_is_one_row_without_a_grant(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let fixture = seed(&pool, json!({})).await;
    observe_membership(&pool, &fixture).await;

    let (status, body) =
        get_access(&router, &cookie, &format!("person_id={}", fixture.person_id)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    let item = &body["items"][0];
    assert_eq!(
        item["id"],
        format!("{}:{}", fixture.account_id, fixture.group_id),
        "the id is the stable pair key: {item}"
    );
    assert_eq!(item["observed"], true, "{item}");
    assert_eq!(item["grant"], Value::Null, "{item}");
    assert_eq!(item["active_grant_count"], 0, "{item}");
    assert_eq!(item["management_available"], false, "{item}");
    assert!(item["management_unavailable_reason"].is_string(), "{item}");
    assert!(item["observed_at"].is_string(), "{item}");
    assert_eq!(item["account_absent_since"], Value::Null, "{item}");
    assert_eq!(item["group_external_id"], fixture.group_external_id, "{item}");
}

/// Seconds are bounded at the boundary and in immutable stage storage. A
/// maximal legal policy remains readable in inventory, lifecycle, and reports.
#[sqlx::test]
async fn an_oversized_lead_is_rejected_by_the_boundary_and_the_schema(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let fixture = seed(&pool, json!({"allow_writes": true})).await;
    let source_id = common::insert_notify_source(
        &pool,
        &format!("test.inventory.notify.{}", common::unique_suffix()),
    )
    .await;
    let mut policy = json!({"stages": [{"id": "holder", "timing": {"kind": "before_expiry", "offset_seconds": 315_360_001},
        "source_id": source_id, "recipients": {"kind": "holder"}, "subject": "Reminder", "body": "{expiry}"}]});
    let payload = |policy: Value| {
        json!({"person_id":fixture.person_id,"account_id": fixture.account_id, "group_id": fixture.group_id,
        "expires_at": "2099-01-01T00:00:00Z", "notice_policy": policy})
    };
    let (status, body) = access_commands::accept(
        &pool,
        &internal,
        INTERNAL_TOKEN,
        actor,
        "access.grant",
        payload(policy.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body, "invalid process access command payload", "{body}");
    let count: i64 = sqlx::query_scalar("select count(*) from access_grant where person_id=$1")
        .bind(fixture.person_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0, "the invalid policy cannot create a grant");
    let id = insert_grant(
        &pool,
        &fixture,
        &GrantRow {
            apply_state: "applied",
            ownership: "urm",
            revoked: false,
            membership_removed: false,
        },
    )
    .await;
    let window: uuid::Uuid =
        sqlx::query_scalar("select id from grant_notice_window where grant_id=$1 and current")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let insert = sqlx::query("insert into grant_notice_stage (window_id, stage_id, position, timing_kind, offset_seconds, source_id, recipients, subject, body) values ($1, 'holder', 0, 'before_expiry', 315360001, $2, '{\"kind\":\"holder\"}', 'Reminder', '')")
        .bind(window).bind(source_id).execute(&pool).await;
    let error =
        insert.expect_err("the schema rejects an oversized stage before any immutable update");
    assert_eq!(
        error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some("23514")
    );
    let maximal_fixture = seed(&pool, json!({"allow_writes": true})).await;
    process_execution::managed_directory(
        &pool,
        &router,
        &cookie,
        actor,
        maximal_fixture.source_id,
        maximal_fixture.account_id,
        maximal_fixture.group_id,
    )
    .await;
    policy["stages"][0]["timing"]["offset_seconds"] = json!(315_360_000);
    let (status, command) = access_commands::accept(
        &pool, &internal, INTERNAL_TOKEN, actor, "access.grant",
            json!({"person_id":maximal_fixture.person_id,"account_id": maximal_fixture.account_id, "group_id": maximal_fixture.group_id,
            "expires_at": (time::OffsetDateTime::now_utc() + time::Duration::days(30))
                .format(&time::format_description::well_known::Rfc3339).unwrap(), "notice_policy": policy}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{command}");
    assert_eq!(command["grant_ids"].as_array().unwrap().len(), 1);
    let (status, access) = get_access(
        &router,
        &cookie,
        &format!("person_id={}&view=approaching", maximal_fixture.person_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{access}");
    assert_eq!(access["total"], 1, "{access}");
    assert_eq!(access["items"][0]["grant"]["id"], command["grant_ids"][0], "{access}");
    assert_eq!(access["items"][0]["grant"]["notice_policy"], policy, "{access}");
    let internal =
        common::internal_router(pool.clone(), "test-reminder-overflow-token-long-enough");
    let (status, due) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/grants/notices/prepare",
        Some("test-reminder-overflow-token-long-enough"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{due}");
    let (status, report) = common::request(
        &router,
        "GET",
        &format!("/api/reports/access-grants?source_id={}", maximal_fixture.source_id),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["items"][0]["notice_policy"], policy, "{report}");
}

#[sqlx::test]
async fn attribute_updates_do_not_forge_membership_observation_time(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let fixture = seed(&pool, json!({})).await;
    observe_membership(&pool, &fixture).await;
    sqlx::query("update source set memberships_observed_at = '2020-01-01Z', updated_at = now() where id = $1")
        .bind(fixture.source_id).execute(&pool).await.unwrap();
    sqlx::query("update account set updated_at = now() where id = $1")
        .bind(fixture.account_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("update directory_group set updated_at = now() where id = $1")
        .bind(fixture.group_id)
        .execute(&pool)
        .await
        .unwrap();
    let (_, access) =
        get_access(&router, &cookie, &format!("person_id={}", fixture.person_id)).await;
    assert_eq!(access["items"][0]["observed_at"], "2020-01-01T00:00:00Z");
    let (status, person) = common::request(
        &router,
        "GET",
        &format!("/api/people/{}", fixture.person_id),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(person["accounts"][0]["observed_at"], "2020-01-01T00:00:00Z");
}

#[sqlx::test]
async fn an_unacknowledged_write_needs_attention_even_with_a_current_snapshot(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let fixture = seed(&pool, json!({"allow_writes": true})).await;
    let grant = insert_grant(
        &pool,
        &fixture,
        &GrantRow {
            apply_state: "pending",
            ownership: "unknown",
            revoked: false,
            membership_removed: false,
        },
    )
    .await;
    sqlx::query("update source set memberships_observed_at = now() where id = $1")
        .bind(fixture.source_id)
        .execute(&pool)
        .await
        .unwrap();
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (status, claim) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/grants/{grant}/write-claim"),
        Some(INTERNAL_TOKEN),
        json!({"operation_id":sqlx::types::Uuid::new_v4(),"kind":"apply"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{claim}");
    assert_eq!(claim["claimed"], true);
    let (status, access) =
        get_access(&router, &cookie, &format!("view=attention&person_id={}", fixture.person_id))
            .await;
    assert_eq!(status, StatusCode::OK, "{access}");
    assert_eq!(access["total"], 1);
    assert_eq!(access["items"][0]["grant"]["write_in_flight"], true);
}

#[sqlx::test]
async fn a_managed_grant_nests_in_its_observed_entry(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let fixture = seed(&pool, json!({ "allow_writes": true })).await;
    observe_membership(&pool, &fixture).await;
    insert_grant(
        &pool,
        &fixture,
        &GrantRow {
            apply_state: "applied",
            ownership: "urm",
            revoked: false,
            membership_removed: false,
        },
    )
    .await;

    let (status, body) =
        get_access(&router, &cookie, &format!("view=all&person_id={}", fixture.person_id)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "one row for the observed+managed pair: {body}");
    let item = &body["items"][0];
    assert_eq!(item["observed"], true, "{item}");
    assert_eq!(item["active_grant_count"], 1, "{item}");
    assert_eq!(item["grant"]["state"], "active", "{item}");
    assert_eq!(item["grant"]["ownership"], "urm", "{item}");
    assert_eq!(item["grant"]["apply_state"], "applied", "{item}");
}

#[sqlx::test]
async fn overlapping_grants_do_not_duplicate_the_observed_row(pool: PgPool) {
    let fixture = seed(&pool, json!({})).await;
    observe_membership(&pool, &fixture).await;
    insert_historical_grant(
        &pool,
        &fixture,
        &GrantRow {
            apply_state: "applied",
            ownership: "urm",
            revoked: false,
            membership_removed: false,
        },
    )
    .await;
    insert_historical_grant(
        &pool,
        &fixture,
        &GrantRow {
            apply_state: "recorded",
            ownership: "unknown",
            revoked: false,
            membership_removed: false,
        },
    )
    .await;
    let router = common::router_with_pool(pool.clone());
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;

    let (status, body) =
        get_access(&router, &cookie, &format!("view=all&person_id={}", fixture.person_id)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "several grants, one observed row: {body}");
    assert_eq!(body["items"][0]["active_grant_count"], 2, "{body}");

    let (status, attention) =
        get_access(&router, &cookie, &format!("view=attention&person_id={}", fixture.person_id))
            .await;
    assert_eq!(status, StatusCode::OK, "{attention}");
    assert_eq!(attention["total"], 1, "an overlap is attention: {attention}");
}

#[sqlx::test]
async fn history_lists_each_historical_grant(pool: PgPool) {
    let fixture = seed(&pool, json!({})).await;
    insert_historical_grant(
        &pool,
        &fixture,
        &GrantRow {
            apply_state: "applied",
            ownership: "urm",
            revoked: true,
            membership_removed: true,
        },
    )
    .await;
    insert_historical_grant(
        &pool,
        &fixture,
        &GrantRow {
            apply_state: "recorded",
            ownership: "unknown",
            revoked: true,
            membership_removed: true,
        },
    )
    .await;
    let router = common::router_with_pool(pool.clone());
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;

    let (status, body) =
        get_access(&router, &cookie, &format!("view=history&person_id={}", fixture.person_id))
            .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 2, "history keeps every grant: {body}");
    assert!(body["items"][0]["grant"]["id"].is_string(), "{body}");
    for item in body["items"].as_array().unwrap() {
        assert!(item["grant"].get("notice_policy").unwrap().is_null(), "{item}");
    }

    let (status, current) =
        get_access(&router, &cookie, &format!("view=all&person_id={}", fixture.person_id)).await;
    assert_eq!(status, StatusCode::OK, "{current}");
    assert_eq!(current["total"], 0, "a removed history grant is not current: {current}");
}

#[sqlx::test]
async fn filters_and_pagination_apply(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let fixture = seed(&pool, json!({})).await;
    observe_membership(&pool, &fixture).await;

    let (status, body) =
        get_access(&router, &cookie, &format!("person_id={}", fixture.person_id)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");

    let (status, body) =
        get_access(&router, &cookie, &format!("source_id={}", fixture.source_id)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");

    let query = format!("q={}", fixture.group_external_id);
    let (status, body) = get_access(&router, &cookie, &query).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "q matches the account external id: {body}");

    let (status, body) = get_access(&router, &cookie, "limit=1&offset=1").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["limit"], 1, "{body}");
    assert_eq!(body["offset"], 1, "{body}");

    let (status, body) = get_access(&router, &cookie, "view=nonsense").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) = get_access(&router, &cookie, "offset=10001").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[sqlx::test]
async fn access_inventory_requires_access_read(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    common::assert_unauthorized(&router, "GET", "/api/access").await;
    let cookie = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;
    common::assert_forbidden(&router, &cookie, "GET", "/api/access").await;
    // A column filter narrows rows; it never stands in for the guard.
    let filtered = access_path(&json!({"management": {"values": ["managed"]}}), &[]);
    common::assert_forbidden(&router, &cookie, "GET", &filtered).await;
}

#[sqlx::test]
async fn absent_account_is_flagged_in_the_entry(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let fixture = seed(&pool, json!({})).await;
    observe_membership(&pool, &fixture).await;
    sqlx::query("update account set absent_since = now() where id = $1")
        .bind(fixture.account_id)
        .execute(&pool)
        .await
        .expect("the account is marked absent");

    let (status, body) =
        get_access(&router, &cookie, &format!("view=attention&person_id={}", fixture.person_id))
            .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    assert!(body["items"][0]["account_absent_since"].is_string(), "{body}");
}

async fn create_grant(
    pool: &PgPool,
    actor: uuid::Uuid,
    router: &Router,
    cookie: &str,
    fixture: &Fixture,
    action: &str,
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
    let mut body = json!({
        "person_id":fixture.person_id,
        "account_id": fixture.account_id.to_string(),
        "group_id": fixture.group_id.to_string(),
        "expires_at":null,
        "notice_policy":{"stages":[]},
    });
    if action == "access.adopt" {
        body["accept_management"] = json!(true);
    }
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let before: i64 = sqlx::query_scalar("select count(*) from access_grant where person_id=$1")
        .bind(fixture.person_id)
        .fetch_one(pool)
        .await
        .unwrap();
    let (status, command) =
        access_commands::accept(pool, &internal, INTERNAL_TOKEN, actor, action, body).await;
    if status != StatusCode::OK {
        let after: i64 = sqlx::query_scalar("select count(*) from access_grant where person_id=$1")
            .bind(fixture.person_id)
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(after, before, "refused command cannot create a grant");
        return (status, command);
    }
    assert_eq!(command["grant_ids"].as_array().unwrap().len(), 1);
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
            .find(|grant| grant["id"] == command["grant_ids"][0])
            .unwrap()
            .clone(),
    )
}

#[sqlx::test]
async fn a_duplicate_active_grant_is_rejected(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed(&pool, json!({ "allow_writes": true })).await;

    let (status, body) =
        create_grant(&pool, actor, &router, &cookie, &fixture, "access.grant").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) =
        create_grant(&pool, actor, &router, &cookie, &fixture, "access.grant").await;
    assert_eq!(status, StatusCode::CONFLICT, "a duplicate must be refused: {body}");
    assert_eq!(body["code"], "access_admission_rejected", "{body}");
}

#[sqlx::test]
async fn a_grant_over_an_observed_membership_is_rejected(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed(&pool, json!({ "allow_writes": true })).await;
    observe_membership(&pool, &fixture).await;

    let (status, body) =
        create_grant(&pool, actor, &router, &cookie, &fixture, "access.grant").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "access_admission_rejected", "{body}");
}

#[sqlx::test]
async fn adopt_takes_ownership_of_an_observed_membership(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed(&pool, json!({ "allow_writes": true })).await;
    observe_membership(&pool, &fixture).await;
    common::register_action(&pool, "test-source-fixture", "directory.add_to_groups", json!({}))
        .await;
    common::register_action(
        &pool,
        "test-source-fixture",
        "directory.remove_from_groups",
        json!({}),
    )
    .await;

    let (status, body) =
        create_grant(&pool, actor, &router, &cookie, &fixture, "access.adopt").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let created = body;
    assert_eq!(created["ownership"], "adopted", "{created}");
    assert_eq!(created["apply_state"], "applied", "{created}");
    let grant_id = created["id"].as_str().expect("id is a string").to_owned();
    assert!(
        common::audit_event_exists(&pool, "access.grant.adopt", &grant_id).await,
        "adoption must record the explicit transfer of management"
    );
}

#[sqlx::test]
async fn adopt_without_an_observed_membership_is_rejected(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed(&pool, json!({ "allow_writes": true })).await;
    common::register_action(&pool, "test-source-fixture", "directory.add_to_groups", json!({}))
        .await;
    common::register_action(
        &pool,
        "test-source-fixture",
        "directory.remove_from_groups",
        json!({}),
    )
    .await;

    let (status, body) =
        create_grant(&pool, actor, &router, &cookie, &fixture, "access.adopt").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "access_admission_rejected", "{body}");
}

#[sqlx::test]
async fn adopt_without_management_capability_is_rejected(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    // Writes disabled and no membership actions registered: adoption must not
    // claim a lifecycle URM cannot execute.
    let fixture = seed(&pool, json!({})).await;
    observe_membership(&pool, &fixture).await;

    let (status, body) =
        create_grant(&pool, actor, &router, &cookie, &fixture, "access.adopt").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "access_admission_rejected", "{body}");
}

#[sqlx::test]
async fn an_unknown_access_action_is_rejected_by_the_immutable_process_proof(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed(&pool, json!({})).await;

    let (status, body) =
        create_grant(&pool, actor, &router, &cookie, &fixture, "access.typo").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body, "step is not a process access action", "{body}");
    let commands: i64 =
        sqlx::query_scalar("select count(*) from access_process_command where actor_id=$1")
            .bind(actor)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(commands, 0, "unknown action proof cannot accept a mutation command");
}

async fn assert_unmanaged_observation(
    router: &Router,
    pool: &PgPool,
    cookie: &str,
    fixture: &Fixture,
) {
    let (_, inventory) =
        get_access(router, cookie, &format!("person_id={}", fixture.person_id)).await;
    assert_eq!(inventory["total"], 1);
    let entry = &inventory["items"][0];
    assert_eq!(entry["observed"], true);
    assert_eq!(entry["grant"], Value::Null);
    assert_eq!(entry["management_available"], false, "{entry}");
    assert!(entry["management_unavailable_reason"].is_string());
    let source_name: String = sqlx::query_scalar("select name from source where id = $1")
        .bind(fixture.source_id)
        .fetch_one(pool)
        .await
        .unwrap();
    let (status, groups) = common::request(
        router,
        "GET",
        &format!("/api/sources/{source_name}/groups"),
        Some(cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(groups["items"][0]["management_available"], false);
    assert_eq!(
        groups["items"][0]["management_unavailable_reason"],
        entry["management_unavailable_reason"]
    );
}

#[sqlx::test]
async fn openldap_dn_membership_remains_observable_but_cannot_be_managed(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let fixture = seed(&pool, json!({"allow_writes":true,"dialect":"openldap"})).await;
    observe_membership(&pool, &fixture).await;
    assert_unmanaged_observation(&router, &pool, &cookie, &fixture).await;
    let (_, inventory) =
        get_access(&router, &cookie, &format!("person_id={}", fixture.person_id)).await;
    assert_eq!(
        inventory["items"][0]["management_unavailable_reason"],
        "OpenLDAP membership writes are unavailable because member DNs can be reused"
    );
    for action in ["access.grant", "access.adopt"] {
        let (status, body) = create_grant(&pool, actor, &router, &cookie, &fixture, action).await;
        assert_eq!(status, StatusCode::CONFLICT, "{action}: {body}");
    }
}

#[sqlx::test]
async fn unsupported_group_models_are_observed_but_never_managed(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let token = "test-posix-readonly-grant-token-long-enough";
    let internal = common::internal_router(pool.clone(), token);
    for support in [
        json!("posix_member_uid"),
        json!("mixed"),
        json!("unsupported"),
        json!("unknown"),
        json!(null),
        json!(true),
    ] {
        let fixture = seed(&pool, json!({"allow_writes":true})).await;
        sqlx::query("update directory_group set attributes = $2 where id = $1")
            .bind(fixture.group_id)
            .bind(json!({"membership_support":support}))
            .execute(&pool)
            .await
            .unwrap();
        observe_membership(&pool, &fixture).await;
        assert_unmanaged_observation(&router, &pool, &cookie, &fixture).await;
        for action in ["access.grant", "access.adopt"] {
            let (status, body) =
                create_grant(&pool, actor, &router, &cookie, &fixture, action).await;
            assert_eq!(status, StatusCode::CONFLICT, "{support}/{action}: {body}");
        }
        let count: i64 =
            sqlx::query_scalar("select count(*) from access_grant where group_id = $1")
                .bind(fixture.group_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count, 0);
        for kind in ["apply", "remove"] {
            let fixture = seed(&pool, json!({"allow_writes":true})).await;
            sqlx::query("update directory_group set attributes=$2 where id=$1")
                .bind(fixture.group_id)
                .bind(json!({"membership_support":support}))
                .execute(&pool)
                .await
                .unwrap();
            observe_membership(&pool, &fixture).await;
            let id = insert_grant(
                &pool,
                &fixture,
                &GrantRow {
                    apply_state: if kind == "apply" { "pending" } else { "applied" },
                    ownership: if kind == "apply" { "unknown" } else { "urm" },
                    revoked: kind == "remove",
                    membership_removed: false,
                },
            )
            .await;
            let before: Value = sqlx::query_scalar(
                "select jsonb_build_array(write_operation_id,write_kind,write_started_at,write_finished_at) from access_grant where id=$1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
            let (status, ack) = common::request_with_bearer_and_body(
                &internal,
                "POST",
                &format!("/internal/grants/{id}/write-claim"),
                Some(token),
                json!({"kind":kind,"operation_id":sqlx::types::Uuid::new_v4()}),
            )
            .await;
            if kind == "apply" {
                assert_eq!(status, StatusCode::CONFLICT, "{support}/{kind}: {ack}");
            } else {
                assert_eq!(status, StatusCode::OK, "{support}/{kind}: {ack}");
                assert_eq!(ack["claimed"], false, "{support}/{kind}: {ack}");
            }
            let after: Value = sqlx::query_scalar(
                "select jsonb_build_array(write_operation_id,write_kind,write_started_at,write_finished_at) from access_grant where id=$1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(before, after, "refusal must retain an earlier apply receipt");
            if kind == "apply" {
                let (status, _) = access_commands::accept(
                    &pool,
                    &internal,
                    token,
                    actor,
                    "access.renew",
                    json!({"person_id":fixture.person_id,"grant_id":id,
                        "expires_at":"2099-01-01T00:00:00Z","notice_policy":{"stages":[]}}),
                )
                .await;
                assert_eq!(status, StatusCode::CONFLICT);
                let renewals: i64 = sqlx::query_scalar(
                    "select count(*) from access_grant_renewal where grant_id = $1",
                )
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
                assert_eq!(renewals, 0);
                sqlx::query("update access_grant set revoked_at = now(), revoke_reason = 'manual' where id = $1")
                    .bind(id).execute(&pool).await.unwrap();
            }
            let (_, pending) = common::request_with_bearer(
                &internal,
                &format!("/internal/grants/pending-{kind}"),
                Some(token),
            )
            .await;
            assert!(
                !pending.as_array().unwrap().iter().any(|row| row["grant_id"] == id.to_string())
            );
        }
    }
}

/// Every column filter narrows `total` as well as the page, so paging through
/// a filtered table covers exactly the matching rows.
#[sqlx::test]
async fn column_filters_count_every_matching_row_across_pages(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let marker = format!("filtered-{}", common::unique_suffix());
    let mut expected = Vec::new();
    for index in 0..3 {
        let fixture = seed(&pool, json!({})).await;
        observe_membership(&pool, &fixture).await;
        sqlx::query("update person set display_name = $2 where id = $1")
            .bind(fixture.person_id)
            .bind(format!("{marker} person {index}"))
            .execute(&pool)
            .await
            .unwrap();
        expected.push(format!("{}:{}", fixture.account_id, fixture.group_id));
    }
    let unrelated = seed(&pool, json!({})).await;
    observe_membership(&pool, &unrelated).await;
    sqlx::query("update person set display_name = $2 where id = $1")
        .bind(unrelated.person_id)
        .bind(format!("unrelated-{}", common::unique_suffix()))
        .execute(&pool)
        .await
        .unwrap();

    let filters = json!({"person": {"text": marker}});
    let (status, first) = common::request(
        &router,
        "GET",
        &access_path(&filters, &[("limit", "2")]),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["total"], 3, "total counts the filtered rows, not the page: {first}");
    assert_eq!(first["items"].as_array().expect("items is an array").len(), 2, "{first}");

    let (status, second) = common::request(
        &router,
        "GET",
        &access_path(&filters, &[("limit", "2"), ("offset", "2")]),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["total"], 3, "{second}");
    assert_eq!(second["items"].as_array().expect("items is an array").len(), 1, "{second}");

    let mut listed: Vec<String> = first["items"]
        .as_array()
        .expect("items is an array")
        .iter()
        .chain(second["items"].as_array().expect("items is an array").iter())
        .map(|item| item["id"].as_str().expect("id is a string").to_owned())
        .collect();
    listed.sort_unstable();
    expected.sort_unstable();
    assert_eq!(listed, expected, "both pages together walk exactly the filtered rows");
}

/// The column predicates are `ANDed` with `q`, `view`, `person_id` and
/// `source_id`: each one can only remove rows, never re-add them.
#[sqlx::test]
async fn column_filters_combine_with_q_view_person_and_source(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let marker = format!("combined-{}", common::unique_suffix());
    let fixture = seed(&pool, json!({})).await;
    observe_membership(&pool, &fixture).await;
    sqlx::query(
        "update directory_group set attributes = jsonb_set(attributes, '{display_name}', to_jsonb($2::text)) where id = $1",
    )
    .bind(fixture.group_id)
    .bind(format!("{marker} admins"))
    .execute(&pool)
    .await
    .unwrap();
    let other = seed(&pool, json!({})).await;
    observe_membership(&pool, &other).await;

    let filters = json!({"access": {"text": &marker}});
    let person = fixture.person_id.to_string();
    let source = fixture.source_id.to_string();
    let matching = [
        ("person_id", person.as_str()),
        ("source_id", source.as_str()),
        ("view", "observed"),
        ("q", marker.as_str()),
    ];
    let (status, body) =
        common::request(&router, "GET", &access_path(&filters, &matching), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "every clause matches this pair: {body}");
    assert_eq!(body["items"][0]["id"], format!("{}:{}", fixture.account_id, fixture.group_id));
    assert_eq!(body["items"][0]["observed"], true, "{body}");
    assert_eq!(body["items"][0]["grant"], Value::Null, "{body}");

    // One disagreeing clause empties the result instead of widening it.
    let other_person = other.person_id.to_string();
    let other_source = other.source_id.to_string();
    for (key, value) in [
        ("view", "managed".to_owned()),
        ("person_id", other_person),
        ("source_id", other_source),
        ("q", "no-such-token".to_owned()),
    ] {
        let mut clauses = matching;
        clauses
            .iter_mut()
            .find(|clause| clause.0 == key)
            .expect("the disagreeing clause exists")
            .1 = value.as_str();
        let (status, body) =
            common::request(&router, "GET", &access_path(&filters, &clauses), Some(&cookie), None)
                .await;
        assert_eq!(status, StatusCode::OK, "{key}: {body}");
        assert_eq!(body["total"], 0, "{key} must narrow the result: {body}");
    }
}

/// Everything the boundary cannot name is refused before SQL runs, and a
/// filter *value* is always a bound literal — never a fragment of the statement.
#[sqlx::test]
async fn column_filters_reject_unknown_columns_and_bind_values_literally(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let fixture = seed(&pool, json!({})).await;
    observe_membership(&pool, &fixture).await;

    for refused in [
        // A column the table does not have.
        json!({"nope": {"text": "x"}}),
        json!({"person; drop table person --": {"text": "x"}}),
        // An operator the column's kind does not take.
        json!({"access": {"values": ["x"]}}),
        json!({"term": {"text": "2026-01-01"}}),
        json!({"source": {"text": "x"}}),
        // A selection outside the column's own vocabulary.
        json!({"status": {"values": ["done"]}}),
        json!({"management": {"values": ["writable"]}}),
        json!({"source": {"values": ["not-a-uuid"]}}),
        // A malformed date and a reversed range.
        json!({"term": {"from": "2026-3-1"}}),
        json!({"term": {"from": "2026-03-05", "to": "2026-03-01"}}),
    ] {
        let (status, body) =
            common::request(&router, "GET", &access_path(&refused, &[]), Some(&cookie), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused} must be refused: {body}");
    }

    let injected = json!({"person": {"text": "x%' or 1=1 --"}});
    let (status, body) =
        common::request(&router, "GET", &access_path(&injected, &[]), Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 0, "an injected value matches nothing: {body}");
    let intact: bool = sqlx::query_scalar("select exists(select 1 from person where id = $1)")
        .bind(fixture.person_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(intact, "the statement and its tables are intact");
}

/// `term` filters on the UTC day of the nested grant's expiry: an instant at
/// 23:30Z belongs to that day, the one at 00:30Z to the next.
#[sqlx::test]
async fn term_filter_uses_the_utc_day_of_the_grant_expiry(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let early = seed(&pool, json!({"allow_writes": true})).await;
    observe_membership(&pool, &early).await;
    let early_grant = insert_grant(
        &pool,
        &early,
        &GrantRow {
            apply_state: "applied",
            ownership: "urm",
            revoked: false,
            membership_removed: false,
        },
    )
    .await;
    sqlx::query("update access_grant set expires_at = $2 where id = $1")
        .bind(early_grant)
        .bind(datetime!(2026-03-01 23:30:00 UTC))
        .execute(&pool)
        .await
        .unwrap();
    let late = seed(&pool, json!({"allow_writes": true})).await;
    observe_membership(&pool, &late).await;
    let late_grant = insert_grant(
        &pool,
        &late,
        &GrantRow {
            apply_state: "applied",
            ownership: "urm",
            revoked: false,
            membership_removed: false,
        },
    )
    .await;
    sqlx::query("update access_grant set expires_at = $2 where id = $1")
        .bind(late_grant)
        .bind(datetime!(2026-03-02 00:30:00 UTC))
        .execute(&pool)
        .await
        .unwrap();
    let forever = seed(&pool, json!({})).await;
    observe_membership(&pool, &forever).await;

    let (status, all) = get_access(&router, &cookie, "").await;
    assert_eq!(status, StatusCode::OK, "{all}");
    assert_eq!(all["total"], 3, "the term filter narrows an existing inventory: {all}");

    let early_id = format!("{}:{}", early.account_id, early.group_id);
    let late_id = format!("{}:{}", late.account_id, late.group_id);
    let cases = [
        (json!({"term": {"from": "2026-03-02"}}), late_id.clone(), "2026-03-02T00:30:00Z"),
        (json!({"term": {"to": "2026-03-01"}}), early_id.clone(), "2026-03-01T23:30:00Z"),
        (
            json!({"term": {"from": "2026-03-01", "to": "2026-03-01"}}),
            early_id.clone(),
            "2026-03-01T23:30:00Z",
        ),
        (
            json!({"term": {"from": "2026-03-02", "to": "2026-03-02"}}),
            late_id.clone(),
            "2026-03-02T00:30:00Z",
        ),
    ];
    for (filters, expected, expires_at) in cases {
        let (status, body) =
            common::request(&router, "GET", &access_path(&filters, &[]), Some(&cookie), None).await;
        assert_eq!(status, StatusCode::OK, "{filters}: {body}");
        assert_eq!(body["total"], 1, "{filters} selects one UTC day: {body}");
        assert_eq!(body["items"][0]["id"], expected, "{filters}: {body}");
        assert_eq!(
            body["items"][0]["grant"]["expires_at"], expires_at,
            "{filters} keeps the instant, not the day: {body}"
        );
    }
    // The membership with no grant has no expiry, so no day range can select it.
    let no_term = json!({"term": {"from": "2020-01-01"}});
    let (status, body) =
        common::request(&router, "GET", &access_path(&no_term, &[]), Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 2, "an observed membership is never a term match: {body}");
    assert!(
        !body["items"]
            .as_array()
            .expect("items is an array")
            .iter()
            .any(|item| item["id"] == format!("{}:{}", forever.account_id, forever.group_id))
    );
}

/// `management` filters on the capability cell the table renders: the source's
/// validated config, the group's observed model and the resolved identity,
/// with the nested grant deciding managed over observed.
#[sqlx::test]
async fn management_filter_matches_the_capability_cell(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;

    // The process fixture installs the provider's managed group facet, so the
    // `allow_writes` sources below become writable capability-wise.
    let managed = seed(&pool, json!({"allow_writes": true})).await;
    observe_membership(&pool, &managed).await;
    insert_grant(
        &pool,
        &managed,
        &GrantRow {
            apply_state: "applied",
            ownership: "urm",
            revoked: false,
            membership_removed: false,
        },
    )
    .await;
    let writable = seed(&pool, json!({"allow_writes": true})).await;
    observe_membership(&pool, &writable).await;
    let posix = seed(&pool, json!({"allow_writes": true})).await;
    sqlx::query("update directory_group set attributes = $2 where id = $1")
        .bind(posix.group_id)
        .bind(json!({"membership_support": "posix_member_uid"}))
        .execute(&pool)
        .await
        .unwrap();
    observe_membership(&pool, &posix).await;
    let read_only = seed(&pool, json!({})).await;
    observe_membership(&pool, &read_only).await;

    let id = |fixture: &Fixture| format!("{}:{}", fixture.account_id, fixture.group_id);
    let (status, all) = get_access(&router, &cookie, "").await;
    assert_eq!(status, StatusCode::OK, "{all}");
    assert_eq!(all["total"], 4, "{all}");

    // Each selection names exactly the entries whose cell shows it: the
    // writable source with a grant is `managed`, the same capability without a
    // grant is `observed`, and both unmanageable shapes are `read_only` — the
    // source that refuses writes and the writable source with a POSIX group.
    let mut covered = 0;
    for (selection, cells, available) in [
        ("managed", vec![id(&managed)], true),
        ("observed", vec![id(&writable)], true),
        ("read_only", vec![id(&posix), id(&read_only)], false),
    ] {
        let filters = json!({"management": {"values": [selection]}});
        let (status, body) =
            common::request(&router, "GET", &access_path(&filters, &[]), Some(&cookie), None).await;
        assert_eq!(status, StatusCode::OK, "{selection}: {body}");
        let items = body["items"].as_array().expect("items is an array");
        let mut listed: Vec<String> = items
            .iter()
            .map(|item| item["id"].as_str().expect("id is a string").to_owned())
            .collect();
        listed.sort_unstable();
        let mut cells = cells;
        cells.sort_unstable();
        assert_eq!(listed, cells, "{selection} selects exactly its cells: {body}");
        assert!(
            items.iter().all(|item| item["management_available"].as_bool() == Some(available)),
            "{selection} must agree with the cell it filters: {body}"
        );
        covered += body["total"].as_i64().expect("total is a number");
    }
    // The three selections partition the inventory: no entry is dropped or
    // counted under two cells.
    assert_eq!(covered, all["total"].as_i64().expect("total is a number"), "{all}");
}

/// The inventory narrowed to one person and one rendered status pill.
async fn status_selection(
    router: &Router,
    cookie: &str,
    fixture: &Fixture,
    status: &str,
) -> (StatusCode, Value) {
    let filters = json!({"status": {"values": [status]}});
    let person = fixture.person_id.to_string();
    common::request(
        router,
        "GET",
        &access_path(&filters, &[("person_id", &person)]),
        Some(cookie),
        None,
    )
    .await
}

/// `status` filters on the exact pill the status cell renders — the
/// `directoryState` label for a grant that needs attention, the
/// `observationLabel` label otherwise — so neighbouring pills are separate
/// selections instead of one coarse category.
#[sqlx::test]
async fn status_filter_follows_the_entry_status_branches(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;

    // `present`: a membership the last sync confirmed.
    let present = seed(&pool, json!({})).await;
    observe_membership(&pool, &present).await;
    // `observation_unknown`: a membership no sync has dated yet.
    let undated = seed(&pool, json!({})).await;
    sqlx::query("insert into group_membership (account_id, group_id) values ($1, $2)")
        .bind(undated.account_id)
        .bind(undated.group_id)
        .execute(&pool)
        .await
        .unwrap();
    // `account_absent`: the last sync no longer finds the account.
    let gone = seed(&pool, json!({})).await;
    observe_membership(&pool, &gone).await;
    sqlx::query("update account set absent_since = now() where id = $1")
        .bind(gone.account_id)
        .execute(&pool)
        .await
        .unwrap();
    // `absent`: the grant outlives a membership the last sync did not report.
    let missing = seed(&pool, json!({"allow_writes": true})).await;
    insert_grant(
        &pool,
        &missing,
        &GrantRow {
            apply_state: "applied",
            ownership: "urm",
            revoked: false,
            membership_removed: false,
        },
    )
    .await;
    sqlx::query("update source set memberships_observed_at = now() where id = $1")
        .bind(missing.source_id)
        .execute(&pool)
        .await
        .unwrap();
    // `writing` and then `write_in_flight`: one grant, two distinct pills, so a
    // pending write is never read as one that was attempted.
    let claimed = seed(&pool, json!({"allow_writes": true})).await;
    let grant = insert_grant(
        &pool,
        &claimed,
        &GrantRow {
            apply_state: "pending",
            ownership: "unknown",
            revoked: false,
            membership_removed: false,
        },
    )
    .await;

    let cases = [
        (&present, "present", 1),
        (&present, "absent", 0),
        (&present, "observation_unknown", 0),
        (&missing, "absent", 1),
        (&missing, "present", 0),
        (&undated, "observation_unknown", 1),
        (&undated, "present", 0),
        (&gone, "account_absent", 1),
        (&gone, "present", 0),
        (&claimed, "writing", 1),
        (&claimed, "write_failed", 0),
        (&claimed, "write_in_flight", 0),
    ];
    for (fixture, status, expected) in cases {
        let person = fixture.person_id;
        let (code, body) = status_selection(&router, &cookie, fixture, status).await;
        assert_eq!(code, StatusCode::OK, "{status} for {person}: {body}");
        assert_eq!(body["total"], expected, "{status} for {person}: {body}");
    }

    // A claimed write outranks the `writing` label it had a moment ago.
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let operation = sqlx::types::Uuid::new_v4();
    let (code, claim) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/grants/{grant}/write-claim"),
        Some(INTERNAL_TOKEN),
        json!({"operation_id": operation, "kind": "apply"}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{claim}");
    assert_eq!(claim["claimed"], true, "{claim}");
    let (code, body) = status_selection(&router, &cookie, &claimed, "write_in_flight").await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "the claimed write is its own pill: {body}");
    let (_, body) = status_selection(&router, &cookie, &claimed, "writing").await;
    assert_eq!(body["total"], 0, "a claimed write is no longer writing: {body}");

    // A negative acknowledgement records the failure of the attempt but does
    // not settle the write (`finish_effect` keeps the acquired operation), so
    // the entry keeps showing the unconfirmed effect and never a settled
    // failure pill: the recorded `apply_state` and the rendered pill differ.
    let (code, failed) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/grants/{grant}/apply-result"),
        Some(INTERNAL_TOKEN),
        json!({"operation_id": operation, "ok": false, "error": "directory refused"}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{failed}");
    assert_eq!(failed["apply_state"], "failed", "{failed}");
    let (code, body) = status_selection(&router, &cookie, &claimed, "write_in_flight").await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "an unconfirmed write stays its own pill: {body}");
    for status in ["writing", "write_failed"] {
        let (_, body) = status_selection(&router, &cookie, &claimed, status).await;
        assert_eq!(body["total"], 0, "{status} is not what the entry shows: {body}");
    }
}

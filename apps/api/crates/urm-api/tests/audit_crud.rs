//! Integration tests for `GET /api/audit/events` — the
//! `rbac::Guard<AuditRead>`-guarded read API over the append-only
//! `audit_event` table (`migrations/0001_init.sql`).
//!
//! Session fabrication follows `tests/sources_crud.rs`'s own technique
//! (`common::authenticated_cookie*`).
//!
//! `audit_event` is append-only: nothing here can clean a row between runs,
//! and every list assertion must be scoped to an `action`/`target` marker
//! unique to this run (the same discipline
//! `tests/settings_group_role_mappings.rs` documents for its own audit
//! assertions) — the tests of this binary run concurrently against one
//! shared Postgres.

use std::time::Duration;

use axum::http::StatusCode;
use serde_json::json;
use sqlx::{PgPool, Row as _};
use time::macros::datetime;

mod common;

/// No seeded role (`urm-admin`/`urm-operator`/`urm-readonly` — `migrations/
/// 0002_rbac_domain.sql`) lacks `audit.read`, unlike `sources.manage`/
/// `secrets.manage`, which `auditor` already lacks for other tests to reuse.
/// An unseeded role name genuinely lacking every permission is the correct
/// fixture for "a session without this permission" here (the same fixture
/// value `tests/people_crud.rs` uses).
const NO_PERMISSIONS_ROLE: &str = "test-role-with-no-permissions";

const EVENTS_PATH: &str = "/api/audit/events";

async fn insert_event(pool: &PgPool, action: &str, target: &str) -> sqlx::types::Uuid {
    sqlx::query_scalar("insert into audit_event (action, target) values ($1, $2) returning id")
        .bind(action)
        .bind(target)
        .fetch_one(pool)
        .await
        .expect("inserting an audit event succeeds")
}

async fn insert_event_with_actor(
    pool: &PgPool,
    actor_id: sqlx::types::Uuid,
    action: &str,
    target: &str,
) {
    sqlx::query("insert into audit_event (actor_principal_id, action, target) values ($1, $2, $3)")
        .bind(actor_id)
        .bind(action)
        .bind(target)
        .execute(pool)
        .await
        .expect("inserting an audit event succeeds");
}

/// `occurred_at` is pinned so the ordering tests below never race the
/// clock: two events inserted with the same timestamp exercise the `id desc`
/// tiebreaker deterministically, distinct timestamps exercise the primary
/// sort.
async fn insert_event_at(
    pool: &PgPool,
    action: &str,
    target: &str,
    occurred_at: time::OffsetDateTime,
) {
    sqlx::query("insert into audit_event (action, target, occurred_at) values ($1, $2, $3)")
        .bind(action)
        .bind(target)
        .bind(occurred_at)
        .execute(pool)
        .await
        .expect("inserting an audit event succeeds");
}

async fn insert_principal(pool: &PgPool, subject: &str) -> sqlx::types::Uuid {
    sqlx::query_scalar("insert into principal (subject, display_name) values ($1, $1) returning id")
        .bind(subject)
        .fetch_one(pool)
        .await
        .expect("inserting a principal succeeds")
}

/// A principal whose display name differs from its login subject — the shape
/// the actor cell renders and the `actor` column filter has to match.
async fn insert_named_principal(
    pool: &PgPool,
    subject: &str,
    display_name: &str,
) -> sqlx::types::Uuid {
    sqlx::query_scalar("insert into principal (subject, display_name) values ($1, $2) returning id")
        .bind(subject)
        .bind(display_name)
        .fetch_one(pool)
        .await
        .expect("inserting a principal succeeds")
}

/// Builds one listing path: the `filters` parameter is a single JSON document,
/// so `{`, `"` and `,` have to be percent-encoded before they can ride in a
/// request URI.
fn events_path(filters: &serde_json::Value, extra: &[(&str, &str)]) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("filters", &filters.to_string());
    for (key, value) in extra {
        query.append_pair(key, value);
    }
    format!("{EVENTS_PATH}?{}", query.finish())
}

/// The ids of `limit` events matching `action`, in the exact order
/// `occurred_at desc, id desc` requires — the SQL ground truth the API must
/// reproduce, so the ordering test compares the API's page against the
/// database's own sort rather than against a hand-written expectation.
async fn expected_ids(pool: &PgPool, action: &str, limit: i64, offset: i64) -> Vec<String> {
    sqlx::query(
        "select id from audit_event where action = $1 \
         order by occurred_at desc, id desc limit $2 offset $3",
    )
    .bind(action)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await
    .expect("audit_event is readable")
    .into_iter()
    .map(|row| row.get::<sqlx::types::Uuid, _>("id").to_string())
    .collect()
}

#[tokio::test]
async fn list_without_a_session_is_unauthorized() {
    let (router, _pool) = common::router_and_pool().await;

    let (status, _body) = common::request(&router, "GET", EVENTS_PATH, None, None).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn list_without_audit_read_is_forbidden() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;

    let (status, _body) = common::request(&router, "GET", EVENTS_PATH, Some(&cookie), None).await;

    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn auditor_can_list_events() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let marker = format!("test.audit.list_ok.{}", common::unique_suffix());
    insert_event(&pool, &marker, "target-a").await;
    insert_event(&pool, &marker, "target-b").await;

    let (status, body) = common::request(&router, "GET", EVENTS_PATH, Some(&cookie), None).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("the body carries an items array");
    assert!(items.iter().any(|item| item["action"] == marker), "{body}");
    let event = items
        .iter()
        .find(|item| item["action"] == marker && item["target"] == "target-a")
        .expect("the seeded event is listed");
    assert!(event["id"].is_string(), "id must be a string: {event}");
    assert!(event["occurred_at"].is_string(), "occurred_at must be RFC 3339 text: {event}");
    assert!(event["actor"].is_null(), "an event without a principal has a null actor: {event}");
}

#[tokio::test]
async fn pagination_walks_all_events_with_stable_total() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let marker = format!("test.audit.pagination.{}", common::unique_suffix());
    let base = datetime!(2026-02-01 00:00:00 UTC);
    for index in 0..5 {
        insert_event_at(
            &pool,
            &marker,
            &format!("target-{index}"),
            base + Duration::from_secs(index),
        )
        .await;
    }

    let (status, first) = common::request(
        &router,
        "GET",
        &format!("{EVENTS_PATH}?action={marker}&limit=2&offset=0"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["total"], 5, "{first}");
    assert_eq!(first["items"].as_array().expect("items is an array").len(), 2, "{first}");

    let (status, second) = common::request(
        &router,
        "GET",
        &format!("{EVENTS_PATH}?action={marker}&limit=2&offset=2"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["total"], 5, "{second}");
    assert_eq!(second["items"].as_array().expect("items is an array").len(), 2, "{second}");

    let (status, third) = common::request(
        &router,
        "GET",
        &format!("{EVENTS_PATH}?action={marker}&limit=2&offset=4"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{third}");
    assert_eq!(third["total"], 5, "{third}");
    assert_eq!(third["items"].as_array().expect("items is an array").len(), 1, "{third}");

    let mut seen = Vec::new();
    for page in [&first, &second, &third] {
        for item in page["items"].as_array().expect("items is an array") {
            seen.push(item["target"].as_str().expect("target is a string").to_owned());
        }
    }
    // Events carry distinct `occurred_at` (`base + index` seconds), so the
    // whole walk must land in `occurred_at desc` order — newest first, which
    // is `target-4` (base+4s) down to `target-0` — with no row twice and no
    // row missing.
    let expected: Vec<String> = (0..5).rev().map(|index| format!("target-{index}")).collect();
    assert_eq!(seen, expected, "every event appears exactly once across the pages");
}

#[tokio::test]
async fn action_filter_matches_exactly() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let marker = format!("test.audit.action.{}", common::unique_suffix());
    insert_event(&pool, &marker, "target-exact").await;
    insert_event(&pool, &format!("{marker}.sibling"), "target-other").await;

    let (status, body) = common::request(
        &router,
        "GET",
        &format!("{EVENTS_PATH}?action={marker}"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    let items = body["items"].as_array().expect("items is an array");
    assert_eq!(items.len(), 1, "{body}");
    assert_eq!(items[0]["action"], marker, "{body}");
    assert_eq!(items[0]["target"], "target-exact", "{body}");
}

#[tokio::test]
async fn actor_filter_matches_principal_subject_by_substring() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let marker = format!("test.audit.actor.{}", common::unique_suffix());
    let subject = format!("{marker}.alice");
    let actor_id = insert_principal(&pool, &subject).await;
    insert_event_with_actor(&pool, actor_id, &marker, "by-alice").await;
    insert_event(&pool, &marker, "no-actor").await;

    // A fragment of the subject, not the full login — the filter is an
    // `ilike` substring match, the same shape people.rs's `q` filter has.
    let fragment = &marker[..marker.len() - 4];
    let (status, body) = common::request(
        &router,
        "GET",
        &format!("{EVENTS_PATH}?action={marker}&actor={fragment}"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    let items = body["items"].as_array().expect("items is an array");
    assert_eq!(items[0]["actor"]["subject"], subject, "{body}");
    assert_eq!(items[0]["actor"]["display_name"], subject, "{body}");
}

/// The console shows the actor's display name, so the filter must accept it
/// even when it differs from the OIDC subject.
#[tokio::test]
async fn actor_filter_matches_principal_display_name() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let marker = format!("test.audit.actor_name.{}", common::unique_suffix());
    let display_name = format!("{marker}-display-name");
    let subject = format!("{marker}.subject-only");
    let actor_id: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into principal (subject, display_name) values ($1, $2) returning id",
    )
    .bind(&subject)
    .bind(&display_name)
    .fetch_one(&pool)
    .await
    .expect("inserting a principal succeeds");
    insert_event_with_actor(&pool, actor_id, &marker, "named").await;

    let fragment = &display_name[..display_name.len() - 6];
    let (status, body) = common::request(
        &router,
        "GET",
        &format!("{EVENTS_PATH}?action={marker}&actor={fragment}"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "the display name must match: {body}");
    let items = body["items"].as_array().expect("items is an array");
    assert_eq!(items[0]["actor"]["display_name"], display_name, "{body}");
    assert_ne!(items[0]["actor"]["subject"], display_name, "{body}");
}

#[tokio::test]
async fn actor_filter_escapes_like_wildcards() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let marker = format!("test.audit.actor_escape.{}", common::unique_suffix());
    // A subject whose literal text contains `%` and `_` — an unescaped
    // pattern would treat both as wildcards and match the sibling below too.
    let literal_subject = format!("{marker}_100%");
    let sibling_subject = format!("{marker}X100Y");
    let literal_actor = insert_principal(&pool, &literal_subject).await;
    let sibling_actor = insert_principal(&pool, &sibling_subject).await;
    insert_event_with_actor(&pool, literal_actor, &marker, "literal").await;
    insert_event_with_actor(&pool, sibling_actor, &marker, "sibling").await;

    let (status, body) = common::request(
        &router,
        "GET",
        &format!("{EVENTS_PATH}?action={marker}&actor={literal_subject}"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["total"], 1,
        "the `%`/`_` in the filter must match literally, not as wildcards: {body}"
    );
    let items = body["items"].as_array().expect("items is an array");
    assert_eq!(items[0]["actor"]["subject"], literal_subject, "{body}");
    assert_eq!(items[0]["target"], "literal", "{body}");
}

/// The column filters narrow the whole query, not just the page: `total` counts
/// the filtered rows and `offset` pages through them, or the SPA renders a
/// denominator it can never reach.
#[tokio::test]
async fn column_filters_narrow_total_and_the_page() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let marker = format!("test.audit.columns.{}", common::unique_suffix());
    let base = datetime!(2026-06-01 00:00:00 UTC);
    for index in 0..3 {
        insert_event_at(
            &pool,
            &marker,
            &format!("{marker}-keep-{index}"),
            base + Duration::from_secs(index),
        )
        .await;
    }
    for index in 0..2 {
        insert_event_at(
            &pool,
            &marker,
            &format!("{marker}-drop-{index}"),
            base + Duration::from_secs(10 + index),
        )
        .await;
    }

    let filters = json!({"object": {"text": "keep"}});
    let (status, first) = common::request(
        &router,
        "GET",
        &events_path(&filters, &[("action", marker.as_str()), ("limit", "2")]),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["total"], 3, "total must count the filtered rows: {first}");
    let first_items = first["items"].as_array().expect("items is an array");
    assert_eq!(first_items.len(), 2, "{first}");

    let (status, second) = common::request(
        &router,
        "GET",
        &events_path(&filters, &[("action", marker.as_str()), ("limit", "2"), ("offset", "2")]),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["total"], 3, "{second}");
    let second_items = second["items"].as_array().expect("items is an array");
    assert_eq!(second_items.len(), 1, "{second}");

    let mut targets: Vec<String> = first_items
        .iter()
        .chain(second_items.iter())
        .map(|item| item["target"].as_str().expect("target is a string").to_owned())
        .collect();
    targets.sort_unstable();
    let expected: Vec<String> = (0..3).map(|index| format!("{marker}-keep-{index}")).collect();
    assert_eq!(targets, expected, "both pages together walk exactly the filtered rows");
}

/// The column filters AND with the global parameters — one predicate, never a
/// union: the global `action` plus the selected action codes, actor and object
/// must all hold for a row to appear.
#[tokio::test]
async fn column_filters_and_with_the_global_action_and_actor() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let marker = format!("test.audit.combined.{}", common::unique_suffix());
    let alpha_display = format!("{marker} Alpha");
    let alpha_id = insert_named_principal(&pool, &format!("{marker}.alpha"), &alpha_display).await;
    let beta_display = format!("{marker} Beta");
    let beta_id = insert_named_principal(&pool, &format!("{marker}.beta"), &beta_display).await;
    insert_event_with_actor(&pool, alpha_id, &marker, "shared-target").await;
    insert_event_with_actor(&pool, beta_id, &marker, "shared-target").await;
    // The same actor and object under another global action: the global
    // parameter must still exclude this row.
    insert_event_with_actor(&pool, alpha_id, &format!("{marker}.sibling"), "shared-target").await;

    // A lowercase fragment matches the capitalised display name: the text
    // column filter is a case-insensitive substring, like the global one.
    let filters = json!({"actor": {"text": "alpha"}, "object": {"text": "shared"}});
    let (status, body) = common::request(
        &router,
        "GET",
        &events_path(&filters, &[("action", marker.as_str())]),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["total"], 1,
        "the global action and both column filters must hold together: {body}"
    );
    let items = body["items"].as_array().expect("items is an array");
    assert_eq!(items.len(), 1, "{body}");
    assert_eq!(items[0]["actor"]["display_name"], alpha_display, "{body}");
    assert_eq!(items[0]["action"], marker, "{body}");

    // The `event` column selects the canonical action codes the cell
    // localises: exact matches, still ANDed with the global `action`, which
    // keeps the `.sibling` row out even though its code is selected here.
    let sibling = format!("{marker}.sibling");
    let selected = json!({
        "actor": {"text": "alpha"},
        "object": {"text": "shared"},
        "event": {"values": [marker, sibling]},
    });
    let (status, body) = common::request(
        &router,
        "GET",
        &events_path(&selected, &[("action", marker.as_str())]),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "the global action still narrows the selection: {body}");
    assert_eq!(body["items"][0]["action"], marker, "{body}");

    // Without the global parameter every selected code matches — and only an
    // exact code does: selecting the marker alone must not pull in the
    // `.sibling` action that starts with the same text.
    let exact = json!({"actor": {"text": "alpha"}, "event": {"values": [marker]}});
    let (status, body) =
        common::request(&router, "GET", &events_path(&exact, &[]), Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "an action selection is exact, not a prefix: {body}");

    let two_actions = json!({
        "actor": {"text": "alpha"},
        "event": {"values": [marker, sibling]},
    });
    let (status, body) =
        common::request(&router, "GET", &events_path(&two_actions, &[]), Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 2, "two selected action codes are ORed: {body}");
}

/// `time` compares UTC calendar days and both bounds are inclusive: an event at
/// 23:30Z stays on that UTC day whatever zone the server itself runs in.
#[tokio::test]
async fn time_column_filter_matches_a_utc_day_inclusively() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let marker = format!("test.audit.day.{}", common::unique_suffix());
    insert_event_at(&pool, &marker, "late-april", datetime!(2026-04-10 23:30:00 UTC)).await;
    insert_event_at(&pool, &marker, "early-may", datetime!(2026-05-02 00:00:01 UTC)).await;
    insert_event_at(&pool, &marker, "late-may", datetime!(2026-05-02 23:59:59 UTC)).await;

    for (from, to, expected) in [
        ("2026-04-10", "2026-04-10", 1),
        ("2026-05-02", "2026-05-02", 2),
        ("2026-04-11", "2026-05-01", 0),
    ] {
        let filters = json!({"time": {"from": from, "to": to}});
        let (status, body) = common::request(
            &router,
            "GET",
            &events_path(&filters, &[("action", marker.as_str())]),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["total"], expected, "{from}..{to}: {body}");
    }

    let filters = json!({"time": {"from": "2026-04-10", "to": "2026-04-10"}});
    let (_, body) = common::request(
        &router,
        "GET",
        &events_path(&filters, &[("action", marker.as_str())]),
        Some(&cookie),
        None,
    )
    .await;
    let items = body["items"].as_array().expect("items is an array");
    assert_eq!(items[0]["target"], "late-april", "{body}");
}

/// A filter the server cannot honour is a 400 from its own validation, not a
/// 500 from Postgres: the column, the operator and the value are all checked
/// before the transaction opens.
#[tokio::test]
async fn invalid_column_filters_are_rejected_before_sql_runs() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;

    for filters in [
        json!({"no_such_column": {"text": "x"}}),
        json!({"event": {"regex": "x"}}),
        // The `event` column is a selection over canonical action codes, not a
        // free-text search over the raw code the cell replaces with a label.
        json!({"event": {"text": "x"}}),
        json!({"time": {"from": "not-a-date"}}),
    ] {
        let (status, body) = common::request(
            &router,
            "GET",
            &events_path(&filters, &[("limit", "1")]),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "an unusable filter must be rejected by validation: {filters} {body}"
        );
    }

    let (status, body) = common::request(
        &router,
        "GET",
        &events_path(&json!({"event": {"values": ["test"]}}), &[("limit", "1")]),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "a supported column filter still answers: {body}");
}

/// The column filters are a narrowing tool for an already-permitted read, so
/// they must not open a path around `audit.read`.
#[tokio::test]
async fn column_filters_do_not_bypass_audit_read() {
    let (router, pool) = common::router_and_pool().await;
    let path = events_path(&json!({"object": {"text": "x"}}), &[]);

    let (status, _) = common::request(&router, "GET", &path, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let cookie = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;
    let (status, _) = common::request(&router, "GET", &path, Some(&cookie), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn ordering_is_occurred_at_desc_then_id_desc() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let marker = format!("test.audit.ordering.{}", common::unique_suffix());
    let pinned = datetime!(2026-03-01 12:00:00 UTC);
    for index in 0..3 {
        insert_event_at(&pool, &marker, &format!("target-{index}"), pinned).await;
    }

    for (offset, expected_len) in [(0, 2), (2, 1)] {
        let (status, body) = common::request(
            &router,
            "GET",
            &format!("{EVENTS_PATH}?action={marker}&limit=2&offset={offset}"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let items = body["items"].as_array().expect("items is an array");
        assert_eq!(items.len(), expected_len, "{body}");
        let actual: Vec<String> = items
            .iter()
            .map(|item| item["id"].as_str().expect("id is a string").to_owned())
            .collect();
        let expected = expected_ids(&pool, &marker, 2, offset).await;
        assert_eq!(
            actual, expected,
            "page {offset} must match the database's `occurred_at desc, id desc` sort"
        );
    }
}

#[tokio::test]
async fn offset_above_the_maximum_is_rejected() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;

    let (status, _body) = common::request(
        &router,
        "GET",
        &format!("{EVENTS_PATH}?offset=10001"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _body) = common::request(
        &router,
        "GET",
        &format!("{EVENTS_PATH}?offset=10000"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn limit_is_clamped_to_the_maximum_page_size() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;

    let (status, body) = common::request(
        &router,
        "GET",
        &format!("{EVENTS_PATH}?limit=999999"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items is an array");
    assert!(items.len() <= 200, "a caller must never be able to request a full dump: {body}");
}

#[tokio::test]
async fn append_only_trigger_still_blocks_update_and_delete() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let marker = format!("test.audit.append_only.{}", common::unique_suffix());
    insert_event(&pool, &marker, "test.target").await;

    let update_result = sqlx::query("update audit_event set target = 'changed' where action = $1")
        .bind(&marker)
        .execute(&pool)
        .await;
    assert!(update_result.is_err(), "UPDATE on audit_event must stay rejected");

    let delete_result =
        sqlx::query("delete from audit_event where action = $1").bind(&marker).execute(&pool).await;
    assert!(delete_result.is_err(), "DELETE on audit_event must stay rejected");
}

#[tokio::test]
async fn admin_can_list_events_too() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let marker = format!("test.audit.admin.{}", common::unique_suffix());
    insert_event(&pool, &marker, "by-admin").await;

    let (status, body) = common::request(
        &router,
        "GET",
        &format!("{EVENTS_PATH}?action={marker}"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
}

const EXPORT_PATH: &str = "/api/audit/export";

#[tokio::test]
async fn export_events_requires_audit_read() {
    let (router, pool) = common::router_and_pool().await;
    let (status, _) = common::request(&router, "GET", EXPORT_PATH, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let cookie_no_perm = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;
    let (status, _) =
        common::request(&router, "GET", EXPORT_PATH, Some(&cookie_no_perm), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn export_events_combines_global_and_column_filters_before_the_limit() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let marker = format!("test.audit.export.filters.{}", common::unique_suffix());
    let actor_name = format!("Export Reviewer {}", common::unique_suffix());
    let actor_id = insert_named_principal(&pool, &marker, &actor_name).await;
    let other_actor = insert_principal(&pool, &format!("{marker}.other")).await;
    let other_action = format!("{marker}.other");
    let target = "keep, \"quoted\"";

    // Newer excluded events must not consume the export limit.
    for (actor, action, target, occurred_at) in [
        (actor_id, marker.as_str(), target, datetime!(2026-07-01 00:00:00 UTC)),
        (actor_id, marker.as_str(), "skip", datetime!(2026-07-02 00:00:00 UTC)),
        (actor_id, other_action.as_str(), target, datetime!(2026-07-03 00:00:00 UTC)),
        (other_actor, marker.as_str(), target, datetime!(2026-07-04 00:00:00 UTC)),
    ] {
        sqlx::query(
            "insert into audit_event (actor_principal_id, action, target, occurred_at) \
             values ($1, $2, $3, $4)",
        )
        .bind(actor)
        .bind(action)
        .bind(target)
        .bind(occurred_at)
        .execute(&pool)
        .await
        .expect("inserting an export event succeeds");
    }

    for format in ["json", "csv"] {
        let filters = json!({"object": {"text": "keep,"}});
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("action", &marker)
            .append_pair("actor", &actor_name)
            .append_pair("filters", &filters.to_string())
            .append_pair("format", format)
            .append_pair("limit", "1")
            .finish();
        let (status, body) = common::request_text(
            &router,
            "GET",
            &format!("{EXPORT_PATH}?{query}"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        if format == "json" {
            let body: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(body["total"], 1, "{body}");
            assert_eq!(body["items"].as_array().unwrap().len(), 1, "{body}");
            assert_eq!(body["items"][0]["action"], marker, "{body}");
            assert_eq!(body["items"][0]["target"], target, "{body}");
            assert_eq!(body["items"][0]["actor"]["display_name"], actor_name, "{body}");
        } else {
            assert!(
                body.starts_with("id,occurred_at,action,target,actor_subject,actor_display_name\n")
            );
            assert_eq!(body.lines().count(), 2, "{body}");
            assert!(body.contains("\"keep, \"\"quoted\"\"\""), "{body}");
            assert!(body.contains(&marker), "{body}");
            assert!(body.contains(&actor_name), "{body}");
            assert!(!body.contains(&other_action), "{body}");
        }
    }
}

#[tokio::test]
async fn export_events_json_and_csv() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let marker = format!("test.audit.export.{}", common::unique_suffix());
    let target = format!("test.target.{}", common::unique_suffix());
    insert_event(&pool, &marker, &target).await;

    // Test JSON export (default)
    let (status, body) = common::request(
        &router,
        "GET",
        &format!("{EXPORT_PATH}?action={marker}&format=json"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    let items = body["items"].as_array().expect("items is an array");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["action"], marker);
    assert_eq!(items[0]["target"], target);

    // Test CSV export
    let (status, csv_text) = common::request_text(
        &router,
        "GET",
        &format!("{EXPORT_PATH}?action={marker}&format=csv"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{csv_text}");
    assert!(
        csv_text.starts_with("id,occurred_at,action,target,actor_subject,actor_display_name\n")
    );
    assert!(csv_text.contains(&marker));
    assert!(csv_text.contains(&target));

    // Test invalid format
    let (status, err_text) = common::request_text(
        &router,
        "GET",
        &format!("{EXPORT_PATH}?action={marker}&format=xml"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err_text}");
    assert!(err_text.contains("format must be 'json' or 'csv'"));
}

/// The export must be reproducible and lossless. Neither property follows
/// from `export_events_json_and_csv`'s "one seeded event shows up": an export
/// that stamped the request time into every row would still pass that test but
/// fail reproducibility, and one whose unpaginated `limit` cut the window
/// short would silently drop the tail.
#[tokio::test]
async fn export_is_reproducible_and_loses_no_events() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let marker = format!("test.audit.export.repro.{}", common::unique_suffix());

    // Three events, each with its own target, so "every event is present" is
    // checkable per row rather than by a single marker that one row satisfies.
    let mut targets = Vec::new();
    for index in 0..3 {
        let target = format!("export-target-{index}");
        insert_event(&pool, &marker, &target).await;
        targets.push(target);
    }
    let written = i64::try_from(targets.len()).expect("the window fits an i64");

    for export_format in ["json", "csv"] {
        let path = format!("{EXPORT_PATH}?action={marker}&format={export_format}");
        let (status, first) =
            common::request_text(&router, "GET", &path, Some(&cookie), None).await;
        assert_eq!(status, StatusCode::OK, "{first}");
        let (status, second) =
            common::request_text(&router, "GET", &path, Some(&cookie), None).await;
        assert_eq!(status, StatusCode::OK, "{second}");

        assert_eq!(
            first, second,
            "two exports of the same window must be byte-identical ({export_format})"
        );

        for target in &targets {
            assert!(
                first.contains(target.as_str()),
                "the export must carry every event in the window; {target} is missing from \
                 {export_format}"
            );
        }

        if export_format == "json" {
            let parsed: serde_json::Value =
                serde_json::from_str(&first).expect("the JSON export parses");
            assert_eq!(
                parsed["total"], written,
                "the JSON export must report every event: {first}"
            );
            assert_eq!(
                parsed["items"].as_array().expect("items is an array").len(),
                targets.len(),
                "the JSON export must carry every event: {first}"
            );
        } else {
            // Header plus one line per event — a dropped event shortens the CSV.
            assert_eq!(
                first.lines().count(),
                targets.len() + 1,
                "the CSV export must carry every event: {first}"
            );
        }
    }
}

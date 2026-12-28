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

async fn cookie_with_permissions(
    router: &axum::Router,
    pool: &PgPool,
    permissions: &[&str],
) -> String {
    let role = format!("audit-person-role-{}", common::unique_suffix());
    sqlx::query("insert into role(name) values($1)")
        .bind(&role)
        .execute(pool)
        .await
        .expect("inserting a role succeeds");
    for permission in permissions {
        sqlx::query(
            "insert into role_permission(role_id,permission_id) \
             select r.id,p.id from role r cross join permission p \
             where r.name=$1 and p.name=$2",
        )
        .bind(&role)
        .bind(permission)
        .execute(pool)
        .await
        .expect("granting a permission succeeds");
    }
    common::authenticated_cookie(router, pool, &role).await
}

async fn insert_person_fixture(
    pool: &PgPool,
    label: &str,
) -> (sqlx::types::Uuid, sqlx::types::Uuid) {
    let source = common::insert_source_with_config(
        pool,
        &format!("audit-person-source-{}", common::unique_suffix()),
        json!({}),
    )
    .await;
    let person: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into person(primary_source_id,display_name) values($1,$2) returning id",
    )
    .bind(source)
    .bind(format!("{label}-{}", common::unique_suffix()))
    .fetch_one(pool)
    .await
    .expect("inserting a person succeeds");
    (source, person)
}

async fn insert_grant_fixture(
    pool: &PgPool,
    source: sqlx::types::Uuid,
    person: sqlx::types::Uuid,
) -> sqlx::types::Uuid {
    let suffix = common::unique_suffix();
    let account: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into account(source_id,external_id,person_id) values($1,$2,$3) returning id",
    )
    .bind(source)
    .bind(format!("account-{suffix}"))
    .bind(person)
    .fetch_one(pool)
    .await
    .expect("inserting an account succeeds");
    let group: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into directory_group(source_id,external_id) values($1,$2) returning id",
    )
    .bind(source)
    .bind(format!("group-{suffix}"))
    .fetch_one(pool)
    .await
    .expect("inserting a group succeeds");
    sqlx::query_scalar(
        "insert into access_grant(person_id,account_id,group_id,provider_receipt) \
         values($1,$2,$3,'{}'::jsonb) returning id",
    )
    .bind(person)
    .bind(account)
    .bind(group)
    .fetch_one(pool)
    .await
    .expect("inserting a grant succeeds")
}

#[tokio::test]
async fn global_page_labels_respect_object_permissions() {
    let (router, pool) = common::router_and_pool().await;
    let (source, person) = insert_person_fixture(&pool, "Readable Person").await;
    let grant = insert_grant_fixture(&pool, source, person).await;
    let actor = insert_principal(&pool, &format!("audit-label-{}", common::unique_suffix())).await;
    let (run, run_request) = insert_run_fixture(&pool, actor).await;
    let step: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into run_step(run_id,name,node_id,phase) values($1,'Form','form','execution') returning id",
    ).bind(run).fetch_one(&pool).await.unwrap();
    sqlx::query("insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,open_fingerprint) values($1,1,1,'running',now(),decode(repeat('00',32),'hex'))")
        .bind(step).execute(&pool).await.unwrap();
    let wait: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into run_form_wait(run_id,step_id,attempt,template_run_request_id,requested_by_principal_id,schema) values($1,$2,1,$3,$4,'{}'::jsonb) returning id",
    ).bind(run).bind(step).bind(run_request).bind(actor).fetch_one(&pool).await.unwrap();
    let (run_target, run_name): (String, String) =
        sqlx::query_as("select temporal_run_id, template_name from run where id=$1")
            .bind(run)
            .fetch_one(&pool)
            .await
            .unwrap();
    let request: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into person_request(source_name,payload,requested_by_principal_id) values('test', $1, $2) returning id",
    )
    .bind(json!({"given_name": "Ada", "surname": "Example"}))
    .bind(actor)
    .fetch_one(&pool)
    .await
    .unwrap();
    let person_name: String = sqlx::query_scalar("select display_name from person where id=$1")
        .bind(person)
        .fetch_one(&pool)
        .await
        .unwrap();
    let group_name = "Readable group";
    sqlx::query("update directory_group set attributes=$2 where id=(select group_id from access_grant where id=$1)")
        .bind(grant).bind(json!({"name": group_name})).execute(&pool).await.unwrap();
    sqlx::query("update template set body=$2, published=true, execution_manifest=$3 where name=$1")
        .bind(&run_name)
        .bind(json!({"launch_form": {"kind": "inline", "schema": {"title": "  Catalog title  "}}}))
        .bind(common::empty_execution_manifest())
        .execute(&pool)
        .await
        .unwrap();
    insert_event(&pool, "person.retire", &person.to_string()).await;
    insert_event(&pool, "access.grant.renew", &grant.to_string()).await;
    insert_event(&pool, "run.cancel_requested", &run_target).await;
    insert_event(&pool, "run.form.submit", &wait.to_string()).await;
    insert_event(&pool, "person.create.requested", &request.to_string()).await;
    insert_event(&pool, "person.create", &request.to_string()).await;
    insert_event(&pool, "template.catalog.publish", &run_name).await;
    let schedule_target = format!("{}/{}", run_name, sqlx::types::Uuid::new_v4());
    insert_event(&pool, "template.schedule.delete", &schedule_target).await;
    let allowed = cookie_with_permissions(
        &router,
        &pool,
        &[
            "audit.read",
            "people.read",
            "access.read",
            "runs.read",
            "people.approve",
            "templates.publish",
        ],
    )
    .await;
    let denied = cookie_with_permissions(&router, &pool, &["audit.read"]).await;
    let starter = cookie_with_permissions(&router, &pool, &["audit.read", "runs.start"]).await;
    for (cookie, visible) in [(&allowed, true), (&denied, false)] {
        let (status, body) = common::request(&router, "GET", EVENTS_PATH, Some(cookie), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let items = body["items"].as_array().unwrap();
        for (target, label) in [
            (person.to_string(), person_name.as_str()),
            (grant.to_string(), group_name),
            (run_target.clone(), run_name.as_str()),
            (wait.to_string(), run_name.as_str()),
            (request.to_string(), "Ada Example"),
            (run_name.clone(), "Catalog title"),
            (schedule_target.clone(), "Catalog title"),
        ] {
            let event = items.iter().find(|item| item["target"] == target).unwrap();
            if visible {
                assert_eq!(event["target_label"], label);
            } else {
                assert!(event.get("target_label").is_none(), "{event}");
            }
        }
        let created = items
            .iter()
            .find(|item| item["target"] == request.to_string() && item["action"] == "person.create")
            .unwrap();
        assert_eq!(
            created.get("target_label").and_then(|v| v.as_str()),
            visible.then_some("Ada Example")
        );
    }
    let (status, body) = common::request(&router, "GET", EVENTS_PATH, Some(&starter), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let catalog = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["target"] == run_name && item["action"] == "template.catalog.publish")
        .unwrap();
    assert_eq!(catalog["target_label"], "Catalog title");
    sqlx::query("update template set published=false where name=$1")
        .bind(&run_name)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("update directory_group set attributes='{}'::jsonb, locator_dn='CN=private,DC=example' where id=(select group_id from access_grant where id=$1)")
        .bind(grant).execute(&pool).await.unwrap();
    for (cookie, target) in [(&starter, run_name.as_str()), (&allowed, &grant.to_string())] {
        let (_, body) = common::request(&router, "GET", EVENTS_PATH, Some(cookie), None).await;
        let event =
            body["items"].as_array().unwrap().iter().find(|item| item["target"] == target).unwrap();
        assert!(event.get("target_label").is_none(), "{event}");
    }
}

async fn insert_run_fixture(
    pool: &PgPool,
    actor: sqlx::types::Uuid,
) -> (sqlx::types::Uuid, sqlx::types::Uuid) {
    let suffix = common::unique_suffix();
    let template: sqlx::types::Uuid =
        sqlx::query_scalar("insert into template(name,body) values($1,'{}'::jsonb) returning id")
            .bind(format!("audit-run-template-{suffix}"))
            .fetch_one(pool)
            .await
            .expect("inserting a template succeeds");
    let manifest = common::empty_execution_manifest();
    let request: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into template_run_request(template_id,template_name,template_revision, \
             requested_by_principal_id,body,execution_manifest,status,temporal_run_id) \
         values($1,$2,1,$3,'{}'::jsonb,$4,'succeeded',$5) returning id",
    )
    .bind(template)
    .bind(format!("audit-run-template-{suffix}"))
    .bind(actor)
    .bind(&manifest)
    .bind(format!("audit-run-{suffix}"))
    .fetch_one(pool)
    .await
    .expect("inserting a run request succeeds");
    let run: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,finished_at, \
             template_run_request_id,template_name,template_revision) \
         values($1,$2,'urm.run-template','succeeded',now(),now(),$3,$4,1) returning id",
    )
    .bind(format!("audit-workflow-{request}"))
    .bind(format!("audit-run-{suffix}"))
    .bind(request)
    .bind(format!("audit-run-template-{suffix}"))
    .fetch_one(pool)
    .await
    .expect("inserting a run succeeds");
    (run, request)
}

async fn insert_process_command(
    pool: &PgPool,
    actor: sqlx::types::Uuid,
    request: sqlx::types::Uuid,
    run: sqlx::types::Uuid,
    action: &str,
    grant_ids: &[sqlx::types::Uuid],
) {
    let marker = common::unique_suffix();
    let step: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into run_step(run_id,name,node_id,phase) values($1,'access',$2,'execution') returning id",
    )
    .bind(run)
    .bind(format!("access-{marker}"))
    .fetch_one(pool)
    .await
    .expect("inserting a step succeeds");
    sqlx::query(
        "insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,open_fingerprint) values($1,1,1,'succeeded',now(),sha256(convert_to('attempt','UTF8')))",
    )
    .bind(step)
    .execute(pool)
    .await
    .expect("inserting a step attempt succeeds");
    let grant_ids = grant_ids.to_vec();
    sqlx::query(
        "insert into access_process_command(request_id,run_id,step_id,actor_id,action, \
             initiating_attempt,authorized_attempt,input_fingerprint,grant_ids,mutation_result) \
         values($1,$2,$3,$4,$5,1,1,sha256(convert_to($6,'UTF8')),$7,'{}'::jsonb)",
    )
    .bind(request)
    .bind(run)
    .bind(step)
    .bind(actor)
    .bind(action)
    .bind(&marker)
    .bind(grant_ids)
    .execute(pool)
    .await
    .expect("inserting a process command succeeds");
}

async fn insert_full_event(
    pool: &PgPool,
    actor: Option<sqlx::types::Uuid>,
    action: &str,
    target: &str,
    run_id: Option<sqlx::types::Uuid>,
) -> sqlx::types::Uuid {
    sqlx::query_scalar(
        "insert into audit_event(actor_principal_id,action,target,run_id) \
         values($1,$2,$3,$4) returning id",
    )
    .bind(actor)
    .bind(action)
    .bind(target)
    .bind(run_id)
    .fetch_one(pool)
    .await
    .expect("inserting an audit event succeeds")
}

#[allow(clippy::too_many_arguments)]
async fn insert_full_event_at(
    pool: &PgPool,
    actor: Option<sqlx::types::Uuid>,
    action: &str,
    target: &str,
    run_id: Option<sqlx::types::Uuid>,
    occurred_at: time::OffsetDateTime,
) -> sqlx::types::Uuid {
    sqlx::query_scalar(
        "insert into audit_event(actor_principal_id,action,target,run_id,occurred_at) \
         values($1,$2,$3,$4,$5) returning id",
    )
    .bind(actor)
    .bind(action)
    .bind(target)
    .bind(run_id)
    .bind(occurred_at)
    .fetch_one(pool)
    .await
    .expect("inserting an audit event succeeds")
}

async fn get_audit(
    router: &axum::Router,
    cookie: &str,
    query: &str,
) -> (StatusCode, serde_json::Value) {
    common::request(router, "GET", &format!("{EVENTS_PATH}?{query}"), Some(cookie), None).await
}

#[tokio::test]
async fn person_filter_returns_exact_person_and_grant_events_with_actor() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let (source, person) = insert_person_fixture(&pool, "person-exact").await;
    let (_, other_person) = insert_person_fixture(&pool, "person-other").await;
    let mine = insert_grant_fixture(&pool, source, person).await;
    let other = insert_grant_fixture(&pool, source, other_person).await;

    let retire =
        insert_full_event(&pool, Some(actor), "person.retire", &person.to_string(), None).await;
    let retry = insert_full_event(
        &pool,
        Some(actor),
        "person.offboarding.retry",
        &person.to_string(),
        None,
    )
    .await;
    let grant_create =
        insert_full_event(&pool, Some(actor), "access.grant.create", &mine.to_string(), None).await;
    let grant_renew =
        insert_full_event(&pool, None, "access.grant.renew", &mine.to_string(), None).await;

    let prefix =
        insert_full_event(&pool, Some(actor), "person.retire", &format!("{person}-copy"), None)
            .await;
    let wrong_action =
        insert_full_event(&pool, Some(actor), "secret.create", &person.to_string(), None).await;
    let other_grant =
        insert_full_event(&pool, Some(actor), "access.grant.create", &other.to_string(), None)
            .await;
    let slash_target = insert_full_event(
        &pool,
        Some(actor),
        "access.grant.cancellation_closed",
        &format!("{}/{}", sqlx::types::Uuid::new_v4(), mine),
        None,
    )
    .await;

    let (status, body) = get_audit(&router, &cookie, &format!("person_id={person}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 4, "{body}");
    let items = body["items"].as_array().expect("items is an array");
    let ids: Vec<&str> = items.iter().map(|item| item["id"].as_str().unwrap()).collect();
    for expected in [retire, retry, grant_create, grant_renew] {
        assert!(ids.contains(&expected.to_string().as_str()), "missing {expected}: {body}");
    }
    for excluded in [prefix, wrong_action, other_grant, slash_target] {
        assert!(!ids.contains(&excluded.to_string().as_str()), "unexpected {excluded}: {body}");
    }

    let grant_item = items.iter().find(|item| item["id"] == grant_create.to_string()).unwrap();
    assert_eq!(grant_item["grant_id"], mine.to_string(), "{grant_item}");
    assert_eq!(
        grant_item["actor"]["subject"],
        items.iter().find(|item| item["id"] == retire.to_string()).unwrap()["actor"]["subject"],
        "actor must come from the principal join: {body}"
    );
    assert!(grant_item.get("run_id").is_none(), "no proven run link exists: {grant_item}");
    let renew_item = items.iter().find(|item| item["id"] == grant_renew.to_string()).unwrap();
    assert_eq!(renew_item["grant_id"], mine.to_string(), "{renew_item}");
    assert!(renew_item["actor"].is_null(), "{renew_item}");
    let retire_item = items.iter().find(|item| item["id"] == retire.to_string()).unwrap();
    assert!(retire_item.get("grant_id").is_none(), "{retire_item}");
    assert!(retire_item.get("run_id").is_none(), "{retire_item}");

    let marker = format!("test.audit.unfiltered.{}", common::unique_suffix());
    let marker_event = insert_event(&pool, &marker, "keep").await;
    let (status, unfiltered) = get_audit(&router, &cookie, &format!("action={marker}")).await;
    assert_eq!(status, StatusCode::OK, "{unfiltered}");
    let item = unfiltered["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == marker_event.to_string())
        .unwrap();
    assert!(
        item.get("grant_id").is_none(),
        "unfiltered shape must not gain grant_id: {unfiltered}"
    );
    assert!(item.get("run_id").is_none(), "unfiltered shape must not gain run_id: {unfiltered}");
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn person_filter_links_grant_create_and_revoke_runs_when_unambiguous() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let (source, person) = insert_person_fixture(&pool, "person-grant-links").await;
    let created_grant = insert_grant_fixture(&pool, source, person).await;

    let (create_run, create_request) = insert_run_fixture(&pool, actor).await;
    insert_process_command(
        &pool,
        actor,
        create_request,
        create_run,
        "access.grant",
        &[created_grant],
    )
    .await;
    let create_event = insert_full_event(
        &pool,
        Some(actor),
        "access.grant.create",
        &created_grant.to_string(),
        None,
    )
    .await;
    let applied_event =
        insert_full_event(&pool, None, "access.grant.applied", &created_grant.to_string(), None)
            .await;

    let (revoke_run, revoke_request) = insert_run_fixture(&pool, actor).await;
    insert_process_command(
        &pool,
        actor,
        revoke_request,
        revoke_run,
        "access.revoke",
        &[created_grant],
    )
    .await;
    let revoke_event = insert_full_event(
        &pool,
        Some(actor),
        "access.grant.revoke",
        &created_grant.to_string(),
        None,
    )
    .await;

    let ambiguous_grant = insert_grant_fixture(&pool, source, person).await;
    for _ in 0..2 {
        let (run, request) = insert_run_fixture(&pool, actor).await;
        insert_process_command(&pool, actor, request, run, "access.grant", &[ambiguous_grant])
            .await;
    }
    let ambiguous_event = insert_full_event(
        &pool,
        Some(actor),
        "access.grant.create",
        &ambiguous_grant.to_string(),
        None,
    )
    .await;

    let mismatched_grant = insert_grant_fixture(&pool, source, person).await;
    let (mismatch_run, mismatch_request) = insert_run_fixture(&pool, actor).await;
    insert_process_command(
        &pool,
        actor,
        mismatch_request,
        mismatch_run,
        "access.revoke",
        &[mismatched_grant],
    )
    .await;
    let mismatched_event = insert_full_event(
        &pool,
        Some(actor),
        "access.grant.create",
        &mismatched_grant.to_string(),
        None,
    )
    .await;

    let adopted_grant = insert_grant_fixture(&pool, source, person).await;
    let (adopt_run, adopt_request) = insert_run_fixture(&pool, actor).await;
    insert_process_command(
        &pool,
        actor,
        adopt_request,
        adopt_run,
        "access.adopt",
        &[adopted_grant],
    )
    .await;
    let adopted_event = insert_full_event(
        &pool,
        Some(actor),
        "access.grant.adopt",
        &adopted_grant.to_string(),
        None,
    )
    .await;

    let (status, body) = get_audit(&router, &cookie, &format!("person_id={person}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().unwrap();
    let find = |id: sqlx::types::Uuid| {
        items
            .iter()
            .find(|item| item["id"] == id.to_string())
            .unwrap_or_else(|| panic!("missing {id}: {body}"))
    };

    let create_item = find(create_event);
    assert_eq!(create_item["grant_id"], created_grant.to_string(), "{create_item}");
    assert_eq!(create_item["run_id"], create_run.to_string(), "{create_item}");
    let revoke_item = find(revoke_event);
    assert_eq!(revoke_item["grant_id"], created_grant.to_string(), "{revoke_item}");
    assert_eq!(revoke_item["run_id"], revoke_run.to_string(), "{revoke_item}");
    let applied_item = find(applied_event);
    assert_eq!(applied_item["grant_id"], created_grant.to_string(), "{applied_item}");
    assert!(applied_item.get("run_id").is_none(), "{applied_item}");

    let ambiguous_item = find(ambiguous_event);
    assert_eq!(ambiguous_item["grant_id"], ambiguous_grant.to_string(), "{ambiguous_item}");
    assert!(
        ambiguous_item.get("run_id").is_none(),
        "two runs must stay unlinked: {ambiguous_item}"
    );
    let mismatched_item = find(mismatched_event);
    assert!(
        mismatched_item.get("run_id").is_none(),
        "mismatched action must stay unlinked: {mismatched_item}"
    );
    let adopted_item = find(adopted_event);
    assert!(adopted_item.get("run_id").is_none(), "only create/revoke link runs: {adopted_item}");
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn person_filter_excludes_shared_runs_and_temporal_target_guesses() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let (source, person) = insert_person_fixture(&pool, "person-shared").await;
    let (_, other_person) = insert_person_fixture(&pool, "person-shared-other").await;
    let mine = insert_grant_fixture(&pool, source, person).await;
    let theirs = insert_grant_fixture(&pool, source, other_person).await;

    let (dedicated_run, dedicated_request) = insert_run_fixture(&pool, actor).await;
    insert_process_command(&pool, actor, dedicated_request, dedicated_run, "access.grant", &[mine])
        .await;
    let dedicated_event =
        insert_full_event(&pool, Some(actor), "run.decision", "run decision", Some(dedicated_run))
            .await;
    let dedicated_download = insert_full_event(
        &pool,
        Some(actor),
        "run.tools.download",
        "run download",
        Some(dedicated_run),
    )
    .await;
    let non_run_run_id = insert_full_event(
        &pool,
        Some(actor),
        "secret.create",
        "secret-with-run-id",
        Some(dedicated_run),
    )
    .await;

    let (two_step_run, two_step_request) = insert_run_fixture(&pool, actor).await;
    insert_process_command(&pool, actor, two_step_request, two_step_run, "access.grant", &[mine])
        .await;
    insert_process_command(
        &pool,
        actor,
        two_step_request,
        two_step_run,
        "access.revoke",
        &[theirs],
    )
    .await;
    let two_step_event = insert_full_event(
        &pool,
        Some(actor),
        "run.decision",
        "shared commands",
        Some(two_step_run),
    )
    .await;

    let (multi_grant_run, multi_grant_request) = insert_run_fixture(&pool, actor).await;
    insert_process_command(
        &pool,
        actor,
        multi_grant_request,
        multi_grant_run,
        "access.grant",
        &[mine, theirs],
    )
    .await;
    let multi_grant_event = insert_full_event(
        &pool,
        Some(actor),
        "run.decision",
        "shared command",
        Some(multi_grant_run),
    )
    .await;

    let temporal_guess = insert_full_event(
        &pool,
        Some(actor),
        "run.cancel_requested",
        &format!("temporal-{person}"),
        None,
    )
    .await;
    let person_event =
        insert_full_event(&pool, Some(actor), "person.retire", &person.to_string(), None).await;

    let (status, body) = get_audit(&router, &cookie, &format!("person_id={person}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().unwrap();
    let ids: Vec<&str> = items.iter().map(|item| item["id"].as_str().unwrap()).collect();
    for expected in [dedicated_event, dedicated_download, person_event] {
        assert!(ids.contains(&expected.to_string().as_str()), "missing {expected}: {body}");
    }
    for excluded in [non_run_run_id, two_step_event, multi_grant_event, temporal_guess] {
        assert!(!ids.contains(&excluded.to_string().as_str()), "unexpected {excluded}: {body}");
    }
    let dedicated_item =
        items.iter().find(|item| item["id"] == dedicated_event.to_string()).unwrap();
    assert_eq!(dedicated_item["run_id"], dedicated_run.to_string(), "{dedicated_item}");

    let (status, other_body) =
        get_audit(&router, &cookie, &format!("person_id={other_person}")).await;
    assert_eq!(status, StatusCode::OK, "{other_body}");
    assert_eq!(
        other_body["total"], 0,
        "shared runs must not expose the other person: {other_body}"
    );
}

#[tokio::test]
async fn person_filter_requires_permissions_and_gates_run_data() {
    let (router, pool) = common::router_and_pool().await;
    let (admin_cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let (source, person) = insert_person_fixture(&pool, "person-permissions").await;
    let grant = insert_grant_fixture(&pool, source, person).await;
    let (run, request) = insert_run_fixture(&pool, actor).await;
    insert_process_command(&pool, actor, request, run, "access.grant", &[grant]).await;
    let person_event =
        insert_full_event(&pool, Some(actor), "person.retire", &person.to_string(), None).await;
    let grant_event =
        insert_full_event(&pool, Some(actor), "access.grant.create", &grant.to_string(), None)
            .await;
    let run_event =
        insert_full_event(&pool, Some(actor), "run.decision", "run decision", Some(run)).await;

    let audit_only = cookie_with_permissions(&router, &pool, &["audit.read"]).await;
    let (status, body) = get_audit(&router, &audit_only, "limit=1").await;
    assert_eq!(status, StatusCode::OK, "unfiltered listing stays audit.read-only: {body}");
    let (status, _) = get_audit(&router, &audit_only, &format!("person_id={person}")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "person filter needs people.read and access.read");

    let audit_people =
        cookie_with_permissions(&router, &pool, &["audit.read", "people.read"]).await;
    let (status, _) = get_audit(&router, &audit_people, &format!("person_id={person}")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "person filter needs access.read");

    let audit_access =
        cookie_with_permissions(&router, &pool, &["audit.read", "access.read"]).await;
    let (status, _) = get_audit(&router, &audit_access, &format!("person_id={person}")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "person filter needs people.read");

    let without_runs =
        cookie_with_permissions(&router, &pool, &["audit.read", "people.read", "access.read"])
            .await;
    let (status, body) = get_audit(&router, &without_runs, &format!("person_id={person}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().unwrap();
    let ids: Vec<&str> = items.iter().map(|item| item["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&person_event.to_string().as_str()), "{body}");
    assert!(ids.contains(&grant_event.to_string().as_str()), "{body}");
    assert!(!ids.contains(&run_event.to_string().as_str()), "run event requires runs.read: {body}");
    let grant_item = items.iter().find(|item| item["id"] == grant_event.to_string()).unwrap();
    assert_eq!(grant_item["grant_id"], grant.to_string(), "{grant_item}");
    assert!(grant_item.get("run_id").is_none(), "run link requires runs.read: {grant_item}");

    let (status, body) = get_audit(&router, &admin_cookie, &format!("person_id={person}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().unwrap();
    let run_item = items.iter().find(|item| item["id"] == run_event.to_string()).unwrap();
    assert_eq!(run_item["run_id"], run.to_string(), "{run_item}");
    let grant_item = items.iter().find(|item| item["id"] == grant_event.to_string()).unwrap();
    assert_eq!(grant_item["run_id"], run.to_string(), "{grant_item}");

    let (status, invalid) = get_audit(&router, &admin_cookie, "person_id=not-a-uuid").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");
}

#[tokio::test]
async fn person_filter_paginates_the_exact_same_set_as_total() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let (source, person) = insert_person_fixture(&pool, "person-pages").await;
    let grant = insert_grant_fixture(&pool, source, person).await;
    let base = datetime!(2026-03-01 00:00:00 UTC);
    let mut expected: Vec<(String, time::OffsetDateTime)> = Vec::new();
    for index in 0..5 {
        let (action, target) = if index % 2 == 0 {
            ("person.retire".to_owned(), person.to_string())
        } else {
            ("access.grant.create".to_owned(), grant.to_string())
        };
        let occurred_at = base + Duration::from_secs(index);
        let id = insert_full_event_at(&pool, Some(actor), &action, &target, None, occurred_at)
            .await
            .to_string();
        expected.push((id, occurred_at));
    }
    for index in 0..3 {
        insert_full_event_at(
            &pool,
            Some(actor),
            "person.retire",
            &format!("{person}-decoy-{index}"),
            None,
            base + Duration::from_secs(10 + index),
        )
        .await;
    }
    expected.sort_by_key(|entry| std::cmp::Reverse(entry.1));
    let expected_ids: Vec<String> = expected.into_iter().map(|(id, _)| id).collect();

    let mut seen = Vec::new();
    for (offset, expected_len) in [(0, 2), (2, 2), (4, 1)] {
        let (status, body) =
            get_audit(&router, &cookie, &format!("person_id={person}&limit=2&offset={offset}"))
                .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["total"], 5, "total counts the filtered set, not the whole trail: {body}");
        let items = body["items"].as_array().unwrap();
        assert_eq!(items.len(), expected_len, "{body}");
        seen.extend(items.iter().map(|item| item["id"].as_str().unwrap().to_owned()));
    }
    assert_eq!(seen, expected_ids);
}

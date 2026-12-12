//! Integration tests for `GET /api/people`/`GET /api/people/{id}` —
//! the `rbac::Guard<PeopleRead>`-guarded read API over `person`/`account`/
//! `directory_group` (`migrations/0001_init.sql`), populated the
//! same way `tests/internal_sync.rs` populates it: `POST
//! /internal/sync/people`.
//!
//! Session fabrication follows `tests/sources_crud.rs`'s own technique.

use std::collections::HashSet;

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{Acquire as _, PgPool};

mod common;

/// No seeded role (`urm-admin`/`urm-operator`/`urm-readonly` — `migrations/
/// 0002_rbac_domain.sql`) lacks `people.read`, unlike `sources.manage`/
/// `secrets.manage`, which `auditor` already lacks for other tests to reuse.
/// `rbac::Guard<P>` only checks whether *some* role grants `P::NAME`, so an
/// unseeded role name genuinely lacking every permission is the correct
/// fixture for "a session without this permission" here.
const NO_PERMISSIONS_ROLE: &str = "test-role-with-no-permissions";

/// Same fixture value as `tests/internal_sync.rs`'s own `TOKEN` — any
/// non-empty string works, `common::internal_router` binds it as the
/// `/internal/*` bearer for this router instance only.
const TOKEN: &str = "test-internal-worker-token-not-a-real-secret";

async fn sync(router: &Router, token: &str, body: Value) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(router, "POST", "/internal/sync/people", Some(token), body)
        .await
}

async fn sync_mailboxes(router: &Router, token: &str, body: Value) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(
        router,
        "POST",
        "/internal/sync/mailboxes",
        Some(token),
        body,
    )
    .await
}

/// One account entry in the shape `internal.rs`'s `DirectoryObjectInput`
/// requires: a canonical lowercase UUID `external_id`, a non-empty
/// `locator_dn`, the source's own `attributes`, and the `manager_external_id`
/// key — its custom deserializer rejects a batch that omits it.
fn account(external_id: &str, attributes: Value) -> Value {
    json!({
        "external_id": external_id,
        "locator_dn": format!("cn={external_id},dc=example"),
        "attributes": attributes,
        "manager_external_id": null,
    })
}

/// The group half of the same contract (`DirectoryGroupInput`): it carries no
/// manager field.
fn group(external_id: &str, attributes: Value) -> Value {
    json!({
        "external_id": external_id,
        "locator_dn": format!("cn={external_id},dc=example"),
        "attributes": attributes,
    })
}

#[tokio::test]
async fn list_without_people_read_is_forbidden() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;

    let (status, _body) = common::request(&router, "GET", "/api/people", Some(&cookie), None).await;

    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn get_without_people_read_is_forbidden() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;

    let (status, _body) = common::request(
        &router,
        "GET",
        "/api/people/00000000-0000-0000-0000-000000000000",
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// No session at all (`rbac::Guard`'s `GuardError::Unauthenticated`) is a
/// distinct failure from "authenticated but lacking `people.read`" above —
/// `tests/secrets_crud.rs`/`tests/settings_group_role_mappings.rs` each carry
/// this same case for their own routes.
#[tokio::test]
async fn list_without_a_session_is_unauthorized() {
    let (router, _pool) = common::router_and_pool().await;

    let (status, _body) = common::request(&router, "GET", "/api/people", None, None).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn get_without_a_session_is_unauthorized() {
    let (router, _pool) = common::router_and_pool().await;

    let (status, _body) = common::request(
        &router,
        "GET",
        "/api/people/00000000-0000-0000-0000-000000000000",
        None,
        None,
    )
    .await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// Syncs `count` single-account people into a fresh source with no
/// `person_match_key` (each account becomes its own `person`), each
/// `external_id`/display name unique to this test run — returns the
/// `source_id` and the external ids in sync order.
async fn seed_people(
    pool: &PgPool,
    internal: &Router,
    token: &str,
    count: usize,
) -> (sqlx::types::Uuid, Vec<String>) {
    let suffix = common::unique_suffix();
    let source_id =
        common::insert_source_with_config(pool, &format!("test.people_page.{suffix}"), json!({}))
            .await;
    let external_ids: Vec<String> = (0..count).map(|_| uuid::Uuid::new_v4().to_string()).collect();
    let accounts: Vec<Value> =
        external_ids.iter().map(|external_id| account(external_id, json!({}))).collect();

    let (status, body) = sync(
        internal,
        token,
        json!({ "source_id": source_id.to_string(), "accounts": accounts, "groups": [], "memberships": [] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    (source_id, external_ids)
}

#[tokio::test]
async fn list_paginates_and_filters_by_source_and_query() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (source_id, external_ids) = seed_people(&pool, &internal, TOKEN, 3).await;

    let (status, first_page) = common::request(
        &router,
        "GET",
        &format!("/api/people?source_id={source_id}&limit=2&offset=0"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first_page}");
    assert_eq!(first_page["total"], 3, "{first_page}");
    assert_eq!(first_page["limit"], 2, "{first_page}");
    assert_eq!(first_page["items"].as_array().expect("items is an array").len(), 2, "{first_page}");

    let (status, second_page) = common::request(
        &router,
        "GET",
        &format!("/api/people?source_id={source_id}&limit=2&offset=2"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second_page}");
    assert_eq!(second_page["total"], 3, "{second_page}");
    assert_eq!(
        second_page["items"].as_array().expect("items is an array").len(),
        1,
        "the third person lands on the second page, not truncated: {second_page}"
    );

    let seen_names: HashSet<&str> = first_page["items"]
        .as_array()
        .expect("items is an array")
        .iter()
        .chain(second_page["items"].as_array().expect("items is an array"))
        .map(|item| item["display_name"].as_str().expect("display_name is a string"))
        .collect();
    let expected_names: HashSet<&str> = external_ids.iter().map(String::as_str).collect();
    assert_eq!(
        seen_names, expected_names,
        "walking every page must show each seeded person exactly once, not a page-2 duplicate \
         of a page-1 row: page1={first_page} page2={second_page}"
    );

    let (status, filtered) = common::request(
        &router,
        "GET",
        &format!("/api/people?source_id={source_id}&q={}", external_ids[1]),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{filtered}");
    assert_eq!(filtered["total"], 1, "{filtered}");
    assert_eq!(
        filtered["items"][0]["display_name"], external_ids[1],
        "the query filter must match by display_name substring: {filtered}"
    );
}

#[tokio::test]
async fn list_clamps_limit_to_the_maximum_page_size() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;

    let (status, body) =
        common::request(&router, "GET", "/api/people?limit=999999", Some(&cookie), None).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["limit"], 100, "a caller must never be able to request a full dump: {body}");
}

/// `q` is user input that reaches an `ILIKE` pattern, so `%` and `_`
/// must match literally — otherwise a search for `100%` returns everything
/// that contains "100" followed by anything.
#[tokio::test]
async fn list_search_matches_like_wildcards_literally() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let suffix = common::unique_suffix();
    let source_id = common::insert_source_with_config(
        &pool,
        &format!("test.wildcard_search.{suffix}"),
        json!({}),
    )
    .await;
    let literal = format!("test-pct-{suffix}-100%");
    let plain = format!("test-pct-{suffix}-100x");
    // The pattern under test rides in the display name; the external ids are
    // canonical UUIDs like every other account of the sync contract.
    let literal_id = uuid::Uuid::new_v4().to_string();
    let plain_id = uuid::Uuid::new_v4().to_string();
    let (status, body) = sync(
        &internal,
        TOKEN,
        json!({
            "source_id": source_id.to_string(),
            "accounts": [
                account(&literal_id, json!({ "display_name": literal })),
                account(&plain_id, json!({ "display_name": plain })),
            ],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // `100%` (URL-encoded `100%25`) must match only the literal `…100%`, not
    // the row whose name is "100" followed by an ordinary letter.
    let (status, body) = common::request(
        &router,
        "GET",
        &format!("/api/people?source_id={source_id}&q=100%25"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "a wildcard must not leak into the pattern: {body}");
    assert_eq!(
        body["items"][0]["display_name"], literal,
        "a search for `100%` must match only the literal string: {body}"
    );
}

/// `q` is bounded to 2..=100 characters (after trimming) and `offset`
/// to 0..=10000 — the "никаких полных выгрузок" side of pagination applied to
/// the parameters that could otherwise walk or scan the whole table. Out-of-
/// range values are rejected with 400 (the same honesty `offset`'s utoipa
/// annotation documents), not silently clamped.
#[tokio::test]
async fn list_rejects_unbounded_search_and_offset_parameters() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;

    let long_q = "x".repeat(101);
    let (status, body) =
        common::request(&router, "GET", &format!("/api/people?q={long_q}"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) =
        common::request(&router, "GET", "/api/people?q=a", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) =
        common::request(&router, "GET", "/api/people?offset=10001", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // The cap itself is still a valid page — only what is past it is not.
    let (status, body) =
        common::request(&router, "GET", "/api/people?offset=10000", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// Builds one `/api/people` listing path: `filters` is a single JSON document,
/// so `{`, `"` and `,` have to be percent-encoded before they can ride in a
/// request URI.
fn people_path(filters: &Value, extra: &[(&str, &str)]) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("filters", &filters.to_string());
    for (key, value) in extra {
        query.append_pair(key, value);
    }
    format!("/api/people?{}", query.finish())
}

/// Seeds one source with four people covering every column the table shows:
/// distinct login/mail values, one account disabled in its source and one person
/// retired here. Returns the source id, its name and the four display names.
///
/// The account payload is the canonical `/internal/sync/people` contract
/// (`internal.rs`'s `DirectoryObjectInput`): a canonical lowercase UUID
/// `external_id`, a non-empty `locator_dn` and the `manager_external_id` key.
async fn seed_filter_people(
    pool: &PgPool,
    internal: &Router,
    suffix: &str,
) -> (sqlx::types::Uuid, String, Vec<String>) {
    let source_name = format!("test.people_columns.{suffix}");
    let source_id =
        common::insert_source_with_config(pool, &source_name, json!({"allow_writes": true})).await;
    let labels = ["alpha", "beta", "gamma", "delta"];
    let mut display_names = Vec::with_capacity(labels.len());
    let mut accounts = Vec::with_capacity(labels.len());
    for label in labels {
        let external_id = uuid::Uuid::new_v4().to_string();
        let login = format!("{label}-{suffix}");
        let display_name = format!("test-columns-{label}-{suffix}");
        let mut attributes = json!({
            "display_name": display_name,
            "login": login,
            "mail": format!("{login}@example.org"),
        });
        if label == "beta" {
            attributes["disabled"] = json!(true);
        }
        accounts.push(account(&external_id, attributes));
        display_names.push(display_name);
    }
    let (status, body) = sync(
        internal,
        TOKEN,
        json!({
            "source_id": source_id.to_string(),
            "accounts": accounts,
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // `gamma` is the retired fixture: retirement is a `person` fact no sync
    // batch sets.
    sqlx::query(
        "update person set retired_at = now() where display_name = $1 and primary_source_id = $2",
    )
    .bind(&display_names[2])
    .bind(source_id)
    .execute(pool)
    .await
    .expect("the retired fixture is stamped");
    (source_id, source_name, display_names)
}

/// The column filters select exactly the values the cells render — the person's
/// display name, the projected login/mail of its own source's account, the
/// source name, and the status pill — each `ANDed` with the global parameters
/// rather than replacing them.
#[tokio::test]
async fn list_column_filters_match_the_projected_cells() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let suffix = common::unique_suffix();
    let (source_id, source_name, display_names) =
        seed_filter_people(&pool, &internal, &suffix).await;
    let source = source_id.to_string();

    for filters in [
        json!({"name": {"text": display_names[0]}}),
        json!({"login": {"text": format!("alpha-{suffix}")}}),
        json!({"email": {"text": format!("alpha-{suffix}@example.org")}}),
    ] {
        let (status, body) = common::request(
            &router,
            "GET",
            &people_path(&filters, &[("source_id", source.as_str())]),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{filters}: {body}");
        assert_eq!(body["total"], 1, "{filters}: {body}");
        assert_eq!(
            body["items"][0]["display_name"], display_names[0],
            "{filters} must select the alpha person: {body}"
        );
    }

    // The status pill's own vocabulary: beta is disabled in its source, gamma is
    // retired here, the other two are active.
    for (value, expected) in [("active", 2), ("disabled", 1), ("retired", 1)] {
        let filters = json!({"status": {"values": [value]}});
        let (status, body) = common::request(
            &router,
            "GET",
            &people_path(&filters, &[("source_id", source.as_str())]),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}: {body}");
        assert_eq!(body["total"], expected, "{value}: {body}");
    }

    // The source column is the name the cell shows; the global `source_id`
    // narrows it to this test's source and is ANDed with it.
    let filters = json!({"source": {"text": source_name}});
    let (status, body) = common::request(
        &router,
        "GET",
        &people_path(&filters, &[("source_id", source.as_str())]),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 4, "the source name matches every person of it: {body}");
}

/// The column filters narrow the whole query, not just the page: `total` counts
/// the filtered people and `offset` walks them, so the SPA never renders a
/// denominator it cannot reach.
#[tokio::test]
async fn list_column_filters_narrow_total_and_the_page() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let suffix = common::unique_suffix();
    let (_, source_name, _) = seed_filter_people(&pool, &internal, &suffix).await;
    let filters = json!({"source": {"text": source_name}});

    let mut seen = Vec::new();
    for offset in ["0", "2", "4"] {
        let (status, body) = common::request(
            &router,
            "GET",
            &people_path(&filters, &[("limit", "2"), ("offset", offset)]),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["total"], 4, "total counts the filtered people: {body}");
        for item in body["items"].as_array().expect("items is an array") {
            seen.push(item["id"].as_str().expect("id is a string").to_owned());
        }
    }
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), 4, "both pages together walk each filtered person exactly once");
}

/// A person with two accounts displays its own source's account values, and the
/// column filter matches that projection — never a secondary account, even when
/// the secondary account's `external_id` sorts first.
#[tokio::test]
async fn list_column_filters_match_the_projected_account_not_a_secondary_one() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let suffix = common::unique_suffix();
    let employee = format!("employee-{suffix}");
    let primary_source = common::insert_source_with_config(
        &pool,
        &format!("test.projected_primary.{suffix}"),
        json!({"allow_writes": true, "person_match_key": "employee_id"}),
    )
    .await;
    let secondary_source = common::insert_source_with_config(
        &pool,
        &format!("test.projected_secondary.{suffix}"),
        json!({"allow_writes": true, "person_match_key": "employee_id"}),
    )
    .await;
    let primary_login = format!("primary-{suffix}");
    let secondary_login = format!("secondary-{suffix}");
    // Canonical directory identities, with the secondary account's id sorting
    // first: an any-account projection would display (and match) its values.
    // The pair stays fixed rather than `new_v4()` because the sort order itself
    // is what this fixture pins.
    for (source_id, external_id, login) in [
        (primary_source, "ffffffff-ffff-4fff-8fff-ffffffffffff", primary_login.as_str()),
        (secondary_source, "00000000-0000-4000-8000-000000000001", secondary_login.as_str()),
    ] {
        let (status, body) = sync(
            &internal,
            TOKEN,
            json!({
                "source_id": source_id.to_string(),
                "accounts": [account(
                    external_id,
                    json!({
                        "display_name": format!("test-projected-{external_id}"),
                        "employee_id": employee,
                        "login": login,
                        "mail": format!("{login}@example.org"),
                    }),
                )],
                "groups": [],
                "memberships": [],
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let source = primary_source.to_string();

    let filters = json!({"email": {"text": primary_login}});
    let (status, body) = common::request(
        &router,
        "GET",
        &people_path(&filters, &[("source_id", source.as_str())]),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "the primary account's mail is the projected one: {body}");
    assert_eq!(body["items"][0]["email"], format!("{primary_login}@example.org"), "{body}");
    assert_eq!(body["items"][0]["login"], primary_login, "{body}");

    for filters in
        [json!({"email": {"text": secondary_login}}), json!({"login": {"text": secondary_login}})]
    {
        let (status, body) = common::request(
            &router,
            "GET",
            &people_path(&filters, &[("source_id", source.as_str())]),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{filters}: {body}");
        assert_eq!(
            body["total"], 0,
            "a secondary account's value must not match the displayed cell: {filters}: {body}"
        );
    }
}

/// Unknown columns, the wrong operator for a column's kind, an unknown enum
/// selection and an oversized text are 400s raised before SQL, and the route
/// keeps its `people.read` gate: the guard answers before the parameter is
/// parsed.
#[tokio::test]
async fn list_column_filters_reject_unsupported_shapes_and_keep_the_gate() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;

    for filters in [
        json!({"display_name": {"text": "x"}}),
        json!({"name": {"values": ["x"]}}),
        json!({"status": {"values": ["unknown"]}}),
        json!({"name": {"text": "x".repeat(201)}}),
        json!({"name": {"from": "2026-01-01"}}),
        json!([]),
    ] {
        let (status, body) =
            common::request(&router, "GET", &people_path(&filters, &[]), Some(&cookie), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{filters}: {body}");
    }

    // A text value is bound, not concatenated: LIKE metacharacters and quotes
    // stay literal, so an injection-shaped value is an empty result, not a
    // statement Postgres runs.
    let filters = json!({"name": {"text": "100%' or true --"}});
    let (status, body) =
        common::request(&router, "GET", &people_path(&filters, &[]), Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 0, "the pattern stays literal: {body}");

    let path = people_path(&json!({"status": {"values": ["active"]}}), &[]);
    let (status, _body) = common::request(&router, "GET", &path, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let denied = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;
    let (status, _body) = common::request(&router, "GET", &path, Some(&denied), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// The count/list consistency defect, pinned at the SQL level because the race
/// window between the two statements is not observable from outside the
/// handler: `total` and the page disagree exactly when a sync commits between
/// them, and the fix is to run both on one REPEATABLE READ snapshot. This
/// test drives the handler's query pair both ways — first the old shape (two
/// autocommit statements, which is what `list_people` used to run and what
/// the audit measured), then the fixed shape (one REPEATABLE READ transaction,
/// what it runs now) — with a real sync committing between the two statements
/// each time.
#[tokio::test]
async fn count_and_list_share_one_repeatable_read_snapshot() {
    let (_router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (source_id, seed_ids) = seed_people(&pool, &internal, TOKEN, 2).await;

    // Mirrors of the count/page statements `people.rs` builds (they are
    // private to the module): count the live people of `source_id`, then page
    // them. Kept here as literals so the test reads exactly what the handler
    // sends to Postgres.
    let count = "select count(distinct person.id) from person \
         join account on account.person_id = person.id and account.absent_since is null \
         where ($1::uuid is null or account.source_id = $1) \
           and ($2::text is null or person.display_name ilike $2 escape '\\')";
    let list = "select distinct person.id, person.display_name from person \
         join account on account.person_id = person.id and account.absent_since is null \
         where ($1::uuid is null or account.source_id = $1) \
           and ($2::text is null or person.display_name ilike $2 escape '\\') \
         order by person.display_name, person.id \
         limit $3 offset $4";
    let no_filter: Option<String> = None;

    // The syncs between the two statements must name every account the
    // source already has, or `mark_absent_accounts` would mark the
    // seeded ones absent and confound the count/page comparison — the batch
    // is a snapshot of the whole source.
    let sync_accounts = |new_id: &str| -> Value {
        let mut ids = seed_ids.clone();
        ids.push(new_id.to_owned());
        json!({
            "source_id": source_id.to_string(),
            "accounts": ids
                .into_iter()
                .map(|id| account(&id, json!({})))
                .collect::<Vec<_>>(),
            "groups": [],
            "memberships": [],
        })
    };

    // Old shape: two autocommit statements with a committed sync between
    // them. The count sees 2 people, the page sees 3 — the disagreement the
    // audit measured. This assertion is the negative control: it pins the
    // defect so the inconsistency stays visible even after the fix.
    let total: i64 = sqlx::query_scalar(count)
        .bind(source_id)
        .bind(&no_filter)
        .fetch_one(&pool)
        .await
        .expect("the count query succeeds");
    let new_1 = uuid::Uuid::new_v4().to_string();
    let (status, body) = sync(&internal, TOKEN, sync_accounts(&new_1)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rows = sqlx::query(list)
        .bind(source_id)
        .bind(&no_filter)
        .bind(100i64)
        .bind(0i64)
        .fetch_all(&pool)
        .await
        .expect("the list query succeeds");
    assert_ne!(
        total,
        i64::try_from(rows.len()).expect("rows never exceed i64"),
        "two autocommit statements with a sync committed between them must \
         disagree — this is the defect the transaction fixes"
    );

    // Fixed shape: one REPEATABLE READ transaction, exactly what `list_people`
    // now opens. The snapshot is pinned at the first statement (the count),
    // so the sync committed after it is invisible to the page: 3 == 3.
    let mut conn = pool.acquire().await.expect("a connection is acquired");
    let mut tx = conn.begin().await.expect("a transaction begins");
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *tx)
        .await
        .expect("the isolation level is set");
    let total: i64 = sqlx::query_scalar(count)
        .bind(source_id)
        .bind(&no_filter)
        .fetch_one(&mut *tx)
        .await
        .expect("the count query succeeds");
    let new_2 = uuid::Uuid::new_v4().to_string();
    let (status, body) = sync(&internal, TOKEN, sync_accounts(&new_2)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rows = sqlx::query(list)
        .bind(source_id)
        .bind(&no_filter)
        .bind(100i64)
        .bind(0i64)
        .fetch_all(&mut *tx)
        .await
        .expect("the list query succeeds");
    tx.commit().await.expect("the transaction commits");
    assert_eq!(
        total,
        i64::try_from(rows.len()).expect("rows never exceed i64"),
        "one REPEATABLE READ snapshot must keep total and the page consistent \
         no matter what commits between the count and the list"
    );
}

/// Syncs one account into `source_id`, resolves its `(person_id, account_id)`,
/// then `GET`s the person detail — the setup shared by both "assert the full
/// detail body" tests below.
async fn sync_one_account_and_fetch_detail(
    router: &Router,
    pool: &PgPool,
    internal: &Router,
    cookie: &str,
    source_id: sqlx::types::Uuid,
    external_id: &str,
) -> (Value, sqlx::types::Uuid, sqlx::types::Uuid) {
    let (status, body) = sync(
        internal,
        TOKEN,
        json!({
            "source_id": source_id.to_string(),
            "accounts": [account(external_id, json!({}))],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (person_id, account_id): (sqlx::types::Uuid, sqlx::types::Uuid) = sqlx::query_as(
        "select person_id, id from account where source_id = $1 and external_id = $2",
    )
    .bind(source_id)
    .bind(external_id)
    .fetch_one(pool)
    .await
    .expect("the account row exists");

    let (status, person) =
        common::request(router, "GET", &format!("/api/people/{person_id}"), Some(cookie), None)
            .await;
    assert_eq!(status, StatusCode::OK, "{person}");

    (person, person_id, account_id)
}

/// The source/account identity a person-detail response must echo back,
/// grouped so [`assert_person_detail_body`] stays below clippy's argument
/// threshold and each test names its source once.
struct PersonDetailCase<'a> {
    person_id: sqlx::types::Uuid,
    account_id: sqlx::types::Uuid,
    source_id: sqlx::types::Uuid,
    source_name: &'a str,
    external_id: &'a str,
    capabilities: &'a Value,
}

/// Asserting the full body — not just `person["accounts"][0]["capabilities"]`
/// — matters here: `serde_json`'s `Index` returns `Value::Null` for a missing
/// key exactly as it does for a present-and-null one, so a narrower
/// assertion could not tell "capabilities passed through" from "capabilities
/// silently dropped or shaped".
fn assert_person_detail_body(person: &Value, case: &PersonDetailCase<'_>) {
    let created_at = person["created_at"].as_str().expect("created_at is a string").to_owned();
    assert_eq!(
        person,
        &json!({
            "id": case.person_id.to_string(),
            "display_name": case.external_id,
            "primary_source_id": case.source_id.to_string(),
            "primary_source_name": case.source_name,
            "created_at": created_at,
            "mailboxes": [],
            "retirement": Value::Null,
            "accounts": [{
                "id": case.account_id.to_string(),
                "source_id": case.source_id.to_string(),
                "source_name": case.source_name,
                "external_id": case.external_id,
                "locator_dn": format!("cn={},dc=example", case.external_id),
                "attributes": {},
                "capabilities": case.capabilities,
                "management_available": false,
                "management_unavailable_reason": "the source does not allow writes",
                "observed_at": created_at,
                "groups": [],
                "absent_since": Value::Null,
            }],
        }),
        "the full response body must match exactly, capabilities/absent_since keys included: {person}"
    );
}

#[tokio::test]
async fn get_person_reports_source_capabilities_exactly_as_stored() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);

    let source_name = format!("test.capabilities_set.{}", common::unique_suffix());
    let source_id = common::insert_source_with_config(&pool, &source_name, json!({})).await;
    let capabilities = json!({ "reset_password": true, "disable": true, "mailbox": false });
    common::set_source_capabilities(&pool, source_id, capabilities.clone()).await;
    let external_id = uuid::Uuid::new_v4().to_string();

    let (person, person_id, account_id) = sync_one_account_and_fetch_detail(
        &router,
        &pool,
        &internal,
        &cookie,
        source_id,
        &external_id,
    )
    .await;

    assert_person_detail_body(
        &person,
        &PersonDetailCase {
            person_id,
            account_id,
            source_id,
            source_name: &source_name,
            external_id: &external_id,
            capabilities: &capabilities,
        },
    );
}

/// `insert_source_with_config` never touches `capabilities` — it stays the
/// column's own default, `null` (`migrations/0001_init.sql`).
/// A source that never reported capabilities must render the key as null,
/// not an invented shape or a dropped key.
#[tokio::test]
async fn get_person_reports_null_capabilities_when_the_source_never_set_any() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);

    let source_name = format!("test.capabilities_unset.{}", common::unique_suffix());
    let source_id = common::insert_source_with_config(&pool, &source_name, json!({})).await;
    let external_id = uuid::Uuid::new_v4().to_string();

    let (person, person_id, account_id) = sync_one_account_and_fetch_detail(
        &router,
        &pool,
        &internal,
        &cookie,
        source_id,
        &external_id,
    )
    .await;

    assert_person_detail_body(
        &person,
        &PersonDetailCase {
            person_id,
            account_id,
            source_id,
            source_name: &source_name,
            external_id: &external_id,
            capabilities: &Value::Null,
        },
    );
}

#[tokio::test]
async fn get_person_includes_group_memberships() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let source_id = common::insert_source_with_config(
        &pool,
        &format!("test.person_groups.{}", common::unique_suffix()),
        json!({}),
    )
    .await;
    let external_id = uuid::Uuid::new_v4().to_string();
    let group_id = uuid::Uuid::new_v4().to_string();

    let (status, body) = sync(
        &internal,
        TOKEN,
        json!({
            "source_id": source_id.to_string(),
            "accounts": [account(&external_id, json!({}))],
            "groups": [group(&group_id, json!({}))],
            "memberships": [{ "account_external_id": external_id, "group_external_id": group_id }],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let person_id: sqlx::types::Uuid = sqlx::query_scalar(
        "select person_id from account where source_id = $1 and external_id = $2",
    )
    .bind(source_id)
    .bind(&external_id)
    .fetch_one(&pool)
    .await
    .expect("the account has a person_id");

    let (status, person) =
        common::request(&router, "GET", &format!("/api/people/{person_id}"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::OK, "{person}");
    assert_eq!(person["accounts"][0]["groups"][0]["external_id"], group_id, "{person}");
}

/// The person card used to run one group query per account (N+1).
/// The fix batch-loads memberships for every account of the person in one
/// query; this test pins the correctness of that batching — two accounts with
/// different groups must each come back with exactly their own group, and no
/// cross-account leakage — on a card that would have taken three round-trips
/// before the fix.
#[tokio::test]
async fn get_person_batch_loads_every_accounts_groups() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let suffix = common::unique_suffix();
    let source_id = common::insert_source_with_config(
        &pool,
        &format!("test.batch_groups.first.{suffix}"),
        json!({ "person_match_key": "mail" }),
    )
    .await;
    let second_source_id = common::insert_source_with_config(
        &pool,
        &format!("test.batch_groups.second.{suffix}"),
        json!({ "person_match_key": "mail" }),
    )
    .await;
    let shared = format!("batch-groups-{suffix}@example.org");
    let acct_1 = uuid::Uuid::new_v4().to_string();
    let acct_2 = uuid::Uuid::new_v4().to_string();
    let group_a = uuid::Uuid::new_v4().to_string();
    let group_b = uuid::Uuid::new_v4().to_string();

    let (status, body) = sync(
        &internal,
        TOKEN,
        json!({
            "source_id": source_id.to_string(),
            "accounts": [account(&acct_1, json!({ "mail": shared }))],
            "groups": [group(&group_a, json!({}))],
            "memberships": [
                { "account_external_id": acct_1, "group_external_id": group_a },
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = sync(
        &internal,
        TOKEN,
        json!({
            "source_id": second_source_id.to_string(),
            "accounts": [account(&acct_2, json!({ "mail": shared }))],
            "groups": [group(&group_b, json!({}))],
            "memberships": [
                { "account_external_id": acct_2, "group_external_id": group_b },
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let person_id: sqlx::types::Uuid = sqlx::query_scalar(
        "select person_id from account where source_id = $1 and external_id = $2",
    )
    .bind(source_id)
    .bind(&acct_1)
    .fetch_one(&pool)
    .await
    .expect("account 1 has a person_id");

    let (status, person) =
        common::request(&router, "GET", &format!("/api/people/{person_id}"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::OK, "{person}");
    let accounts = person["accounts"].as_array().expect("accounts is an array");
    assert_eq!(accounts.len(), 2, "{person}");
    for account in accounts {
        let external_id = account["external_id"].as_str().expect("external_id is a string");
        let groups = account["groups"].as_array().expect("groups is an array");
        let expected = if external_id == acct_1 {
            group_a.as_str()
        } else if external_id == acct_2 {
            group_b.as_str()
        } else {
            panic!("unexpected account {external_id}")
        };
        assert_eq!(groups.len(), 1, "{person}");
        assert_eq!(groups[0]["external_id"], expected, "{person}");
    }
}

/// `GET /api/people` is a live directory, not a permanent record —
/// a person whose only account is absent must not still appear as if it
/// were a live member of `source_id`.
#[tokio::test]
async fn a_person_whose_only_account_is_absent_disappears_from_the_list() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let source_id = common::insert_source_with_config(
        &pool,
        &format!("test.list_hides_absent.{}", common::unique_suffix()),
        json!({}),
    )
    .await;
    let external_id = uuid::Uuid::new_v4().to_string();

    let (status, body) = sync(
        &internal,
        TOKEN,
        json!({
            "source_id": source_id.to_string(),
            "accounts": [account(&external_id, json!({}))],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, listed) = common::request(
        &router,
        "GET",
        &format!("/api/people?source_id={source_id}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["total"], 1, "the person is listed while its account is live: {listed}");

    // A later batch for the same source no longer names the account.
    let (status, body) = sync(
        &internal,
        TOKEN,
        json!({ "source_id": source_id.to_string(), "accounts": [], "groups": [], "memberships": [] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, listed_after) = common::request(
        &router,
        "GET",
        &format!("/api/people?source_id={source_id}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed_after}");
    assert_eq!(
        listed_after["total"], 0,
        "a person whose only account is absent must not be listed: {listed_after}"
    );
}

/// The other half: a person with one absent and one still-live account must
/// keep appearing in the list, and `GET /api/people/{id}` must tell the two
/// accounts apart rather than rendering both as equally live.
#[tokio::test]
async fn a_person_with_one_absent_and_one_live_account_still_appears_and_the_card_distinguishes_them()
 {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let suffix = common::unique_suffix();
    let shared_value = format!("test-shared-{suffix}@example.org");

    let live_source = common::insert_source_with_config(
        &pool,
        &format!("test.mixed_live.{suffix}"),
        json!({ "person_match_key": "mail" }),
    )
    .await;
    let gone_source = common::insert_source_with_config(
        &pool,
        &format!("test.mixed_gone.{suffix}"),
        json!({ "person_match_key": "mail" }),
    )
    .await;
    let gone_external_id = uuid::Uuid::new_v4().to_string();
    let live_external_id = uuid::Uuid::new_v4().to_string();

    // Both accounts link into one person via the shared `mail` value.
    let (status, body) = sync(
        &internal,
        TOKEN,
        json!({
            "source_id": live_source.to_string(),
            "accounts": [account(&live_external_id, json!({ "mail": shared_value }))],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = sync(
        &internal,
        TOKEN,
        json!({
            "source_id": gone_source.to_string(),
            "accounts": [account(&gone_external_id, json!({ "mail": shared_value }))],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let person_id: sqlx::types::Uuid = sqlx::query_scalar(
        "select person_id from account where source_id = $1 and external_id = $2",
    )
    .bind(live_source)
    .bind(&live_external_id)
    .fetch_one(&pool)
    .await
    .expect("the live account has a person_id");

    // `gone_source`'s next batch no longer names its account.
    let (status, body) = sync(
        &internal,
        TOKEN,
        json!({ "source_id": gone_source.to_string(), "accounts": [], "groups": [], "memberships": [] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, listed) = common::request(
        &router,
        "GET",
        // Поиск по имени сужает выборку до этой записи: список пагинирован,
        // а параллельные тесты наполняют общую базу, поэтому без фильтра
        // целевой человек может оказаться за пределами первой страницы.
        &format!("/api/people?q={live_external_id}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let listed_ids: Vec<&str> = listed["items"]
        .as_array()
        .expect("items is an array")
        .iter()
        .map(|item| item["id"].as_str().expect("id is a string"))
        .collect();
    assert!(
        listed_ids.contains(&person_id.to_string().as_str()),
        "a person with at least one live account must still be listed: {listed}"
    );

    let (status, person) =
        common::request(&router, "GET", &format!("/api/people/{person_id}"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::OK, "{person}");
    let accounts = person["accounts"].as_array().expect("accounts is an array");
    assert_eq!(
        accounts.len(),
        2,
        "the card must list both accounts, absent one included: {person}"
    );
    let live_account = accounts
        .iter()
        .find(|account| account["external_id"] == live_external_id.as_str())
        .expect("the live account is present");
    let gone_account = accounts
        .iter()
        .find(|account| account["external_id"] == gone_external_id.as_str())
        .expect("the absent account is present");
    assert_eq!(live_account["absent_since"], Value::Null, "{person}");
    assert!(
        gone_account["absent_since"].is_string(),
        "the absent account's card entry must say so, not render as if still live: {person}"
    );
}

/// The person card's mailbox list is the link rule from docs/en/architecture.md
/// applied literally: `lower(mailbox.address) =
/// lower(account.attributes->>'mail')` for the person's non-absent accounts.
/// A mailbox at any other address must not appear.
#[tokio::test]
async fn get_person_reports_matching_mailboxes_only() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let suffix = common::unique_suffix();
    let source_id = common::insert_source_with_config(
        &pool,
        &format!("test.person_mailboxes.{suffix}"),
        json!({ "person_match_key": "mail" }),
    )
    .await;
    let external_id = uuid::Uuid::new_v4().to_string();
    let address = format!("person-{suffix}@example.org");
    let other_address = format!("other-{suffix}@example.org");

    // The account's `mail` carries different case on purpose: the link must be
    // case-insensitive.
    let (status, body) = sync(
        &internal,
        TOKEN,
        json!({
            "source_id": source_id.to_string(),
            "accounts": [account(&external_id, json!({ "mail": address.to_uppercase() }))],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = sync_mailboxes(
        &internal,
        TOKEN,
        json!({
            "source_id": source_id.to_string(),
            "mailboxes": [
                {
                    "external_id": "match",
                    "address": address,
                    "enabled": true,
                    "quota_bytes": 500,
                    "used_bytes": 5,
                },
                {
                    "external_id": "other",
                    "address": other_address,
                    "enabled": true,
                    "quota_bytes": null,
                    "used_bytes": null,
                },
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let person_id: sqlx::types::Uuid = sqlx::query_scalar(
        "select person_id from account where source_id = $1 and external_id = $2",
    )
    .bind(source_id)
    .bind(&external_id)
    .fetch_one(&pool)
    .await
    .expect("the account has a person_id");

    let (status, person) =
        common::request(&router, "GET", &format!("/api/people/{person_id}"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::OK, "{person}");
    let mailboxes = person["mailboxes"].as_array().expect("mailboxes is an array");
    assert_eq!(
        mailboxes.len(),
        1,
        "only the address matching the account's `mail` may appear: {person}"
    );
    assert_eq!(mailboxes[0]["address"], address, "{person}");
    assert_eq!(mailboxes[0]["enabled"], true, "{person}");
    assert_eq!(mailboxes[0]["quota_bytes"], 500, "{person}");
    assert_eq!(mailboxes[0]["used_bytes"], 5, "{person}");
    assert!(
        !mailboxes.iter().any(|mailbox| mailbox["address"] == other_address),
        "a mailbox at another address must not appear: {person}"
    );
}

/// A person with mailboxes across multiple domains must see all of them:
/// matching by exact address, by local-part of account `mail`, and by `login`.
/// A mailbox belonging to another user must not appear.
#[tokio::test]
async fn get_person_reports_mailboxes_across_multiple_domains() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let suffix = common::unique_suffix();
    let source_id = common::insert_source_with_config(
        &pool,
        &format!("test.person_multidomain.{suffix}"),
        json!({ "person_match_key": "mail" }),
    )
    .await;
    let external_id = uuid::Uuid::new_v4().to_string();
    let primary_address = format!("user-{suffix}@example.com");
    let secondary_address = format!("user-{suffix}@example.org");
    let login = format!("loginuser-{suffix}");
    let login_domain_address = format!("{login}@example.net");
    let stranger_address = format!("stranger-{suffix}@example.org");

    let (status, body) = sync(
        &internal,
        TOKEN,
        json!({
            "source_id": source_id.to_string(),
            "accounts": [account(
                &external_id,
                json!({
                    "mail": primary_address.clone(),
                    "login": login.clone(),
                }),
            )],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = sync_mailboxes(
        &internal,
        TOKEN,
        json!({
            "source_id": source_id.to_string(),
            "mailboxes": [
                { "external_id": "primary", "address": primary_address, "enabled": true, "quota_bytes": 1000, "used_bytes": 100 },
                { "external_id": "secondary", "address": secondary_address, "enabled": true, "quota_bytes": 2000, "used_bytes": 200 },
                { "external_id": "by_login", "address": login_domain_address, "enabled": false, "quota_bytes": null, "used_bytes": null },
                { "external_id": "stranger", "address": stranger_address, "enabled": true, "quota_bytes": null, "used_bytes": null },
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let person_id: sqlx::types::Uuid = sqlx::query_scalar(
        "select person_id from account where source_id = $1 and external_id = $2",
    )
    .bind(source_id)
    .bind(&external_id)
    .fetch_one(&pool)
    .await
    .expect("the account has a person_id");

    let (status, person) =
        common::request(&router, "GET", &format!("/api/people/{person_id}"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::OK, "{person}");
    let mailboxes = person["mailboxes"].as_array().expect("mailboxes is an array");

    let addresses: Vec<&str> =
        mailboxes.iter().map(|m| m["address"].as_str().expect("address is string")).collect();

    assert!(
        addresses.contains(&primary_address.as_str()),
        "primary domain mailbox must appear: {person}"
    );
    assert!(
        addresses.contains(&secondary_address.as_str()),
        "second domain mailbox matching local-part must appear: {person}"
    );
    assert!(
        addresses.contains(&login_domain_address.as_str()),
        "mailbox matching account login must appear: {person}"
    );
    assert!(
        !addresses.contains(&stranger_address.as_str()),
        "stranger mailbox in second domain must NOT appear: {person}"
    );
    assert_eq!(mailboxes.len(), 3, "exactly 3 matching mailboxes must appear: {person}");
}

/// `mail.read` is granted to admin/operator only (`migrations/0001_init.sql`),
/// and it gates the person card's mailbox sub-resource too: an auditor — a role
/// that may read the directory (`people.read`) — must get the card, not a
/// `403`, and must not read a mailbox address/state/quota through it.
#[tokio::test]
async fn get_person_hides_mailboxes_from_a_role_without_mail_read() {
    let (router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let suffix = common::unique_suffix();
    let source_id = common::insert_source_with_config(
        &pool,
        &format!("test.person_mailbox_permission.{suffix}"),
        json!({ "person_match_key": "mail" }),
    )
    .await;
    let external_id = uuid::Uuid::new_v4().to_string();
    let address = format!("perm-{suffix}@example.org");

    let (status, body) = sync(
        &internal,
        TOKEN,
        json!({
            "source_id": source_id.to_string(),
            "accounts": [account(&external_id, json!({ "mail": address }))],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = sync_mailboxes(
        &internal,
        TOKEN,
        json!({
            "source_id": source_id.to_string(),
            "mailboxes": [{
                "external_id": "perm",
                "address": address,
                "enabled": true,
                "quota_bytes": 100,
                "used_bytes": 1,
            }],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let person_id: sqlx::types::Uuid = sqlx::query_scalar(
        "select person_id from account where source_id = $1 and external_id = $2",
    )
    .bind(source_id)
    .bind(&external_id)
    .fetch_one(&pool)
    .await
    .expect("the account has a person_id");

    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let (status, person) =
        common::request(&router, "GET", &format!("/api/people/{person_id}"), Some(&auditor), None)
            .await;
    assert_eq!(status, StatusCode::OK, "the directory card itself stays readable: {person}");
    assert_eq!(
        person["mailboxes"].as_array().expect("mailboxes is an array").len(),
        0,
        "a session without mail.read must not read mailbox rows through the person card: {person}"
    );

    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let (status, person) =
        common::request(&router, "GET", &format!("/api/people/{person_id}"), Some(&admin), None)
            .await;
    assert_eq!(status, StatusCode::OK, "{person}");
    let mailboxes = person["mailboxes"].as_array().expect("mailboxes is an array");
    assert_eq!(mailboxes.len(), 1, "admin carries mail.read and must see the mailbox: {person}");
    assert_eq!(mailboxes[0]["address"], address, "{person}");
}

/// The card's mailbox join only considers a person's non-absent accounts: a
/// mailbox that matches only an account its source stopped reporting must drop
/// off the card, exactly as the account itself is marked absent.
#[tokio::test]
async fn get_person_hides_a_mailbox_matched_only_by_an_absent_account() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let suffix = common::unique_suffix();
    let source_id = common::insert_source_with_config(
        &pool,
        &format!("test.person_absent_account_mailbox.live.{suffix}"),
        json!({ "person_match_key": "uid" }),
    )
    .await;
    let gone_source_id = common::insert_source_with_config(
        &pool,
        &format!("test.person_absent_account_mailbox.gone.{suffix}"),
        json!({ "person_match_key": "uid" }),
    )
    .await;
    let shared_uid = format!("absent-mailbox-{suffix}");
    let live_id = uuid::Uuid::new_v4().to_string();
    let gone_id = uuid::Uuid::new_v4().to_string();
    let live_address = format!("live-{suffix}@example.org");
    let gone_address = format!("gone-{suffix}@example.org");

    // Matching values can link accounts across sources, not two independent LDAP
    // identities in the same source.
    let (status, body) = sync(
        &internal,
        TOKEN,
        json!({
            "source_id": source_id.to_string(),
            "accounts": [account(&live_id, json!({ "uid": shared_uid, "mail": live_address }))],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = sync(
        &internal,
        TOKEN,
        json!({
            "source_id": gone_source_id.to_string(),
            "accounts": [account(&gone_id, json!({ "uid": shared_uid, "mail": gone_address }))],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = sync_mailboxes(
        &internal,
        TOKEN,
        json!({
            "source_id": source_id.to_string(),
            "mailboxes": [
                { "external_id": live_id, "address": live_address, "enabled": true, "quota_bytes": null, "used_bytes": null },
                { "external_id": gone_id, "address": gone_address, "enabled": true, "quota_bytes": null, "used_bytes": null },
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let person_id: sqlx::types::Uuid = sqlx::query_scalar(
        "select person_id from account where source_id = $1 and external_id = $2",
    )
    .bind(source_id)
    .bind(&live_id)
    .fetch_one(&pool)
    .await
    .expect("the live account has a person_id");

    // While both accounts are live, both mailboxes are on the card.
    let (status, person) =
        common::request(&router, "GET", &format!("/api/people/{person_id}"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::OK, "{person}");
    assert_eq!(person["accounts"].as_array().expect("accounts is an array").len(), 2);
    assert_eq!(
        person["mailboxes"].as_array().expect("mailboxes is an array").len(),
        2,
        "both accounts are live, so both mailboxes are on the card: {person}"
    );

    // The second source's snapshot no longer names its account.
    let (status, body) = sync(
        &internal,
        TOKEN,
        json!({
            "source_id": gone_source_id.to_string(),
            "accounts": [],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, person) =
        common::request(&router, "GET", &format!("/api/people/{person_id}"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::OK, "{person}");
    let mailboxes = person["mailboxes"].as_array().expect("mailboxes is an array");
    assert_eq!(mailboxes.len(), 1, "only the live account's mailbox may remain: {person}");
    assert_eq!(mailboxes[0]["address"], live_address, "{person}");
    assert!(
        !mailboxes.iter().any(|mailbox| mailbox["address"] == gone_address),
        "a mailbox matching only an absent account must not appear: {person}"
    );
}

/// A mailbox the source stops reporting drops off the card through the
/// mailbox's own `absent_since` (not the account's), and a later push that
/// reports it again restores it.
#[tokio::test]
async fn get_person_drops_and_restores_a_mailbox_absent_from_the_source() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let suffix = common::unique_suffix();
    let source_id = common::insert_source_with_config(
        &pool,
        &format!("test.person_mailbox_absence.{suffix}"),
        json!({ "person_match_key": "mail" }),
    )
    .await;
    let external_id = uuid::Uuid::new_v4().to_string();
    let address = format!("absence-{suffix}@example.org");

    let (status, body) = sync(
        &internal,
        TOKEN,
        json!({
            "source_id": source_id.to_string(),
            "accounts": [account(&external_id, json!({ "mail": address }))],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mailbox_batch = |addresses: &[&str]| -> Value {
        json!({
            "source_id": source_id.to_string(),
            "mailboxes": addresses
                .iter()
                .map(|address| json!({
                    "external_id": address,
                    "address": address,
                    "enabled": true,
                    "quota_bytes": null,
                    "used_bytes": null,
                }))
                .collect::<Vec<_>>(),
        })
    };
    let (status, body) = sync_mailboxes(&internal, TOKEN, mailbox_batch(&[&address])).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let person_id: sqlx::types::Uuid = sqlx::query_scalar(
        "select person_id from account where source_id = $1 and external_id = $2",
    )
    .bind(source_id)
    .bind(&external_id)
    .fetch_one(&pool)
    .await
    .expect("the account has a person_id");

    let (status, person) =
        common::request(&router, "GET", &format!("/api/people/{person_id}"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::OK, "{person}");
    assert_eq!(
        person["mailboxes"].as_array().expect("mailboxes is an array").len(),
        1,
        "the reported mailbox is on the card: {person}"
    );

    // The source's next push no longer reports the mailbox at all.
    let (status, body) = sync_mailboxes(&internal, TOKEN, mailbox_batch(&[])).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, person) =
        common::request(&router, "GET", &format!("/api/people/{person_id}"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::OK, "{person}");
    assert_eq!(
        person["mailboxes"].as_array().expect("mailboxes is an array").len(),
        0,
        "a mailbox no longer reported must drop off the card: {person}"
    );

    // The push after that reports it again.
    let (status, body) = sync_mailboxes(&internal, TOKEN, mailbox_batch(&[&address])).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, person) =
        common::request(&router, "GET", &format!("/api/people/{person_id}"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::OK, "{person}");
    let mailboxes = person["mailboxes"].as_array().expect("mailboxes is an array");
    assert_eq!(mailboxes.len(), 1, "a mailbox reported again must be restored: {person}");
    assert_eq!(mailboxes[0]["address"], address, "{person}");
}

#[tokio::test]
async fn get_person_not_found_is_404() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;

    let (status, _body) = common::request(
        &router,
        "GET",
        "/api/people/00000000-0000-0000-0000-000000000000",
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

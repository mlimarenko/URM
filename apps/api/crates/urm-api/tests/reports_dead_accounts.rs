//! Integration tests for `GET /api/reports/dead-accounts` (F-02 «мёртвые учётки»).

use axum::http::StatusCode;
use serde_json::json;
use sqlx::PgPool;
use time::{Duration, OffsetDateTime};

mod common;

const NO_PERMISSIONS_ROLE: &str = "test-role-with-no-permissions";
const DEAD_ACCOUNTS_PATH: &str = "/api/reports/dead-accounts";

fn column_query(source_id: sqlx::types::Uuid, filters: &serde_json::Value, offset: i64) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("source_id", &source_id.to_string())
        .append_pair("days", "90")
        .append_pair("never_logged_in", "false")
        .append_pair("limit", "25")
        .append_pair("offset", &offset.to_string())
        .append_pair("filters", &filters.to_string())
        .finish();
    format!("{DEAD_ACCOUNTS_PATH}?{query}")
}

#[tokio::test]
async fn column_filters_apply_before_dead_account_count_and_pagination() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let suffix = common::unique_suffix();
    let source_id =
        common::insert_source_with_config(&pool, &format!("columns-{suffix}"), json!({})).await;
    sqlx::query(
        "insert into account(source_id, external_id, attributes) \
         select $1, 'column-' || n, jsonb_build_object(\
             'login', 'column-' || n, 'display_name', 'Column%_target', \
             'last_login_at', '2020-02-29T23:59:59Z', 'password_must_change', n <= 28) \
         from generate_series(1,31) n",
    )
    .bind(source_id)
    .execute(&pool)
    .await
    .unwrap();
    insert_account_with_attrs(
        &pool,
        source_id,
        "wildcard-decoy",
        json!({
            "display_name": "ColumnXXtarget",
            "last_login_at": "2020-02-29T23:59:59Z",
            "password_must_change": true
        }),
        false,
    )
    .await;
    insert_account_with_attrs(
        &pool,
        source_id,
        "outside-date",
        json!({
            "display_name": "Column%_target",
            "last_login_at": "2020-03-01T00:00:00Z",
            "password_must_change": true
        }),
        false,
    )
    .await;
    let filters = json!({
        "account": {"text": "cOlUmN%_"},
        "lastLogin": {"from": "2020-02-29", "to": "2020-02-29"},
        "state": {"values": ["password_must_change"]}
    });
    let mut ids = std::collections::HashSet::new();
    for (offset, expected_len) in [(0, 25), (25, 3), (50, 0)] {
        let (status, body) = common::request(
            &router,
            "GET",
            &column_query(source_id, &filters, offset),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["total"], 28, "{body}");
        let items = body["items"].as_array().unwrap();
        assert_eq!(items.len(), expected_len);
        for item in items {
            assert_eq!(item["source_id"], source_id.to_string());
            assert!(ids.insert(item["account_id"].as_str().unwrap().to_owned()));
        }
    }
    let mut either_state = filters;
    either_state["state"]["values"] = json!(["password_must_change", "unlinked"]);
    let (status, body) = common::request(
        &router,
        "GET",
        &column_query(source_id, &either_state, 0),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 31, "selections are OR, columns remain AND: {body}");
}

#[tokio::test]
async fn dead_account_column_filters_reject_invalid_shapes_and_preserve_permissions() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let source_id = sqlx::types::Uuid::new_v4();
    for filters in [
        json!({"account); drop table account;--": {"text": "x"}}),
        json!({"account": {"values": ["x"]}}),
        json!({"account": {"text": null}}),
        json!({"account": {"text": "invalid\0text"}}),
        json!({"account": {"text": "x".repeat(201)}}),
        json!({"state": {"values": ["unknown"]}}),
        json!({"state": {"values": vec!["unlinked"; 51]}}),
        json!({"lastLogin": {"from": "2023-02-29"}}),
        json!({"lastLogin": {"to": "2020-2-29"}}),
        json!({"lastLogin": {"from": "2020-03-01", "to": "2020-02-29"}}),
        json!({"lastLogin": {"text": "2020"}}),
        json!([]),
    ] {
        let (status, body) = common::request(
            &router,
            "GET",
            &column_query(source_id, &filters, 0),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{filters}: {body}");
    }
    for raw in ["{".to_owned(), " ".repeat(8_193)] {
        let encoded = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("filters", &raw)
            .finish();
        let (status, body) = common::request(
            &router,
            "GET",
            &format!("{DEAD_ACCOUNTS_PATH}?{encoded}"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    let denied = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;
    let path = column_query(source_id, &json!({"state": {"values": ["unlinked"]}}), 0);
    let (status, _) = common::request(&router, "GET", &path, Some(&denied), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

async fn insert_account_with_attrs(
    pool: &PgPool,
    source_id: sqlx::types::Uuid,
    external_id: &str,
    attributes: serde_json::Value,
    absent: bool,
) -> sqlx::types::Uuid {
    let absent_since = if absent { Some(OffsetDateTime::now_utc()) } else { None };
    sqlx::query_scalar(
        "insert into account (source_id, external_id, attributes, absent_since) \
         values ($1, $2, $3, $4) returning id",
    )
    .bind(source_id)
    .bind(external_id)
    .bind(attributes)
    .bind(absent_since)
    .fetch_one(pool)
    .await
    .expect("inserting account succeeds")
}

#[tokio::test]
async fn portal_logins_never_count_as_a_directory_account_login() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let suffix = common::unique_suffix();
    let source_id = common::insert_source_with_config(
        &pool,
        &format!("test.reports.identity.{suffix}"),
        json!({}),
    )
    .await;
    let login = format!("provider-collision-{suffix}");
    insert_account_with_attrs(&pool, source_id, &login, json!({"login": login}), false).await;
    let path = format!("{DEAD_ACCOUNTS_PATH}?source_id={source_id}&days=90&never_logged_in=true");

    // A local principal with the same name is an URM portal identity, not a
    // directory sign-in: the account must stay in the report and keep no
    // sign-in date.
    sqlx::query("insert into principal(identity_provider,subject,display_name,last_login_at) values('local',$1,$1,now())")
        .bind(&login).execute(&pool).await.expect("unrelated local principal with same name");
    let (status, body) = common::request(&router, "GET", &path, Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 1, "local activity cannot hide an inactive directory account");
    let items = body["items"].as_array().expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(body["items"][0]["login"], login);
    assert!(body["items"][0]["last_login_at"].is_null(), "{body}");
    assert_eq!(body["items"][0]["never_logged_in"], true, "{body}");

    // The same holds for an OIDC principal: only the account's own
    // `last_login_at` attribute carries a directory sign-in.
    sqlx::query("insert into principal(identity_provider,subject,display_name,last_login_at) values('oidc',$1,$1,now())")
        .bind(&login).execute(&pool).await.expect("OIDC identity with same subject");
    let (status, body) = common::request(&router, "GET", &path, Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 1, "OIDC activity is not a directory sign-in");
    assert!(body["items"][0]["last_login_at"].is_null(), "{body}");
}

#[tokio::test]
async fn dead_accounts_requires_permission() {
    let (router, pool) = common::router_and_pool().await;
    let (status, _) = common::request(&router, "GET", DEAD_ACCOUNTS_PATH, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let cookie_no_perm = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;
    let (status, _) =
        common::request(&router, "GET", DEAD_ACCOUNTS_PATH, Some(&cookie_no_perm), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn dead_accounts_filter_by_activity() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let suffix = common::unique_suffix();
    let source_id = common::insert_source_with_config(
        &pool,
        &format!("test.reports.activity.{suffix}"),
        json!({}),
    )
    .await;

    let now = OffsetDateTime::now_utc();
    let old_ts =
        (now - Duration::days(100)).format(&time::format_description::well_known::Rfc3339).unwrap();
    let recent_ts =
        (now - Duration::days(10)).format(&time::format_description::well_known::Rfc3339).unwrap();

    let ext_never = format!("never-{suffix}");
    insert_account_with_attrs(
        &pool,
        source_id,
        &ext_never,
        json!({ "login": ext_never, "display_name": "Never Logged In" }),
        false,
    )
    .await;

    let ext_old = format!("old-{suffix}");
    insert_account_with_attrs(
        &pool,
        source_id,
        &ext_old,
        json!({ "login": ext_old, "display_name": "Old Login", "last_login_at": old_ts }),
        false,
    )
    .await;

    let ext_recent = format!("recent-{suffix}");
    insert_account_with_attrs(
        &pool,
        source_id,
        &ext_recent,
        json!({ "login": ext_recent, "display_name": "Recent Login", "last_login_at": recent_ts }),
        false,
    )
    .await;

    let (status, body) = common::request(
        &router,
        "GET",
        &format!("{DEAD_ACCOUNTS_PATH}?source_id={source_id}&days=90&never_logged_in=true"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items array");
    let logins: Vec<&str> =
        items.iter().map(|i| i["login"].as_str().expect("login string")).collect();

    assert!(logins.contains(&ext_never.as_str()));
    assert!(logins.contains(&ext_old.as_str()));
    assert!(!logins.contains(&ext_recent.as_str()));

    let (status, body) = common::request(
        &router,
        "GET",
        &format!("{DEAD_ACCOUNTS_PATH}?source_id={source_id}&days=90&never_logged_in=false"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items array");
    let logins_without_never: Vec<&str> =
        items.iter().map(|i| i["login"].as_str().expect("login string")).collect();

    assert!(!logins_without_never.contains(&ext_never.as_str()));
    assert!(logins_without_never.contains(&ext_old.as_str()));
}

#[tokio::test]
async fn dead_accounts_reports_directory_metrics_without_guessing() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let suffix = common::unique_suffix();
    let source_id = common::insert_source_with_config(
        &pool,
        &format!("test.reports.metrics.{suffix}"),
        json!({}),
    )
    .await;

    // Fixed, whole-second sign-in: the assertion compares the serialized value,
    // and `now()`-derived timestamps carry sub-microsecond digits.
    let old_ts = "2024-01-15T09:30:00Z";

    let ext_measured = format!("measured-{suffix}");
    insert_account_with_attrs(
        &pool,
        source_id,
        &ext_measured,
        json!({
            "login": ext_measured,
            "last_login_at": old_ts,
            "password_changed_at": "2025-03-04T05:06:07Z",
            "account_expires_at": "2027-01-02T03:04:05Z",
            "bad_password_count": 4,
            "password_must_change": true,
        }),
        false,
    )
    .await;

    // Every metric is optional and unparsable values are absent, not guessed:
    // this account still counts as never signed in and reports no counters.
    let ext_garbled = format!("garbled-{suffix}");
    insert_account_with_attrs(
        &pool,
        source_id,
        &ext_garbled,
        json!({
            "login": ext_garbled,
            "last_login_at": "not-a-timestamp",
            "password_changed_at": "2025-13-45",
            "bad_password_count": "many",
            "password_must_change": "maybe",
        }),
        false,
    )
    .await;

    let (status, body) = common::request(
        &router,
        "GET",
        &format!("{DEAD_ACCOUNTS_PATH}?source_id={source_id}&days=90&never_logged_in=true"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items array");
    let item = |login: &str| {
        items
            .iter()
            .find(|item| item["login"] == login)
            .unwrap_or_else(|| panic!("{login} must be reported: {body}"))
    };

    let measured = item(&ext_measured);
    assert_eq!(measured["last_login_at"], old_ts, "{body}");
    assert_eq!(measured["never_logged_in"], false, "{body}");
    assert!(measured["days_inactive"].as_i64().expect("days") >= 120, "{body}");
    assert_eq!(measured["password_changed_at"], "2025-03-04T05:06:07Z", "{body}");
    assert_eq!(measured["account_expires_at"], "2027-01-02T03:04:05Z", "{body}");
    assert_eq!(measured["bad_password_count"], 4, "{body}");
    assert_eq!(measured["password_must_change"], true, "{body}");

    let garbled = item(&ext_garbled);
    assert!(garbled["last_login_at"].is_null(), "{body}");
    assert_eq!(garbled["never_logged_in"], true, "{body}");
    assert!(garbled["password_changed_at"].is_null(), "{body}");
    assert!(garbled["account_expires_at"].is_null(), "{body}");
    assert!(garbled["bad_password_count"].is_null(), "{body}");
    assert!(garbled["password_must_change"].is_null(), "{body}");
}

#[tokio::test]
async fn dead_accounts_excludes_disabled_locked_and_absent() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, _principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-readonly").await;
    let suffix = common::unique_suffix();
    let source_id = common::insert_source_with_config(
        &pool,
        &format!("test.reports.excluded.{suffix}"),
        json!({}),
    )
    .await;

    let ext_disabled = format!("disabled-{suffix}");
    insert_account_with_attrs(
        &pool,
        source_id,
        &ext_disabled,
        json!({ "login": ext_disabled, "disabled": true }),
        false,
    )
    .await;

    let ext_locked = format!("locked-{suffix}");
    insert_account_with_attrs(
        &pool,
        source_id,
        &ext_locked,
        json!({ "login": ext_locked, "locked_at": "2025-01-01T00:00:00Z" }),
        false,
    )
    .await;

    let ext_absent = format!("absent-{suffix}");
    insert_account_with_attrs(&pool, source_id, &ext_absent, json!({ "login": ext_absent }), true)
        .await;

    let (status, body) = common::request(
        &router,
        "GET",
        &format!("{DEAD_ACCOUNTS_PATH}?source_id={source_id}&days=90&never_logged_in=true"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items array");
    let logins: Vec<&str> =
        items.iter().map(|i| i["login"].as_str().expect("login string")).collect();

    assert!(!logins.contains(&ext_disabled.as_str()));
    assert!(!logins.contains(&ext_locked.as_str()));
    assert!(!logins.contains(&ext_absent.as_str()));
}

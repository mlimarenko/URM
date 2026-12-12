//! Integration tests for the optional approval gate before a person is created
//! (`migrations/0001_init.sql`, URM-146): a source can require
//! approval, in which case `POST /api/people` records a `person_request` that
//! waits for a `people.approve` holder to approve or reject it. Approval sends
//! the request to the source through the unchanged `/internal/people/*`
//! contract; rejection closes it without touching the source. With approval
//! off, the create path is exactly the one `tests/person_create_request.rs`
//! already pins.
//!
//! Session fabrication follows `tests/person_create_request.rs`; the internal
//! bearer calls follow `tests/internal_grant_directory_writes.rs`.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::PgPool;

mod common;

const NO_PERMISSIONS_ROLE: &str = "test-role-with-no-permissions";
const INTERNAL_TOKEN: &str = "test-internal-person-approval-token-long-enough";

/// A fresh source that accepts directory writes and links people by `login`.
/// `requires_person_approval` is written directly: it is a source column, not
/// part of the provider config the API validates.
async fn source_with_approval(
    pool: &PgPool,
    requires_person_approval: bool,
) -> (sqlx::types::Uuid, String) {
    let suffix = common::unique_suffix();
    let name = format!("test.person_approval.{suffix}");
    let id = common::insert_source_with_config(
        pool,
        &name,
        json!({ "allow_writes": true, "person_match_key": "login" }),
    )
    .await;
    sqlx::query("update source set requires_person_approval = $2 where id = $1")
        .bind(id)
        .bind(requires_person_approval)
        .execute(pool)
        .await
        .expect("`source.requires_person_approval` is settable");
    (id, name)
}

/// A role carrying exactly `permission`, for the author/approver split.
async fn role_with(pool: &PgPool, permission: &str) -> String {
    let role =
        format!("test-approval-{}-{}", permission.replace('.', "-"), common::unique_suffix());
    sqlx::query("insert into role (name) values ($1) on conflict (name) do nothing")
        .bind(&role)
        .execute(pool)
        .await
        .expect("the role is inserted");
    sqlx::query(
        "insert into role_permission (role_id, permission_id) \
         select r.id, p.id from role r join permission p on p.name = $2 \
         where r.name = $1 on conflict do nothing",
    )
    .bind(&role)
    .bind(permission)
    .execute(pool)
    .await
    .expect("the permission is granted to the role");
    role
}

fn unique_login(prefix: &str) -> String {
    format!("{prefix}.{}", common::unique_suffix())
}

fn create_body(source_name: &str, login: &str, mail: &str, password: Option<&str>) -> Value {
    json!({
        "source_name": source_name,
        "login": login,
        "given_name": "Jane",
        "surname": "Tester",
        "mail": mail,
        "password": password,
    })
}

async fn create_request(
    router: &Router,
    cookie: &str,
    source_name: &str,
    login: &str,
    mail: &str,
) -> (StatusCode, Value) {
    common::request(
        router,
        "POST",
        "/api/people",
        Some(cookie),
        Some(create_body(source_name, login, mail, Some("s3cret-pw"))),
    )
    .await
}

async fn decide(
    router: &Router,
    cookie: &str,
    request_id: &str,
    action: &str,
    reason: Option<&str>,
) -> (StatusCode, Value) {
    common::request(
        router,
        "POST",
        &format!("/api/people/requests/{request_id}/{action}"),
        Some(cookie),
        Some(json!({ "reason": reason })),
    )
    .await
}

async fn pending_creates(internal: &Router) -> Vec<Value> {
    let (status, body) = common::request_with_bearer(
        internal,
        "/internal/people/pending-create",
        Some(INTERNAL_TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body.as_array().cloned().expect("the pending list is an array")
}

fn find_request<'a>(records: &'a [Value], request_id: &str) -> Option<&'a Value> {
    records.iter().find(|entry| entry["request_id"] == request_id)
}

async fn create_result(internal: &Router, request_id: &str) -> Value {
    let (status, body) = common::request_with_bearer_and_body(
        internal,
        "POST",
        &format!("/internal/people/{request_id}/create-result"),
        Some(INTERNAL_TOKEN),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn person_create_request_count_for_login(pool: &PgPool, login: &str) -> i64 {
    sqlx::query_scalar("select count(*) from person_create_request where login = $1")
        .bind(login)
        .fetch_one(pool)
        .await
        .expect("person_create_request is readable")
}

async fn person_request_state(pool: &PgPool, request_id: &str) -> Option<String> {
    let id: sqlx::types::Uuid = request_id.parse().expect("the request id is a UUID");
    sqlx::query_scalar("select state from person_request where id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
        .expect("person_request is readable")
}

#[tokio::test]
async fn approval_off_reaches_the_source_exactly_as_before() {
    let (router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let (_source_id, source_name) = source_with_approval(&pool, false).await;
    let login = unique_login("off");
    let mail = format!("{login}@urm.test");

    let (status, created) = create_request(&router, &cookie, &source_name, &login, &mail).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    assert_eq!(created["state"], "pending", "with approval off the state is unchanged: {created}");
    let request_id = created["id"].as_str().expect("id is a string").to_owned();

    let pending = pending_creates(&internal).await;
    assert!(
        find_request(&pending, &request_id).is_some(),
        "with approval off the request reaches the source immediately"
    );
    assert!(
        common::audit_event_exists(&pool, "person.create.requested", &request_id).await,
        "the requested audit is unchanged"
    );
}

#[tokio::test]
async fn approval_on_holds_the_request_before_the_source() {
    let (router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let (_source_id, source_name) = source_with_approval(&pool, true).await;
    let login = unique_login("hold");
    let mail = format!("{login}@urm.test");

    let (status, created) = create_request(&router, &cookie, &source_name, &login, &mail).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    assert_eq!(created["state"], "pending_approval", "{created}");
    let request_id = created["id"].as_str().expect("id is a string").to_owned();

    assert_eq!(person_request_state(&pool, &request_id).await.as_deref(), Some("pending_approval"));
    assert_eq!(
        person_create_request_count_for_login(&pool, &login).await,
        0,
        "the source must not see the request before the decision"
    );
    let pending = pending_creates(&internal).await;
    assert!(
        find_request(&pending, &request_id).is_none(),
        "the source-polling endpoint must not offer the unapproved request"
    );
    assert!(
        common::audit_event_exists(&pool, "person.create.requested", &request_id).await,
        "the request is still audited"
    );
}

#[tokio::test]
async fn approval_enqueues_an_id_only_request_without_premature_settlement() {
    let (router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let author_role = role_with(&pool, "people.create").await;
    let approver_role = role_with(&pool, "people.approve").await;
    let author = common::authenticated_cookie(&router, &pool, &author_role).await;
    let approver = common::authenticated_cookie(&router, &pool, &approver_role).await;
    let (_source_id, source_name) = source_with_approval(&pool, true).await;
    let login = unique_login("approve");
    let mail = format!("{login}@urm.test");

    let (status, created) = create_request(&router, &author, &source_name, &login, &mail).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let request_id = created["id"].as_str().expect("id is a string").to_owned();

    let (status, decision) = decide(&router, &approver, &request_id, "approve", None).await;
    assert_eq!(status, StatusCode::OK, "{decision}");
    assert_eq!(decision["state"], "approved", "{decision}");
    let source_request_id = decision["source_request_id"]
        .as_str()
        .expect("approval records the source request id")
        .to_owned();
    assert!(
        common::audit_event_exists(&pool, "person.create.approved", &request_id).await,
        "the approval is audited against the request"
    );

    let pending = pending_creates(&internal).await;
    let entry =
        find_request(&pending, &source_request_id).expect("the source now sees the request");
    assert_eq!(entry, &json!({"request_id":source_request_id}));
    let result = create_result(&internal, &source_request_id).await;
    assert_eq!(result["state"], "pending", "{result}");

    let card =
        common::get_ok(&router, &format!("/api/people/requests/{request_id}"), &author).await;
    assert_eq!(card["state"], "approved", "{card}");
    assert!(card["person_id"].is_null(), "no person is linked before completion: {card}");
}

#[tokio::test]
async fn rejecting_with_a_reason_closes_the_request_and_sends_nothing() {
    let (router, pool) = common::router_and_pool().await;
    let author_role = role_with(&pool, "people.create").await;
    let approver_role = role_with(&pool, "people.approve").await;
    let author = common::authenticated_cookie(&router, &pool, &author_role).await;
    let approver = common::authenticated_cookie(&router, &pool, &approver_role).await;
    let (_source_id, source_name) = source_with_approval(&pool, true).await;
    let login = unique_login("reject");
    let mail = format!("{login}@urm.test");

    let (status, created) = create_request(&router, &author, &source_name, &login, &mail).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let request_id = created["id"].as_str().expect("id is a string").to_owned();

    let (status, body) = decide(&router, &approver, &request_id, "reject", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "reject without a reason is refused: {body}");

    let (status, rejected) =
        decide(&router, &approver, &request_id, "reject", Some("нет места")).await;
    assert_eq!(status, StatusCode::OK, "{rejected}");
    assert_eq!(rejected["state"], "rejected", "{rejected}");
    assert_eq!(rejected["reason"], "нет места", "{rejected}");
    assert_eq!(person_request_state(&pool, &request_id).await.as_deref(), Some("rejected"));
    assert_eq!(
        person_create_request_count_for_login(&pool, &login).await,
        0,
        "a rejected request never reaches the source"
    );
    assert!(
        common::audit_event_exists(&pool, "person.create.rejected", &request_id).await,
        "the rejection is audited against the request"
    );
}

#[tokio::test]
async fn a_decision_requires_the_people_approve_permission() {
    let (router, pool) = common::router_and_pool().await;
    let author_role = role_with(&pool, "people.create").await;
    let author = common::authenticated_cookie(&router, &pool, &author_role).await;
    let stranger = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;
    let (_source_id, source_name) = source_with_approval(&pool, true).await;
    let login = unique_login("forbidden");
    let mail = format!("{login}@urm.test");

    let (status, created) = create_request(&router, &author, &source_name, &login, &mail).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let request_id = created["id"].as_str().expect("id is a string").to_owned();

    let (status, body) = decide(&router, &author, &request_id, "approve", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "people.create is not people.approve: {body}");
    let (status, body) = decide(&router, &stranger, &request_id, "reject", Some("нет")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(person_request_state(&pool, &request_id).await.as_deref(), Some("pending_approval"));
}

#[tokio::test]
async fn a_second_decision_is_a_conflict() {
    let (router, pool) = common::router_and_pool().await;
    let approver_role = role_with(&pool, "people.approve").await;
    let author = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let approver = common::authenticated_cookie(&router, &pool, &approver_role).await;
    let (_source_id, source_name) = source_with_approval(&pool, true).await;
    let login = unique_login("repeat");
    let mail = format!("{login}@urm.test");

    let (status, created) = create_request(&router, &author, &source_name, &login, &mail).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let request_id = created["id"].as_str().expect("id is a string").to_owned();

    let (status, body) = decide(&router, &approver, &request_id, "approve", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = decide(&router, &approver, &request_id, "approve", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "a repeated approval is a conflict: {body}");
    let (status, body) = decide(&router, &approver, &request_id, "reject", Some("поздно")).await;
    assert_eq!(status, StatusCode::CONFLICT, "a decided request cannot be rejected: {body}");
}

#[tokio::test]
async fn approving_still_works_after_the_source_flag_turns_off() {
    let (router, pool) = common::router_and_pool().await;
    let approver_role = role_with(&pool, "people.approve").await;
    let author = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let approver = common::authenticated_cookie(&router, &pool, &approver_role).await;
    let (source_id, source_name) = source_with_approval(&pool, true).await;
    let login = unique_login("flip");
    let mail = format!("{login}@urm.test");

    let (status, created) = create_request(&router, &author, &source_name, &login, &mail).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let request_id = created["id"].as_str().expect("id is a string").to_owned();

    sqlx::query("update source set requires_person_approval = false where id = $1")
        .bind(source_id)
        .execute(&pool)
        .await
        .expect("the flag can be turned off");

    let (status, decision) = decide(&router, &approver, &request_id, "approve", None).await;
    assert_eq!(status, StatusCode::OK, "the decision is about the request: {decision}");
    assert_eq!(decision["state"], "approved", "{decision}");
}

#[tokio::test]
async fn an_author_lists_their_own_requests_and_an_approver_sees_all() {
    let (router, pool) = common::router_and_pool().await;
    let author_role = role_with(&pool, "people.create").await;
    let approver_role = role_with(&pool, "people.approve").await;
    let author_a = common::authenticated_cookie(&router, &pool, &author_role).await;
    let author_b = common::authenticated_cookie(&router, &pool, &author_role).await;
    let approver = common::authenticated_cookie(&router, &pool, &approver_role).await;
    let (_source_id, source_name) = source_with_approval(&pool, true).await;

    let login_a = unique_login("list-a");
    let login_b = unique_login("list-b");
    let (_, created_a) =
        create_request(&router, &author_a, &source_name, &login_a, &format!("{login_a}@urm.test"))
            .await;
    let (_, created_b) =
        create_request(&router, &author_b, &source_name, &login_b, &format!("{login_b}@urm.test"))
            .await;
    let id_a = created_a["id"].as_str().expect("id is a string").to_owned();
    let id_b = created_b["id"].as_str().expect("id is a string").to_owned();

    let own = common::get_ok(&router, "/api/people/requests", &author_a).await;
    let own_ids = ids(&own);
    assert!(own_ids.contains(&id_a), "an author sees their own request: {own}");
    assert!(!own_ids.contains(&id_b), "an author does not see another author's: {own}");

    let all = common::get_ok(&router, "/api/people/requests", &approver).await;
    let all_ids = ids(&all);
    assert!(all_ids.contains(&id_a), "an approver sees every request: {all}");
    assert!(all_ids.contains(&id_b), "an approver sees every request: {all}");

    let filtered =
        common::get_ok(&router, "/api/people/requests?state=pending_approval", &approver).await;
    assert!(ids(&filtered).contains(&id_a), "the state filter keeps pending approvals: {filtered}");
}

fn ids(list: &Value) -> Vec<String> {
    list["items"]
        .as_array()
        .expect("the list envelope has items")
        .iter()
        .filter_map(|item| item["id"].as_str().map(str::to_owned))
        .collect()
}

/// Builds one `/api/people/requests` listing path: `filters` is a single JSON
/// document, so `{`, `"` and `,` have to be percent-encoded before they can
/// ride in a request URI.
fn requests_path(filters: &Value, extra: &[(&str, &str)]) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("filters", &filters.to_string());
    for (key, value) in extra {
        query.append_pair(key, value);
    }
    format!("/api/people/requests?{}", query.finish())
}

/// One request with a unique surname (the `person` cell is `surname
/// given_name`), returning its id.
async fn create_named_request(
    router: &Router,
    cookie: &str,
    source_name: &str,
    login: &str,
    surname: &str,
) -> String {
    let (status, created) = common::request(
        router,
        "POST",
        "/api/people",
        Some(cookie),
        Some(json!({
            "source_name": source_name,
            "login": login,
            "given_name": "Given",
            "surname": surname,
            "mail": format!("{login}@urm.test"),
            "password": "s3cret-pw",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    created["id"].as_str().expect("id is a string").to_owned()
}

/// The queue's column filters select exactly what its cells render — the
/// requested person, the login, the source name, the requester, the requested
/// day and the state — each `ANDed` with the author scope and the global `state`.
#[tokio::test]
async fn request_column_filters_match_the_projected_cells() {
    let (router, pool) = common::router_and_pool().await;
    let approver_role = role_with(&pool, "people.approve").await;
    let approver = common::authenticated_cookie(&router, &pool, &approver_role).await;
    let (author, author_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let (_source_id, source_name) = source_with_approval(&pool, true).await;
    let suffix = common::unique_suffix();
    let login_a = format!("queue-a-{suffix}");
    let login_b = format!("queue-b-{suffix}");
    let surname_a = format!("Alpha{suffix}");
    let surname_b = format!("Beta{suffix}");
    let id_a = create_named_request(&router, &author, &source_name, &login_a, &surname_a).await;
    let id_b = create_named_request(&router, &author, &source_name, &login_b, &surname_b).await;
    let author_subject: String = sqlx::query_scalar("select subject from principal where id = $1")
        .bind(author_id)
        .fetch_one(&pool)
        .await
        .expect("the requesting principal is readable");
    let today: time::Date = sqlx::query_scalar("select (now() at time zone 'utc')::date")
        .fetch_one(&pool)
        .await
        .expect("the database clock is readable");

    for (filters, expected) in [
        (json!({"person": {"text": surname_a}}), id_a.as_str()),
        (json!({"login": {"text": login_b}}), id_b.as_str()),
    ] {
        let (status, body) = common::request(
            &router,
            "GET",
            &requests_path(&filters, &[("state", "pending_approval")]),
            Some(&approver),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{filters}: {body}");
        assert_eq!(body["total"], 1, "{filters}: {body}");
        assert_eq!(body["items"][0]["id"], expected, "{filters}: {body}");
    }

    // The source column is the name the cell shows, and the global `state` is
    // ANDed with it; the source is unique to this test, so both ids are all of
    // its pending requests.
    let mut source_ids = ids(&common::get_ok(
        &router,
        &requests_path(&json!({"source": {"text": source_name}}), &[("state", "pending_approval")]),
        &approver,
    )
    .await);
    source_ids.sort_unstable();
    let mut expected = vec![id_a.clone(), id_b.clone()];
    expected.sort_unstable();
    assert_eq!(source_ids, expected, "the source name matches every request of it");

    // The requester cell is the principal's display name; both requests carry
    // this test's one author.
    let requester = common::get_ok(
        &router,
        &requests_path(
            &json!({"requester": {"text": author_subject}}),
            &[("state", "pending_approval")],
        ),
        &approver,
    )
    .await;
    let requester_ids = ids(&requester);
    assert!(requester_ids.contains(&id_a), "{requester}");
    assert!(requester_ids.contains(&id_b), "{requester}");

    // The date column compares the requested UTC day, inclusive on both ends.
    let today_text = today.to_string();
    let dated = common::get_ok(
        &router,
        &requests_path(
            &json!({"person": {"text": surname_a}, "date": {"from": today_text, "to": today_text}}),
            &[],
        ),
        &approver,
    )
    .await;
    assert_eq!(dated["total"], 1, "today's request matches its own day: {dated}");
    assert_eq!(dated["items"][0]["id"], id_a, "{dated}");

    // The state column follows the decision: after the approval the request
    // leaves `pending_approval` and appears under `approved`.
    let (status, decision) = decide(&router, &approver, &id_a, "approve", None).await;
    assert_eq!(status, StatusCode::OK, "{decision}");
    let approved = common::get_ok(
        &router,
        &requests_path(
            &json!({"person": {"text": surname_a}, "status": {"values": ["approved"]}}),
            &[],
        ),
        &approver,
    )
    .await;
    assert_eq!(approved["total"], 1, "the decided request matches its new state: {approved}");
    let still_pending = common::get_ok(
        &router,
        &requests_path(
            &json!({"person": {"text": surname_a}, "status": {"values": ["pending_approval"]}}),
            &[],
        ),
        &approver,
    )
    .await;
    assert_eq!(still_pending["total"], 0, "a decided request leaves the queue: {still_pending}");
}

/// The column filters keep the queue's author scope and its any-of gate: an
/// author filtering for another author's login still sees nothing, and a
/// session without either permission is refused before the parameter is parsed.
#[tokio::test]
async fn request_column_filters_keep_the_author_scope_and_the_gate() {
    let (router, pool) = common::router_and_pool().await;
    let author_role = role_with(&pool, "people.create").await;
    let author_a = common::authenticated_cookie(&router, &pool, &author_role).await;
    let author_b = common::authenticated_cookie(&router, &pool, &author_role).await;
    let (_source_id, source_name) = source_with_approval(&pool, true).await;
    let suffix = common::unique_suffix();
    let login_a = format!("scope-a-{suffix}");
    let login_b = format!("scope-b-{suffix}");
    let id_a =
        create_named_request(&router, &author_a, &source_name, &login_a, &format!("A{suffix}"))
            .await;
    create_named_request(&router, &author_b, &source_name, &login_b, &format!("B{suffix}")).await;

    let own = common::get_ok(
        &router,
        &requests_path(&json!({"person": {"text": format!("A{suffix}")}}), &[]),
        &author_a,
    )
    .await;
    assert_eq!(own["total"], 1, "an author sees their own request through the filter: {own}");
    assert_eq!(own["items"][0]["id"], id_a, "{own}");

    let foreign = common::get_ok(
        &router,
        &requests_path(&json!({"person": {"text": format!("B{suffix}")}}), &[]),
        &author_a,
    )
    .await;
    assert_eq!(
        foreign["total"], 0,
        "a filter cannot widen the author scope to another author's request: {foreign}"
    );

    let path = requests_path(&json!({"status": {"values": ["pending_approval"]}}), &[]);
    let (status, _body) = common::request(&router, "GET", &path, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let denied = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;
    let (status, _body) = common::request(&router, "GET", &path, Some(&denied), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_migration_defaults_the_flag_and_seeds_the_permission() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let flags: Vec<(String, String)> = sqlx::query_as(
        "select is_nullable, column_default from information_schema.columns \
         where table_schema = current_schema() and table_name = 'source' \
           and column_name = 'requires_person_approval'",
    )
    .fetch_all(&pool)
    .await
    .expect("the column metadata is readable");
    assert_eq!(flags.len(), 1, "`source.requires_person_approval` must exist");
    assert_eq!(flags[0].0, "NO", "the flag is not nullable");
    assert_eq!(flags[0].1, "false", "the flag defaults to false");

    let granted: bool = sqlx::query_scalar(
        "select exists(select 1 from role r \
         join role_permission rp on rp.role_id = r.id \
         join permission p on p.id = rp.permission_id \
         where r.name = 'urm-admin' and p.name = 'people.approve')",
    )
    .fetch_one(&pool)
    .await
    .expect("the grant is readable");
    assert!(granted, "`people.approve` must be granted to the admin role");
}

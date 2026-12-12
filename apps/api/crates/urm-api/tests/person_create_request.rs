//! Integration tests for `POST /api/people` and its request lifecycle: an
//! admin schedules the creation of a directory account, the worker-facing
//! `/internal/people/*` endpoints carry the request to the directory and
//! report the outcome, and only a successful report materialises
//! `person`/`account` (`migrations/0001_init.sql`).
//!
//! Session fabrication follows `tests/access_grants.rs`; the internal bearer
//! calls follow `tests/internal_grant_directory_writes.rs`.

use axum::{
    Router,
    body::Body,
    http::{
        Request, StatusCode,
        header::{CONTENT_TYPE, COOKIE},
    },
};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use sqlx::{PgPool, Row as _};
use tower::ServiceExt as _;

mod common;

const NO_PERMISSIONS_ROLE: &str = "test-role-with-no-permissions";
const INTERNAL_TOKEN: &str = "test-internal-person-create-token-long-enough";

#[tokio::test]
async fn person_create_admission_rejects_worker_supplied_values_and_authority() {
    let (_, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool, INTERNAL_TOKEN);
    let path = format!("/internal/people/{}/resource-operation", sqlx::types::Uuid::new_v4());
    for extra in
        [json!({"actor_id":sqlx::types::Uuid::new_v4()}), json!({"values":{"login":"injected"}})]
    {
        let (status, _) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &path,
            Some(INTERNAL_TOKEN),
            extra,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    }
    let (status, _) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &path,
        Some(INTERNAL_TOKEN),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn pending_person_create_exposes_only_id_and_rejects_legacy_result() {
    let (router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let (_, source) = writable_source(&pool).await;
    let login = unique_login("id-only");
    let (status, created) =
        create_request(&router, &cookie, &source, &login, &format!("{login}@urm.test"), None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let id = created["id"].as_str().unwrap();
    let pending = pending_creates(&internal).await;
    let item = find_request(&pending, id).unwrap();
    assert_eq!(item, &json!({"request_id":id}));
    let path = format!("/internal/people/{id}/create-result");
    let (status, _) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &path,
        Some(INTERNAL_TOKEN),
        json!({"ok":true,"dn":"uid=wrong"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, body) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &path,
        Some(INTERNAL_TOKEN),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "pending");
    assert_eq!(request_state(&pool, id).await, "pending");
}

/// A fresh source that accepts directory writes and links people by `login` —
/// the same config shape `internal::sync_people` reads. Returns both its id
/// (for the internal/DB assertions) and the public `name` the browser uses.
async fn writable_source(pool: &PgPool) -> (sqlx::types::Uuid, String) {
    let suffix = common::unique_suffix();
    let name = format!("test.person_create.{suffix}");
    let id = common::insert_source_with_config(
        pool,
        &name,
        json!({ "allow_writes": true, "person_match_key": "login" }),
    )
    .await;
    (id, name)
}

/// A login unique to this test run: it satisfies the request's charset rule
/// (letters/digits/`.`/`_`/`-`) and cannot collide with another test's person
/// match on `login`.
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
    password: Option<&str>,
) -> (StatusCode, Value) {
    common::request(
        router,
        "POST",
        "/api/people",
        Some(cookie),
        Some(create_body(source_name, login, mail, password)),
    )
    .await
}

/// Like [`create_request`], but keeps the raw `text/plain` refusal body so a
/// test can pin its exact wording rather than a JSON `null`.
async fn create_request_text(
    router: &Router,
    cookie: &str,
    source_name: &str,
    login: &str,
    mail: &str,
    password: Option<&str>,
) -> (StatusCode, String) {
    request_text(
        router,
        "POST",
        "/api/people",
        cookie,
        create_body(source_name, login, mail, password),
    )
    .await
}

async fn request_text(
    router: &Router,
    method: &str,
    path: &str,
    cookie: &str,
    body: Value,
) -> (StatusCode, String) {
    let builder = Request::builder()
        .method(method)
        .uri(path)
        .header(COOKIE, cookie)
        .header(CONTENT_TYPE, "application/json");
    let response = router
        .clone()
        .oneshot(
            builder
                .body(Body::from(serde_json::to_vec(&body).expect("the body serializes")))
                .expect("the request is well formed"),
        )
        .await
        .expect("the router is infallible");
    let status = response.status();
    let bytes =
        response.into_body().collect().await.expect("the body is fully buffered").to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn create_result(
    internal: &Router,
    request_id: &str,
    ok: bool,
    dn: Option<&str>,
    error: Option<&str>,
) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(
        internal,
        "POST",
        &format!("/internal/people/{request_id}/create-result"),
        Some(INTERNAL_TOKEN),
        json!({ "ok": ok, "dn": dn, "error": error }),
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

async fn request_row_count(pool: &PgPool, source_id: sqlx::types::Uuid) -> i64 {
    sqlx::query_scalar("select count(*) from person_create_request where source_id = $1")
        .bind(source_id)
        .fetch_one(pool)
        .await
        .expect("person_create_request is readable")
}

async fn seed_invalid_provider(
    pool: &PgPool,
    kind: &str,
    package: &str,
    malformed_kind: &str,
    null_kind: &str,
) {
    if kind == malformed_kind {
        common::register_provider_for_package(
            pool,
            package,
            kind,
            json!({ "type": "not-a-json-schema-type" }),
        )
        .await;
    } else if kind == null_kind {
        common::register_provider_for_package(pool, package, kind, json!({ "type": "object" }))
            .await;
        let updated = sqlx::query(
            "update plugin_manifest set config_schema = null \
             where package = $1 and kind = 'provider' and name = $2",
        )
        .bind(package)
        .bind(kind)
        .execute(pool)
        .await
        .expect("nullable schema is seeded");
        assert_eq!(updated.rows_affected(), 1, "only this fixture is made invalid");
    }
}

async fn remove_invalid_provider(pool: &PgPool, package: &str, kind: &str) {
    let removed = sqlx::query(
        "delete from plugin_manifest where package = $1 and kind = 'provider' and name = $2",
    )
    .bind(package)
    .bind(kind)
    .execute(pool)
    .await
    .expect("invalid provider fixture is removed");
    assert_eq!(removed.rows_affected(), 1, "only this fixture is removed");
}

fn assert_capability_refusal_results(
    name: &str,
    status: StatusCode,
    requests: i64,
    detail: &Value,
    summary: &Value,
) {
    assert_eq!(status, StatusCode::CONFLICT, "POST must refuse {name}");
    assert_eq!(requests, 0, "no pending request for {name}");
    assert_eq!(detail["can_create_person"], false, "GET {name}: {detail}");
    assert_eq!(summary["can_create_person"], false, "LIST {name}: {summary}");
}

fn assert_provider_listing(kind: &str, provider_listing: Option<(StatusCode, Value)>) {
    if let Some((provider_status, providers)) = provider_listing {
        assert_eq!(provider_status, StatusCode::OK, "provider listing: {providers}");
        assert!(
            providers.as_array().is_some_and(|rows| rows.iter().all(|row| row["kind"] != kind)),
            "a provider without a schema must not be advertised: {providers}"
        );
    }
}

async fn assert_capability_refusal(
    router: &Router,
    pool: &PgPool,
    cookie: &str,
    name: &str,
    (kind, config): (&str, Value),
    (invalid_package, malformed_kind, null_kind): (&str, &str, &str),
) {
    seed_invalid_provider(pool, kind, invalid_package, malformed_kind, null_kind).await;
    let id: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into source (name, kind, config) values ($1, $2, $3::jsonb) returning id",
    )
    .bind(name)
    .bind(kind)
    .bind(config.to_string())
    .fetch_one(pool)
    .await
    .expect("source inserted");
    let login = unique_login("capability");
    let (status, _) =
        create_request_text(router, cookie, name, &login, &format!("{login}@urm.test"), None).await;
    let requests = request_row_count(pool, id).await;
    let detail = common::get_ok(router, &format!("/api/sources/{name}"), cookie).await;
    let listed = common::get_ok(router, "/api/sources", cookie).await;
    let summary = listed
        .as_array()
        .expect("source list")
        .iter()
        .find(|item| item["name"] == name)
        .expect("source listed")
        .clone();
    let provider_listing = if kind == null_kind {
        Some(common::request(router, "GET", "/api/providers", Some(cookie), None).await)
    } else {
        None
    };
    if kind == malformed_kind || kind == null_kind {
        remove_invalid_provider(pool, invalid_package, kind).await;
    }
    assert_capability_refusal_results(name, status, requests, &detail, &summary);
    assert_provider_listing(kind, provider_listing);
}

/// Source creation is offered only when a single provider manifest owns the
/// kind and that same package advertises the worker's create action.
#[tokio::test]
async fn create_capability_is_authoritative_for_summaries_and_requests() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, principal_id) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let foreign_package = format!("test-foreign-{suffix}");
    let notify_kind = "notify.smtp";
    let ambiguous_kind = format!("directory.ambiguous.{suffix}");
    let malformed_schema_kind = format!("directory.invalid_schema.{suffix}");
    let null_schema_kind = format!("directory.null_schema.{suffix}");
    let invalid_package = format!("test-capability-invalid-{suffix}");
    common::register_provider_for_package(
        &pool,
        &format!("test-notify-{suffix}"),
        notify_kind,
        json!({ "type": "object" }),
    )
    .await;
    common::register_provider_for_package(
        &pool,
        "test-source-fixture",
        &ambiguous_kind,
        json!({ "type": "object" }),
    )
    .await;
    common::register_provider_for_package(
        &pool,
        &foreign_package,
        &ambiguous_kind,
        json!({ "type": "object" }),
    )
    .await;
    common::register_action(
        &pool,
        &foreign_package,
        "directory.create_user",
        json!({ "type": "object" }),
    )
    .await;

    let cases = [
        (notify_kind, json!({ "allow_writes": true })),
        ("directory.ldap", json!({ "allow_writes": false })),
        ("directory.ldap", json!({ "allow_writes": "true" })),
        ("directory.ldap", json!({ "allow_writes": true, "bind_password_ref": 3 })),
        ("mail.stalwart", json!({ "allow_writes": true })),
        ("unregistered.kind", json!({ "allow_writes": true })),
        (ambiguous_kind.as_str(), json!({ "allow_writes": true })),
        (&malformed_schema_kind, json!({ "allow_writes": true })),
        (&null_schema_kind, json!({ "allow_writes": true })),
    ];
    for (index, case) in cases.into_iter().enumerate() {
        let name = format!("test.capability.{suffix}.{index}");
        assert_capability_refusal(
            &router,
            &pool,
            &cookie,
            &name,
            case,
            (&invalid_package, &malformed_schema_kind, &null_schema_kind),
        )
        .await;
    }
    let leaked: i64 = sqlx::query_scalar(
        "select count(*) from plugin_manifest where package = $1 and kind = 'provider' and name = $2",
    )
    .bind(&invalid_package)
    .bind(&null_schema_kind)
    .fetch_one(&pool)
    .await
    .expect("the fixture manifest can be counted");
    assert_eq!(leaked, 0, "the null-schema fixture must not outlive its assertions");
    let audit_count: i64 = sqlx::query_scalar(
        "select count(*) from audit_event where actor_principal_id = $1 and action = 'person.create.requested'",
    )
    .bind(principal_id)
    .fetch_one(&pool)
    .await
    .expect("audit is readable");
    assert_eq!(audit_count, 0, "refusals never record request audits");
}

#[tokio::test]
async fn eligible_source_reports_capability_on_create_read_update_and_schedules() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let good_name = format!("test.capability.good.{suffix}");
    let (status, created) = common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({ "name": good_name, "kind": "directory.ldap", "config": { "allow_writes": true } })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["can_create_person"], true, "POST summary: {created}");
    let detail = common::get_ok(&router, &format!("/api/sources/{good_name}"), &cookie).await;
    assert_eq!(detail["can_create_person"], true, "GET summary: {detail}");
    let listed = common::get_ok(&router, "/api/sources", &cookie).await;
    let summary = listed
        .as_array()
        .expect("source list")
        .iter()
        .find(|item| item["name"] == good_name)
        .expect("source listed");
    assert_eq!(summary["can_create_person"], true, "LIST summary: {summary}");
    let good_login = unique_login("permitted");
    let (status, body) = create_request(
        &router,
        &cookie,
        &good_name,
        &good_login,
        &format!("{good_login}@urm.test"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    let (status, updated) = common::request(
        &router,
        "PUT",
        &format!("/api/sources/{good_name}"),
        Some(&cookie),
        Some(json!({ "name": good_name, "kind": "directory.ldap", "config": { "allow_writes": false } })),
    ).await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["can_create_person"], false, "PUT summary: {updated}");
    let another_login = unique_login("revoked");
    let (status, _) = create_request_text(
        &router,
        &cookie,
        &good_name,
        &another_login,
        &format!("{another_login}@urm.test"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "POST must honor updated config");
}

#[tokio::test]
async fn source_capability_tracks_manifest_removal_and_schema_changes() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let package = format!("test.capability.package.{suffix}");
    let kind = format!("test.capability.kind.{suffix}");
    let name = format!("test.capability.source.{suffix}");
    common::register_provider_for_package(
        &pool,
        &package,
        &kind,
        json!({ "type": "object", "properties": { "allow_writes": { "type": "boolean" } } }),
    )
    .await;
    common::register_action(&pool, &package, "directory.create_user", json!({ "type": "object" }))
        .await;
    let (status, created) = common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({ "name": name, "kind": kind, "config": { "allow_writes": true } })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["can_create_person"], true);

    sqlx::query("delete from plugin_manifest where package = $1 and kind = 'action'")
        .bind(&package)
        .execute(&pool)
        .await
        .expect("remove the action");
    let detail = common::get_ok(&router, &format!("/api/sources/{name}"), &cookie).await;
    assert_eq!(detail["can_create_person"], false, "action removed: {detail}");

    common::register_action(&pool, &package, "directory.create_user", json!({ "type": "object" }))
        .await;
    sqlx::query("update plugin_manifest set config_schema = $2::jsonb where package = $1 and kind = 'provider'")
        .bind(&package)
        .bind(json!({ "type": "object", "properties": { "allow_writes": { "const": false } } }).to_string())
        .execute(&pool).await.expect("update the provider schema");
    let listed = common::get_ok(&router, "/api/sources", &cookie).await;
    let item = listed
        .as_array()
        .expect("list")
        .iter()
        .find(|row| row["name"] == name)
        .expect("source listed");
    assert_eq!(item["can_create_person"], false, "schema changed: {item}");
}

async fn account_count(pool: &PgPool, source_id: sqlx::types::Uuid, dn: &str) -> i64 {
    sqlx::query_scalar("select count(*) from account where source_id = $1 and external_id = $2")
        .bind(source_id)
        .bind(dn)
        .fetch_one(pool)
        .await
        .expect("account is readable")
}

async fn password_columns(
    pool: &PgPool,
    request_id: &str,
) -> (Option<Vec<u8>>, Option<Vec<u8>>, Option<i32>) {
    let row = sqlx::query(
        "select password_ciphertext, password_nonce, password_key_version \
         from person_create_request where id = $1::uuid",
    )
    .bind(request_id)
    .fetch_one(pool)
    .await
    .expect("the request row is readable");
    (row.get("password_ciphertext"), row.get("password_nonce"), row.get("password_key_version"))
}

async fn request_state(pool: &PgPool, request_id: &str) -> String {
    sqlx::query_scalar("select state from person_create_request where id = $1::uuid")
        .bind(request_id)
        .fetch_one(pool)
        .await
        .expect("the request state is readable")
}

#[tokio::test]
async fn legacy_result_fields_never_settle_a_person_request() {
    let (router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let (source, source_name) = writable_source(&pool).await;
    let login = unique_login("legacy");
    let (status, created) =
        create_request(&router, &cookie, &source_name, &login, &format!("{login}@urm.test"), None)
            .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let id = created["id"].as_str().unwrap();
    let dn = format!("uid={login},dc=example,dc=test");
    for (ok, supplied_dn, error) in [
        (true, Some(dn.as_str()), None),
        (false, None, Some("failure")),
        (false, Some(dn.as_str()), Some("failure")),
    ] {
        let (status, _) = create_result(&internal, id, ok, supplied_dn, error).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    }
    assert_eq!(request_state(&pool, id).await, "pending");
    assert_eq!(account_count(&pool, source, &dn).await, 0);
}

/// The plugin (`urm_directory_ldap.plugin.LdapUserCreateIn`) refuses DN
/// metacharacters in a name and a looser mail shape; the API must refuse the
/// same input, so a `202` always means the worker can satisfy the request.
#[tokio::test]
async fn create_rejects_names_and_mail_the_directory_plugin_would_reject() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let (source_id, source_name) = writable_source(&pool).await;

    for (given_name, surname) in [
        ("Jane,Admin", "Tester"),
        ("Jane;Admin", "Tester"),
        ("Jane", "Tester=Admin"),
        ("Jane", "Tester+Admin"),
        ("Jane\nAdmin", "Tester"),
    ] {
        let login = unique_login("dnsafe");
        let (status, body) = common::request(
            &router,
            "POST",
            "/api/people",
            Some(&cookie),
            Some(json!({
                "source_name": source_name,
                "login": login,
                "given_name": given_name,
                "surname": surname,
                "mail": format!("{login}@urm.test"),
                "password": null,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{given_name:?} / {surname:?}: {body}");
    }

    let bad_mail_login = unique_login("badmail");
    let (status, body) =
        create_request(&router, &cookie, &source_name, &bad_mail_login, "a,b@urm.test", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a comma in the mail local part: {body}");

    assert_eq!(
        request_row_count(&pool, source_id).await,
        0,
        "no plugin-rejected request is inserted"
    );
}

#[tokio::test]
async fn create_requires_the_people_create_permission() {
    let (router, pool) = common::router_and_pool().await;
    common::assert_unauthorized(&router, "POST", "/api/people").await;
    let no_permissions = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;
    common::assert_forbidden(&router, &no_permissions, "POST", "/api/people").await;

    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let (_source_id, source_name) = writable_source(&pool).await;
    let login = unique_login("perm");
    let (status, body) =
        create_request(&router, &cookie, &source_name, &login, &format!("{login}@urm.test"), None)
            .await;
    assert_eq!(status, StatusCode::ACCEPTED, "an admin may schedule the create: {body}");
}

#[tokio::test]
async fn create_validates_the_boundary() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let (_source_id, source_name) = writable_source(&pool).await;
    let login = unique_login("valid");
    let mail = format!("{login}@urm.test");
    let unknown_source = format!("test.person_create.missing.{}", common::unique_suffix());

    let cases: [(&str, &str, &str); 5] = [
        ("", &login, &mail),
        (&source_name, "", &mail),
        (&source_name, &login, "not-a-mail"),
        (&source_name, &format!("{login},x"), &mail),
        (&source_name, &format!("{login}\nx"), &mail),
    ];
    for (source, login, mail) in cases {
        let (status, body) = create_request(&router, &cookie, source, login, mail, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{source} / {login} / {mail}: {body}");
    }

    let (status, body) =
        create_request_text(&router, &cookie, &unknown_source, &login, &mail, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "unknown source name: {body}");
    assert_eq!(body, format!("no such source: {unknown_source}"), "{body}");
}

#[tokio::test]
async fn create_refuses_unwritable_source_and_a_duplicate_pending_request() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let readonly_name = format!("test.person_create.readonly.{suffix}");
    let readonly = common::insert_source_with_config(&pool, &readonly_name, json!({})).await;
    let readonly_login = unique_login("readonly");
    let (status, body) = create_request_text(
        &router,
        &cookie,
        &readonly_name,
        &readonly_login,
        &format!("{readonly_login}@urm.test"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "a read-only source refuses: {body}");
    assert_eq!(body, "source cannot create a person", "{body}");
    assert_eq!(request_row_count(&pool, readonly).await, 0, "a refused request inserts nothing");

    let (writable, writable_name) = writable_source(&pool).await;
    let duplicate_login = unique_login("duplicate");
    let duplicate_mail = format!("{duplicate_login}@urm.test");
    let (status, first) =
        create_request(&router, &cookie, &writable_name, &duplicate_login, &duplicate_mail, None)
            .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{first}");
    let (status, body) =
        create_request(&router, &cookie, &writable_name, &duplicate_login, &duplicate_mail, None)
            .await;
    assert_eq!(status, StatusCode::CONFLICT, "a second pending request conflicts: {body}");
    assert_eq!(
        request_row_count(&pool, writable).await,
        1,
        "the duplicate request is not inserted"
    );

    let spare_login = unique_login("spare");
    let (status, body) = create_request(
        &router,
        &cookie,
        &writable_name,
        &spare_login,
        &format!("{spare_login}@urm.test"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "a different login still works: {body}");
    assert_eq!(request_row_count(&pool, writable).await, 2);
}

#[tokio::test]
async fn pending_settlement_is_idempotent_without_an_admitted_operation() {
    let (router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let (_, source) = writable_source(&pool).await;
    let login = unique_login("pending");
    let (status, created) =
        create_request(&router, &cookie, &source, &login, &format!("{login}@urm.test"), None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let id = created["id"].as_str().unwrap();
    for _ in 0..2 {
        let (status, body) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &format!("/internal/people/{id}/create-result"),
            Some(INTERNAL_TOKEN),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["state"], "pending");
    }
    assert_eq!(request_state(&pool, id).await, "pending");
    assert!(find_request(&pending_creates(&internal).await, id).is_some());
}

#[tokio::test]
async fn pending_password_is_encrypted_and_retained_without_a_completion() {
    let (router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let (_source_id, source_name) = writable_source(&pool).await;
    let login = unique_login("encrypted");
    let mail = format!("{login}@urm.test");
    let password = format!("Plain-Pw-{}", common::unique_suffix());

    let (status, created) =
        create_request(&router, &cookie, &source_name, &login, &mail, Some(&password)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let request_id = created["id"].as_str().expect("id is a string").to_owned();

    let (ciphertext, nonce, key_version) = password_columns(&pool, &request_id).await;
    assert!(
        ciphertext.is_some() && nonce.is_some() && key_version.is_some(),
        "the password is stored encrypted"
    );

    let ciphertext_text: Option<String> = sqlx::query_scalar(
        "select password_ciphertext::text from person_create_request where id = $1::uuid",
    )
    .bind(&request_id)
    .fetch_one(&pool)
    .await
    .expect("the ciphertext is readable");
    assert!(
        !ciphertext_text.expect("a ciphertext is present").contains(&password),
        "the plaintext password must not appear in the stored row"
    );

    let (status, result) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/people/{request_id}/create-result"),
        Some(INTERNAL_TOKEN),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["state"], "pending");
    let (ciphertext, nonce, key_version) = password_columns(&pool, &request_id).await;
    assert!(ciphertext.is_some() && nonce.is_some() && key_version.is_some());
}

#[tokio::test]
async fn empty_create_result_validates_request_identity() {
    let (_router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool, INTERNAL_TOKEN);
    for (id, expected) in [
        ("not-a-uuid", StatusCode::BAD_REQUEST),
        ("00000000-0000-0000-0000-000000000000", StatusCode::NOT_FOUND),
    ] {
        let (status, body) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &format!("/internal/people/{id}/create-result"),
            Some(INTERNAL_TOKEN),
            json!({}),
        )
        .await;
        assert_eq!(status, expected, "{body}");
    }
}

#[tokio::test]
async fn get_request_validates_the_id_and_the_permission() {
    let (router, pool) = common::router_and_pool().await;
    let unknown = "00000000-0000-0000-0000-000000000000";
    common::assert_unauthorized(&router, "GET", &format!("/api/people/requests/{unknown}")).await;
    let no_permissions = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;
    common::assert_forbidden(
        &router,
        &no_permissions,
        "GET",
        &format!("/api/people/requests/{unknown}"),
    )
    .await;

    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let (status, body) =
        common::request(&router, "GET", "/api/people/requests/not-a-uuid", Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = common::request(
        &router,
        "GET",
        &format!("/api/people/requests/{unknown}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

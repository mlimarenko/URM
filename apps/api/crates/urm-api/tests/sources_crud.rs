//! Integration tests for `GET/POST/PUT/DELETE /api/sources` — the
//! `rbac::Guard<SourcesManage>`-guarded source CRUD, including `SecretRef`
//! validation of `config` (see `src/sources.rs`'s module doc for the
//! `_ref`-suffix convention).
//!
//! Session fabrication and `audit_event` scoping follow
//! `tests/secrets_crud.rs`'s own technique (see its header comment).

use axum::{Router, http::StatusCode};
use serde_json::json;
use sqlx::PgPool;

mod common;

#[tokio::test]
async fn group_source_choices_require_only_access_manage_and_expose_minimal_registry_data() {
    let (router, pool) = common::router_and_pool().await;
    let suffix = common::unique_suffix();
    let role = format!("group-source-choice-{suffix}");
    sqlx::query("insert into role(name) values($1)").bind(&role).execute(&pool).await.unwrap();
    sqlx::query("insert into role_permission(role_id,permission_id) select r.id,p.id from role r join permission p on p.name='access.manage' where r.name=$1")
        .bind(&role).execute(&pool).await.unwrap();
    let reader = common::authenticated_cookie(&router, &pool, &role).await;
    let denied = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let present_name = format!("choice-present-{suffix}");
    let absent_name = format!("choice-absent-{suffix}");
    let empty_name = format!("choice-empty-{suffix}");
    let mut sources = Vec::new();
    for name in [&present_name, &absent_name, &empty_name] {
        let id: sqlx::types::Uuid = sqlx::query_scalar(
            "insert into source(name,kind,config) values($1,'directory.ldap',$2) returning id",
        )
        .bind(name)
        .bind(json!({"private_setting":"not-for-choices"}))
        .fetch_one(&pool)
        .await
        .unwrap();
        sources.push(id);
    }
    sqlx::query("insert into directory_group(source_id,external_id,absent_since) values($1,'active',null),($1,'second',null),($2,'absent',now())")
        .bind(sources[0]).bind(sources[1]).execute(&pool).await.unwrap();
    let (status, body) =
        common::request(&router, "GET", "/api/sources/groups/choices", Some(&reader), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rows = body.as_array().expect("choices array");
    assert!(rows.iter().all(|row| row.as_object().is_some_and(|object| object.len() == 2
        && object.contains_key("id")
        && object.contains_key("name"))));
    let ours: Vec<_> = rows
        .iter()
        .filter(|row| row["name"].as_str().is_some_and(|name| name.ends_with(&suffix)))
        .cloned()
        .collect();
    assert_eq!(
        ours,
        vec![
            json!({"id":sources[1].to_string(),"name":absent_name}),
            json!({"id":sources[0].to_string(),"name":present_name})
        ]
    );
    assert!(!body.to_string().contains("not-for-choices"));
    assert_eq!(
        common::request(&router, "GET", "/api/sources", Some(&reader), None).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        common::request(&router, "GET", "/api/sources/groups/choices", Some(&denied), None).await.0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test(flavor = "current_thread")]
async fn listing_same_kind_sources_evaluates_each_config_independently() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    for (index, config) in [
        json!({ "allow_writes": true }),
        json!({ "allow_writes": false }),
        json!({ "allow_writes": "true" }),
        json!({ "allow_writes": true, "bind_password_ref": "missing" }),
        json!({ "allow_writes": true }),
        json!({}),
    ]
    .into_iter()
    .enumerate()
    {
        sqlx::query(
            "insert into source (name, kind, config) values ($1, 'directory.ldap', $2::jsonb)",
        )
        .bind(format!("test.catalog.{suffix}.{index}"))
        .bind(config.to_string())
        .execute(&pool)
        .await
        .expect("fixture source inserts");
    }

    let (status, body) = common::request(&router, "GET", "/api/sources", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "source list responds");
    let rows = body.as_array().expect("source list is an array");
    for (index, expected) in [true, false, false, false, true, false].into_iter().enumerate() {
        let name = format!("test.catalog.{suffix}.{index}");
        let row = rows.iter().find(|row| row["name"] == name).expect("source listed");
        assert_eq!(row["can_create_person"], expected, "{name}: {row}");
    }
}

async fn create_secret(router: &Router, cookie: &str, name: &str) {
    let (status, body) = common::request(
        router,
        "POST",
        "/api/secrets",
        Some(cookie),
        Some(json!({ "name": name, "value": "irrelevant-for-these-tests" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

/// Creates an admin-authenticated router/pool and POSTs a fresh source of
/// `kind` under a unique name — the shared setup every PUT/DELETE/GET test
/// below needs before it can act on an existing source.
async fn create_admin_source(kind: &str) -> (Router, PgPool, String, String) {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-source-{}", common::unique_suffix());
    common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({ "name": name, "kind": kind })),
    )
    .await;
    (router, pool, cookie, name)
}

#[tokio::test]
async fn post_without_sources_manage_is_forbidden_and_writes_nothing() {
    let (router, pool) = common::router_and_pool().await;
    // `urm-readonly` carries neither `sources.manage` nor `secrets.manage` (seed:
    // `migrations/0001_init.sql`).
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let name = format!("test-source-{}", common::unique_suffix());

    let (status, _body) = common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({ "name": name, "kind": "directory.ldap" })),
    )
    .await;

    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        !common::source_row_exists(&pool, &name).await,
        "a forbidden POST must not create a source"
    );
}

#[tokio::test]
async fn post_rejects_an_overlong_source_name() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-{}", "x".repeat(256));
    let (status, body) = common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({"name":name,"kind":"directory.ldap"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(!common::source_row_exists(&pool, &name).await);
}

#[tokio::test]
async fn post_creates_a_source_with_an_empty_config_by_default() {
    let (router, pool) = common::router_and_pool().await;
    // `urm-operator` carries `sources.manage` (seed).
    let cookie = common::authenticated_cookie(&router, &pool, "urm-operator").await;
    let name = format!("test-source-{}", common::unique_suffix());

    let (status, body) = common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({ "name": name, "kind": "directory.ldap" })),
    )
    .await;

    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["name"], name);
    assert!(
        body["id"].as_str().and_then(|id| id.parse::<sqlx::types::Uuid>().ok()).is_some(),
        "source id must be available for people and run filters: {body}"
    );
    assert_eq!(body["kind"], "directory.ldap");
    assert_eq!(body["config"], json!({}));
    assert!(
        body["created_at"].as_str().is_some_and(|timestamp| timestamp.ends_with('Z')),
        "created_at must be an RFC3339 UTC string: {body}"
    );
    assert!(
        body["updated_at"].as_str().is_some_and(|timestamp| timestamp.ends_with('Z')),
        "updated_at must be an RFC3339 UTC string: {body}"
    );

    assert!(
        common::audit_event_exists(&pool, "source.create", &name).await,
        "POST must record an audit_event naming the source by name"
    );
}

#[tokio::test]
async fn source_groups_return_source_scoped_membership_counts_and_no_wildcard_search() {
    let (router, pool, cookie, name) = create_admin_source("directory.ldap").await;
    let other = format!("other-{}", common::unique_suffix());
    sqlx::query("insert into source (name, kind) values ($1, 'directory.ldap')")
        .bind(&other)
        .execute(&pool)
        .await
        .expect("other source");
    let id: sqlx::types::Uuid = sqlx::query_scalar("select id from source where name = $1")
        .bind(&name)
        .fetch_one(&pool)
        .await
        .expect("source id");
    let external = "CN=Finance%_,OU=Groups,DC=example,DC=test";
    sqlx::query("insert into directory_group (source_id, external_id, attributes) values ($1, $2, '{\"name\": \"Finance%_\"}')")
        .bind(id).bind(external).execute(&pool).await.expect("group");
    let other_id: sqlx::types::Uuid = sqlx::query_scalar("select id from source where name = $1")
        .bind(&other)
        .fetch_one(&pool)
        .await
        .expect("other id");
    sqlx::query(
        "insert into directory_group (source_id, external_id) values ($1, 'CN=Finance%_,OU=Other')",
    )
    .bind(other_id)
    .execute(&pool)
    .await
    .expect("other group");
    let (status, body) = common::request(
        &router,
        "GET",
        &format!("/api/sources/{name}/groups?q=Finance%25_&limit=10"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "a group of another source must not leak: {body}");
    assert_eq!(body["items"][0]["source_id"], id.to_string());
    assert_eq!(body["items"][0]["external_id"], external);
    assert_eq!(body["items"][0]["members_count"], 0);
}

#[tokio::test]
async fn post_accepts_a_config_whose_secret_refs_all_resolve() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let secret_name = format!("test-source-secret-{}", common::unique_suffix());
    create_secret(&router, &cookie, &secret_name).await;
    let name = format!("test-source-{}", common::unique_suffix());
    let config = json!({ "bind_password_ref": secret_name });

    let (status, body) = common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({ "name": name, "kind": "directory.ldap", "config": config })),
    )
    .await;

    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["config"], config);
}

#[tokio::test]
async fn post_rejects_a_config_referencing_an_unknown_secret_and_writes_nothing() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-source-{}", common::unique_suffix());
    let missing_ref = format!("test-source-missing-secret-{}", common::unique_suffix());

    let (status, body) = common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&cookie),
        Some(json!({
            "name": name,
            "kind": "directory.ldap",
            "config": { "bind_password_ref": missing_ref },
        })),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        !common::source_row_exists(&pool, &name).await,
        "a rejected SecretRef must leave no source row behind"
    );
}

#[tokio::test]
async fn get_returns_a_source_by_name() {
    let (router, _pool, cookie, name) = create_admin_source("mail.stalwart").await;

    let (status, body) =
        common::request(&router, "GET", &format!("/api/sources/{name}"), Some(&cookie), None).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], name);
    assert_eq!(body["kind"], "mail.stalwart");
}

#[tokio::test]
async fn get_of_an_unknown_source_is_not_found() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-source-{}-never-created", common::unique_suffix());

    let (status, _body) =
        common::request(&router, "GET", &format!("/api/sources/{name}"), Some(&cookie), None).await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn put_updates_the_config_and_records_an_audit_event() {
    let (router, pool, cookie, name) = create_admin_source("directory.ldap").await;

    let secret_name = format!("test-source-secret-{}", common::unique_suffix());
    create_secret(&router, &cookie, &secret_name).await;
    let new_config = json!({ "bind_password_ref": secret_name, "base_dn": "dc=example,dc=org" });
    let (status, body) = common::request(
        &router,
        "PUT",
        &format!("/api/sources/{name}"),
        Some(&cookie),
        Some(json!({ "name": name, "kind": "directory.ldap", "config": new_config })),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["config"], new_config);
    assert!(
        common::audit_event_exists(&pool, "source.update", &name).await,
        "PUT must record an audit_event naming the source by name"
    );
}

#[tokio::test]
async fn put_with_a_body_name_that_does_not_match_the_path_is_rejected_and_makes_no_change() {
    let (router, pool, cookie, name) = create_admin_source("directory.ldap").await;

    let other_name = format!("test-source-{}", common::unique_suffix());
    let (status, body) = common::request(
        &router,
        "PUT",
        &format!("/api/sources/{name}"),
        Some(&cookie),
        Some(json!({ "name": other_name, "kind": "mail.stalwart" })),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let kind: String = sqlx::query_scalar("select kind from source where name = $1")
        .bind(&name)
        .fetch_one(&pool)
        .await
        .expect("source is readable");
    assert_eq!(kind, "directory.ldap", "a name-mismatched PUT must not change the source");
}

#[tokio::test]
async fn put_without_sources_manage_is_forbidden_and_makes_no_change() {
    let (router, pool) = common::router_and_pool().await;
    let admin_cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-source-{}", common::unique_suffix());
    common::request(
        &router,
        "POST",
        "/api/sources",
        Some(&admin_cookie),
        Some(json!({ "name": name, "kind": "directory.ldap" })),
    )
    .await;

    let auditor_cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let (status, _body) = common::request(
        &router,
        "PUT",
        &format!("/api/sources/{name}"),
        Some(&auditor_cookie),
        Some(json!({ "name": name, "kind": "mail.stalwart" })),
    )
    .await;

    assert_eq!(status, StatusCode::FORBIDDEN);
    let kind: String = sqlx::query_scalar("select kind from source where name = $1")
        .bind(&name)
        .fetch_one(&pool)
        .await
        .expect("source is readable");
    assert_eq!(kind, "directory.ldap", "a forbidden PUT must not change the source");
}

#[tokio::test]
async fn delete_removes_the_source_and_records_an_audit_event() {
    let (router, pool, cookie, name) = create_admin_source("directory.ldap").await;

    let (status, _body) =
        common::request(&router, "DELETE", &format!("/api/sources/{name}"), Some(&cookie), None)
            .await;

    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!common::source_row_exists(&pool, &name).await, "DELETE must remove the row");
    assert!(
        common::audit_event_exists(&pool, "source.delete", &name).await,
        "DELETE must record an audit_event naming the source by name"
    );
}

/// A source pinned as a grant's notice transport cannot be deleted, and the
/// refusal names the grant policy — not the person primary-source case, which
/// is a different reference and a different fix for the operator.
///
/// The guard reads the stored policy, never a provider write, so the grant is
/// seeded as a stored assignment with its accepted receipt before the router
/// runs.
#[sqlx::test]
async fn deleting_a_source_pinned_by_a_grant_notice_is_refused_with_its_own_message(pool: PgPool) {
    let suffix = common::unique_suffix();
    let pinned_name = format!("test.pinned.notice.{suffix}");
    let pinned_id = common::insert_notify_source(&pool, &pinned_name).await;

    {
        let source_id = common::insert_source_with_config(
            &pool,
            &format!("test.pinned.dir.{suffix}"),
            json!({"allow_writes": true}),
        )
        .await;
        let person_id: sqlx::types::Uuid = sqlx::query_scalar(
            "insert into person (primary_source_id, display_name) values ($1, $2) returning id",
        )
        .bind(source_id)
        .bind(format!("Pinned Person {suffix}"))
        .fetch_one(&pool)
        .await
        .expect("the person inserts");
        let account_id: sqlx::types::Uuid = sqlx::query_scalar(
            "insert into account (source_id, external_id, person_id) values ($1, $2, $3) returning id",
        )
        .bind(source_id)
        .bind(format!("pinned-{suffix}"))
        .bind(person_id)
        .fetch_one(&pool)
        .await
        .expect("the account inserts");
        let group_id: sqlx::types::Uuid = sqlx::query_scalar(
            "insert into directory_group (source_id, external_id, attributes) values ($1, $2, '{\"membership_support\":\"member_dn\"}') returning id",
        )
        .bind(source_id)
        .bind(format!("pinned-group-{suffix}"))
        .fetch_one(&pool)
        .await
        .expect("the group inserts");
        // Seed an existing assignment and its immutable notice window. This
        // source-reference test does not execute a process or a retired public mutation.
        let policy = json!({"stages": [{
            "id": "holder", "timing": {"kind": "before_expiry", "offset_seconds": 259_200},
            "source_id": pinned_id, "recipients": {"kind": "holder"},
            "subject": "Reminder", "body": "{expiry}"}]});
        sqlx::query(
            "with g as (insert into access_grant(person_id,account_id,group_id,provider_receipt,expires_at) \
             values($1,$2,$3,'{}','2099-01-01T00:00:00Z'::timestamptz) returning id,expires_at), \
             w as (insert into grant_notice_window(grant_id,expires_at,policy) \
             select id,expires_at,$4 from g returning id) \
             insert into grant_notice_stage(window_id,stage_id,position,timing_kind,offset_seconds, \
             source_id,recipients,subject,body) \
             select id,'holder',0,'before_expiry',259200,$5,'{\"kind\":\"holder\"}'::jsonb,'Reminder','{expiry}' from w",
        )
        .bind(person_id)
        .bind(account_id)
        .bind(group_id)
        .bind(policy)
        .bind(pinned_id)
        .execute(&pool)
        .await
        .expect("the existing grant notice pins its source");
    }

    let router = common::router_with_fixture_pool(pool.clone()).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;

    let (status, body) = common::request_text(
        &router,
        "DELETE",
        &format!("/api/sources/{pinned_name}"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body, "source is pinned as the notice transport for one or more grants", "{body}");
    assert!(common::source_row_exists(&pool, &pinned_name).await, "the pinned source must survive");
}

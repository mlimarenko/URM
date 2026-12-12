//! Integration tests for `POST /internal/sync/people` — the
//! bearer-token-guarded batch upsert into `account`/`directory_group`/
//! `group_membership` (`migrations/0001_init.sql`), entirely
//! separate from `rbac::Guard<P>` and from `tower-sessions`, same as
//! `tests/internal_secrets.rs`. `linking_*`/`accounts_without_*`/
//! `resending_a_batch_does_not_relink_*` cover `person` linking
//! inside the same handler.

use axum::http::StatusCode;
use serde_json::json;
use sqlx::Row as _;

#[path = "common/access_commands.rs"]
mod access_commands;
mod common;
#[path = "common/process_execution.rs"]
mod process_execution;

/// Reads `account.absent_since` for one `(source_id, external_id)` pair —
/// the assertion every absence test below needs.
async fn account_absent_since(
    pool: &sqlx::PgPool,
    source_id: sqlx::types::Uuid,
    external_id: &str,
) -> Option<time::OffsetDateTime> {
    sqlx::query_scalar("select absent_since from account where source_id = $1 and external_id = $2")
        .bind(source_id)
        .bind(external_id)
        .fetch_one(pool)
        .await
        .expect("the account row exists")
}

/// Like [`account_absent_since`], for `directory_group`.
async fn group_absent_since(
    pool: &sqlx::PgPool,
    source_id: sqlx::types::Uuid,
    external_id: &str,
) -> Option<time::OffsetDateTime> {
    sqlx::query_scalar(
        "select absent_since from directory_group where source_id = $1 and external_id = $2",
    )
    .bind(source_id)
    .bind(external_id)
    .fetch_one(pool)
    .await
    .expect("the directory_group row exists")
}

/// Like [`account_absent_since`], for `mailbox`.
async fn mailbox_absent_since(
    pool: &sqlx::PgPool,
    source_id: sqlx::types::Uuid,
    external_id: &str,
) -> Option<time::OffsetDateTime> {
    sqlx::query_scalar("select absent_since from mailbox where source_id = $1 and external_id = $2")
        .bind(source_id)
        .bind(external_id)
        .fetch_one(pool)
        .await
        .expect("the mailbox row exists")
}

/// Reads the manager a person's `person_manager` row names — `None` when the
/// person has no current manager link.
async fn person_manager_row(
    pool: &sqlx::PgPool,
    person_id: sqlx::types::Uuid,
) -> Option<sqlx::types::Uuid> {
    sqlx::query_scalar("select manager_person_id from person_manager where person_id = $1")
        .bind(person_id)
        .fetch_optional(pool)
        .await
        .expect("the person_manager row is readable")
}

const TOKEN: &str = "test-internal-worker-token-not-a-real-secret";

async fn accepted_grant(
    pool: &sqlx::PgPool,
    public: &axum::Router,
    source: sqlx::types::Uuid,
    person: sqlx::types::Uuid,
    account: sqlx::types::Uuid,
    group: sqlx::types::Uuid,
) -> sqlx::types::Uuid {
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(public, pool, "urm-admin").await;
    process_execution::managed_directory(pool, public, &cookie, actor, source, account, group)
        .await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let observed: bool = sqlx::query_scalar(
        "select exists(select 1 from group_membership where account_id=$1 and group_id=$2)",
    )
    .bind(account)
    .bind(group)
    .fetch_one(pool)
    .await
    .unwrap();
    let mut inputs = json!({"person_id":person,"account_id":account,"group_id":group,"expires_at":null,"notice_policy":{"stages":[]}});
    let action = if observed {
        inputs["accept_management"] = json!(true);
        "access.adopt"
    } else {
        "access.grant"
    };
    let (status, command) =
        access_commands::accept(pool, &internal, TOKEN, actor, action, inputs).await;
    assert_eq!(status, StatusCode::OK, "{command}");
    command["grant_ids"][0].as_str().unwrap().parse().unwrap()
}

async fn sync(
    router: &axum::Router,
    bearer: Option<&str>,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    common::request_with_bearer_and_body(router, "POST", "/internal/sync/people", bearer, body)
        .await
}

async fn sync_mailboxes(
    router: &axum::Router,
    bearer: Option<&str>,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    common::request_with_bearer_and_body(router, "POST", "/internal/sync/mailboxes", bearer, body)
        .await
}

#[sqlx::test]
async fn identity_snapshot_rename_keeps_registry_and_membership(pool: sqlx::PgPool) {
    let public = common::router_with_fixture_pool(pool.clone()).await;
    let source = common::insert_source_with_config(
        &pool,
        &format!("identity.rename.{}", common::unique_suffix()),
        json!({"allow_writes":true}),
    )
    .await;
    let router = common::internal_router(pool.clone(), TOKEN);
    let account = "11111111-1111-4111-8111-111111111111";
    let group = "22222222-2222-4222-8222-222222222222";
    let mut original = None;
    let mut original_grant = None;
    for dn in ["cn=old,dc=example", "cn=new,dc=example"] {
        let (status, body) = sync(&router, Some(TOKEN), json!({
            "source_id": source,
            "accounts": [{"external_id": account, "locator_dn": dn, "attributes": {}, "manager_external_id": null}],
            "groups": [{"external_id": group, "locator_dn": "cn=group,dc=example", "attributes": {"membership_support":"member_dn"}}],
            "memberships": [{"account_external_id": account, "group_external_id": group}]
        })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let row = sqlx::query("select a.id, a.person_id, a.locator_dn, g.id as group_id from account a join group_membership m on m.account_id=a.id join directory_group g on g.id=m.group_id where a.source_id=$1 and a.external_id=$2")
            .bind(source).bind(account).fetch_one(&pool).await.unwrap();
        assert_eq!(row.get::<String, _>("locator_dn"), dn);
        let ids = (
            row.get::<sqlx::types::Uuid, _>("id"),
            row.get::<sqlx::types::Uuid, _>("person_id"),
            row.get::<sqlx::types::Uuid, _>("group_id"),
        );
        if dn.starts_with("cn=old") {
            original = Some(ids);
            original_grant =
                Some(accepted_grant(&pool, &public, source, ids.1, ids.0, ids.2).await);
            let (status, body) = sync(&router, Some(TOKEN), json!({
                "source_id": source,
                "accounts": [{"external_id": "invalid", "locator_dn": "cn=bad", "attributes": {}, "manager_external_id": null}],
                "groups": [], "memberships": []
            })).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            let count: i64 = sqlx::query_scalar(
                "select count(*) from group_membership where account_id=$1 and group_id=$2",
            )
            .bind(ids.0)
            .bind(ids.2)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(count, 1);
        } else {
            assert_eq!(Some(ids), original);
            let grant: sqlx::types::Uuid = sqlx::query_scalar(
                "select id from access_grant where person_id=$1 and account_id=$2 and group_id=$3",
            )
            .bind(ids.1)
            .bind(ids.0)
            .bind(ids.2)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(Some(grant), original_grant);
            let count: i64 = sqlx::query_scalar("select count(*) from account where source_id=$1")
                .bind(source)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(count, 1);
        }
    }
}

#[tokio::test]
async fn identity_manager_is_linked_by_immutable_uuid_not_locator() {
    let (_router, pool) = common::router_and_pool().await;
    let source =
        common::insert_source(&pool, &format!("identity.manager.{}", common::unique_suffix()))
            .await;
    let router = common::internal_router(pool.clone(), TOKEN);
    let worker = "11111111-1111-4111-8111-111111111111";
    let manager = "22222222-2222-4222-8222-222222222222";
    let (status, body) = sync(&router, Some(TOKEN), json!({"source_id":source,
        "accounts":[
            {"external_id":worker,"locator_dn":"cn=worker,dc=example","attributes":{"manager":"cn=wrong,dc=example"},"manager_external_id":manager},
            {"external_id":manager,"locator_dn":"cn=manager,dc=example","attributes":{},"manager_external_id":null}],
        "groups":[],"memberships":[]})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let persons: Vec<sqlx::types::Uuid> =
        sqlx::query_scalar("select person_id from account where source_id=$1 order by external_id")
            .bind(source)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(persons.len(), 2);
    assert_eq!(person_manager_row(&pool, persons[0]).await, Some(persons[1]));
}

#[tokio::test]
async fn identity_invalid_or_missing_input_never_changes_snapshot() {
    let (_router, pool) = common::router_and_pool().await;
    let source =
        common::insert_source(&pool, &format!("identity.invalid.{}", common::unique_suffix()))
            .await;
    let router = common::internal_router(pool.clone(), TOKEN);
    let id = "11111111-1111-4111-8111-111111111111";
    let valid = json!({"external_id":id,"locator_dn":"cn=one,dc=example","attributes":{},"manager_external_id":null});
    let invalid = [
        json!({"locator_dn":"cn=one,dc=example","attributes":{},"manager_external_id":null}),
        json!({"external_id":id,"attributes":{},"manager_external_id":null}),
        json!({"external_id":id,"locator_dn":"cn=one,dc=example","attributes":{}}),
        json!({"external_id":"11111111-1111-4111-8111-11111111111A","locator_dn":"cn=one,dc=example","attributes":{},"manager_external_id":null}),
        json!({"external_id":id,"locator_dn":"  ","attributes":{},"manager_external_id":null}),
        json!({"external_id":id,"locator_dn":"cn=one,dc=example","attributes":[],"manager_external_id":null}),
        json!({"external_id":id,"locator_dn":"cn=one,dc=example","attributes":{},"manager_external_id":"cn=manager,dc=example"}),
    ];
    for account in invalid {
        let (status, _) = sync(
            &router,
            Some(TOKEN),
            json!({"source_id":source,"accounts":[account],"groups":[],"memberships":[]}),
        )
        .await;
        assert!(status.is_client_error(), "{status}");
    }
    let (status, _) = sync(
        &router,
        Some(TOKEN),
        json!({"source_id":source,"accounts":[valid.clone(), valid],"groups":[],"memberships":[]}),
    )
    .await;
    assert!(status.is_client_error());
    let (status, _) = sync(&router, Some(TOKEN), json!({"source_id":source,"accounts":[
        {"external_id":id,"locator_dn":"cn=one,dc=example","attributes":{},"manager_external_id":null},
        {"external_id":"22222222-2222-4222-8222-222222222222","locator_dn":"CN=one,dc=example","attributes":{},"manager_external_id":null}
    ],"groups":[],"memberships":[]})).await;
    assert!(status.is_client_error());
    let count: i64 = sqlx::query_scalar("select count(*) from account where source_id=$1")
        .bind(source)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn post_without_a_token_is_unauthorized() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id = common::insert_source(
        &pool,
        &format!("test.post_without_a_token_is_unauthorized.{}", common::unique_suffix()),
    )
    .await;

    let internal = common::internal_router(pool, TOKEN);
    let (status, _body) = sync(
        &internal,
        None,
        json!({ "source_id": source_id.to_string(), "accounts": [], "groups": [], "memberships": [] }),
    )
    .await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn post_with_the_correct_token_upserts_accounts_and_groups() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id = common::insert_source(
        &pool,
        &format!(
            "test.post_with_the_correct_token_upserts_accounts_and_groups.{}",
            common::unique_suffix()
        ),
    )
    .await;

    let internal = common::internal_router(pool.clone(), TOKEN);
    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [{ "external_id": "11111111-1111-4111-8111-111111111111", "locator_dn": "cn=alice,dc=example,dc=org", "attributes": { "mail": "alice@example.org" }, "manager_external_id": null }],
            "groups": [{ "external_id": "22222222-2222-4222-8222-222222222222", "locator_dn": "cn=admins,dc=example,dc=org", "attributes": {} }],
            "memberships": [{ "account_external_id": "11111111-1111-4111-8111-111111111111", "group_external_id": "22222222-2222-4222-8222-222222222222" }],
        }),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accounts"], 1);
    assert_eq!(body["groups"], 1);
    assert_eq!(body["memberships"], 1);

    let stored_mail: String = sqlx::query_scalar(
        "select attributes->>'mail' from account where source_id = $1 and external_id = $2",
    )
    .bind(source_id)
    .bind("11111111-1111-4111-8111-111111111111")
    .fetch_one(&pool)
    .await
    .expect("the account row exists");
    assert_eq!(stored_mail, "alice@example.org");

    let membership_count: i64 = sqlx::query_scalar(
        "select count(*) from group_membership gm \
         join account a on a.id = gm.account_id \
         join directory_group g on g.id = gm.group_id \
         where a.source_id = $1 and g.source_id = $1",
    )
    .bind(source_id)
    .fetch_one(&pool)
    .await
    .expect("the count query succeeds");
    assert_eq!(membership_count, 1);
}

#[tokio::test]
async fn resending_the_same_batch_does_not_create_duplicates() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id = common::insert_source(
        &pool,
        &format!(
            "test.resending_the_same_batch_does_not_create_duplicates.{}",
            common::unique_suffix()
        ),
    )
    .await;
    let batch = json!({
        "source_id": source_id.to_string(),
        "accounts": [{ "external_id": "11111111-1111-4111-8111-111111111111", "locator_dn": "cn=bob,dc=example,dc=org", "attributes": {}, "manager_external_id": null }],
        "groups": [{ "external_id": "22222222-2222-4222-8222-222222222222", "locator_dn": "cn=members,dc=example,dc=org", "attributes": {} }],
        "memberships": [{ "account_external_id": "11111111-1111-4111-8111-111111111111", "group_external_id": "22222222-2222-4222-8222-222222222222" }],
    });

    let internal = common::internal_router(pool.clone(), TOKEN);
    let (first_status, first_body) = sync(&internal, Some(TOKEN), batch.clone()).await;
    assert_eq!(first_status, StatusCode::OK, "{first_body}");
    let (second_status, second_body) = sync(&internal, Some(TOKEN), batch).await;
    assert_eq!(second_status, StatusCode::OK, "{second_body}");

    let account_count: i64 =
        sqlx::query_scalar("select count(*) from account where source_id = $1")
            .bind(source_id)
            .fetch_one(&pool)
            .await
            .expect("the count query succeeds");
    assert_eq!(account_count, 1, "resending the batch must not duplicate the account row");

    let group_count: i64 =
        sqlx::query_scalar("select count(*) from directory_group where source_id = $1")
            .bind(source_id)
            .fetch_one(&pool)
            .await
            .expect("the count query succeeds");
    assert_eq!(group_count, 1, "resending the batch must not duplicate the group row");

    let membership_count: i64 = sqlx::query_scalar(
        "select count(*) from group_membership gm \
         join account a on a.id = gm.account_id \
         where a.source_id = $1",
    )
    .bind(source_id)
    .fetch_one(&pool)
    .await
    .expect("the count query succeeds");
    assert_eq!(membership_count, 1, "resending the batch must not duplicate the membership row");
}

#[tokio::test]
async fn a_membership_referencing_an_account_outside_the_batch_is_rejected() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id = common::insert_source(
        &pool,
        &format!(
            "test.a_membership_referencing_an_account_outside_the_batch_is_rejected.{}",
            common::unique_suffix()
        ),
    )
    .await;

    let internal = common::internal_router(pool.clone(), TOKEN);
    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [],
            "groups": [{ "external_id": "22222222-2222-4222-8222-222222222222", "locator_dn": "cn=admins,dc=example,dc=org", "attributes": {} }],
            "memberships": [{ "account_external_id": "11111111-1111-4111-8111-111111111111", "group_external_id": "22222222-2222-4222-8222-222222222222" }],
        }),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // Scoped to this test's own `source_id`, not a bare `count(*)`: every
    // `#[tokio::test]` in this binary runs concurrently against the same
    // shared database (`tests/internal_secrets.rs`'s module doc), so an
    // unscoped count would race other tests' rows.
    let group_persisted: bool =
        sqlx::query_scalar("select exists(select 1 from directory_group where source_id = $1)")
            .bind(source_id)
            .fetch_one(&pool)
            .await
            .expect("the exists query succeeds");
    assert!(!group_persisted, "a rejected batch must not persist the group");
}

#[tokio::test]
async fn membership_cannot_reference_a_previously_synced_object_omitted_from_snapshot() {
    let (_router, pool) = common::router_and_pool().await;
    let source =
        common::insert_source(&pool, &format!("snapshot.references.{}", common::unique_suffix()))
            .await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let account = "11111111-1111-4111-8111-111111111111";
    let group = "22222222-2222-4222-8222-222222222222";
    let member = json!({"account_external_id":account,"group_external_id":group});
    let account_record = json!({"external_id":account,"locator_dn":"cn=account,dc=test","attributes":{"name":"original"},"manager_external_id":null});
    let group_record = json!({"external_id":group,"locator_dn":"cn=group,dc=test","attributes":{"name":"original"}});
    let (status, body) = sync(&internal, Some(TOKEN), json!({"source_id":source,"accounts":[account_record.clone()],"groups":[group_record.clone()],"memberships":[member.clone()]})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut changed_account = account_record;
    changed_account["attributes"]["name"] = json!("changed");
    let mut changed_group = group_record;
    changed_group["attributes"]["name"] = json!("changed");
    for (accounts, groups) in
        [(json!([]), json!([changed_group])), (json!([changed_account]), json!([]))]
    {
        let (status, body) = sync(&internal, Some(TOKEN), json!({"source_id":source,"accounts":accounts,"groups":groups,"memberships":[member.clone()]})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let intact: bool = sqlx::query_scalar("select exists(select 1 from account a join group_membership m on m.account_id=a.id join directory_group g on g.id=m.group_id where a.source_id=$1 and a.external_id=$2 and g.external_id=$3 and a.absent_since is null and g.absent_since is null and a.attributes->>'name'='original' and g.attributes->>'name'='original')")
            .bind(source).bind(account).bind(group).fetch_one(&pool).await.unwrap();
        assert!(intact, "the rejected snapshot must not alter registry or membership");
    }
}

#[tokio::test]
async fn linking_by_attribute_value_across_sources_creates_one_person() {
    let (_router, pool) = common::router_and_pool().await;
    let suffix = common::unique_suffix();
    let source_a = common::insert_source_with_config(
        &pool,
        &format!("test.linking_a.{suffix}"),
        json!({ "person_match_key": "mail", "person_display_name_key": "displayName" }),
    )
    .await;
    let source_b = common::insert_source_with_config(
        &pool,
        &format!("test.linking_b.{suffix}"),
        json!({ "person_match_key": "address" }),
    )
    .await;

    // The identity value must be unique to this test *run*, not just this
    // test's name: `find_linked_person` deliberately matches across every
    // source, so a fixed literal would collide with the same test's own
    // leftovers from an earlier `cargo test` invocation against a reused
    // database, exactly the shared-database hazard `tests/common/mod.rs`'s
    // `unique_suffix` exists for.
    let shared_value = format!("shared-{suffix}@example.org");

    let internal = common::internal_router(pool.clone(), TOKEN);
    let (status_a, body_a) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_a.to_string(),
            "accounts": [{
                "external_id": "11111111-1111-4111-8111-111111111111", "locator_dn": "cn=alice,dc=example", "manager_external_id": null,
                "attributes": { "mail": shared_value, "displayName": "Alice A" },
            }],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status_a, StatusCode::OK, "{body_a}");

    let (status_b, body_b) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_b.to_string(),
            "accounts": [{
                "external_id": "22222222-2222-4222-8222-222222222222", "locator_dn": "cn=alice,dc=example", "manager_external_id": null,
                "attributes": { "address": shared_value },
            }],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status_b, StatusCode::OK, "{body_b}");

    let person_a: sqlx::types::Uuid = sqlx::query_scalar(
        "select person_id from account where source_id = $1 and external_id = '11111111-1111-4111-8111-111111111111'",
    )
    .bind(source_a)
    .fetch_one(&pool)
    .await
    .expect("account a has a person_id");
    let person_b: sqlx::types::Uuid = sqlx::query_scalar(
        "select person_id from account where source_id = $1 and external_id = '22222222-2222-4222-8222-222222222222'",
    )
    .bind(source_b)
    .fetch_one(&pool)
    .await
    .expect("account b has a person_id");
    assert_eq!(person_a, person_b, "matching mail/address values must link into one person");

    let display_name: String = sqlx::query_scalar("select display_name from person where id = $1")
        .bind(person_a)
        .fetch_one(&pool)
        .await
        .expect("the person row exists");
    assert_eq!(display_name, "Alice A");

    let primary_source_id: sqlx::types::Uuid =
        sqlx::query_scalar("select primary_source_id from person where id = $1")
            .bind(person_a)
            .fetch_one(&pool)
            .await
            .expect("the person row exists");
    assert_eq!(primary_source_id, source_a, "the person is created from its first source");
}

#[sqlx::test]
async fn identity_reused_dn_and_login_cannot_relink_through_secondary_source(pool: sqlx::PgPool) {
    let public = common::router_with_fixture_pool(pool.clone()).await;
    let suffix = common::unique_suffix();
    let config = json!({"person_match_key": "login", "allow_writes":true});
    let source =
        common::insert_source_with_config(&pool, &format!("reuse-a-{suffix}"), config.clone())
            .await;
    let secondary =
        common::insert_source_with_config(&pool, &format!("reuse-b-{suffix}"), config).await;
    let router = common::internal_router(pool.clone(), TOKEN);
    let login = format!("reuse-{suffix}");
    let mut original_grant = None;
    for (source_id, external_id) in [
        (source, "11111111-1111-4111-8111-111111111111"),
        (secondary, "22222222-2222-4222-8222-222222222222"),
        (source, "33333333-3333-4333-8333-333333333333"),
    ] {
        let (status, body) = sync(
            &router,
            Some(TOKEN),
            json!({
                "source_id": source_id.to_string(),
                "accounts": [{"external_id": external_id, "locator_dn":"cn=reused,dc=example", "attributes": {"login": login}, "manager_external_id": null}],
                "groups": [], "memberships": []
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        if external_id == "11111111-1111-4111-8111-111111111111" {
            let group: sqlx::types::Uuid = sqlx::query_scalar("insert into directory_group(source_id,external_id,locator_dn,attributes) values($1,'44444444-4444-4444-8444-444444444444','cn=history,dc=example','{\"membership_support\":\"member_dn\"}') returning id")
                .bind(source).fetch_one(&pool).await.unwrap();
            let (account, person): (sqlx::types::Uuid, sqlx::types::Uuid) = sqlx::query_as(
                "select id,person_id from account where source_id=$1 and external_id=$2",
            )
            .bind(source)
            .bind(external_id)
            .fetch_one(&pool)
            .await
            .unwrap();
            original_grant =
                Some(accepted_grant(&pool, &public, source, person, account, group).await);
        }
    }
    let people: Vec<(String, sqlx::types::Uuid)> = sqlx::query_as(
        "select external_id, person_id from account where source_id=$1 order by external_id",
    )
    .bind(source)
    .fetch_all(&pool)
    .await
    .expect("accounts retain person links");
    assert_eq!(people.len(), 2);
    assert_ne!(people[0].1, people[1].1, "a replacement cannot inherit the old person");
    let secondary_person: sqlx::types::Uuid = sqlx::query_scalar(
        "select person_id from account where source_id=$1 and external_id='22222222-2222-4222-8222-222222222222'",
    )
    .bind(secondary)
    .fetch_one(&pool)
    .await
    .expect("secondary person exists");
    assert_eq!(secondary_person, people[0].1, "secondary source is linked to the original");
    let grant_person: sqlx::types::Uuid =
        sqlx::query_scalar("select person_id from access_grant where id=$1")
            .bind(original_grant.unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(grant_person, people[0].1, "replacement must not inherit grant history");
}

#[tokio::test]
async fn accounts_without_a_matching_value_get_separate_persons() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id = common::insert_source_with_config(
        &pool,
        &format!("test.no_match.{}", common::unique_suffix()),
        json!({ "person_match_key": "mail" }),
    )
    .await;

    let internal = common::internal_router(pool.clone(), TOKEN);
    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [
                { "external_id": "11111111-1111-4111-8111-111111111111", "locator_dn": "cn=one,dc=example", "attributes": {}, "manager_external_id": null },
                { "external_id": "22222222-2222-4222-8222-222222222222", "locator_dn": "cn=two,dc=example", "attributes": {}, "manager_external_id": null },
            ],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let person_1: sqlx::types::Uuid = sqlx::query_scalar(
        "select person_id from account where source_id = $1 and external_id = '11111111-1111-4111-8111-111111111111'",
    )
    .bind(source_id)
    .fetch_one(&pool)
    .await
    .expect("account 1 has a person_id");
    let person_2: sqlx::types::Uuid = sqlx::query_scalar(
        "select person_id from account where source_id = $1 and external_id = '22222222-2222-4222-8222-222222222222'",
    )
    .bind(source_id)
    .fetch_one(&pool)
    .await
    .expect("account 2 has a person_id");
    assert_ne!(
        person_1, person_2,
        "two accounts with no value for the configured match key must not merge into one person"
    );
}

#[tokio::test]
async fn resending_a_batch_does_not_relink_or_duplicate_the_person() {
    let (_router, pool) = common::router_and_pool().await;
    let suffix = common::unique_suffix();
    let source_id = common::insert_source_with_config(
        &pool,
        &format!("test.resend_person.{suffix}"),
        json!({ "person_match_key": "mail" }),
    )
    .await;
    // Unique per run, same reason as `linking_by_attribute_value_across_
    // sources_creates_one_person`'s `shared_value`.
    let batch = json!({
        "source_id": source_id.to_string(),
        "accounts": [{
            "external_id": "11111111-1111-4111-8111-111111111111", "locator_dn": "cn=resend,dc=example", "manager_external_id": null,
            "attributes": { "mail": format!("resend-{suffix}@example.org") },
        }],
        "groups": [],
        "memberships": [],
    });

    let internal = common::internal_router(pool.clone(), TOKEN);
    let (first_status, first_body) = sync(&internal, Some(TOKEN), batch.clone()).await;
    assert_eq!(first_status, StatusCode::OK, "{first_body}");
    let first_person: sqlx::types::Uuid = sqlx::query_scalar(
        "select person_id from account where source_id = $1 and external_id = '11111111-1111-4111-8111-111111111111'",
    )
    .bind(source_id)
    .fetch_one(&pool)
    .await
    .expect("account has a person_id after the first sync");

    let (second_status, second_body) = sync(&internal, Some(TOKEN), batch).await;
    assert_eq!(second_status, StatusCode::OK, "{second_body}");
    let second_person: sqlx::types::Uuid = sqlx::query_scalar(
        "select person_id from account where source_id = $1 and external_id = '11111111-1111-4111-8111-111111111111'",
    )
    .bind(source_id)
    .fetch_one(&pool)
    .await
    .expect("account has a person_id after the second sync");
    assert_eq!(first_person, second_person, "resending must not re-link an already-linked account");

    let person_count: i64 =
        sqlx::query_scalar("select count(*) from person where primary_source_id = $1")
            .bind(source_id)
            .fetch_one(&pool)
            .await
            .expect("the count query succeeds");
    assert_eq!(person_count, 1, "resending the batch must not create a second person");
}

#[tokio::test]
async fn a_conventional_display_name_attribute_is_used_without_a_configured_key() {
    // No `person_display_name_key` in this source's config — the sync's
    // directory plugins now send the conventional `display_name` attribute
    // regardless, and `resolve_person_id` must fall back to it before
    // `external_id`.
    let (_router, pool) = common::router_and_pool().await;
    let source_id = common::insert_source(
        &pool,
        &format!("test.conventional_display_name.{}", common::unique_suffix()),
    )
    .await;

    let internal = common::internal_router(pool.clone(), TOKEN);
    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [{
                "external_id": "11111111-1111-4111-8111-111111111111", "locator_dn": "uid=alice,ou=People,dc=example,dc=org", "manager_external_id": null,
                "attributes": { "display_name": "Alice Anderson" },
            }],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let person_id: sqlx::types::Uuid = sqlx::query_scalar(
        "select person_id from account where source_id = $1 and external_id = '11111111-1111-4111-8111-111111111111'",
    )
    .bind(source_id)
    .fetch_one(&pool)
    .await
    .expect("account has a person_id");
    let display_name: String = sqlx::query_scalar("select display_name from person where id = $1")
        .bind(person_id)
        .fetch_one(&pool)
        .await
        .expect("the person row exists");
    assert_eq!(display_name, "Alice Anderson");
}

#[tokio::test]
async fn an_account_without_the_conventional_attribute_falls_back_to_external_id() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id = common::insert_source(
        &pool,
        &format!("test.no_display_name_at_all.{}", common::unique_suffix()),
    )
    .await;

    let internal = common::internal_router(pool.clone(), TOKEN);
    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [{
                "external_id": "11111111-1111-4111-8111-111111111111", "locator_dn": "uid=bob,ou=People,dc=example,dc=org", "manager_external_id": null,
                "attributes": {},
            }],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let person_id: sqlx::types::Uuid = sqlx::query_scalar(
        "select person_id from account where source_id = $1 and external_id = '11111111-1111-4111-8111-111111111111'",
    )
    .bind(source_id)
    .fetch_one(&pool)
    .await
    .expect("account has a person_id");
    let display_name: String = sqlx::query_scalar("select display_name from person where id = $1")
        .bind(person_id)
        .fetch_one(&pool)
        .await
        .expect("the person row exists");
    assert_eq!(display_name, "11111111-1111-4111-8111-111111111111");
}

#[tokio::test]
async fn an_unknown_source_id_is_rejected() {
    let (_router, pool) = common::router_and_pool().await;
    let unknown_source_id = "00000000-0000-0000-0000-000000000000";

    let internal = common::internal_router(pool, TOKEN);
    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({ "source_id": unknown_source_id, "accounts": [{ "external_id": "11111111-1111-4111-8111-111111111111", "locator_dn": "cn=x,dc=example", "attributes": {}, "manager_external_id": null }], "groups": [], "memberships": [] }),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn a_later_sync_refreshes_the_display_name_of_an_existing_person() {
    // Человек, заведённый когда каталог ещё не присылал имя, должен получить
    // его на следующей синхронизации, а не остаться навсегда со своим DN.
    let (_router, pool) = common::router_and_pool().await;
    let suffix = common::unique_suffix();
    let source_id = common::insert_source_with_config(
        &pool,
        &format!("test.display_name_refresh.{suffix}"),
        serde_json::json!({ "person_match_key": "login" }),
    )
    .await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let external_id = "11111111-1111-4111-8111-111111111111";

    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [{ "external_id": external_id, "locator_dn": "uid=bob,dc=example", "attributes": { "login": "bob" }, "manager_external_id": null }],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [{
                "external_id": external_id,
                "locator_dn": "uid=bob,dc=example", "manager_external_id": null,
                "attributes": { "login": "bob", "display_name": "Bob Brown" },
            }],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let display_name: String = sqlx::query_scalar(
        "select p.display_name from person p join account a on a.person_id = p.id \
         where a.source_id = $1 and a.external_id = $2",
    )
    .bind(source_id)
    .bind(external_id)
    .fetch_one(&pool)
    .await
    .expect("the person row exists");
    assert_eq!(display_name, "Bob Brown");
}

/// The cross-source name-priority rule: only the person's
/// `primary_source_id` may refresh its display name; a secondary source may
/// only fill an empty name. Without the fix, the secondary source's weaker
/// attribute («alice») overwrote the primary's «Alice Anderson» on every
/// sync of the secondary source.
#[tokio::test]
async fn a_secondary_source_cannot_rename_a_person_the_primary_named() {
    let (_router, pool) = common::router_and_pool().await;
    let suffix = common::unique_suffix();
    let primary = common::insert_source_with_config(
        &pool,
        &format!("test.name_primary.{suffix}"),
        json!({ "person_match_key": "mail", "person_display_name_key": "displayName" }),
    )
    .await;
    let secondary = common::insert_source_with_config(
        &pool,
        &format!("test.name_secondary.{suffix}"),
        json!({ "person_match_key": "address" }),
    )
    .await;
    let shared_value = format!("name-priority-{suffix}@example.org");
    let internal = common::internal_router(pool.clone(), TOKEN);

    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": primary.to_string(),
            "accounts": [{
                "external_id": "11111111-1111-4111-8111-111111111111", "locator_dn": "cn=primary,dc=example", "manager_external_id": null,
                "attributes": { "mail": shared_value, "displayName": "Alice Anderson" },
            }],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // The secondary source links into the same person (same identity value)
    // and brings a weaker name of its own.
    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": secondary.to_string(),
            "accounts": [{
                "external_id": "22222222-2222-4222-8222-222222222222", "locator_dn": "cn=secondary,dc=example", "manager_external_id": null,
                "attributes": { "address": shared_value, "display_name": "alice" },
            }],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let display_name: String = sqlx::query_scalar(
        "select p.display_name from person p join account a on a.person_id = p.id \
         where a.source_id = $1 and a.external_id = '11111111-1111-4111-8111-111111111111'",
    )
    .bind(primary)
    .fetch_one(&pool)
    .await
    .expect("the person row exists");
    assert_eq!(
        display_name, "Alice Anderson",
        "a non-primary source must not rename a person whose name the primary source set"
    );
}

/// Batches of the same source serialize on a per-source advisory
/// lock, so two syncs racing on one source cannot both read "no linked
/// person" for the same identity value and create two. Without the lock both
/// transactions resolve concurrently against each other's uncommitted rows
/// and each creates its own person.
#[tokio::test]
async fn two_concurrent_ldap_accounts_do_not_share_a_person_by_login() {
    let (_router, pool) = common::router_and_pool().await;
    let suffix = common::unique_suffix();
    let source_id = common::insert_source_with_config(
        &pool,
        &format!("test.concurrent_same_source.{suffix}"),
        json!({ "person_match_key": "mail" }),
    )
    .await;
    let shared_value = format!("concurrent-{suffix}@example.org");
    let internal = common::internal_router(pool.clone(), TOKEN);

    // The pool must hand both syncs an idle connection instantly, or the
    // second sync's connection setup (~20ms) would let the first sync finish
    // first and the race below would never overlap. Warm the pool with
    // concurrent trivial queries so both syncs start in lockstep.
    let (w1, w2, w3, w4) = tokio::join!(
        sqlx::query("select 1").execute(&pool),
        sqlx::query("select 1").execute(&pool),
        sqlx::query("select 1").execute(&pool),
        sqlx::query("select 1").execute(&pool),
    );
    w1.expect("warm query succeeds");
    w2.expect("warm query succeeds");
    w3.expect("warm query succeeds");
    w4.expect("warm query succeeds");

    // A shared mutable match value does not prove two LDAP identities equal.
    let (result_a, result_b) = tokio::join!(
        sync(
            &internal,
            Some(TOKEN),
            json!({
                "source_id": source_id.to_string(),
                "accounts": [{ "external_id": "11111111-1111-4111-8111-111111111111", "locator_dn": "cn=a,dc=example", "manager_external_id": null, "attributes": { "mail": shared_value } }],
                "groups": [],
                "memberships": [],
            }),
        ),
        sync(
            &internal,
            Some(TOKEN),
            json!({
                "source_id": source_id.to_string(),
                "accounts": [{ "external_id": "22222222-2222-4222-8222-222222222222", "locator_dn": "cn=b,dc=example", "manager_external_id": null, "attributes": { "mail": shared_value } }],
                "groups": [],
                "memberships": [],
            }),
        ),
    );
    assert_eq!(result_a.0, StatusCode::OK, "{:?}", result_a.1);
    assert_eq!(result_b.0, StatusCode::OK, "{:?}", result_b.1);

    let person_a: sqlx::types::Uuid = sqlx::query_scalar(
        "select person_id from account where source_id = $1 and external_id = '11111111-1111-4111-8111-111111111111'",
    )
    .bind(source_id)
    .fetch_one(&pool)
    .await
    .expect("account a has a person_id");
    let person_b: sqlx::types::Uuid = sqlx::query_scalar(
        "select person_id from account where source_id = $1 and external_id = '22222222-2222-4222-8222-222222222222'",
    )
    .bind(source_id)
    .fetch_one(&pool)
    .await
    .expect("account b has a person_id");
    assert_ne!(person_a, person_b, "distinct LDAP accounts must not share a person by login");

    let person_count: i64 =
        sqlx::query_scalar("select count(distinct person_id) from account where source_id = $1")
            .bind(source_id)
            .fetch_one(&pool)
            .await
            .expect("the count query succeeds");
    assert_eq!(person_count, 2, "distinct LDAP accounts must retain separate people");
}

/// The cross-source half of the same race. Two *different* sources
/// syncing the same identity value concurrently have different per-source
/// locks, so the per-source lock cannot serialize them — the value-keyed
/// advisory lock inside `resolve_person_id` must. Without it both sources
/// resolve the value to nobody and each creates its own person.
#[tokio::test]
async fn two_concurrent_cross_source_syncs_with_one_match_value_create_one_person() {
    let (_router, pool) = common::router_and_pool().await;
    let suffix = common::unique_suffix();
    let source_a = common::insert_source_with_config(
        &pool,
        &format!("test.concurrent_cross_a.{suffix}"),
        json!({ "person_match_key": "mail" }),
    )
    .await;
    let source_b = common::insert_source_with_config(
        &pool,
        &format!("test.concurrent_cross_b.{suffix}"),
        json!({ "person_match_key": "address" }),
    )
    .await;
    let shared_value = format!("concurrent-cross-{suffix}@example.org");
    let internal = common::internal_router(pool.clone(), TOKEN);

    let (w1, w2, w3, w4) = tokio::join!(
        sqlx::query("select 1").execute(&pool),
        sqlx::query("select 1").execute(&pool),
        sqlx::query("select 1").execute(&pool),
        sqlx::query("select 1").execute(&pool),
    );
    w1.expect("warm query succeeds");
    w2.expect("warm query succeeds");
    w3.expect("warm query succeeds");
    w4.expect("warm query succeeds");

    let (result_a, result_b) = tokio::join!(
        sync(
            &internal,
            Some(TOKEN),
            json!({
                "source_id": source_a.to_string(),
                "accounts": [{ "external_id": "11111111-1111-4111-8111-111111111111", "locator_dn": "cn=a,dc=example", "manager_external_id": null, "attributes": { "mail": shared_value } }],
                "groups": [],
                "memberships": [],
            }),
        ),
        sync(
            &internal,
            Some(TOKEN),
            json!({
                "source_id": source_b.to_string(),
                "accounts": [{ "external_id": "22222222-2222-4222-8222-222222222222", "locator_dn": "cn=b,dc=example", "manager_external_id": null, "attributes": { "address": shared_value } }],
                "groups": [],
                "memberships": [],
            }),
        ),
    );
    assert_eq!(result_a.0, StatusCode::OK, "{:?}", result_a.1);
    assert_eq!(result_b.0, StatusCode::OK, "{:?}", result_b.1);

    let person_a: sqlx::types::Uuid = sqlx::query_scalar(
        "select person_id from account where source_id = $1 and external_id = '11111111-1111-4111-8111-111111111111'",
    )
    .bind(source_a)
    .fetch_one(&pool)
    .await
    .expect("account a has a person_id");
    let person_b: sqlx::types::Uuid = sqlx::query_scalar(
        "select person_id from account where source_id = $1 and external_id = '22222222-2222-4222-8222-222222222222'",
    )
    .bind(source_b)
    .fetch_one(&pool)
    .await
    .expect("account b has a person_id");
    assert_eq!(person_a, person_b, "matching values across sources must link into one person");

    let person_count: i64 = sqlx::query_scalar(
        "select count(distinct p.id) from person p \
         join account a on a.person_id = p.id \
         where a.source_id = $1 or a.source_id = $2",
    )
    .bind(source_a)
    .bind(source_b)
    .fetch_one(&pool)
    .await
    .expect("the count query succeeds");
    assert_eq!(
        person_count, 1,
        "two concurrent cross-source syncs with one identity value must create one person, not two"
    );
}

/// The measured production defect: an account deleted from the
/// directory stayed in URM forever because `sync_people` only ever upserted.
/// A later batch that no longer names a previously-synced account must
/// stamp `absent_since` on it, in the same transaction as the upsert of
/// whatever the batch *does* still contain.
#[tokio::test]
async fn a_later_batch_without_a_previously_synced_account_marks_it_absent() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id = common::insert_source(
        &pool,
        &format!("test.absent_marks_account.{}", common::unique_suffix()),
    )
    .await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let stays = "11111111-1111-4111-8111-111111111111";
    let leaves = "22222222-2222-4222-8222-222222222222";

    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [
                { "external_id": stays, "locator_dn": "cn=carol,dc=example", "attributes": {}, "manager_external_id": null },
                { "external_id": leaves, "locator_dn": "cn=dave,dc=example", "attributes": {}, "manager_external_id": null },
            ],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(account_absent_since(&pool, source_id, stays).await.is_none());
    assert!(account_absent_since(&pool, source_id, leaves).await.is_none());

    // The directory's next snapshot no longer lists `leaves` at all — not
    // even a group-less, attribute-less entry, exactly like the two LDAP
    // accounts the defect was measured against.
    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [{ "external_id": stays, "locator_dn": "cn=carol,dc=example", "attributes": {}, "manager_external_id": null }],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    assert!(
        account_absent_since(&pool, source_id, leaves).await.is_some(),
        "an account missing from a later batch must be marked absent"
    );
    assert!(
        account_absent_since(&pool, source_id, stays).await.is_none(),
        "an account the batch still names must stay live"
    );
}

/// The other half of the same defect: an account that reappears in a later
/// batch (re-provisioned, or a sync that had dropped it by mistake) must
/// have its absence mark cleared, not kept forever once set.
#[tokio::test]
async fn a_batch_naming_a_previously_absent_account_again_clears_the_mark() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id = common::insert_source(
        &pool,
        &format!("test.absent_clears_account.{}", common::unique_suffix()),
    )
    .await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let external_id = "11111111-1111-4111-8111-111111111111";

    let (status, _) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [{ "external_id": external_id, "locator_dn": "cn=erin,dc=example", "attributes": {}, "manager_external_id": null }],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Second batch: gone.
    let (status, _) = sync(
        &internal,
        Some(TOKEN),
        json!({ "source_id": source_id.to_string(), "accounts": [], "groups": [], "memberships": [] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(account_absent_since(&pool, source_id, external_id).await.is_some());

    // Third batch: back.
    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [{ "external_id": external_id, "locator_dn": "cn=erin,dc=example", "attributes": {}, "manager_external_id": null }],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    assert!(
        account_absent_since(&pool, source_id, external_id).await.is_none(),
        "an account named again after being marked absent must have the mark cleared"
    );
}

/// A batch with a membership referencing objects outside the snapshot must not
/// change absence marks. Otherwise a
/// worker retrying a transiently-failing batch would watch every other
/// account of the same source get wrongly marked absent on the failed
/// attempt, then un-marked again on the retry that actually succeeds.
#[tokio::test]
async fn a_batch_with_missing_references_marks_nothing_absent() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id =
        common::insert_source(&pool, &format!("test.absent_rollback.{}", common::unique_suffix()))
            .await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let survivor = "11111111-1111-4111-8111-111111111111";

    let (status, _) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [{ "external_id": survivor, "locator_dn": "cn=frank,dc=example", "attributes": {}, "manager_external_id": null }],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // This batch omits `survivor` (which would otherwise get marked absent)
    // and fails on an unresolvable membership reference.
    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [],
            "groups": [],
            "memberships": [{
                "account_external_id": "22222222-2222-4222-8222-222222222222",
                "group_external_id": "33333333-3333-4333-8333-333333333333",
            }],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    assert!(
        account_absent_since(&pool, source_id, survivor).await.is_none(),
        "a rolled-back batch must not leave any account marked absent"
    );
}

/// Same absence treatment for `directory_group` as for `account` — the task
/// explicitly requires it, and the sweep is a separate query
/// (`mark_absent_groups`) that could silently diverge from the account one.
#[tokio::test]
async fn a_later_batch_without_a_previously_synced_group_marks_it_absent() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id = common::insert_source(
        &pool,
        &format!("test.absent_marks_group.{}", common::unique_suffix()),
    )
    .await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let group_external_id = "11111111-1111-4111-8111-111111111111";

    let (status, _) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [],
            "groups": [{ "external_id": group_external_id, "locator_dn": "cn=finance,dc=example", "attributes": {} }],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(group_absent_since(&pool, source_id, group_external_id).await.is_none());

    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({ "source_id": source_id.to_string(), "accounts": [], "groups": [], "memberships": [] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    assert!(
        group_absent_since(&pool, source_id, group_external_id).await.is_some(),
        "a group missing from a later batch must be marked absent"
    );
}

/// `POST /internal/sync/mailboxes` upserts by `(source_id, external_id)`,
/// exactly like the account path: re-sending a batch after a dropped response
/// must refresh the row, not grow the table, and the returned count is how
/// many mailboxes the batch named.
#[tokio::test]
async fn mailboxes_resend_updates_without_duplicating() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id =
        common::insert_source(&pool, &format!("test.sync_mailboxes.{}", common::unique_suffix()))
            .await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let external_id = "mbox-resend";

    let (status, first) = sync_mailboxes(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "mailboxes": [{
                "external_id": external_id,
                "address": "first@example.org",
                "enabled": true,
                "quota_bytes": 2048,
                "used_bytes": 12,
            }],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["mailboxes"], 1);

    // A retry with drifted contents must update the same row.
    let (status, second) = sync_mailboxes(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "mailboxes": [{
                "external_id": external_id,
                "address": "second@example.org",
                "enabled": false,
                "quota_bytes": null,
                "used_bytes": 99,
            }],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["mailboxes"], 1);

    let row = sqlx::query(
        "select address, enabled, quota_bytes, used_bytes from mailbox \
         where source_id = $1 and external_id = $2",
    )
    .bind(source_id)
    .bind(external_id)
    .fetch_one(&pool)
    .await
    .expect("the mailbox row exists");
    assert_eq!(row.get::<String, _>("address"), "second@example.org");
    assert!(!row.get::<bool, _>("enabled"));
    assert_eq!(row.get::<Option<i64>, _>("quota_bytes"), None);
    assert_eq!(row.get::<Option<i64>, _>("used_bytes"), Some(99));

    let count: i64 = sqlx::query_scalar("select count(*) from mailbox where source_id = $1")
        .bind(source_id)
        .fetch_one(&pool)
        .await
        .expect("the count query succeeds");
    assert_eq!(count, 1, "resending the batch must not duplicate the mailbox row");
}

#[tokio::test]
async fn mailboxes_with_an_unknown_source_are_rejected() {
    let (_router, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool, TOKEN);

    let (status, body) = sync_mailboxes(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": "00000000-0000-0000-0000-000000000000",
            "mailboxes": [{
                "external_id": "mbox",
                "address": "nobody@example.org",
                "enabled": true,
                "quota_bytes": null,
                "used_bytes": null,
            }],
        }),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) = sync_mailboxes(
        &internal,
        Some(TOKEN),
        json!({ "source_id": "not-a-uuid", "mailboxes": [] }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

/// The mailbox mirror's absence sweep, the same shape as the account one
/// (`mark_absent_accounts`): a mailbox a later batch omits is marked absent,
/// not deleted, in the same transaction as the upsert of what the batch does
/// still contain.
#[tokio::test]
async fn a_later_batch_without_a_previously_synced_mailbox_marks_it_absent() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id = common::insert_source(
        &pool,
        &format!("test.absent_marks_mailbox.{}", common::unique_suffix()),
    )
    .await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let stays = "mbox-stays";
    let leaves = "mbox-leaves";

    let (status, body) = sync_mailboxes(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "mailboxes": [
                { "external_id": stays, "address": "stays@example.org", "enabled": true, "quota_bytes": null, "used_bytes": null },
                { "external_id": leaves, "address": "leaves@example.org", "enabled": true, "quota_bytes": null, "used_bytes": null },
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(mailbox_absent_since(&pool, source_id, stays).await.is_none());
    assert!(mailbox_absent_since(&pool, source_id, leaves).await.is_none());

    // The source's next snapshot no longer lists `leaves` at all.
    let (status, body) = sync_mailboxes(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "mailboxes": [
                { "external_id": stays, "address": "stays@example.org", "enabled": true, "quota_bytes": null, "used_bytes": null },
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    assert!(
        mailbox_absent_since(&pool, source_id, leaves).await.is_some(),
        "a mailbox missing from a later batch must be marked absent"
    );
    assert!(
        mailbox_absent_since(&pool, source_id, stays).await.is_none(),
        "a mailbox the batch still names must stay live"
    );
}

/// The other half of the same sweep: a mailbox reported again after being
/// marked absent must have the mark cleared, or a re-created mailbox would
/// stay invisible forever.
#[tokio::test]
async fn a_batch_naming_a_previously_absent_mailbox_again_clears_the_mark() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id = common::insert_source(
        &pool,
        &format!("test.absent_clears_mailbox.{}", common::unique_suffix()),
    )
    .await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let external_id = "mbox-returns";

    let (status, _) = sync_mailboxes(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "mailboxes": [{
                "external_id": external_id,
                "address": "returns@example.org",
                "enabled": true,
                "quota_bytes": null,
                "used_bytes": null,
            }],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Second batch: gone.
    let (status, _) = sync_mailboxes(
        &internal,
        Some(TOKEN),
        json!({ "source_id": source_id.to_string(), "mailboxes": [] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(mailbox_absent_since(&pool, source_id, external_id).await.is_some());

    // Third batch: back.
    let (status, body) = sync_mailboxes(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "mailboxes": [{
                "external_id": external_id,
                "address": "returns@example.org",
                "enabled": true,
                "quota_bytes": null,
                "used_bytes": null,
            }],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        mailbox_absent_since(&pool, source_id, external_id).await.is_none(),
        "a mailbox named again after being marked absent must have the mark cleared"
    );
}

/// Memberships get no `absent_since` column: `SyncBatch`'s memberships are a
/// full replacement per source, so one absent from the current batch is
/// deleted outright, same as the module doc for `replace_memberships`
/// documents. A membership synced once, then omitted from a later batch
/// that still names both its account and group, must not survive that
/// second batch.
#[tokio::test]
async fn a_membership_absent_from_a_later_batch_is_deleted() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id = common::insert_source(
        &pool,
        &format!("test.membership_replace.{}", common::unique_suffix()),
    )
    .await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let account_external_id = "11111111-1111-4111-8111-111111111111";
    let group_external_id = "22222222-2222-4222-8222-222222222222";

    let (status, _) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [{ "external_id": account_external_id, "locator_dn": "cn=grace,dc=example", "attributes": {}, "manager_external_id": null }],
            "groups": [{ "external_id": group_external_id, "locator_dn": "cn=ops,dc=example", "attributes": {} }],
            "memberships": [{
                "account_external_id": account_external_id,
                "group_external_id": group_external_id,
            }],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let membership_count_before: i64 = sqlx::query_scalar(
        "select count(*) from group_membership gm join account a on a.id = gm.account_id \
         where a.source_id = $1",
    )
    .bind(source_id)
    .fetch_one(&pool)
    .await
    .expect("the count query succeeds");
    assert_eq!(membership_count_before, 1);

    // Second batch: account and group both still present, but the
    // membership between them is gone — the source's own truth changed.
    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [{ "external_id": account_external_id, "locator_dn": "cn=grace,dc=example", "attributes": {}, "manager_external_id": null }],
            "groups": [{ "external_id": group_external_id, "locator_dn": "cn=ops,dc=example", "attributes": {} }],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let membership_count_after: i64 = sqlx::query_scalar(
        "select count(*) from group_membership gm join account a on a.id = gm.account_id \
         where a.source_id = $1",
    )
    .bind(source_id)
    .fetch_one(&pool)
    .await
    .expect("the count query succeeds");
    assert_eq!(
        membership_count_after, 0,
        "a membership absent from a later batch must be deleted, not kept"
    );
}

/// Resolves one account's own `person_id` after a sync — the subject every
/// manager-link assertion below keys on.
async fn account_person(
    pool: &sqlx::PgPool,
    source_id: sqlx::types::Uuid,
    external_id: &str,
) -> sqlx::types::Uuid {
    sqlx::query_scalar("select person_id from account where source_id = $1 and external_id = $2")
        .bind(source_id)
        .bind(external_id)
        .fetch_one(pool)
        .await
        .expect("the account has a person_id after a sync")
}

/// A batch that names a `manager` attribute stores a `directory` link from
/// the account's person to the manager account's person, within the same
/// source.
#[tokio::test]
async fn sync_stores_a_directory_manager_link() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id = common::insert_source(
        &pool,
        &format!("test.sync_manager_link.{}", common::unique_suffix()),
    )
    .await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let alice = "11111111-1111-4111-8111-111111111111";
    let bob = "22222222-2222-4222-8222-222222222222";

    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [
                { "external_id": alice, "locator_dn": format!("cn={},dc=example", alice), "attributes": {}, "manager_external_id": bob },
                { "external_id": bob, "locator_dn": format!("cn={},dc=example", bob), "attributes": {}, "manager_external_id": null },
            ],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let alice_person = account_person(&pool, source_id, alice).await;
    let bob_person = account_person(&pool, source_id, bob).await;
    assert_eq!(
        person_manager_row(&pool, alice_person).await,
        Some(bob_person),
        "the sync must store the directory-derived manager link"
    );
}

/// A later batch that no longer carries the `manager` attribute removes only
/// the directory-derived link; the person keeps existing, only the link goes.
#[tokio::test]
async fn a_later_sync_without_the_attribute_removes_the_directory_link() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id = common::insert_source(
        &pool,
        &format!("test.sync_manager_clear.{}", common::unique_suffix()),
    )
    .await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let alice = "11111111-1111-4111-8111-111111111111";
    let bob = "22222222-2222-4222-8222-222222222222";

    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [
                { "external_id": alice, "locator_dn": format!("cn={},dc=example", alice), "attributes": {}, "manager_external_id": bob },
                { "external_id": bob, "locator_dn": format!("cn={},dc=example", bob), "attributes": {}, "manager_external_id": null },
            ],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let alice_person = account_person(&pool, source_id, alice).await;
    assert!(
        person_manager_row(&pool, alice_person).await.is_some(),
        "the first batch must have stored the link before this test can prove its removal"
    );

    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [
                { "external_id": alice, "locator_dn": format!("cn={},dc=example", alice), "attributes": {}, "manager_external_id": null },
                { "external_id": bob, "locator_dn": format!("cn={},dc=example", bob), "attributes": {}, "manager_external_id": null },
            ],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    assert_eq!(
        person_manager_row(&pool, alice_person).await,
        None,
        "a batch without the attribute must remove the directory link"
    );
}

/// A retired person is not a usable manager: a directory batch that names one
/// must store nothing and must clear a stale directory row.
#[tokio::test]
async fn a_retired_manager_is_not_linked_by_sync() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id = common::insert_source(
        &pool,
        &format!("test.sync_manager_retired.{}", common::unique_suffix()),
    )
    .await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let alice = "11111111-1111-4111-8111-111111111111";
    let bob = "22222222-2222-4222-8222-222222222222";
    let batch = json!({
        "source_id": source_id.to_string(),
        "accounts": [
            { "external_id": alice, "locator_dn": format!("cn={},dc=example", alice), "attributes": {}, "manager_external_id": bob },
            { "external_id": bob, "locator_dn": format!("cn={},dc=example", bob), "attributes": {}, "manager_external_id": null },
        ],
        "groups": [],
        "memberships": [],
    });

    let (status, body) = sync(&internal, Some(TOKEN), batch.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let alice_person = account_person(&pool, source_id, alice).await;
    let bob_person = account_person(&pool, source_id, bob).await;
    assert!(
        person_manager_row(&pool, alice_person).await.is_some(),
        "the first batch must store the link before this test can prove the refusal"
    );

    sqlx::query("update person set retired_at = now() where id = $1")
        .bind(bob_person)
        .execute(&pool)
        .await
        .expect("retiring the candidate manager succeeds");

    let (status, body) = sync(&internal, Some(TOKEN), batch).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        person_manager_row(&pool, alice_person).await,
        None,
        "a retired person must not stay a manager after a directory sync"
    );
}

/// A `manager` attribute naming an account that is not in the source (a
/// dangling DN or one outside the synced scope) stores nothing and invents no
/// person — and must not stop a sibling's resolvable link from landing in the
/// same batch.
#[tokio::test]
async fn a_dangling_manager_dn_stores_nothing_and_invents_no_person() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id = common::insert_source(
        &pool,
        &format!("test.sync_manager_dangling.{}", common::unique_suffix()),
    )
    .await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let alice = "11111111-1111-4111-8111-111111111111";
    let bob = "22222222-2222-4222-8222-222222222222";
    let ghost = "44444444-4444-4444-8444-444444444444";

    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [
                { "external_id": alice, "locator_dn": format!("cn={},dc=example", alice), "attributes": {}, "manager_external_id": bob },
                { "external_id": bob, "locator_dn": format!("cn={},dc=example", bob), "attributes": {}, "manager_external_id": ghost },
            ],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let alice_person = account_person(&pool, source_id, alice).await;
    let bob_person = account_person(&pool, source_id, bob).await;
    assert_eq!(
        person_manager_row(&pool, alice_person).await,
        Some(bob_person),
        "a resolvable sibling link must still be stored"
    );
    assert_eq!(
        person_manager_row(&pool, bob_person).await,
        None,
        "a dangling manager DN must store nothing"
    );

    let person_count: i64 =
        sqlx::query_scalar("select count(*) from person where primary_source_id = $1")
            .bind(source_id)
            .fetch_one(&pool)
            .await
            .expect("the count query succeeds");
    assert_eq!(person_count, 2, "a dangling DN must not invent a person");
}

/// A manager value that was resolvable in an earlier batch but no longer
/// resolves (the named account left the source or moved outside the synced
/// scope) must clear the now-stale directory link: leaving it would keep
/// notifying a manager the directory no longer names.
#[tokio::test]
async fn an_unresolvable_manager_attribute_clears_a_previous_directory_link() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id = common::insert_source(
        &pool,
        &format!("test.sync_manager_stale.{}", common::unique_suffix()),
    )
    .await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let alice = "11111111-1111-4111-8111-111111111111";
    let bob = "22222222-2222-4222-8222-222222222222";
    let ghost = "44444444-4444-4444-8444-444444444444";

    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [
                { "external_id": alice, "locator_dn": format!("cn={},dc=example", alice), "attributes": {}, "manager_external_id": bob },
                { "external_id": bob, "locator_dn": format!("cn={},dc=example", bob), "attributes": {}, "manager_external_id": null },
            ],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let alice_person = account_person(&pool, source_id, alice).await;
    let bob_person = account_person(&pool, source_id, bob).await;
    assert_eq!(
        person_manager_row(&pool, alice_person).await,
        Some(bob_person),
        "the first batch must have stored the link before this test can prove its clearing"
    );

    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [
                { "external_id": alice, "locator_dn": format!("cn={},dc=example", alice), "attributes": {}, "manager_external_id": ghost },
                { "external_id": bob, "locator_dn": format!("cn={},dc=example", bob), "attributes": {}, "manager_external_id": null },
            ],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    assert_eq!(
        person_manager_row(&pool, alice_person).await,
        None,
        "a manager value that resolves to no account must clear the stale directory link"
    );
    let person_count: i64 =
        sqlx::query_scalar("select count(*) from person where primary_source_id = $1")
            .bind(source_id)
            .fetch_one(&pool)
            .await
            .expect("the count query succeeds");
    assert_eq!(person_count, 2, "a dangling DN must not invent a person");
}

/// Two accounts naming each other as manager in one batch must not both be
/// stored: at most one edge lands, so the graph stays acyclic.
#[tokio::test]
async fn a_cycle_is_refused_and_at_most_one_edge_is_stored() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id = common::insert_source(
        &pool,
        &format!("test.sync_manager_cycle.{}", common::unique_suffix()),
    )
    .await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let alice = "11111111-1111-4111-8111-111111111111";
    let bob = "22222222-2222-4222-8222-222222222222";

    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [
                { "external_id": alice, "locator_dn": format!("cn={},dc=example", alice), "attributes": {}, "manager_external_id": bob },
                { "external_id": bob, "locator_dn": format!("cn={},dc=example", bob), "attributes": {}, "manager_external_id": alice },
            ],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Both persons belong to this test's own source, so this count is scoped
    // to the graph this batch could have written.
    let stored_edges: i64 = sqlx::query_scalar(
        "select count(*) from person_manager pm join person p on p.id = pm.person_id \
         where p.primary_source_id = $1",
    )
    .bind(source_id)
    .fetch_one(&pool)
    .await
    .expect("the count query succeeds");
    assert_eq!(
        stored_edges, 1,
        "two mutually-managing accounts must yield at most one stored edge, never a cycle"
    );
}

/// A `manager` value naming the person's own account is a self-reference, and
/// hitting that branch must not merely skip the link: a previously stored
/// `directory` row would otherwise survive and keep notifying a manager the
/// directory has dropped. The self-reference takes the same
/// `manager_person_id == person_id` branch as a cycle.
#[tokio::test]
async fn a_self_reference_clears_a_previous_directory_link() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id = common::insert_source(
        &pool,
        &format!("test.sync_manager_self_clear.{}", common::unique_suffix()),
    )
    .await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let alice = "11111111-1111-4111-8111-111111111111";
    let bob = "22222222-2222-4222-8222-222222222222";

    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [
                { "external_id": alice, "locator_dn": format!("cn={},dc=example", alice), "attributes": {}, "manager_external_id": bob },
                { "external_id": bob, "locator_dn": format!("cn={},dc=example", bob), "attributes": {}, "manager_external_id": null },
            ],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let alice_person = account_person(&pool, source_id, alice).await;
    let bob_person = account_person(&pool, source_id, bob).await;
    assert_eq!(
        person_manager_row(&pool, alice_person).await,
        Some(bob_person),
        "the first batch must store the link before this test can prove its clearing"
    );

    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [
                { "external_id": alice, "locator_dn": format!("cn={},dc=example", alice), "attributes": {}, "manager_external_id": alice },
                { "external_id": bob, "locator_dn": format!("cn={},dc=example", bob), "attributes": {}, "manager_external_id": null },
            ],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    assert_eq!(
        person_manager_row(&pool, alice_person).await,
        None,
        "a self-reference must clear the previously stored directory link, not leave it behind"
    );
}

/// A cycle must not only be refused for its closing edge: the cycle-closing
/// person's previously stored `directory` row must be cleared too, or the
/// directory would keep notifying a manager the new batch no longer names.
#[tokio::test]
async fn a_cycle_clears_a_previous_directory_link() {
    let (_router, pool) = common::router_and_pool().await;
    let source_id = common::insert_source(
        &pool,
        &format!("test.sync_manager_cycle_clear.{}", common::unique_suffix()),
    )
    .await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let alice = "11111111-1111-4111-8111-111111111111";
    let bob = "22222222-2222-4222-8222-222222222222";
    let carol = "33333333-3333-4333-8333-333333333333";

    // Carol starts with a resolvable directory link to Bob.
    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [
                { "external_id": alice, "locator_dn": format!("cn={},dc=example", alice), "attributes": {}, "manager_external_id": null },
                { "external_id": bob, "locator_dn": format!("cn={},dc=example", bob), "attributes": {}, "manager_external_id": null },
                { "external_id": carol, "locator_dn": format!("cn={},dc=example", carol), "attributes": {}, "manager_external_id": bob },
            ],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let carol_person = account_person(&pool, source_id, carol).await;
    let bob_person = account_person(&pool, source_id, bob).await;
    assert_eq!(
        person_manager_row(&pool, carol_person).await,
        Some(bob_person),
        "the first batch must store Carol's link before this test can prove its clearing"
    );

    // Alice names Carol first (no cycle yet, so it lands), then Carol names
    // Alice, which would close the cycle the first edge opened: Carol's edge
    // is refused and her stale directory row must go with it.
    let (status, body) = sync(
        &internal,
        Some(TOKEN),
        json!({
            "source_id": source_id.to_string(),
            "accounts": [
                { "external_id": alice, "locator_dn": format!("cn={},dc=example", alice), "attributes": {}, "manager_external_id": carol },
                { "external_id": carol, "locator_dn": format!("cn={},dc=example", carol), "attributes": {}, "manager_external_id": alice },
                { "external_id": bob, "locator_dn": format!("cn={},dc=example", bob), "attributes": {}, "manager_external_id": null },
            ],
            "groups": [],
            "memberships": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let alice_person = account_person(&pool, source_id, alice).await;
    assert_eq!(
        person_manager_row(&pool, alice_person).await,
        Some(carol_person),
        "the first edge of the batch must land"
    );
    assert_eq!(
        person_manager_row(&pool, carol_person).await,
        None,
        "the cycle-closing edge must not survive, and Carol's stale directory row must be cleared"
    );
    let stored_edges: i64 = sqlx::query_scalar(
        "select count(*) from person_manager pm join person p on p.id = pm.person_id \
         where p.primary_source_id = $1",
    )
    .bind(source_id)
    .fetch_one(&pool)
    .await
    .expect("the count query succeeds");
    assert_eq!(stored_edges, 1, "the committed graph must stay acyclic with exactly one edge");
}

//! Native UUID `idp.keycloak` directory pairs through canonical sync, managed
//! grants, exact delegated scopes, write claims and expiry/removal.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, types::Uuid};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

mod common;
#[path = "common/process_execution.rs"]
mod process_execution;
use process_execution::Execution;

const INTERNAL_TOKEN: &str = "test-keycloak-access-internal-token-long-enough";
const DELEGATED: [&str; 4] = ["runs.start", "access.manage", "access.read", "people.read"];

fn keycloak_spec() -> Value {
    let operations: Vec<Value> = ["grant", "adopt", "renew", "revoke"]
        .into_iter()
        .map(|name| {
            json!({
                "name": name,
                "action": format!("access.{name}"),
                "permission": "access.manage",
                "target": "object",
                "effect": "access",
                "idempotency": "unsafe",
                "guarantee": "access_owner",
                "managed_by": "access",
            })
        })
        .collect();
    json!({"version":1,"types":[
        {"name":"user","title":"Users","identity_attribute":"id","read":{"get":true},
         "attributes":[{"name":"id","title":"ID","value_type":"string","mutation_class":"protected"}]},
        {"name":"group","title":"Groups","identity_attribute":"id","read":{"get":true},
         "attributes":[{"name":"id","title":"ID","value_type":"string","mutation_class":"protected"}],
         "operations":operations}
    ]})
}

async fn register_catalog(pool: &PgPool) {
    let spec = serde_json::to_string(&keycloak_spec()).expect("spec serializes");
    sqlx::query(
        "insert into plugin_manifest(package,kind,name,content_digest,config_schema,resource_spec) \
         values('urm-idp-keycloak','provider','idp.keycloak',$1,'{}'::jsonb,$2::jsonb) \
         on conflict (package,kind,name) do update set \
             config_schema=excluded.config_schema, resource_spec=excluded.resource_spec",
    )
    .bind(common::TEST_CONTENT_DIGEST)
    .bind(spec)
    .execute(pool)
    .await
    .unwrap();
    for action in ["access.grant", "access.adopt", "access.renew", "access.revoke"] {
        common::register_action(pool, "urm-access", action, json!({"type":"object"})).await;
    }
    sqlx::query(
        "update plugin_manifest set outputs_schema='{\"type\":\"object\"}'::jsonb,undo=null,form_check=false \
         where kind='action' and package='urm-access' and name=any($1)",
    )
    .bind(["access.grant", "access.adopt", "access.renew", "access.revoke"].as_slice())
    .execute(pool)
    .await
    .unwrap();
}

async fn insert_keycloak_source(pool: &PgPool, config: &Value) -> (Uuid, String) {
    let name = format!("keycloak-{}", common::unique_suffix());
    let id: Uuid = sqlx::query_scalar(
        "insert into source(name,kind,config) values($1,'idp.keycloak',$2::jsonb) returning id",
    )
    .bind(&name)
    .bind(config.to_string())
    .fetch_one(pool)
    .await
    .unwrap();
    (id, name)
}

async fn sync(
    internal: &Router,
    source: Uuid,
    accounts: Vec<Value>,
    groups: Vec<Value>,
    memberships: Vec<Value>,
) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(
        internal,
        "POST",
        "/internal/sync/people",
        Some(INTERNAL_TOKEN),
        json!({
            "source_id": source,
            "accounts": accounts,
            "groups": groups,
            "memberships": memberships,
        }),
    )
    .await
}

fn account(user: &str) -> Value {
    json!({
        "external_id": user,
        "locator_dn": format!("users/{user}"),
        "manager_external_id": null,
        "attributes": {
            "login": "alice",
            "display_name": "Alice",
            "mail": "alice@example.test",
            "disabled": false,
        },
    })
}

fn group(group: &str, name: &str, support: &str) -> Value {
    json!({
        "external_id": group,
        "locator_dn": format!("groups/{group}"),
        "attributes": {"cn": name, "membership_support": support},
    })
}

async fn run_sync(pool: &PgPool, source: Uuid, user: &str, group_id: &str) -> (StatusCode, Value) {
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    sync(
        &internal,
        source,
        vec![account(user)],
        vec![group(group_id, "Managed", "keycloak_direct")],
        vec![json!({"account_external_id": user, "group_external_id": group_id})],
    )
    .await
}

#[sqlx::test]
async fn opted_in_keycloak_sync_observes_uuid_pairs_and_inventory_uses_allowlist(pool: PgPool) {
    register_catalog(&pool).await;
    let user = Uuid::new_v4().to_string();
    let managed = Uuid::new_v4().to_string();
    let other = Uuid::new_v4().to_string();
    let (source, source_name) = insert_keycloak_source(
        &pool,
        &json!({
            "allow_writes": true,
            "sync_memberships": true,
            "managed_group_ids": [managed],
        }),
    )
    .await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (status, summary) = sync(
        &internal,
        source,
        vec![account(&user)],
        vec![
            group(&managed, "Managed", "keycloak_direct"),
            group(&other, "Other", "keycloak_direct"),
        ],
        vec![
            json!({"account_external_id": user, "group_external_id": managed}),
            json!({"account_external_id": user, "group_external_id": other}),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    assert_eq!(summary["memberships"], 2);

    let stored: (String, String) = sqlx::query_as(
        "select a.external_id, g.attributes->>'membership_support' \
         from group_membership m join account a on a.id=m.account_id \
         join directory_group g on g.id=m.group_id \
         where a.source_id=$1 and g.external_id=$2",
    )
    .bind(source)
    .bind(&managed)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, (user.clone(), "keycloak_direct".to_owned()));

    let public = common::router_with_fixture_pool(pool.clone()).await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
    let (status, inventory) = common::request(
        &public,
        "GET",
        &format!("/api/access?source_id={source}&view=all"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{inventory}");
    let items = inventory["items"].as_array().unwrap();
    let managed_entry = items
        .iter()
        .find(|item| item["group_external_id"] == json!(managed))
        .expect("managed group entry");
    assert_eq!(managed_entry["management_available"], json!(true), "{managed_entry}");
    assert_eq!(managed_entry["group_name"], json!("Managed"), "{managed_entry}");
    let other_entry = items
        .iter()
        .find(|item| item["group_external_id"] == json!(other))
        .expect("other group entry");
    assert_eq!(other_entry["management_available"], json!(false), "{other_entry}");

    let (status, groups) = common::request(
        &public,
        "GET",
        &format!("/api/sources/{source_name}/groups"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{groups}");
    let listed = groups["items"].as_array().unwrap();
    let managed_row = listed.iter().find(|item| item["external_id"] == json!(managed)).unwrap();
    assert_eq!(managed_row["management_available"], json!(true), "{managed_row}");
    let other_row = listed.iter().find(|item| item["external_id"] == json!(other)).unwrap();
    assert_eq!(other_row["management_available"], json!(false), "{other_row}");
    let (status, page) = common::request(
        &public,
        "GET",
        &format!("/api/sources/{source_name}/groups?q=manaGED&limit=1"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["total"], 1);
    assert_eq!(page["items"][0]["external_id"], managed);
    assert_eq!(page["items"][0]["display_name"], "Managed");
}

#[sqlx::test]
async fn non_opt_in_keycloak_sync_is_refused_and_writes_no_registry_rows(pool: PgPool) {
    register_catalog(&pool).await;
    for config in [
        json!({"allow_writes": true, "managed_group_ids": [Uuid::new_v4()]}),
        json!({
            "allow_writes": true,
            "sync_memberships": false,
            "managed_group_ids": [Uuid::new_v4()],
        }),
    ] {
        let user = Uuid::new_v4().to_string();
        let group_id = Uuid::new_v4().to_string();
        let (source, _) = insert_keycloak_source(&pool, &config).await;
        let (status, body) = run_sync(&pool, source, &user, &group_id).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let counts: (i64, i64, i64) = sqlx::query_as(
            "select (select count(*) from account where source_id=$1), \
                    (select count(*) from directory_group where source_id=$1), \
                    (select count(*) from group_membership m join account a on a.id=m.account_id where a.source_id=$1)",
        )
        .bind(source)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(counts, (0, 0, 0));
    }
}

#[sqlx::test]
async fn keycloak_sync_never_auto_links_a_person_from_another_source(pool: PgPool) {
    register_catalog(&pool).await;
    let ldap = common::insert_source_with_config(
        &pool,
        &format!("ldap-link-{}", common::unique_suffix()),
        json!({"person_match_key": "mail"}),
    )
    .await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let ldap_user = Uuid::new_v4().to_string();
    let (status, body) = sync(
        &internal,
        ldap,
        vec![json!({
            "external_id": ldap_user,
            "locator_dn": format!("uid={ldap_user},dc=test"),
            "manager_external_id": null,
            "attributes": {"mail": "shared@example.test", "display_name": "Shared LDAP"},
        })],
        vec![],
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let keycloak_user = Uuid::new_v4().to_string();
    let keycloak_group = Uuid::new_v4().to_string();
    let (keycloak, _) = insert_keycloak_source(
        &pool,
        &json!({
            "allow_writes": true,
            "sync_memberships": true,
            "managed_group_ids": [keycloak_group],
            "person_match_key": "mail",
        }),
    )
    .await;
    let (status, body) = sync(
        &internal,
        keycloak,
        vec![json!({
            "external_id": keycloak_user,
            "locator_dn": format!("users/{keycloak_user}"),
            "manager_external_id": null,
            "attributes": {"login": "shared", "mail": "shared@example.test", "display_name": "Shared Keycloak"},
        })],
        vec![group(&keycloak_group, "KC", "keycloak_direct")],
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ldap_person: Uuid =
        sqlx::query_scalar("select person_id from account where source_id=$1 and external_id=$2")
            .bind(ldap)
            .bind(&ldap_user)
            .fetch_one(&pool)
            .await
            .unwrap();
    let keycloak_person: Uuid =
        sqlx::query_scalar("select person_id from account where source_id=$1 and external_id=$2")
            .bind(keycloak)
            .bind(&keycloak_user)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_ne!(ldap_person, keycloak_person);
}

struct Fixture {
    pool: PgPool,
    public: Router,
    internal: Router,
    token: String,
    admin_cookie: String,
    source: Uuid,
    source_name: String,
    person: Uuid,
    account: Uuid,
    group: Uuid,
    account_external: String,
    group_external: String,
}

async fn fixture(pool: PgPool) -> Fixture {
    register_catalog(&pool).await;
    let public = common::router_with_fixture_pool(pool.clone()).await;
    let (admin_cookie, _) =
        common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
    let user = Uuid::new_v4().to_string();
    let group_external = Uuid::new_v4().to_string();
    let (source, source_name) = insert_keycloak_source(
        &pool,
        &json!({
            "allow_writes": true,
            "sync_memberships": true,
            "managed_group_ids": [group_external],
        }),
    )
    .await;
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let (status, body) = sync(
        &internal,
        source,
        vec![account(&user)],
        vec![group(&group_external, "Managed", "keycloak_direct")],
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (person, account): (Uuid, Uuid) =
        sqlx::query_as("select person_id, id from account where source_id=$1 and external_id=$2")
            .bind(source)
            .bind(&user)
            .fetch_one(&pool)
            .await
            .unwrap();
    let group: Uuid =
        sqlx::query_scalar("select id from directory_group where source_id=$1 and external_id=$2")
            .bind(source)
            .bind(&group_external)
            .fetch_one(&pool)
            .await
            .unwrap();
    Fixture {
        pool,
        public,
        internal,
        token: INTERNAL_TOKEN.to_owned(),
        admin_cookie,
        source,
        source_name,
        person,
        account,
        group,
        account_external: user,
        group_external,
    }
}

impl Fixture {
    fn grant_inputs(&self, expires_at: Option<&str>) -> Value {
        json!({
            "person_id": self.person,
            "account_id": self.account,
            "group_id": self.group,
            "expires_at": expires_at,
            "notice_policy": {"stages": []},
        })
    }

    fn expiry(&self) -> String {
        (OffsetDateTime::now_utc() + Duration::days(30))
            .replace_nanosecond(0)
            .unwrap()
            .format(&Rfc3339)
            .unwrap()
    }

    async fn delegate(&self, permissions: &[&str]) -> (String, Uuid, Uuid) {
        let role_name = format!("keycloak-delegated-{}", Uuid::new_v4());
        let role: Uuid = sqlx::query_scalar("insert into role(name) values($1) returning id")
            .bind(&role_name)
            .fetch_one(&self.pool)
            .await
            .unwrap();
        sqlx::query(
            "insert into role_permission(role_id,permission_id) \
             select $1,id from permission where name=any($2)",
        )
        .bind(role)
        .bind(permissions)
        .execute(&self.pool)
        .await
        .unwrap();
        let (cookie, actor) =
            common::authenticated_cookie_and_principal(&self.public, &self.pool, &role_name).await;
        self.grant_scopes(actor, &self.group_external, &self.account_external).await;
        (cookie, actor, role)
    }

    async fn grant_scopes(&self, actor: Uuid, group_external: &str, account_external: &str) {
        for (resource_type, operation, external) in [
            ("group", "grant".to_owned(), group_external),
            ("user", "access.grant".to_owned(), account_external),
        ] {
            let (status, body) = common::request(
                &self.public,
                "PUT",
                &format!("/api/sources/{}/resources/grants", self.source_name),
                Some(&self.admin_cookie),
                Some(json!({
                    "principal_id": actor,
                    "resource_type": resource_type,
                    "operation": operation,
                    "target": "object",
                    "external_ids": [external],
                    "attributes": [],
                })),
            )
            .await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{resource_type}/{operation}: {body}");
        }
    }

    async fn eligibility(&self, cookie: &str) -> (StatusCode, Value) {
        common::request(
            &self.public,
            "POST",
            "/api/access/eligibility",
            Some(cookie),
            Some(json!({
                "action": "access.grant",
                "person_id": self.person,
                "account_id": self.account,
                "group_id": self.group,
            })),
        )
        .await
    }

    async fn open_grant(&self, actor: Uuid) -> Execution {
        process_execution::open(
            &self.pool,
            &self.internal,
            &self.token,
            process_execution::Start {
                actor,
                action: "access.grant",
                inputs: self.grant_inputs(Some(&self.expiry())),
                dry_run: false,
            },
        )
        .await
    }

    async fn post_grant(&self, execution: &Execution) -> (StatusCode, Value) {
        common::request_with_bearer_and_body(
            &self.internal,
            "POST",
            &format!("/internal/runs/{}/access-actions", execution.temporal),
            Some(&self.token),
            json!({
                "step_id": execution.step,
                "attempt": 1,
                "pin": execution.pin,
                "inputs": execution.inputs,
            }),
        )
        .await
    }

    async fn accept_grant(&self, actor: Uuid) -> String {
        let execution = self.open_grant(actor).await;
        let _ = execution.run;
        let (status, accepted) = self.post_grant(&execution).await;
        assert_eq!(status, StatusCode::OK, "{accepted}");
        accepted["grant_ids"][0].as_str().expect("grant id").to_owned()
    }

    async fn worker(&self, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        common::request_with_bearer_and_body(&self.internal, method, path, Some(&self.token), body)
            .await
    }

    async fn claim(&self, grant: &str, kind: &str) -> (StatusCode, Value) {
        self.worker(
            "POST",
            &format!("/internal/grants/{grant}/write-claim"),
            json!({"operation_id": Uuid::new_v4(), "kind": kind}),
        )
        .await
    }

    async fn grant_count(&self) -> i64 {
        sqlx::query_scalar("select count(*) from access_grant where person_id=$1")
            .bind(self.person)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

#[sqlx::test]
async fn delegated_exact_grant_claims_writes_and_expiry_removal_without_sources_manage(
    pool: PgPool,
) {
    let f = fixture(pool).await;
    let (cookie, actor, role) = f.delegate(&DELEGATED).await;
    let lacks_manage: bool = sqlx::query_scalar(
        "select not exists(select 1 from role_permission rp join permission p on p.id=rp.permission_id \
         where rp.role_id=$1 and p.name='sources.manage')",
    )
    .bind(role)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert!(lacks_manage);

    let (status, eligible) = f.eligibility(&cookie).await;
    assert_eq!(status, StatusCode::OK, "{eligible}");
    assert_eq!(eligible["eligible"], json!(true), "{eligible}");

    let grant = f.accept_grant(actor).await;
    let (status, history) = common::request(
        &f.public,
        "GET",
        &format!("/api/people/{}/grants", f.person),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    let item = &history["items"][0];
    assert_eq!(item["group_name"], "Managed");
    assert_eq!(item["account_login"], "alice");
    assert_eq!(item["group_external_id"], f.group_external);
    let (status, pending) = f.worker("GET", "/internal/grants/pending-apply", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{pending}");
    assert!(
        pending.as_array().unwrap().iter().any(|item| item["grant_id"] == json!(grant)),
        "pending-apply lists the opted-in Keycloak grant"
    );

    let operation = Uuid::new_v4();
    let (status, claim) = f
        .worker(
            "POST",
            &format!("/internal/grants/{grant}/write-claim"),
            json!({"operation_id": operation, "kind": "apply"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{claim}");
    assert_eq!(claim["claimed"], json!(true), "{claim}");
    assert_eq!(claim["record"]["source_kind"], json!("idp.keycloak"));
    assert_eq!(claim["record"]["member_ref"]["external_id"], json!(f.account_external));
    assert_eq!(claim["record"]["group_ref"]["external_id"], json!(f.group_external));

    let (status, applied) = f
        .worker(
            "POST",
            &format!("/internal/grants/{grant}/apply-result"),
            json!({"operation_id": operation, "ok": true, "owned": true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(applied["apply_state"], json!("applied"));

    sqlx::query("update access_grant set expires_at=now()-interval '1 second' where id=$1::uuid")
        .bind(&grant)
        .execute(&f.pool)
        .await
        .unwrap();
    let (status, expired) =
        f.worker("GET", "/internal/grants/expired-unrevoked", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{expired}");
    assert!(expired.as_array().unwrap().iter().any(|item| item["grant_id"] == json!(grant)));
    let (status, revoked) =
        f.worker("POST", &format!("/internal/grants/{grant}/revoke-expired"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{revoked}");

    let (status, removals) = f.worker("GET", "/internal/grants/pending-remove", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{removals}");
    assert!(
        removals.as_array().unwrap().iter().any(|item| item["grant_id"] == json!(grant)),
        "expiry enters the Keycloak removal scan"
    );
    let remove_operation = Uuid::new_v4();
    let (status, remove_claim) = f
        .worker(
            "POST",
            &format!("/internal/grants/{grant}/write-claim"),
            json!({"operation_id": remove_operation, "kind": "remove"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{remove_claim}");
    assert_eq!(remove_claim["claimed"], json!(true), "{remove_claim}");
    let (status, removed) = f
        .worker(
            "POST",
            &format!("/internal/grants/{grant}/remove-result"),
            json!({"operation_id": remove_operation, "ok": true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{removed}");
    assert!(removed["membership_removed_at"].is_string(), "{removed}");
}

#[sqlx::test]
async fn delegated_wrong_group_scope_is_refused_before_any_command_or_grant(pool: PgPool) {
    let f = fixture(pool).await;
    let (cookie, actor, _) =
        f.delegate(&["runs.start", "access.manage", "access.read", "people.read"]).await;
    let wrong = Uuid::new_v4().to_string();
    sqlx::query(
        "update resource_operation_grant set external_ids=array[$4]::text[] \
         where principal_id=$1 and source_id=$2 and resource_type='group' and operation='grant'",
    )
    .bind(actor)
    .bind(f.source)
    .bind(&f.group_external)
    .bind(&wrong)
    .execute(&f.pool)
    .await
    .unwrap();
    let (status, eligible) = f.eligibility(&cookie).await;
    assert_eq!(status, StatusCode::OK, "{eligible}");
    assert_eq!(eligible["eligible"], json!(false), "{eligible}");
    assert_eq!(eligible["reason"], json!("managed_access_unavailable"));
    let execution = f.open_grant(actor).await;
    let (status, body) = f.post_grant(&execution).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], json!("access_admission_rejected"));
    assert_eq!(f.grant_count().await, 0);
}

#[sqlx::test]
async fn allowlist_is_rechecked_at_eligibility_and_write_claim_not_only_sync(pool: PgPool) {
    let f = fixture(pool).await;
    let (cookie, actor, _) =
        f.delegate(&["runs.start", "access.manage", "access.read", "people.read"]).await;
    let grant = f.accept_grant(actor).await;

    let replacement = Uuid::new_v4().to_string();
    sqlx::query(
        "update source set config=jsonb_set(config,'{managed_group_ids}',jsonb_build_array($2::text)) where id=$1",
    )
    .bind(f.source)
    .bind(&replacement)
    .execute(&f.pool)
    .await
    .unwrap();

    let (status, eligible) = f.eligibility(&cookie).await;
    assert_eq!(status, StatusCode::OK, "{eligible}");
    assert_eq!(eligible["eligible"], json!(false), "{eligible}");

    let (status, pending) = f.worker("GET", "/internal/grants/pending-apply", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{pending}");
    assert!(
        pending.as_array().unwrap().iter().all(|item| item["grant_id"] != json!(grant)),
        "a group removed from the allowlist must not be offered for apply"
    );

    let (status, claim) = f.claim(&grant, "apply").await;
    assert!(
        status == StatusCode::CONFLICT
            || (status == StatusCode::OK && claim["claimed"] == json!(false)),
        "{status}: {claim}"
    );
    let write: Option<Uuid> =
        sqlx::query_scalar("select write_operation_id from access_grant where id=$1::uuid")
            .bind(&grant)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(write.is_none(), "the write claim must not acquire an allowlisted-out group");
}

#[sqlx::test]
async fn empty_allowlist_or_missing_sync_opt_in_denies_inventory_and_grant(pool: PgPool) {
    register_catalog(&pool).await;
    for config in [
        json!({"allow_writes": true, "sync_memberships": true, "managed_group_ids": []}),
        json!({
            "allow_writes": true,
            "sync_memberships": false,
            "managed_group_ids": [Uuid::new_v4()],
        }),
    ] {
        let user = Uuid::new_v4().to_string();
        let group_external = Uuid::new_v4().to_string();
        let (source, _) = insert_keycloak_source(&pool, &config).await;
        let person: Uuid = sqlx::query_scalar(
            "insert into person(primary_source_id,display_name) values($1,'KC') returning id",
        )
        .bind(source)
        .fetch_one(&pool)
        .await
        .unwrap();
        let account: Uuid = sqlx::query_scalar(
            "insert into account(source_id,external_id,person_id,locator_dn) values($1,$2,$3,$4) returning id",
        )
        .bind(source)
        .bind(&user)
        .bind(person)
        .bind(format!("users/{user}"))
        .fetch_one(&pool)
        .await
        .unwrap();
        let group_id: Uuid = sqlx::query_scalar(
            "insert into directory_group(source_id,external_id,locator_dn,attributes) values($1,$2,$3,'{\"membership_support\":\"keycloak_direct\"}') returning id",
        )
        .bind(source)
        .bind(&group_external)
        .bind(format!("groups/{group_external}"))
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query("insert into group_membership(account_id,group_id) values($1,$2)")
            .bind(account)
            .bind(group_id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("update source set memberships_observed_at=now() where id=$1")
            .bind(source)
            .execute(&pool)
            .await
            .unwrap();

        let public = common::router_with_fixture_pool(pool.clone()).await;
        let (cookie, actor) =
            common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
        let (status, inventory) = common::request(
            &public,
            "GET",
            &format!("/api/access?source_id={source}&view=all"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{inventory}");
        let entry = &inventory["items"][0];
        assert_eq!(entry["management_available"], json!(false), "{entry}");

        let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
        let execution = process_execution::open(
            &pool,
            &internal,
            INTERNAL_TOKEN,
            process_execution::Start {
                actor,
                action: "access.grant",
                inputs: json!({
                    "person_id": person,
                    "account_id": account,
                    "group_id": group_id,
                    "expires_at": null,
                    "notice_policy": {"stages": []},
                }),
                dry_run: false,
            },
        )
        .await;
        let (status, body) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &format!("/internal/runs/{}/access-actions", execution.temporal),
            Some(INTERNAL_TOKEN),
            json!({
                "step_id": execution.step,
                "attempt": 1,
                "pin": execution.pin,
                "inputs": execution.inputs,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let grants: i64 =
            sqlx::query_scalar("select count(*) from access_grant where person_id=$1")
                .bind(person)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(grants, 0);
    }
}

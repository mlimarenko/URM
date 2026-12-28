//! URM-353: launch-form managed group selections stay bound to the selected
//! Keycloak source, its live allowlist/write policy and the actor's group grant
//! scope before a run, schedule or form submission is accepted.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, types::Uuid};
use time::OffsetDateTime;

mod common;

const INTERNAL_TOKEN: &str = "managed-group-selection-internal-token-0123456789";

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

async fn register_keycloak_catalog(pool: &PgPool) {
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
}

async fn insert_source(pool: &PgPool, kind: &str, config: &Value) -> (Uuid, String) {
    let name = format!("managed-selection-{}", common::unique_suffix());
    let id: Uuid = sqlx::query_scalar(
        "insert into source(name,kind,config) values($1,$2,$3::jsonb) returning id",
    )
    .bind(&name)
    .bind(kind)
    .bind(config.to_string())
    .fetch_one(pool)
    .await
    .unwrap();
    (id, name)
}

async fn insert_group(
    pool: &PgPool,
    source: Uuid,
    external_id: &str,
    support: Option<&str>,
    absent: bool,
) -> Uuid {
    let attributes = match support {
        Some(support) => {
            json!({"membership_support": support, "name": format!("Group {external_id}")})
        }
        None => json!({}),
    };
    let absent_since = absent.then(OffsetDateTime::now_utc);
    sqlx::query_scalar(
        "insert into directory_group(source_id,external_id,locator_dn,attributes,absent_since) \
         values($1,$2,$3,$4::jsonb,$5) returning id",
    )
    .bind(source)
    .bind(external_id)
    .bind(format!("groups/{external_id}"))
    .bind(attributes.to_string())
    .bind(absent_since)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn grant_group_scope(pool: &PgPool, principal: Uuid, source: Uuid, external_id: &str) {
    sqlx::query(
        "insert into resource_operation_grant \
          (principal_id,source_id,resource_type,operation,target,external_ids,attributes) \
         values($1,$2,'group','grant','object',array[$3]::text[],array[]::text[]) \
         on conflict (principal_id,source_id,resource_type,operation,target,scope,container_type) \
         do update set external_ids=excluded.external_ids",
    )
    .bind(principal)
    .bind(source)
    .bind(external_id)
    .execute(pool)
    .await
    .unwrap();
}

fn managed_form() -> Value {
    json!({
        "type":"object",
        "title":"Managed group",
        "additionalProperties":false,
        "required":["source","group_id","second_group_id"],
        "x-urm-order":["source","group_id","second_group_id"],
        "properties":{
            "source":{
                "type":"string",
                "title":"Keycloak source",
                "x-urm-source-kind":"idp.keycloak"
            },
            "group_id":{
                "type":"string",
                "title":"Group",
                "format":"urm-group-id",
                "x-urm-single":true,
                "x-urm-managed-group-source":"source"
            },
            "second_group_id":{
                "type":"string",
                "title":"Second group",
                "format":"urm-group-id",
                "x-urm-single":true,
                "x-urm-managed-group-source":"source"
            }
        }
    })
}

async fn published_managed_template(
    router: &Router,
    pool: &PgPool,
    cookie: &str,
    suffix: &str,
) -> String {
    let action = format!("urm353.managed.{suffix}");
    common::register_action(
        pool,
        "urm353-managed-fixture",
        &action,
        json!({"type":"object","properties":{
            "source":{"type":"string"},
            "group_id":{"type":"string"},
            "second_group_id":{"type":"string"}
        }}),
    )
    .await;
    let name = format!("urm353-managed-{suffix}");
    let body = json!({
        "schema_version":1,
        "start":"apply",
        "nodes":[{
            "id":"apply",
            "type":"action",
            "action":action,
            "inputs":{
                "source":"{{ form.source }}",
                "group_id":"{{ form.group_id }}",
                "second_group_id":"{{ form.second_group_id }}"
            }
        }],
        "edges":[{"from":"apply","to":null}],
        "launch_form":{"kind":"inline","schema":managed_form()}
    });
    let (status, response) = common::request(
        router,
        "POST",
        "/api/templates",
        Some(cookie),
        Some(json!({"name":name,"body":body})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    let (status, response) = common::request(
        router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(cookie),
        Some(json!({"expected_revision":1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    name
}

async fn request_scheduled_run(
    internal: &Router,
    schedule_id: &str,
    fire_key: &str,
) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(
        internal,
        "POST",
        &format!("/internal/template-schedules/{schedule_id}/request"),
        Some(INTERNAL_TOKEN),
        json!({"fire_key":fire_key}),
    )
    .await
}

#[sqlx::test]
async fn managed_only_lists_ready_allowlisted_keycloak_groups_before_count_and_page(pool: PgPool) {
    register_keycloak_catalog(&pool).await;
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;

    let ready_one = "10000000-0000-4000-8000-000000000001";
    let ready_two = "10000000-0000-4000-8000-000000000005";
    let unlisted = "10000000-0000-4000-8000-000000000004";
    let member_only = "10000000-0000-4000-8000-000000000002";
    let absent = "10000000-0000-4000-8000-000000000003";
    let (source, source_name) = insert_source(
        &pool,
        "idp.keycloak",
        &json!({
            "allow_writes":true,
            "sync_memberships":true,
            "managed_group_ids":[ready_one, ready_two, member_only, absent]
        }),
    )
    .await;
    insert_group(&pool, source, ready_one, Some("keycloak_direct"), false).await;
    insert_group(&pool, source, unlisted, Some("keycloak_direct"), false).await;
    insert_group(&pool, source, member_only, Some("member_dn"), false).await;
    insert_group(&pool, source, absent, Some("keycloak_direct"), true).await;
    insert_group(&pool, source, ready_two, Some("keycloak_direct"), false).await;

    let (status, all) = common::request(
        &router,
        "GET",
        &format!("/api/sources/{source_name}/groups"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{all}");
    assert_eq!(all["total"], 5, "{all}");

    let (status, first) = common::request(
        &router,
        "GET",
        &format!("/api/sources/{source_name}/groups?managed_only=true&limit=1&offset=0"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["total"], 2, "{first}");
    assert_eq!(first["items"][0]["external_id"], ready_one);
    assert_eq!(first["items"][0]["management_available"], true);

    let (status, second) = common::request(
        &router,
        "GET",
        &format!("/api/sources/{source_name}/groups?managed_only=true&limit=1&offset=1"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["total"], 2, "{second}");
    assert_eq!(second["items"][0]["external_id"], ready_two);

    let (directory_source, directory_name) =
        insert_source(&pool, "directory.ldap", &json!({"allow_writes":true})).await;
    insert_group(&pool, directory_source, "cn=managed,dc=example", Some("member_dn"), false).await;
    let (status, none) = common::request(
        &router,
        "GET",
        &format!("/api/sources/{directory_name}/groups?managed_only=true"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{none}");
    assert_eq!(none["total"], 0, "{none}");
    assert_eq!(none["items"].as_array().unwrap().len(), 0);
}

#[sqlx::test]
async fn openldap_managed_group_listing_tracks_live_transactional_opt_in(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    sqlx::query(
        "update plugin_manifest set resource_spec=$1::jsonb \
         where package='test-source-fixture' and kind='provider' and name='directory.ldap'",
    )
    .bind(keycloak_spec())
    .execute(&pool)
    .await
    .unwrap();
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let config = json!({"allow_writes":true,"dialect":"openldap","mode":"ldaps",
        "user_parent_dn":"ou=people,dc=example","group_parent_dn":"ou=groups,dc=example"});
    let (source, name) = insert_source(&pool, "directory.ldap", &config).await;
    insert_group(&pool, source, "supported", Some("member_dn"), false).await;
    insert_group(&pool, source, "unsupported", Some("member_uid"), false).await;
    let url = format!("/api/sources/{name}/groups?managed_only=true");
    let (_, before) = common::request(&router, "GET", &url, Some(&cookie), None).await;
    assert_eq!(before["total"], 0, "{before}");
    sqlx::query("update source set config=jsonb_set(config,'{openldap_transactional_memberships}','true'::jsonb) where id=$1")
        .bind(source).execute(&pool).await.unwrap();
    let (status, enabled) = common::request(&router, "GET", &url, Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{enabled}");
    assert_eq!(enabled["total"], 1, "{enabled}");
    assert_eq!(enabled["items"][0]["external_id"], "supported");
    sqlx::query(
        "update source set config=jsonb_set(config,'{mode}','\"plain\"'::jsonb) where id=$1",
    )
    .bind(source)
    .execute(&pool)
    .await
    .unwrap();
    let (_, disabled) = common::request(&router, "GET", &url, Some(&cookie), None).await;
    assert_eq!(disabled["total"], 0, "{disabled}");
}

#[sqlx::test]
async fn managed_group_selection_is_refused_before_runs_schedules_and_live_allowlist_changes(
    pool: PgPool,
) {
    register_keycloak_catalog(&pool).await;
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let template = published_managed_template(&router, &pool, &cookie, &suffix).await;

    let good = "20000000-0000-4000-8000-000000000001";
    let absent_external = "20000000-0000-4000-8000-000000000002";
    let unlisted_external = "20000000-0000-4000-8000-000000000003";
    let posix_external = "20000000-0000-4000-8000-000000000004";
    let (source, _) = insert_source(
        &pool,
        "idp.keycloak",
        &json!({
            "allow_writes":true,
            "sync_memberships":true,
            "managed_group_ids":[good, absent_external, unlisted_external, posix_external]
        }),
    )
    .await;
    let good_group = insert_group(&pool, source, good, Some("keycloak_direct"), false).await;
    let absent_group =
        insert_group(&pool, source, absent_external, Some("keycloak_direct"), true).await;
    let unlisted_group =
        insert_group(&pool, source, unlisted_external, Some("keycloak_direct"), false).await;
    sqlx::query("update source set config=jsonb_set(config,'{managed_group_ids}',jsonb_build_array($2::text,$3::text,$4::text)) where id=$1")
        .bind(source)
        .bind(good)
        .bind(absent_external)
        .bind(posix_external)
        .execute(&pool)
        .await
        .unwrap();
    let posix_group = insert_group(&pool, source, posix_external, Some("member_dn"), false).await;

    let other_external = "20000000-0000-4000-8000-000000000005";
    let (other_source, _) = insert_source(
        &pool,
        "idp.keycloak",
        &json!({
            "allow_writes":true,
            "sync_memberships":true,
            "managed_group_ids":[other_external]
        }),
    )
    .await;
    let other_group =
        insert_group(&pool, other_source, other_external, Some("keycloak_direct"), false).await;

    let read_only_external = "20000000-0000-4000-8000-000000000006";
    let (read_only_source, _) = insert_source(
        &pool,
        "idp.keycloak",
        &json!({
            "allow_writes":false,
            "sync_memberships":true,
            "managed_group_ids":[read_only_external]
        }),
    )
    .await;
    let read_only_group =
        insert_group(&pool, read_only_source, read_only_external, Some("keycloak_direct"), false)
            .await;

    grant_group_scope(&pool, actor, source, good).await;

    let valid_input = json!({
        "expected_revision":2,
        "variables":{
            "source":source.to_string(),
            "group_id":good_group.to_string(),
            "second_group_id":good_group.to_string()
        }
    });
    let (status, preflight) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{template}/preflight"),
        Some(&cookie),
        Some(valid_input.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preflight}");
    assert_eq!(preflight["valid"], true, "{preflight}");

    let missing = Uuid::new_v4().to_string();
    let good_group_text = good_group.to_string();
    let invalid_cases = [
        ("missing", source, missing, good_group_text.clone(), "group_id"),
        ("absent", source, absent_group.to_string(), good_group_text.clone(), "group_id"),
        (
            "not allowlisted",
            source,
            unlisted_group.to_string(),
            good_group_text.clone(),
            "group_id",
        ),
        ("posix model", source, posix_group.to_string(), good_group_text.clone(), "group_id"),
        ("cross source", source, other_group.to_string(), good_group_text.clone(), "group_id"),
        (
            "write opt-in",
            read_only_source,
            read_only_group.to_string(),
            read_only_group.to_string(),
            "group_id",
        ),
        (
            "second group",
            source,
            good_group_text.clone(),
            unlisted_group.to_string(),
            "second_group_id",
        ),
    ];
    let request_count_before: i64 =
        sqlx::query_scalar("select count(*) from template_run_request where template_name=$1")
            .bind(&template)
            .fetch_one(&pool)
            .await
            .unwrap();
    for (label, source_id, group_id, second_group_id, field) in invalid_cases {
        let input = json!({
            "expected_revision":2,
            "variables":{
                "source":source_id.to_string(),
                "group_id":group_id,
                "second_group_id":second_group_id
            }
        });
        let (status, preflight) = common::request(
            &router,
            "POST",
            &format!("/api/templates/{template}/preflight"),
            Some(&cookie),
            Some(input.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{label}: {preflight}");
        assert_eq!(preflight["valid"], false, "{label}: {preflight}");
        assert_eq!(preflight["issues"][0]["field"], field, "{label}: {preflight}");
        assert_eq!(
            preflight["issues"][0]["code"], "managed_group_unavailable",
            "{label}: {preflight}"
        );

        let (status, body) = common::request(
            &router,
            "POST",
            &format!("/api/templates/{template}/run"),
            Some(&cookie),
            Some(json!({
                "expected_revision":2,
                "variables":input["variables"]
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {body}");

        let (status, body) = common::request(
            &router,
            "POST",
            &format!("/api/templates/{template}/schedules"),
            Some(&cookie),
            Some(json!({
                "expected_revision":2,
                "every_seconds":3600,
                "variables":input["variables"]
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {body}");
    }
    let request_count_after: i64 =
        sqlx::query_scalar("select count(*) from template_run_request where template_name=$1")
            .bind(&template)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(request_count_after, request_count_before);

    // Missing group/grant scope is refused before a run or schedule exists.
    sqlx::query("delete from resource_operation_grant where principal_id=$1 and source_id=$2")
        .bind(actor)
        .bind(source)
        .execute(&pool)
        .await
        .unwrap();
    let (status, body) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{template}/preflight"),
        Some(&cookie),
        Some(valid_input.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    grant_group_scope(&pool, actor, source, good).await;

    let (status, accepted) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{template}/run"),
        Some(&cookie),
        Some(valid_input.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");

    let (status, schedule) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{template}/schedules"),
        Some(&cookie),
        Some(json!({
            "expected_revision":2,
            "every_seconds":3600,
            "variables":valid_input["variables"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{schedule}");
    let schedule_id = schedule["id"].as_str().expect("schedule id");
    let internal = common::internal_router(pool.clone(), INTERNAL_TOKEN);
    let ok_fire = format!("managed-ok-{suffix}");
    let (status, receipt) = request_scheduled_run(&internal, schedule_id, &ok_fire).await;
    assert_eq!(status, StatusCode::OK, "{receipt}");

    // Removing the live allowlist entry after schedule creation stops the fire.
    sqlx::query(
        "update source set config=jsonb_set(config,'{managed_group_ids}',jsonb_build_array($2::text)) where id=$1",
    )
    .bind(source)
    .bind(unlisted_external)
    .execute(&pool)
    .await
    .unwrap();
    let removed_fire = format!("managed-removed-{suffix}");
    let (status, body) = request_scheduled_run(&internal, schedule_id, &removed_fire).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let fired: i64 =
        sqlx::query_scalar("select count(*) from template_run_request where fire_key=$1")
            .bind(&removed_fire)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(fired, 0);
}

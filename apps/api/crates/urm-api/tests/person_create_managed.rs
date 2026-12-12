//! Directory person requests settle only from their resource-operation outcome.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, types::Uuid};

mod common;

const TOKEN: &str = "person-managed-test-internal-token-0123456789";

struct ManagedFixture {
    pool: PgPool,
    internal: Router,
    actor: Uuid,
    source: Uuid,
    request: Uuid,
    login: String,
    mail: String,
}

async fn managed_fixture(pool: PgPool) -> ManagedFixture {
    let public = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
    let fields = ["login_names", "given_names", "surnames", "mail_addresses"];
    let mut attributes =
        vec![json!({"name":"id","title":"ID","value_type":"string","mutation_class":"protected"})];
    for name in fields {
        attributes.push(json!({"name":name,"title":name,"value_type":"string_list","mutable":true,
            "mutation_class":if name == "login_names" { "protected" } else { "ordinary" }}));
    }
    attributes.push(json!({"name":"password","title":"Password","value_type":"string",
        "mutable":true,"mutation_class":"protected","visibility":"secret"}));
    let spec = json!({"version":1,"types":[{"name":"user","title":"Users","identity_attribute":"id",
        "read":{"get":true},"attributes":attributes,"operations":[{"name":"create",
        "action":"directory.create_user","permission":"people.create","target":"collection",
        "effect":"create","idempotency":"unsafe","guarantee":"create",
        "attributes":["login_names","given_names","surnames","mail_addresses","password"]}]}]});
    let updated = sqlx::query("update plugin_manifest set resource_spec=$1 where package='test-source-fixture' and kind='provider' and name='directory.ldap'")
        .bind(&spec).execute(&pool).await.unwrap();
    assert_eq!(updated.rows_affected(), 1, "fixture provider descriptor owner");
    let stored_spec: Value = sqlx::query_scalar("select resource_spec from plugin_manifest where package='test-source-fixture' and kind='provider' and name='directory.ldap'")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(stored_spec, spec, "fixture provider descriptor");
    common::register_action(
        &pool,
        "test-source-fixture",
        "directory.create_user",
        json!({"type":"object","x-urm-resource-action":true}),
    )
    .await;
    common::register_action(
        &pool,
        "person-managed-wrapper",
        "resource.execute",
        json!({"type":"object"}),
    )
    .await;
    let providers: Vec<(String, String)> = sqlx::query_as("select package,content_digest from plugin_manifest where kind='provider' and name='directory.ldap'")
        .fetch_all(&pool).await.unwrap();
    let actions: Vec<(String, String, Value, Value, bool, Option<String>)> = sqlx::query_as("select package,content_digest,inputs_schema,outputs_schema,form_check,undo from plugin_manifest where kind='action' and name='directory.create_user'")
        .fetch_all(&pool).await.unwrap();
    assert_eq!(providers.len(), 1, "expected one directory provider owner");
    assert_eq!(actions.len(), 1, "expected one create action owner");
    assert_eq!(providers[0].0, "test-source-fixture");
    assert_eq!(actions[0].0, providers[0].0, "provider/action package mismatch");
    assert_eq!(actions[0].1, providers[0].1, "provider/action digest mismatch");
    assert_eq!(providers[0].1, common::TEST_CONTENT_DIGEST);
    assert_eq!(actions[0].2, json!({"type":"object","x-urm-resource-action":true}));
    assert_eq!(actions[0].3, json!({}));
    assert!(!actions[0].4, "create action is not a form check");
    assert!(actions[0].5.is_none(), "create action has no undo");
    let wrappers: Vec<(String, String, Value, Value, bool, Option<String>)> = sqlx::query_as("select package,content_digest,inputs_schema,outputs_schema,form_check,undo from plugin_manifest where kind='action' and name='resource.execute'")
        .fetch_all(&pool).await.unwrap();
    assert_eq!(wrappers.len(), 1, "expected one resource wrapper owner");
    assert_eq!(
        wrappers[0],
        (
            "person-managed-wrapper".to_owned(),
            common::TEST_CONTENT_DIGEST.to_owned(),
            json!({"type":"object"}),
            json!({}),
            false,
            None
        )
    );
    let suffix = common::unique_suffix();
    let source_name = format!("person-managed-{suffix}");
    let source = common::insert_source_with_config(
        &pool,
        &source_name,
        json!({"allow_writes":true,"person_match_key":"login"}),
    )
    .await;
    sqlx::query("insert into resource_operation_grant(principal_id,source_id,resource_type,operation,target,external_ids,attributes) values($1,$2,'user','create','collection','{}',array['login_names','given_names','surnames','mail_addresses','password'])")
        .bind(actor).bind(source).execute(&pool).await.unwrap();
    let login = format!("managed.{suffix}");
    let mail = format!("{login}@urm.test");
    let (status, body) = common::request(&public, "POST", "/api/people", Some(&cookie),
        Some(json!({"source_name":source_name,"login":login,"given_name":"Jane","surname":"Tester","mail":mail,"password":"fixture-password"}))).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let request = body["id"].as_str().unwrap().parse().unwrap();
    let persisted: (String, Option<Uuid>, Uuid) = sqlx::query_as(
        "select state,requested_by_principal_id,source_id from person_create_request where id=$1",
    )
    .bind(request)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(persisted, ("pending".to_owned(), Some(actor), source));
    ManagedFixture { pool, internal, actor, source, request, login, mail }
}

async fn post(internal: &Router, path: &str, payload: Value) -> Value {
    let (status, body) =
        common::request_with_bearer_and_body(internal, "POST", path, Some(TOKEN), payload).await;
    assert_eq!(status, StatusCode::OK, "{path}: {body}");
    body
}

async fn bind_and_claim(f: &ManagedFixture, operation: Uuid) -> Value {
    let temporal = format!("person-managed-{}", Uuid::new_v4());
    let workflow = format!("resource-operation/{operation}");
    let bound = post(
        &f.internal,
        &format!("/internal/resource-operations/{operation}/bind"),
        json!({"temporal_workflow_id":workflow,"temporal_run_id":temporal}),
    )
    .await;
    assert_eq!(bound["id"], json!(operation));
    assert_eq!(bound["source_id"], json!(f.source));
    let run: Uuid = sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,source_id,is_dry_run) values($1,$2,'urm.resource-operation','running',now(),$3,false) returning id")
        .bind(&workflow).bind(&temporal).bind(f.source).fetch_one(&f.pool).await.unwrap();
    let step: Uuid = sqlx::query_scalar("insert into run_step(run_id,node_id,phase,name,occurrence,accepted_inputs) values($1,'operation','execution','resource.execute',1,$2) returning id")
        .bind(run).bind(&bound["inputs"]).fetch_one(&f.pool).await.unwrap();
    sqlx::query("insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,inputs,open_fingerprint) values($1,1,1,'running',now(),$2,sha256(convert_to($2::jsonb::text,'UTF8')))")
        .bind(step).bind(&bound["inputs"]).execute(&f.pool).await.unwrap();
    let claim = post(
        &f.internal,
        &format!("/internal/runs/{temporal}/resource-operations/claim"),
        json!({"operation_id":operation,"step_id":step,"attempt":1,"pin":bound["pin"]}),
    )
    .await;
    assert_eq!(claim["state"], "execute");
    claim
}

type SecretPayload = (Option<Vec<u8>>, Option<Vec<u8>>, Option<i32>);

async fn payloads(f: &ManagedFixture) -> (SecretPayload, SecretPayload) {
    let request = sqlx::query_as("select password_ciphertext,password_nonce,password_key_version from person_create_request where id=$1")
        .bind(f.request).fetch_one(&f.pool).await.unwrap();
    let owned = sqlx::query_as(
        "select ciphertext,nonce,key_version from secret where person_create_owner_request_id=$1",
    )
    .bind(f.request)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    (request, owned)
}

async fn admit_and_claim(f: &ManagedFixture) -> (Uuid, Value) {
    let ticket =
        post(&f.internal, &format!("/internal/people/{}/resource-operation", f.request), json!({}))
            .await;
    let operation = ticket["id"].as_str().unwrap().parse().unwrap();
    let claim = bind_and_claim(f, operation).await;
    (operation, claim)
}

async fn complete(
    f: &ManagedFixture,
    operation: Uuid,
    claim: &Value,
    result: Value,
    error: Value,
) -> Value {
    post(
        &f.internal,
        &format!("/internal/resource-operations/{operation}/complete"),
        json!({"lease_id":claim["lease_id"],"result":result,"error":error}),
    )
    .await
}

fn provider_result(source: Uuid, resource_type: &str, external_id: &str) -> Value {
    json!({"status":"applied","resource":{"ref":{"source_id":source,"resource_type":resource_type,"external_id":external_id},
        "attributes":{"id":external_id},"freshness":{"origin":"live","observed_at":"2026-01-01T00:00:00Z"}},"changed_attributes":[]})
}

async fn request_state(f: &ManagedFixture) -> (String, Option<Uuid>) {
    sqlx::query_as("select state,person_id from person_create_request where id=$1")
        .bind(f.request)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

async fn account_count(f: &ManagedFixture) -> i64 {
    sqlx::query_scalar("select count(*) from account where source_id=$1")
        .bind(f.source)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

#[sqlx::test]
async fn managed_person_pending_and_unknown_retain_payloads_and_operation(pool: PgPool) {
    let f = managed_fixture(pool).await;
    let (operation, claim) = admit_and_claim(&f).await;
    let original = payloads(&f).await;
    assert!(original.0.0.is_some() && original.0.1.is_some() && original.0.2.is_some());
    assert_eq!(original.0, original.1);
    let settle = format!("/internal/people/{}/create-result", f.request);
    assert_eq!(post(&f.internal, &settle, json!({})).await["state"], "pending");
    assert_eq!(request_state(&f).await, ("pending".to_owned(), None));
    assert_eq!(account_count(&f).await, 0);
    let completion =
        complete(&f, operation, &claim, Value::Null, json!({"code":"effect_unknown"})).await;
    assert_eq!(completion["status"], "unknown");
    assert_eq!(post(&f.internal, &settle, json!({})).await["state"], "pending");
    let ticket =
        post(&f.internal, &format!("/internal/people/{}/resource-operation", f.request), json!({}))
            .await;
    assert_eq!(ticket["id"], json!(operation));
    assert_eq!(request_state(&f).await, ("pending".to_owned(), None));
    assert_eq!(payloads(&f).await, original);
    assert_eq!(account_count(&f).await, 0);
    let origin: (Uuid, i64) = sqlx::query_as("select x.operation_id,(select count(*) from resource_operation o where o.source_id=x.source_id) from person_create_resource_origin x where x.request_id=$1")
        .bind(f.request).fetch_one(&f.pool).await.unwrap();
    assert_eq!(origin, (operation, 1));
}

#[sqlx::test]
async fn managed_person_not_applied_failure_clears_both_secret_payloads(pool: PgPool) {
    let f = managed_fixture(pool).await;
    let (operation, claim) = admit_and_claim(&f).await;
    let before = payloads(&f).await;
    assert!(before.0.0.is_some() && before.1.0.is_some());
    let completion =
        complete(&f, operation, &claim, Value::Null, json!({"code":"permission_denied"})).await;
    assert_eq!(completion["status"], "failed");
    let settled =
        post(&f.internal, &format!("/internal/people/{}/create-result", f.request), json!({}))
            .await;
    assert_eq!(settled, json!({"request_id":f.request,"state":"failed"}));
    assert_eq!(request_state(&f).await, ("failed".to_owned(), None));
    assert_eq!(payloads(&f).await, ((None, None, None), (None, None, None)));
    assert_eq!(account_count(&f).await, 0);
}

#[sqlx::test]
async fn managed_person_invalid_provider_identity_never_binds_business_account(pool: PgPool) {
    for variant in ["source", "type", "noncanonical"] {
        let f = managed_fixture(pool.clone()).await;
        let (operation, claim) = admit_and_claim(&f).await;
        let before = payloads(&f).await;
        let source = if variant == "source" { Uuid::new_v4() } else { f.source };
        let resource_type = if variant == "type" { "group" } else { "user" };
        let external_id = if variant == "noncanonical" {
            Uuid::new_v4().to_string().to_uppercase()
        } else {
            Uuid::new_v4().to_string()
        };
        let completion = complete(
            &f,
            operation,
            &claim,
            provider_result(source, resource_type, &external_id),
            Value::Null,
        )
        .await;
        let settle = format!("/internal/people/{}/create-result", f.request);
        if variant == "noncanonical" {
            assert_eq!(completion["status"], "succeeded", "{completion}");
            let (status, _) = common::request_with_bearer_and_body(
                &f.internal,
                "POST",
                &settle,
                Some(TOKEN),
                json!({}),
            )
            .await;
            assert_ne!(status, StatusCode::OK);
        } else {
            assert_eq!(completion["status"], "unknown", "{completion}");
            assert_eq!(post(&f.internal, &settle, json!({})).await["state"], "pending");
        }
        assert_eq!(request_state(&f).await, ("pending".to_owned(), None));
        assert_eq!(payloads(&f).await, before);
        assert_eq!(account_count(&f).await, 0);
    }
}

#[sqlx::test]
async fn managed_person_existing_account_collision_does_not_relink_or_clear_secrets(pool: PgPool) {
    let f = managed_fixture(pool).await;
    let directory_id = Uuid::new_v4().to_string();
    let existing: Uuid = sqlx::query_scalar("insert into person(primary_source_id,display_name) values($1,'Existing owner') returning id")
        .bind(f.source).fetch_one(&f.pool).await.unwrap();
    sqlx::query("insert into account(source_id,external_id,person_id) values($1,$2,$3)")
        .bind(f.source)
        .bind(&directory_id)
        .bind(existing)
        .execute(&f.pool)
        .await
        .unwrap();
    let (operation, claim) = admit_and_claim(&f).await;
    let before = payloads(&f).await;
    let completion = complete(
        &f,
        operation,
        &claim,
        provider_result(f.source, "user", &directory_id),
        Value::Null,
    )
    .await;
    assert_eq!(completion["status"], "succeeded", "{completion}");
    let (status, _) = common::request_with_bearer_and_body(
        &f.internal,
        "POST",
        &format!("/internal/people/{}/create-result", f.request),
        Some(TOKEN),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(request_state(&f).await, ("pending".to_owned(), None));
    assert_eq!(payloads(&f).await, before);
    assert_eq!(account_count(&f).await, 1);
    let owner: Uuid =
        sqlx::query_scalar("select person_id from account where source_id=$1 and external_id=$2")
            .bind(f.source)
            .bind(&directory_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(owner, existing);
    let people: i64 = sqlx::query_scalar("select count(*) from person where primary_source_id=$1")
        .bind(f.source)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(people, 1);
}

#[sqlx::test]
async fn managed_person_success_maps_request_and_settles_saved_completion_idempotently(
    pool: PgPool,
) {
    let f = managed_fixture(pool).await;
    let path = format!("/internal/people/{}/resource-operation", f.request);
    let ticket = post(&f.internal, &path, json!({})).await;
    let operation: Uuid = ticket["id"].as_str().unwrap().parse().unwrap();
    let repeated = post(&f.internal, &path, json!({})).await;
    assert_eq!(repeated["id"], json!(operation));
    let saved: Value = sqlx::query_scalar("select request from resource_operation where id=$1")
        .bind(operation)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        saved["target"],
        json!({"kind":"collection","ref":{"source_id":f.source,"resource_type":"user"}})
    );
    assert_eq!(saved["values"]["login_names"], json!([f.login]));
    assert_eq!(saved["values"]["given_names"], json!(["Jane"]));
    assert_eq!(saved["values"]["surnames"], json!(["Tester"]));
    assert_eq!(saved["values"]["mail_addresses"], json!([f.mail]));
    let owned_before: (Option<Vec<u8>>, Option<Vec<u8>>, Option<i32>) = sqlx::query_as(
        "select ciphertext,nonce,key_version from secret where person_create_owner_request_id=$1",
    )
    .bind(f.request)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert!(owned_before.0.is_some() && owned_before.1.is_some() && owned_before.2.is_some());
    let request_secret: (Option<Vec<u8>>, Option<Vec<u8>>, Option<i32>) = sqlx::query_as("select password_ciphertext,password_nonce,password_key_version from person_create_request where id=$1")
        .bind(f.request).fetch_one(&f.pool).await.unwrap();
    assert_eq!(request_secret, owned_before);
    let claim = bind_and_claim(&f, operation).await;
    let directory_id = Uuid::new_v4().to_string();
    let reference = json!({"source_id":f.source,"resource_type":"user","external_id":directory_id});
    let completion = post(&f.internal, &format!("/internal/resource-operations/{operation}/complete"),
        json!({"lease_id":claim["lease_id"],"result":{"status":"applied","resource":{
            "ref":reference,"attributes":{"id":directory_id},
            "freshness":{"origin":"live","observed_at":"2026-01-01T00:00:00Z"}},"changed_attributes":[]},"error":null})).await;
    assert_eq!(completion["status"], "succeeded", "{completion}");
    sqlx::query("delete from resource_operation_grant where principal_id=$1 and source_id=$2")
        .bind(f.actor)
        .bind(f.source)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("update principal set oidc_groups='{}' where id=$1")
        .bind(f.actor)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("update plugin_manifest set content_digest=$1 where package='test-source-fixture' and kind='provider' and name='directory.ldap'")
        .bind(format!("sha256:{}", "b".repeat(64))).execute(&f.pool).await.unwrap();
    sqlx::query("update source set config='{}'::jsonb where id=$1")
        .bind(f.source)
        .execute(&f.pool)
        .await
        .unwrap();
    let settle_path = format!("/internal/people/{}/create-result", f.request);
    let result = post(&f.internal, &settle_path, json!({})).await;
    assert_eq!(result, json!({"request_id":f.request,"state":"created"}));
    let (person, ciphertext, nonce, version): (Uuid, Option<Vec<u8>>, Option<Vec<u8>>, Option<i32>) = sqlx::query_as("select person_id,password_ciphertext,password_nonce,password_key_version from person_create_request where id=$1")
        .bind(f.request).fetch_one(&f.pool).await.unwrap();
    assert_eq!((ciphertext, nonce, version), (None, None, None));
    let owner: (Option<Vec<u8>>, Option<Vec<u8>>, Option<i32>) = sqlx::query_as(
        "select ciphertext,nonce,key_version from secret where person_create_owner_request_id=$1",
    )
    .bind(f.request)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(owner, (None, None, None));
    let account_person: Uuid =
        sqlx::query_scalar("select person_id from account where source_id=$1 and external_id=$2")
            .bind(f.source)
            .bind(&directory_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(account_person, person);
    assert_eq!(post(&f.internal, &settle_path, json!({})).await, result);
    let counts: (i64, i64) = sqlx::query_as("select (select count(*) from person where id=$1),(select count(*) from account where source_id=$2 and external_id=$3)")
        .bind(person).bind(f.source).bind(&directory_id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(counts, (1, 1));
}

#[tokio::test]
async fn settlement_before_admission_keeps_request_pending_and_password_intact() {
    let _registry = common::CATALOG_SUITE.lock().await;
    let (public, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let cookie = common::authenticated_cookie(&public, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let source_name = format!("person-managed-{suffix}");
    let source = common::insert_source_with_config(
        &pool,
        &source_name,
        json!({"allow_writes":true,"person_match_key":"login"}),
    )
    .await;
    let login = format!("managed.{suffix}");
    let (status, created) = common::request(
        &public,
        "POST",
        "/api/people",
        Some(&cookie),
        Some(json!({"source_name":source_name,"login":login,"given_name":"Jane",
            "surname":"Tester","mail":format!("{login}@urm.test"),"password":"fixture-password"})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let id: Uuid = created["id"].as_str().unwrap().parse().unwrap();
    let before: (Option<Vec<u8>>, Option<Vec<u8>>, Option<i32>) = sqlx::query_as(
        "select password_ciphertext,password_nonce,password_key_version from person_create_request where id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(before.0.is_some() && before.1.is_some() && before.2.is_some());

    for _ in 0..2 {
        let (status, result) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &format!("/internal/people/{id}/create-result"),
            Some(TOKEN),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result, json!({"request_id":id,"state":"pending"}));
    }
    let after: (String, Option<Vec<u8>>, Option<Vec<u8>>, Option<i32>) = sqlx::query_as(
        "select state,password_ciphertext,password_nonce,password_key_version from person_create_request where id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (after.0.as_str(), after.1, after.2, after.3),
        ("pending", before.0, before.1, before.2)
    );
    let origins: i64 = sqlx::query_scalar(
        "select count(*) from person_create_resource_origin where request_id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(origins, 0);
    let accounts: i64 = sqlx::query_scalar("select count(*) from account where source_id=$1")
        .bind(source)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(accounts, 0);
}

//! Person-owned resource origin and secret retention boundaries.

use axum::http::StatusCode;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

mod common;

const TOKEN: &str = "person-create-origin-token-0123456789";

async fn fixture_for(pool: &PgPool, existing_actor: Option<Uuid>) -> (Uuid, Uuid, Uuid, String) {
    let actor = existing_actor.unwrap_or_else(Uuid::new_v4);
    let source = Uuid::new_v4();
    let request_id = Uuid::new_v4();
    let operation = Uuid::new_v4();
    let name = format!("person-create-{request_id}");
    let encrypted = common::test_keyring().encrypt(b"fixture-value").unwrap();
    if existing_actor.is_none() {
        sqlx::query(
            "insert into principal(id,subject,display_name) values($1,$2,'origin fixture')",
        )
        .bind(actor)
        .bind(format!("origin-{actor}"))
        .execute(pool)
        .await
        .unwrap();
    }
    let config = format!("fixture-config-{source}");
    let victim = format!("victim-note-{source}");
    let encrypted_config = common::test_keyring().encrypt(b"fixture-configuration").unwrap();
    for name in [&config, &victim] {
        sqlx::query("insert into secret(name,ciphertext,nonce,key_version) values($1,$2,$3,1)")
            .bind(name.as_str())
            .bind(&encrypted_config.ciphertext)
            .bind(&encrypted_config.nonce)
            .execute(pool)
            .await
            .unwrap();
    }
    sqlx::query("insert into source(id,name,kind,config) values($1,$2,'test.provider',$3)")
        .bind(source)
        .bind(format!("origin-{source}"))
        .bind(json!({
            // The source-config contract is the raw secret name, exactly what the
            // guarded source validator accepts for an `urm-secret-ref` field.
            "fixture_config": config,
            // A plain field that carries a real secret name must not authorize it.
            "note": victim,
        }))
        .execute(pool)
        .await
        .unwrap();
    let config_schema = json!({"type":"object","properties":{
        "fixture_config":{"type":"string","format":"urm-secret-ref"},
        "note":{"type":"string"}}});
    sqlx::query("insert into plugin_manifest(package,kind,name,config_schema,content_digest) values('origin-fixture','provider','test.provider',$1,$2) on conflict (package,kind,name) do update set config_schema=excluded.config_schema, content_digest=excluded.content_digest")
        .bind(&config_schema)
        .bind(common::TEST_CONTENT_DIGEST)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("insert into person_create_request(id,source_id,login,given_name,surname,mail,requested_by_principal_id,password_ciphertext,password_nonce,password_key_version) values($1,$2,$3,'Given','Surname','fixture@example.invalid',$4,$5,$6,1)")
        .bind(request_id).bind(source).bind(format!("origin-{request_id}"))
        .bind(actor).bind(&encrypted.ciphertext).bind(&encrypted.nonce).execute(pool).await.unwrap();
    sqlx::query("insert into secret(name,ciphertext,nonce,key_version,person_create_owner_request_id) values($1,$2,$3,1,$4)")
        .bind(&name).bind(&encrypted.ciphertext).bind(&encrypted.nonce).bind(request_id)
        .execute(pool).await.unwrap();
    let request = json!({"target":{"kind":"collection","ref":{"source_id":source,"resource_type":"user"}},"operation":"create","required_guarantee":"create","values":{"password":format!("secret://{name}")},"preconditions":{}});
    let spec = json!({"version":1,"types":[{"name":"user","title":"Users","identity_attribute":"id","attributes":[
        {"name":"id","title":"ID","value_type":"string","mutation_class":"protected"},
        {"name":"password","title":"Password","value_type":"string","mutable":true,"visibility":"secret","mutation_class":"protected"}],
        "operations":[{"name":"create","action":"directory.create_user","permission":"people.create","target":"collection","effect":"create","idempotency":"unsafe","guarantee":"create","attributes":["password"]}]}]});
    sqlx::query("insert into resource_operation(id,requested_by_principal_id,source_id,request,idempotency_key,safe_plan,source_updated_at,provider_package,provider_kind,content_digest,resource_spec,action_pin,wrapper_pin) values($1,$2,$3,$4,$5,'{}',(select updated_at from source where id=$3),'origin-fixture','test.provider',$6,$7::jsonb,'{}','{}')")
        .bind(operation).bind(actor).bind(source).bind(request).bind(format!("person-create:{request_id}"))
        .bind(common::TEST_CONTENT_DIGEST).bind(&spec).execute(pool).await.unwrap();
    sqlx::query("insert into person_create_resource_origin(request_id,operation_id,source_id,requester_id,intent_fingerprint,secret_name) values($1,$2,$3,$4,$5,$6)")
        .bind(request_id).bind(operation).bind(source).bind(actor).bind(vec![3_u8; 32]).bind(&name)
        .execute(pool).await.unwrap();
    (request_id, operation, source, name)
}

async fn fixture(pool: &PgPool) -> (Uuid, Uuid, Uuid, String) {
    fixture_for(pool, None).await
}

#[tokio::test]
async fn origin_request_and_secret_identity_cannot_be_reassigned_or_deleted() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let (request, operation, _, name) = fixture(&pool).await;
    assert!(
        sqlx::query(
            "update person_create_resource_origin set intent_fingerprint=$2 where request_id=$1"
        )
        .bind(request)
        .bind(vec![4_u8; 32])
        .execute(&pool)
        .await
        .is_err()
    );
    assert!(
        sqlx::query("delete from person_create_resource_origin where request_id=$1")
            .bind(request)
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("update person_create_request set login='substituted' where id=$1")
            .bind(request)
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("update secret set ciphertext=$2 where name=$1")
            .bind(&name)
            .bind(vec![5_u8; 32])
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("delete from secret where name=$1").bind(&name).execute(&pool).await.is_err()
    );
    assert!(
        sqlx::query("update resource_operation set action_pin='{\"changed\":true}' where id=$1")
            .bind(operation)
            .execute(&pool)
            .await
            .is_err()
    );
}

/// The row that records a person's creation origin is immutable and pins its
/// source with `ON DELETE RESTRICT`
/// (`migrations/0001_init.sql`). Deleting that source
/// is the documented `409`, not an internal error, and leaves both rows behind.
#[tokio::test]
async fn source_retained_by_a_person_create_origin_is_not_deletable() {
    let (public, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
    let (request, _, source, _) = fixture(&pool).await;
    let name: String = sqlx::query_scalar("select name from source where id=$1")
        .bind(source)
        .fetch_one(&pool)
        .await
        .unwrap();

    let (status, body) = common::request_text(
        &public,
        "DELETE",
        &format!("/api/sources/{name}"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body, "source is retained by a person-create origin");
    let kept_source: bool = sqlx::query_scalar("select exists(select 1 from source where id=$1)")
        .bind(source)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(kept_source, "a refused delete keeps the source row");
    let kept_origin: bool = sqlx::query_scalar(
        "select exists(select 1 from person_create_resource_origin where request_id=$1 and source_id=$2)",
    )
    .bind(request)
    .bind(source)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(kept_origin, "a refused delete keeps the person-create origin");
}

#[tokio::test]
async fn unknown_effect_cannot_be_settled_as_safe_failure_or_erased() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let (request, operation, _, name) = fixture(&pool).await;
    sqlx::query("update resource_operation set status='running',lease_id=$2,lease_expires_at=clock_timestamp()+interval '2 minutes' where id=$1")
        .bind(operation).bind(Uuid::new_v4()).execute(&pool).await.unwrap();
    sqlx::query("update resource_operation set status='unknown',error='{\"code\":\"effect_unknown\"}',completed_at=clock_timestamp() where id=$1")
        .bind(operation).execute(&pool).await.unwrap();
    assert!(sqlx::query("update person_create_request set state='failed',password_ciphertext=null,password_nonce=null,password_key_version=null where id=$1")
        .bind(request).execute(&pool).await.is_err());
    assert!(
        sqlx::query("delete from secret where name=$1").bind(name).execute(&pool).await.is_err()
    );
}

#[tokio::test]
async fn person_secret_is_neither_a_public_credential_nor_unscoped_worker_secret() {
    let (public, pool) = common::router_and_pool().await;
    let (cookie, _) = common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
    let (_, _, _, name) = fixture(&pool).await;
    let (status, listed) =
        common::request(&public, "GET", "/api/secrets", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!listed.to_string().contains(&name));
    let (status, _) =
        common::request(&public, "DELETE", &format!("/api/secrets/{name}"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let internal = common::internal_router(pool, TOKEN);
    let (status, _) =
        common::request_with_bearer(&internal, &format!("/internal/secrets/{name}"), Some(TOKEN))
            .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn scoped_secret_requires_active_owner_lease_and_allows_configuration() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let (_, operation, source, name) = fixture(&pool).await;
    let (_, _, _, foreign) = fixture(&pool).await;
    let lease = Uuid::new_v4();
    let temporal = format!("person-origin-{}", Uuid::new_v4());
    let workflow = format!("resource-operation/{operation}");
    sqlx::query("insert into run(temporal_run_id,temporal_workflow_id,workflow_type,status,started_at,source_id) values($1,$2,'urm.resource-operation','running',now(),$3)")
        .bind(&temporal).bind(&workflow).bind(source).execute(&pool).await.unwrap();
    sqlx::query("update resource_operation set status='running',lease_id=$2,lease_expires_at=clock_timestamp()+interval '2 minutes',temporal_run_id=$3,temporal_workflow_id=$4 where id=$1")
        .bind(operation).bind(lease).bind(&temporal).bind(&workflow).execute(&pool).await.unwrap();
    let config = format!("fixture-config-{source}");
    let victim = format!("victim-note-{source}");
    let internal = common::internal_router(pool.clone(), TOKEN);
    let path = format!("/internal/runs/{temporal}/resource-operations/{operation}/secret");
    for allowed in [&name, &config] {
        let (status, _) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &path,
            Some(TOKEN),
            json!({"lease_id":lease,"name":allowed}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    // A plain configuration field that happens to contain the scheme names no
    // credential: only a `urm-secret-ref` field does.
    let (status, _) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &path,
        Some(TOKEN),
        json!({"lease_id":lease,"name":victim}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for (bad_lease, denied) in [(lease, &foreign), (Uuid::new_v4(), &name)] {
        let (status, _) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &path,
            Some(TOKEN),
            json!({"lease_id":bad_lease,"name":denied}),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}

/// An expired lease is created lawfully at the first binding transition; the
/// fence forbids rewriting a bound lease, not binding it already expired.
#[tokio::test]
async fn scoped_secret_refuses_an_operation_bound_with_an_expired_lease() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let (_, operation, source, name) = fixture(&pool).await;
    let lease = Uuid::new_v4();
    let temporal = format!("person-origin-expired-{}", Uuid::new_v4());
    let workflow = format!("resource-operation/{operation}");
    sqlx::query("insert into run(temporal_run_id,temporal_workflow_id,workflow_type,status,started_at,source_id) values($1,$2,'urm.resource-operation','running',now(),$3)")
        .bind(&temporal).bind(&workflow).bind(source).execute(&pool).await.unwrap();
    let bound = sqlx::query("update resource_operation set status='running',lease_id=$2,lease_expires_at=clock_timestamp()-interval '1 minute',temporal_run_id=$3,temporal_workflow_id=$4 where id=$1 and status='planned'")
        .bind(operation).bind(lease).bind(&temporal).bind(&workflow).execute(&pool).await.unwrap();
    assert_eq!(bound.rows_affected(), 1, "the first binding transition is lawful");
    let internal = common::internal_router(pool.clone(), TOKEN);
    let path = format!("/internal/runs/{temporal}/resource-operations/{operation}/secret");
    let (status, _) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &path,
        Some(TOKEN),
        json!({"lease_id":lease,"name":name}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let stored: Option<Vec<u8>> = sqlx::query_scalar("select ciphertext from secret where name=$1")
        .bind(&name)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(stored.is_some(), "an expired lease does not clear the secret");
}

#[tokio::test]
async fn public_execute_cannot_detach_a_person_origin() {
    let (public, pool) = common::router_and_pool().await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
    let (_, operation, source, _) = fixture_for(&pool, Some(actor)).await;
    let path = format!("/api/sources/origin-{source}/resources/operations/{operation}/execute");
    let (status, _) = common::request(&public, "POST", &path, Some(&cookie), None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let state: String = sqlx::query_scalar("select status from resource_operation where id=$1")
        .bind(operation)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(state, "planned");
}

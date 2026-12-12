//! The completion response is the persisted, sanitized outcome, including replays.

use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

mod common;

const TOKEN: &str = "resource-operation-completion-token-0123456789";

async fn running_operation(pool: &sqlx::PgPool) -> (Uuid, Uuid, Uuid) {
    let actor = Uuid::new_v4();
    let source = Uuid::new_v4();
    let id = Uuid::new_v4();
    let lease = Uuid::new_v4();
    sqlx::query("insert into principal (id,subject,display_name) values ($1,$2,'completion test')")
        .bind(actor)
        .bind(format!("completion-{actor}"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("insert into source (id,name,kind) values ($1,$2,'test.provider')")
        .bind(source)
        .bind(format!("completion-{source}"))
        .execute(pool)
        .await
        .unwrap();
    let request = json!({"target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},"operation":"edit","required_guarantee":"backend_atomic","values":{"label":"new"},"preconditions":{"version":"v1"}});
    let spec = json!({"version":1,"types":[{"name":"user","title":"Users","identity_attribute":"id","attributes":[{"name":"id","title":"ID","value_type":"string","mutation_class":"ordinary"},{"name":"label","title":"Label","value_type":"string","mutation_class":"ordinary","mutable":true}],"operations":[{"name":"edit","action":"user.edit","permission":"sources.manage","target":"object","effect":"write","idempotency":"safe","guarantee":"backend_atomic","attributes":["label"]}]}]});
    sqlx::query("insert into resource_operation (id,requested_by_principal_id,source_id,request,idempotency_key,safe_plan,source_updated_at,provider_package,provider_kind,content_digest,resource_spec,action_pin,wrapper_pin,status,lease_id,lease_expires_at) values ($1,$2,$3,$4::jsonb,$5,'{}'::jsonb,now(),'test','test.provider',$6,$7::jsonb,'{}'::jsonb,'{}'::jsonb,'running',$8,clock_timestamp()+interval '2 minutes')")
        .bind(id).bind(actor).bind(source).bind(request.to_string()).bind(id.to_string())
        .bind(format!("sha256:{}", "a".repeat(64))).bind(spec.to_string()).bind(lease)
        .execute(pool).await.unwrap();
    (id, lease, source)
}

async fn complete(
    router: &axum::Router,
    id: Uuid,
    lease: Uuid,
    result: Value,
) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(
        router,
        "POST",
        &format!("/internal/resource-operations/{id}/complete"),
        Some(TOKEN),
        json!({"lease_id":lease,"result":result,"error":null}),
    )
    .await
}

#[tokio::test]
async fn invalid_completion_is_authoritative_and_replay_is_stable() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let router = common::internal_router(pool.clone(), TOKEN);
    let (id, lease, _) = running_operation(&pool).await;
    let applied =
        json!({"status":"applied","resource":null,"changed_attributes":["label","label"]});
    let (status, body) = complete(&router, id, lease, applied).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "unknown");
    assert_eq!(body["error"]["code"], "effect_unknown");
    let (status, replay) = complete(
        &router,
        id,
        lease,
        json!({"status":"applied","resource":null,"changed_attributes":["label"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(replay, body);
    let (status, _) = complete(&router, id, Uuid::new_v4(), json!({"status":"applied"})).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn successful_completion_replays_stored_result() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let router = common::internal_router(pool.clone(), TOKEN);
    let (id, lease, _) = running_operation(&pool).await;
    let result = json!({"status":"unchanged","resource":null,"changed_attributes":[]});
    let (status, body) = complete(&router, id, lease, result).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "succeeded");
    let (status, replay) =
        complete(&router, id, lease, json!({"status":"applied","changed_attributes":["label"]}))
            .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(replay, body);
}

#[tokio::test]
async fn object_guard_conflicts_and_unknown_cannot_be_released() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let (id, lease, source) = running_operation(&pool).await;
    let (other, other_lease, _) = running_operation(&pool).await;
    sqlx::query("insert into resource_object_effect_guard (source_id,resource_type,external_id,identity_digest,operation_id,lease_id,status) values ($1,'user','id-1',sha256(convert_to('user','UTF8') || decode('00','hex') || convert_to('id-1','UTF8')),$2,$3,'running')")
        .bind(source).bind(id).bind(lease).execute(&pool).await.unwrap();
    let conflict = sqlx::query("insert into resource_object_effect_guard (source_id,resource_type,external_id,identity_digest,operation_id,lease_id,status) values ($1,'user','id-1',sha256(convert_to('user','UTF8') || decode('00','hex') || convert_to('id-1','UTF8')),$2,$3,'running')")
        .bind(source).bind(other).bind(other_lease).execute(&pool).await.unwrap_err();
    assert!(
        conflict.as_database_error().is_some_and(sqlx::error::DatabaseError::is_unique_violation)
    );
    sqlx::query("update resource_operation set status='unknown',error='{\"code\":\"effect_unknown\"}'::jsonb,completed_at=clock_timestamp() where id=$1")
        .bind(id).execute(&pool).await.unwrap();
    sqlx::query("update resource_object_effect_guard set status='unknown' where operation_id=$1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        sqlx::query("delete from resource_object_effect_guard where operation_id=$1")
            .bind(id)
            .execute(&pool)
            .await
            .is_err()
    );
}

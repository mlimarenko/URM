//! Grants follow declared operation channels, and stale grants remain removable.

use axum::http::StatusCode;
use serde_json::json;
use sqlx::PgPool;

mod common;

#[sqlx::test]
async fn access_admission_collection_grant_round_trips_through_policy_api(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let (cookie, principal) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let package = format!("collection-policy-{suffix}");
    let kind = format!("test.collection_{suffix}");
    let name = format!("collection-policy-{suffix}");
    common::register_provider_for_package(&pool, &package, &kind, json!({"type":"object"})).await;
    let spec = json!({"version":1,"types":[
        {"name":"group","title":"Groups","identity_attribute":"id","read":{"get":true},"attributes":[{"name":"id","title":"ID","value_type":"string","mutation_class":"protected"}],"operations":[
            {"name":"grant","action":"access.grant","permission":"access.manage","target":"object","effect":"access","idempotency":"unsafe","guarantee":"access_owner","managed_by":"access"}]},
        {"name":"user","title":"Users","identity_attribute":"id","read":{"get":true},"attributes":[{"name":"id","title":"ID","value_type":"string","mutation_class":"protected"}]}
    ]});
    sqlx::query("update plugin_manifest set resource_spec=$3::jsonb where package=$1 and kind='provider' and name=$2")
        .bind(&package).bind(&kind).bind(spec.to_string()).execute(&pool).await.unwrap();
    common::register_action(&pool, &package, "access.grant", json!({"type":"object"})).await;
    sqlx::query("insert into source(name,kind,config) values($1,$2,'{}'::jsonb)")
        .bind(&name)
        .bind(&kind)
        .execute(&pool)
        .await
        .unwrap();
    let path = format!("/api/sources/{name}/resources/grants");
    let grant = json!({"principal_id":principal,"resource_type":"user","operation":"access.grant","target":"collection","scope":"target","container_type":"","external_ids":[],"attributes":[]});
    let (status, body) =
        common::request(&router, "PUT", &path, Some(&cookie), Some(grant.clone())).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = common::request(&router, "GET", &path, Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!([grant]));
    let selector = json!({"principal_id":principal,"resource_type":"user","operation":"access.grant","target":"collection","scope":"target","container_type":""});
    let (status, body) =
        common::request(&router, "DELETE", &path, Some(&cookie), Some(selector)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (_, body) = common::request(&router, "GET", &path, Some(&cookie), None).await;
    assert_eq!(body, json!([]));
}

#[tokio::test]
async fn target_grants_include_each_declared_writable_channel() {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, principal) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let package = format!("grant-channels-{suffix}");
    let kind = format!("test.grant_channels_{suffix}");
    let name = format!("grant-channels-{suffix}");
    let action = format!("test.edit_{suffix}");
    common::register_provider_for_package(&pool, &package, &kind, json!({"type":"object"})).await;
    common::register_action(
        &pool,
        &package,
        &action,
        json!({"type":"object","x-urm-resource-action":true}),
    )
    .await;
    let spec = json!({"version":1,"types":[{
        "name":"user","title":"Users","identity_attribute":"id","read":{"get":true},
        "attributes":[
            {"name":"id","title":"ID","value_type":"string","mutation_class":"protected"},
            {"name":"label","title":"Label","value_type":"string","mutable":true,"mutation_class":"ordinary"},
            {"name":"password","title":"Password","value_type":"string","mutable":true,"visibility":"secret","mutation_class":"protected"},
            {"name":"enabled","title":"Enabled","value_type":"boolean","mutable":true,"mutation_class":"security"},
            {"name":"unoffered","title":"Not offered","value_type":"string","mutable":true,"mutation_class":"ordinary"}
        ],
        "operations":[{"name":"edit","action":action,"permission":"sources.manage",
            "target":"object","effect":"write","idempotency":"safe","guarantee":"backend_atomic",
            "attributes":["label"],"secret_attributes":["password"],"security_attributes":["enabled"]}]
    }]});
    sqlx::query("update plugin_manifest set resource_spec=$3 where package=$1 and kind='provider' and name=$2")
        .bind(&package).bind(&kind).bind(spec).execute(&pool).await.unwrap();
    sqlx::query("insert into source(name,kind,config) values($1,$2,'{}'::jsonb)")
        .bind(&name)
        .bind(&kind)
        .execute(&pool)
        .await
        .unwrap();
    let path = format!("/api/sources/{name}/resources/grants");
    let mut grant = json!({"principal_id":principal,"resource_type":"user","operation":"edit",
        "target":"object","scope":"target","container_type":"","external_ids":["user-id"],"attributes":[]});
    for attributes in
        [vec!["label"], vec!["password"], vec!["enabled"], vec!["label", "password", "enabled"]]
    {
        grant["attributes"] = json!(attributes);
        let (status, body) =
            common::request(&router, "PUT", &path, Some(&cookie), Some(grant.clone())).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }
    for attribute in ["id", "unoffered", "unknown"] {
        let mut refused = grant.clone();
        refused["attributes"] = json!([attribute]);
        let (status, _) =
            common::request(&router, "PUT", &path, Some(&cookie), Some(refused)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (status, stored) = common::request(&router, "GET", &path, Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stored, json!([grant]));
}

#[sqlx::test]
async fn reference_grant_requires_capability_but_delete_survives_removal(pool: PgPool) {
    let router = common::router_with_fixture_pool(pool.clone()).await;
    let (cookie, principal) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let package = format!("access-policy-{suffix}");
    let kind = format!("test.access_{suffix}");
    let name = format!("access-policy-{suffix}");
    common::register_provider_for_package(&pool, &package, &kind, json!({"type":"object"})).await;
    let spec = json!({"version":1,"types":[
        {"name":"group","title":"Groups","identity_attribute":"id","read":{"get":true},"attributes":[{"name":"id","title":"ID","value_type":"string","mutation_class":"protected"}],"operations":[
            {"name":"grant","action":"access.grant","permission":"access.manage","target":"object","effect":"access","idempotency":"unsafe","guarantee":"access_owner","managed_by":"access"}]},
        {"name":"user","title":"Users","identity_attribute":"id","read":{"get":true},"attributes":[{"name":"id","title":"ID","value_type":"string","mutation_class":"protected"}]}
    ]});
    sqlx::query("update plugin_manifest set resource_spec=$3::jsonb where package=$1 and kind='provider' and name=$2")
        .bind(&package).bind(&kind).bind(spec.to_string()).execute(&pool).await.unwrap();
    common::register_action(&pool, &package, "access.grant", json!({"type":"object"})).await;
    sqlx::query(
        "insert into source(name,kind,config) values($1,$2,'{\"allow_writes\":false}'::jsonb)",
    )
    .bind(&name)
    .bind(&kind)
    .execute(&pool)
    .await
    .unwrap();
    let path = format!("/api/sources/{name}/resources/grants");
    let grant = json!({"principal_id":principal,"resource_type":"user","operation":"access.grant","target":"object","external_ids":["user-id"],"attributes":[]});
    let (status, _) =
        common::request(&router, "PUT", &path, Some(&cookie), Some(grant.clone())).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let mut invalid = grant;
    invalid["attributes"] = json!(["id"]);
    let (status, _) = common::request(&router, "PUT", &path, Some(&cookie), Some(invalid)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    sqlx::query("update plugin_manifest set resource_spec=null where package=$1 and kind='provider' and name=$2")
        .bind(&package).bind(&kind).execute(&pool).await.unwrap();
    let selector = json!({"principal_id":principal,"resource_type":"user","operation":"access.grant","target":"object"});
    let (status, _) =
        common::request(&router, "DELETE", &path, Some(&cookie), Some(selector)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let count: i64 = sqlx::query_scalar("select count(*) from resource_operation_grant g join source s on s.id=g.source_id where s.name=$1 and g.principal_id=$2")
        .bind(&name).bind(principal).fetch_one(&pool).await.unwrap();
    assert_eq!(count, 0);
}

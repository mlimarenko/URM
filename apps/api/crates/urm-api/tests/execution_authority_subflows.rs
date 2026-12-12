mod common;

use axum::http::StatusCode;
use serde_json::json;

#[tokio::test]
async fn child_inherits_token_and_replay_survives_revocation() {
    let (public, pool) = common::router_and_pool().await;
    let (_, actor) = common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
    let internal_token = "subflow-execution-authority-test-token";
    let internal = common::internal_router(pool.clone(), internal_token);
    let name = format!("authority-child-{}", common::unique_suffix());
    let child_body = json!({"nodes":[]});
    let child_manifest = common::empty_execution_manifest();
    let child: uuid::Uuid = sqlx::query_scalar("insert into template(name,body,published,execution_manifest) values($1,$2,true,$3) returning id")
        .bind(&name).bind(&child_body).bind(&child_manifest).fetch_one(&pool).await.unwrap();
    let parent_name = format!("{name}-parent");
    let body = json!({"nodes":[{"id":"nested","type":"subflow","template":name}]});
    let mut manifest = common::empty_execution_manifest();
    manifest["subflows"]["nested"] = json!({"template_id":child.to_string(),"template_name":name,"template_revision":1,"body":child_body,"execution_manifest":child_manifest,"inputs_schema":child_manifest["launch_form"]});
    let template: uuid::Uuid = sqlx::query_scalar("insert into template(name,body,published,execution_manifest) values($1,$2,true,$3) returning id")
        .bind(&parent_name).bind(&body).bind(&manifest).fetch_one(&pool).await.unwrap();
    let token: uuid::Uuid = sqlx::query_scalar("insert into api_token(principal_id,name,token_hash,permissions) values($1,'child',$2,array['runs.start']) returning id")
        .bind(actor).bind(uuid::Uuid::new_v4().as_bytes().as_slice()).fetch_one(&pool).await.unwrap();
    let temporal = format!("{name}-run");
    let parent: uuid::Uuid = sqlx::query_scalar("insert into template_run_request(template_id,template_name,template_revision,requested_by_principal_id,body,execution_manifest,status,temporal_run_id,authority_token_id,authority_permission_ceiling) values($1,$2,1,$3,$4,$5,'started',$6,$7,array['runs.start']) returning id")
        .bind(template).bind(&parent_name).bind(actor).bind(&body).bind(&manifest).bind(&temporal).bind(token).fetch_one(&pool).await.unwrap();
    sqlx::query("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,template_run_request_id,template_name,template_revision) values($1,$2,'urm.run-template','running',now(),$3,$4,1)")
        .bind(format!("template-run-{parent}")).bind(&temporal).bind(parent).bind(&parent_name).execute(&pool).await.unwrap();
    let path = format!("/internal/template-runs/{parent}/children");
    let input = json!({"node_id":"nested","occurrence":1,"variables":{}});
    let call = |input| {
        common::request_with_bearer_and_body(&internal, "POST", &path, Some(internal_token), input)
    };
    let (status, snapshot) = call(input.clone()).await;
    assert_eq!(status, StatusCode::OK, "{snapshot}");
    let child_id = snapshot["id"].as_str().unwrap().parse::<uuid::Uuid>().unwrap();
    let authority: (uuid::Uuid, Option<uuid::Uuid>, Option<Vec<String>>) = sqlx::query_as("select requested_by_principal_id,authority_token_id,authority_permission_ceiling from template_run_request where id=$1")
        .bind(child_id).fetch_one(&pool).await.unwrap();
    assert_eq!(authority, (actor, Some(token), Some(vec!["runs.start".into()])));
    sqlx::query("update api_token set revoked_at=now() where id=$1")
        .bind(token)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(call(input.clone()).await.0, StatusCode::OK);
    assert_eq!(
        call(json!({"node_id":"nested","occurrence":1,"variables":{"changed":true}})).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(json!({"node_id":"nested","occurrence":2,"variables":{}})).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
}

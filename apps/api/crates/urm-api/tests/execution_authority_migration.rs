mod common;

#[tokio::test]
async fn execution_authority_constraints_preserve_request_identity() {
    let pool = urm_api::connect(&common::database_url()).await.unwrap();
    let name = format!("authority-{}", common::unique_suffix());
    let actor: uuid::Uuid = sqlx::query_scalar(
        "insert into principal(subject,display_name) values($1,$1) returning id",
    )
    .bind(&name)
    .fetch_one(&pool)
    .await
    .unwrap();
    let other: uuid::Uuid = sqlx::query_scalar(
        "insert into principal(subject,display_name) values($1,$1) returning id",
    )
    .bind(format!("{name}-other"))
    .fetch_one(&pool)
    .await
    .unwrap();
    let template: uuid::Uuid = sqlx::query_scalar("insert into template(name,body,published,execution_manifest) values($1,$2,true,$3) returning id")
        .bind(&name).bind(common::minimal_graph()).bind(common::empty_execution_manifest()).fetch_one(&pool).await.unwrap();
    let token: uuid::Uuid = sqlx::query_scalar("insert into api_token(principal_id,name,token_hash,permissions) values($1,'test',$2,array['runs.start']) returning id")
        .bind(actor).bind(uuid::Uuid::new_v4().as_bytes().as_slice()).fetch_one(&pool).await.unwrap();
    let insert = "insert into template_run_request(template_id,template_name,template_revision,body,variables,execution_manifest,requested_by_principal_id,authority_token_id,authority_permission_ceiling) values($1,$2,1,$3,'{\"keep\":true}',$4,$5,$6,$7) returning id";
    let create = |token: Option<uuid::Uuid>, ceiling: Option<Vec<String>>| {
        sqlx::query_scalar::<_, uuid::Uuid>(insert)
            .bind(template)
            .bind(name.clone())
            .bind(common::minimal_graph())
            .bind(common::empty_execution_manifest())
            .bind(actor)
            .bind(token)
            .bind(ceiling)
    };
    let legacy = create(None, None).fetch_one(&pool).await.unwrap();
    let parent =
        create(Some(token), Some(vec!["runs.start".into()])).fetch_one(&pool).await.unwrap();
    let child =
        create(Some(token), Some(vec!["runs.start".into()])).fetch_one(&pool).await.unwrap();
    assert!(create(Some(token), None).fetch_one(&pool).await.is_err());
    assert!(create(Some(token), Some(vec![])).fetch_one(&pool).await.is_err());
    assert!(create(Some(token), Some(vec![" ".into()])).fetch_one(&pool).await.is_err());
    assert!(sqlx::query("update template_run_request set authority_token_id=null,authority_permission_ceiling=null where id=$1")
        .bind(parent).execute(&pool).await.is_err());
    assert!(
        sqlx::query("update template_run_request set requested_by_principal_id=$2 where id=$1")
            .bind(parent)
            .bind(other)
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(sqlx::query("insert into template_run_child(parent_request_id,node_id,occurrence,child_request_id,input_fingerprint) values($1,'node',1,$2,decode(repeat('00',32),'hex'))")
        .bind(parent).bind(legacy).execute(&pool).await.is_err());
    sqlx::query("insert into template_run_child(parent_request_id,node_id,occurrence,child_request_id,input_fingerprint) values($1,'node',1,$2,decode(repeat('00',32),'hex'))")
        .bind(parent).bind(child).execute(&pool).await.unwrap();
    let saved: (serde_json::Value, Option<uuid::Uuid>, Option<Vec<String>>) = sqlx::query_as("select variables,authority_token_id,authority_permission_ceiling from template_run_request where id=$1")
        .bind(legacy).fetch_one(&pool).await.unwrap();
    assert_eq!(saved, (serde_json::json!({"keep":true}), None, None));
}

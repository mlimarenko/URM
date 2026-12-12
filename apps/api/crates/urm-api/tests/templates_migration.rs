//! Native constraints of the current template and immutable request model.
use serde_json::{Value, json};
use sqlx::Row as _;
mod common;

async fn request_actor(pool: &sqlx::PgPool) -> sqlx::types::Uuid {
    sqlx::query_scalar(
        "insert into principal(subject,display_name) values($1,'request actor') returning id",
    )
    .bind(format!("request-actor-{}", common::unique_suffix()))
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn current_template_has_positive_bigint_revision_and_sql_null_draft_manifest() {
    let pool = urm_api::connect(&common::database_url()).await.unwrap();
    let name = format!("template-schema-{}", common::unique_suffix());
    let row = sqlx::query("insert into template(name,body) values($1,$2) returning *")
        .bind(&name)
        .bind(common::minimal_graph())
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(row.get::<i64, _>("revision"), 1);
    assert!(!row.get::<bool, _>("published"));
    assert!(row.get::<Option<Value>, _>("execution_manifest").is_none());
    let id: sqlx::types::Uuid = row.get("id");
    for revision in [0_i64, -1] {
        assert!(
            sqlx::query("update template set revision=$2 where id=$1")
                .bind(id)
                .bind(revision)
                .execute(&pool)
                .await
                .is_err()
        );
    }
    assert!(
        sqlx::query("update template set published=true where id=$1")
            .bind(id)
            .execute(&pool)
            .await
            .is_err()
    );
    sqlx::query("update template set execution_manifest=$2 where id=$1")
        .bind(id)
        .bind(common::empty_execution_manifest())
        .execute(&pool)
        .await
        .expect("a draft can retain a valid pinned manifest");
    for manifest in [
        Value::Null,
        json!({}),
        json!({"state":"pinned","actions":[]}),
        json!({"state":"unavailable","reason":"not-recorded"}),
    ] {
        assert!(
            sqlx::query("update template set published=false, execution_manifest=$2 where id=$1")
                .bind(id)
                .bind(&manifest)
                .execute(&pool)
                .await
                .is_err(),
            "a non-null draft manifest must be pinned"
        );
        assert!(
            sqlx::query("update template set published=true, execution_manifest=$2 where id=$1")
                .bind(id)
                .bind(manifest)
                .execute(&pool)
                .await
                .is_err()
        );
    }
    sqlx::query("update template set published=false, execution_manifest=null where id=$1")
        .bind(id)
        .execute(&pool)
        .await
        .expect("a draft without a manifest is valid");
    sqlx::query(
        "update template set published=true,execution_manifest=$2,revision=2147483648 where id=$1",
    )
    .bind(id)
    .bind(common::empty_execution_manifest())
    .execute(&pool)
    .await
    .unwrap();
    let revision: i64 = sqlx::query_scalar("select revision from template where id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(revision, 2_147_483_648);
    assert!(
        sqlx::query("insert into template(name,body) values($1,$2)")
            .bind(&name)
            .bind(common::minimal_graph())
            .execute(&pool)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn retained_template_manifest_does_not_weaken_accepted_request_identity() {
    let pool = urm_api::connect(&common::database_url()).await.unwrap();
    let actor = request_actor(&pool).await;
    let name = format!("retained-manifest-{}", common::unique_suffix());
    let body = common::minimal_graph();
    let manifest = common::empty_execution_manifest();
    let template: sqlx::types::Uuid = sqlx::query_scalar("insert into template(name,body,published,execution_manifest) values($1,$2,true,$3) returning id")
        .bind(&name).bind(&body).bind(&manifest).fetch_one(&pool).await.unwrap();
    let request: sqlx::types::Uuid = sqlx::query_scalar("insert into template_run_request(template_id,template_name,template_revision,body,execution_manifest,requested_by_principal_id) values($1,$2,1,$3,$4,$5) returning id")
        .bind(template).bind(&name).bind(&body).bind(&manifest).bind(actor).fetch_one(&pool).await.unwrap();
    sqlx::query("update template set published=false,revision=revision+1 where id=$1")
        .bind(template)
        .execute(&pool)
        .await
        .unwrap();
    let current: (bool, i64, Value, Value) = sqlx::query_as(
        "select published,revision,body,execution_manifest from template where id=$1",
    )
    .bind(template)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(current, (false, 2, body.clone(), manifest.clone()));
    let frozen: (sqlx::types::Uuid, i64, Value, Value) = sqlx::query_as("select template_id,template_revision,body,execution_manifest from template_run_request where id=$1")
        .bind(request).fetch_one(&pool).await.unwrap();
    assert_eq!(frozen, (template, 1, body, manifest));
    let error = sqlx::query("update template_run_request set template_revision=2 where id=$1")
        .bind(request)
        .execute(&pool)
        .await
        .expect_err("request identity remains fenced");
    assert_eq!(
        error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some("UR160")
    );
}

#[tokio::test]
async fn accepted_request_snapshot_is_immutable_after_current_authoring_changes() {
    let pool = urm_api::connect(&common::database_url()).await.unwrap();
    let actor = request_actor(&pool).await;
    let name = format!("snapshot-schema-{}", common::unique_suffix());
    let body = common::minimal_graph();
    let manifest = common::empty_execution_manifest();
    let template:sqlx::types::Uuid=sqlx::query_scalar("insert into template(name,body,published,execution_manifest) values($1,$2,true,$3) returning id")
        .bind(&name).bind(&body).bind(&manifest).fetch_one(&pool).await.unwrap();
    let missing_actor = sqlx::query("insert into template_run_request(template_id,template_name,template_revision,body,execution_manifest) values($1,$2,1,$3,$4)")
        .bind(template).bind(&name).bind(&body).bind(&manifest).execute(&pool).await.expect_err("a request requires its authenticated actor");
    assert_eq!(
        missing_actor.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some("23502")
    );
    let request:sqlx::types::Uuid=sqlx::query_scalar("insert into template_run_request(template_id,template_name,template_revision,body,execution_manifest,requested_by_principal_id) values($1,$2,1,$3,$4,$5) returning id")
        .bind(template).bind(&name).bind(&body).bind(&manifest).bind(actor).fetch_one(&pool).await.unwrap();
    let deleted_actor = sqlx::query("delete from principal where id=$1")
        .bind(actor)
        .execute(&pool)
        .await
        .expect_err("the accepted request retains its actor");
    assert_eq!(
        deleted_actor.as_database_error().and_then(sqlx::error::DatabaseError::constraint),
        Some("template_run_request_requested_by_principal_id_fkey")
    );
    let mut edited = body.clone();
    edited["launch_form"]["schema"]["title"] = json!("Later");
    sqlx::query("update template set body=$2,published=false,execution_manifest=null,revision=revision+1 where id=$1")
        .bind(template).bind(&edited).execute(&pool).await.unwrap();
    let frozen:(sqlx::types::Uuid,i64,Value,Value)=sqlx::query_as("select template_id,template_revision,body,execution_manifest from template_run_request where id=$1")
        .bind(request).fetch_one(&pool).await.unwrap();
    assert_eq!(frozen, (template, 1, body, manifest));
    for statement in [
        "update template_run_request set template_revision=2 where id=$1",
        "update template_run_request set body='{}' where id=$1",
        "update template_run_request set execution_manifest='{}' where id=$1",
    ] {
        assert!(
            sqlx::query(statement).bind(request).execute(&pool).await.is_err(),
            "accepted execution snapshot must not change"
        );
    }
    assert!(
        sqlx::query("delete from template where id=$1")
            .bind(template)
            .execute(&pool)
            .await
            .is_err(),
        "request stable template identity is retained"
    );
}

#[tokio::test]
async fn template_runs_require_matching_request_provenance_but_source_sync_does_not() {
    let pool = urm_api::connect(&common::database_url()).await.unwrap();
    let actor = request_actor(&pool).await;
    let suffix = common::unique_suffix();
    let name = format!("run-provenance-{suffix}");
    let temporal = format!("provenance-{suffix}");
    let template: sqlx::types::Uuid =
        sqlx::query_scalar("insert into template(name,body) values($1,$2) returning id")
            .bind(&name)
            .bind(common::minimal_graph())
            .fetch_one(&pool)
            .await
            .unwrap();
    let request: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into template_run_request(template_id,template_name,template_revision,body,execution_manifest,temporal_run_id,requested_by_principal_id) \
         values($1,$2,1,$3,$4,$5,$6) returning id",
    ).bind(template).bind(&name).bind(common::minimal_graph()).bind(common::empty_execution_manifest())
        .bind(&temporal).bind(actor).fetch_one(&pool).await.unwrap();
    let insert = "insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,template_name,template_revision,template_run_request_id) \
        values($1,$2,'urm.run-template','running',now(),$3,$4,$5)";
    assert!(
        sqlx::query(insert)
            .bind(&temporal)
            .bind(&temporal)
            .bind(&name)
            .bind(2_i64)
            .bind(request)
            .execute(&pool)
            .await
            .is_err(),
        "a wrong revision cannot bind the accepted request"
    );
    assert!(
        sqlx::query(insert)
            .bind(&temporal)
            .bind(&temporal)
            .bind(&name)
            .bind(1_i64)
            .bind(Option::<sqlx::types::Uuid>::None)
            .execute(&pool)
            .await
            .is_err(),
        "a template run cannot omit its request identity"
    );
    sqlx::query(insert)
        .bind(&temporal)
        .bind(&temporal)
        .bind(&name)
        .bind(1_i64)
        .bind(request)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at) values($1,$1,'urm.sync-source','running',now())")
        .bind(format!("source-{suffix}")).execute(&pool).await.unwrap();
}

/// The migration relies on the `templates.publish` permission `0002` already
/// seeds and grants to `urm-admin` — it must not re-seed it. This asserts the
/// catalogue is intact and that permission stays usable.
#[tokio::test]
async fn rbac_catalogue_is_intact_and_templates_publish_is_granted() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let baseline = [
        "people.read",
        "sources.manage",
        "secrets.manage",
        "templates.publish",
        "audit.read",
        "settings.manage",
    ];
    for name in baseline {
        let exists: bool =
            sqlx::query_scalar("select exists(select 1 from permission where name = $1)")
                .bind(name)
                .fetch_one(&pool)
                .await
                .expect("permission is readable");
        assert!(exists, "baseline permission {name} must still be present and unique");
    }

    let admin_granted: bool = sqlx::query_scalar(
        "select exists(select 1 from role \
         join role_permission on role_permission.role_id = role.id \
         join permission on permission.id = role_permission.permission_id \
         where role.name = 'urm-admin' and permission.name = 'templates.publish')",
    )
    .fetch_one(&pool)
    .await
    .expect("role_permission is readable");
    assert!(admin_granted, "admin must be granted templates.publish");

    let operator_granted: bool = sqlx::query_scalar(
        "select exists(select 1 from role \
         join role_permission on role_permission.role_id = role.id \
         join permission on permission.id = role_permission.permission_id \
         where role.name = 'urm-operator' and permission.name = 'templates.publish')",
    )
    .fetch_one(&pool)
    .await
    .expect("role_permission is readable");
    assert!(!operator_granted, "operator must not be granted templates.publish");
}

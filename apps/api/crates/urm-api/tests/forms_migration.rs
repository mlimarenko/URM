//! Native current-form constraints.
use serde_json::Value;
use sqlx::Row as _;
mod common;

#[tokio::test]
async fn current_form_owns_schema_and_positive_bigint_revision() {
    let pool = urm_api::connect(&common::database_url()).await.unwrap();
    let name = format!("form-schema-{}", common::unique_suffix());
    let schema = common::empty_launch_form()["schema"].clone();
    let row = sqlx::query("insert into form(name,schema) values($1,$2) returning *")
        .bind(&name)
        .bind(&schema)
        .fetch_one(&pool)
        .await
        .unwrap();
    let id: sqlx::types::Uuid = row.get("id");
    assert_eq!(row.get::<i64, _>("revision"), 1);
    assert!(!row.get::<bool, _>("published"));
    assert_eq!(row.get::<Value, _>("schema"), schema);
    assert!(
        sqlx::query("insert into form(name,schema) values($1,$2)")
            .bind(&name)
            .bind(&schema)
            .execute(&pool)
            .await
            .is_err()
    );
    for revision in [0_i64, -1] {
        assert!(
            sqlx::query("update form set revision=$2 where id=$1")
                .bind(id)
                .bind(revision)
                .execute(&pool)
                .await
                .is_err()
        );
    }
    sqlx::query("update form set published=true,revision=2147483648 where id=$1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    let revision: i64 = sqlx::query_scalar("select revision from form where id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(revision, 2_147_483_648);
}

/// The migration relies on the `templates.publish` permission `0002` already
/// seeds and grants to `urm-admin` — forms add no permission of their own.
#[tokio::test]
async fn rbac_catalogue_is_intact_and_templates_publish_is_granted() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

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

    let forms_permission: bool =
        sqlx::query_scalar("select exists(select 1 from permission where name like 'forms.%')")
            .fetch_one(&pool)
            .await
            .expect("permission is readable");
    assert!(!forms_permission, "forms must add no permission of its own");
}

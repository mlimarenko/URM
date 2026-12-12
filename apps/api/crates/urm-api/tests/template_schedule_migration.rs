//! Integration tests for the template-schedule migration
//! (`migrations/0001_init.sql`). The public and internal routes
//! are covered elsewhere; this file proves the schema itself — the table and
//! its columns, the foreign keys, the unique `fire_key` that makes enqueue
//! idempotent, the run lookup index, the `run.schedule_id` denormalised
//! identity column (deliberately without a foreign key) and the RBAC grant.

use sqlx::Row as _;

mod common;

/// Every column `template_schedule` must expose after the migration.
const SCHEDULE_COLUMNS: [&str; 9] = [
    "id",
    "template_id",
    "template_revision",
    "every_seconds",
    "variables",
    "enabled",
    "created_by_principal_id",
    "created_at",
    "updated_at",
];

#[tokio::test]
async fn migration_creates_template_schedule_with_expected_columns() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let rows = sqlx::query(
        "select column_name, is_nullable, column_default from information_schema.columns \
         where table_schema = current_schema() and table_name = 'template_schedule'",
    )
    .fetch_all(&pool)
    .await
    .expect("information_schema.columns is readable");

    let mut columns: Vec<String> = rows.iter().map(|row| row.get("column_name")).collect();
    columns.sort();
    let mut expected: Vec<String> =
        SCHEDULE_COLUMNS.iter().map(|name| (*name).to_owned()).collect();
    expected.sort();
    assert_eq!(columns, expected, "template_schedule must expose exactly its documented columns");
    let pin = rows
        .iter()
        .find(|row| row.get::<String, _>("column_name") == "template_revision")
        .expect("schedule version pin column");
    assert_eq!(pin.get::<String, _>("is_nullable"), "NO", "schedules require a frozen version");
}

#[tokio::test]
async fn a_fresh_schedule_defaults_to_enabled_with_empty_variables() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let name = format!("test.template_schedule.defaults.{}", common::unique_suffix());
    let template_id: sqlx::types::Uuid =
        sqlx::query("insert into template (name,body) values ($1,'{}') returning id")
            .bind(&name)
            .fetch_one(&pool)
            .await
            .expect("template insert succeeds")
            .get("id");

    let missing_creator = sqlx::query("insert into template_schedule(template_id,every_seconds,template_revision) values($1,3600,1)")
        .bind(template_id).execute(&pool).await.expect_err("a schedule requires its authenticated creator");
    assert_eq!(
        missing_creator.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some("23502")
    );
    let creator: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into principal(subject,display_name) values($1,'schedule creator') returning id",
    )
    .bind(format!("schedule-creator-{}", common::unique_suffix()))
    .fetch_one(&pool)
    .await
    .unwrap();

    let row = sqlx::query(
        "insert into template_schedule (template_id, every_seconds, template_revision, created_by_principal_id) values ($1, 3600, 1, $2) \
         returning enabled, variables::text as variables",
    )
    .bind(template_id)
    .bind(creator)
    .fetch_one(&pool)
    .await
    .expect("a schedule with only the required columns succeeds");

    assert!(row.get::<bool, _>("enabled"), "a schedule must default to enabled");
    let deleted_creator = sqlx::query("delete from principal where id=$1")
        .bind(creator)
        .execute(&pool)
        .await
        .expect_err("a schedule retains its creator");
    assert_eq!(
        deleted_creator.as_database_error().and_then(sqlx::error::DatabaseError::constraint),
        Some("template_schedule_created_by_principal_id_fkey")
    );
    assert_eq!(
        row.get::<String, _>("variables"),
        "{}",
        "a schedule with no variables must default to an empty object"
    );
    sqlx::query("delete from template where id=$1")
        .bind(template_id)
        .execute(&pool)
        .await
        .expect("an unused template can be deleted");
    let remaining: i64 =
        sqlx::query_scalar("select count(*) from template_schedule where template_id=$1")
            .bind(template_id)
            .fetch_one(&pool)
            .await
            .expect("schedule cascade");
    assert_eq!(remaining, 0, "deleting an unused template deletes its schedules");
}

struct History {
    template: sqlx::types::Uuid,
    owner: sqlx::types::Uuid,
    schedule: sqlx::types::Uuid,
    request: sqlx::types::Uuid,
    body: serde_json::Value,
    manifest: serde_json::Value,
}

async fn history(pool: &sqlx::PgPool) -> History {
    let name = format!("schedule-history-{}", common::unique_suffix());
    let owner = sqlx::query_scalar(
        "insert into principal(subject,display_name) values ($1,'history owner') returning id",
    )
    .bind(&name)
    .fetch_one(pool)
    .await
    .expect("history principal");
    let template =
        sqlx::query_scalar("insert into template(name,body) values ($1,'{}') returning id")
            .bind(&name)
            .fetch_one(pool)
            .await
            .expect("history template");
    let body = common::minimal_graph();
    let manifest = common::empty_execution_manifest();
    sqlx::query("update template set body=$2,published=true,execution_manifest=$3 where id=$1")
        .bind(template)
        .bind(&body)
        .bind(&manifest)
        .execute(pool)
        .await
        .expect("history publication");
    let schedule = sqlx::query_scalar("insert into template_schedule(template_id,template_revision,created_by_principal_id,every_seconds) values ($1,1,$2,60) returning id")
        .bind(template).bind(owner).fetch_one(pool).await.expect("history schedule");
    let execution = sqlx::types::Uuid::new_v4().to_string();
    let request = sqlx::query_scalar("insert into template_run_request(template_name,template_revision,template_id,requested_by_principal_id,schedule_id,body,execution_manifest,status,temporal_run_id) values ($1,1,$2,$3,$4,$5,$6,'started',$7) returning id")
        .bind(&name).bind(template).bind(owner).bind(schedule).bind(&body).bind(&manifest).bind(&execution)
        .fetch_one(pool).await.expect("history request");
    sqlx::query("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,finished_at,template_name,template_revision,template_run_request_id,schedule_id) values ($1,$2,'urm.run-template','succeeded',now(),now(),$3,1,$4,$5)")
        .bind(format!("template-run-{request}")).bind(execution).bind(name).bind(request).bind(schedule)
        .execute(pool).await.expect("history run");
    History { template, owner, schedule, request, body, manifest }
}

#[tokio::test]
async fn schedule_and_request_owners_cannot_be_erased() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let fixture = history(&pool).await;
    let error = sqlx::query("delete from principal where id=$1")
        .bind(fixture.owner)
        .execute(&pool)
        .await
        .expect_err("stable initiator is retained");
    assert_eq!(
        error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some("23001")
    );
    let owners: (sqlx::types::Uuid,sqlx::types::Uuid) = sqlx::query_as("select s.created_by_principal_id,q.requested_by_principal_id from template_schedule s join template_run_request q on q.schedule_id=s.id where q.id=$1")
        .bind(fixture.request).fetch_one(&pool).await.expect("owners survive rejected deletion");
    assert_eq!(owners, (fixture.owner, fixture.owner));
}

#[tokio::test]
async fn template_run_request_gains_a_unique_fire_key() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let fixture = history(&pool).await;
    let fire_key = format!("fire-a-{}", common::unique_suffix());

    let insert = |fire_key: String| {
        let pool = pool.clone();
        let body = fixture.body.clone();
        let manifest = fixture.manifest.clone();
        let template = fixture.template;
        let owner = fixture.owner;
        async move {
            sqlx::query(
                "insert into template_run_request \
                  (template_id, template_name, template_revision, body, execution_manifest, fire_key, requested_by_principal_id) \
                  select id, name, 1, $2, $3, $4, $5 from template where id=$1",
            )
            .bind(template)
            .bind(body)
            .bind(manifest)
            .bind(&fire_key)
            .bind(owner)
            .execute(&pool)
            .await
        }
    };

    insert(fire_key.clone()).await.expect("the first fire_key insert succeeds");
    let duplicate = insert(fire_key).await.expect_err("two requests must not share one fire_key");
    assert_eq!(
        duplicate.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some("23505")
    );
}

#[tokio::test]
async fn deleting_schedule_keeps_snapshot_and_template_deletion_is_restricted() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let fixture = history(&pool).await;
    sqlx::query("delete from template_schedule where id=$1")
        .bind(fixture.schedule)
        .execute(&pool)
        .await
        .expect("schedule deletion is allowed");
    let identities: (Option<sqlx::types::Uuid>,Option<sqlx::types::Uuid>) = sqlx::query_as("select q.schedule_id,r.schedule_id from template_run_request q join run r on r.template_run_request_id=q.id where q.id=$1")
        .bind(fixture.request).fetch_one(&pool).await.expect("schedule history");
    assert_eq!(identities, (Some(fixture.schedule), Some(fixture.schedule)));
    let error = sqlx::query("delete from template where id=$1")
        .bind(fixture.template)
        .execute(&pool)
        .await
        .expect_err("an accepted request retains its stable template identity");
    assert_eq!(
        error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some("23001")
    );
    let schedules: i64 =
        sqlx::query_scalar("select count(*) from template_schedule where template_id=$1")
            .bind(fixture.template)
            .fetch_one(&pool)
            .await
            .expect("deleted schedule stays deleted");
    assert_eq!(schedules, 0);
    let row = sqlx::query("select q.template_id,q.template_revision as request_revision,r.template_revision as run_revision,q.body,q.execution_manifest,q.requested_by_principal_id from template_run_request q join run r on r.template_run_request_id=q.id where q.id=$1")
        .bind(fixture.request).fetch_one(&pool).await.expect("immutable retained history");
    assert_eq!(row.get::<sqlx::types::Uuid, _>("template_id"), fixture.template);
    assert_eq!(row.get::<i64, _>("request_revision"), 1);
    assert_eq!(row.get::<i64, _>("run_revision"), 1);
    assert_eq!(row.get::<serde_json::Value, _>("body"), fixture.body);
    assert_eq!(row.get::<serde_json::Value, _>("execution_manifest"), fixture.manifest);
    assert_eq!(row.get::<sqlx::types::Uuid, _>("requested_by_principal_id"), fixture.owner);
}

#[tokio::test]
async fn run_schedule_id_has_no_foreign_key_and_a_partial_index() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let has_fk: bool = sqlx::query_scalar(
        "select exists( \
           select 1 from pg_constraint c \
           join pg_class t on t.oid = c.conrelid \
           join pg_attribute a on a.attrelid = t.oid and a.attnum = any(c.conkey) \
           where t.relname = 'run' and c.contype = 'f' and a.attname = 'schedule_id' \
         )",
    )
    .fetch_one(&pool)
    .await
    .expect("pg_constraint is readable");
    assert!(
        !has_fk,
        "run.schedule_id is denormalised run identity and must not carry a foreign key"
    );

    let indexdef: String = sqlx::query_scalar(
        "select indexdef from pg_indexes \
         where schemaname = current_schema() and indexname = 'run_schedule_idx'",
    )
    .fetch_one(&pool)
    .await
    .expect("run_schedule_idx must exist");
    assert!(
        indexdef.contains("schedule_id") && indexdef.contains("IS NOT NULL"),
        "run_schedule_idx must be partial on scheduled runs: {indexdef}"
    );
}

#[tokio::test]
async fn template_schedule_template_index_exists() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let exists: bool = sqlx::query_scalar(
        "select exists(select 1 from pg_indexes \
         where schemaname = current_schema() and indexname = 'template_schedule_template_idx')",
    )
    .fetch_one(&pool)
    .await
    .expect("pg_indexes is readable");

    assert!(exists, "template_schedule_template_idx must serve per-template lookups");
}

#[tokio::test]
async fn schedules_manage_is_granted_to_admin_alone() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let exists: bool = sqlx::query_scalar(
        "select exists(select 1 from permission where name = 'schedules.manage')",
    )
    .fetch_one(&pool)
    .await
    .expect("permission is readable");
    assert!(exists, "the schedules.manage permission must be seeded");

    for (role, expected) in [("urm-admin", true), ("urm-operator", false), ("urm-readonly", false)]
    {
        let granted: bool = sqlx::query_scalar(
            "select exists(select 1 from role \
             join role_permission on role_permission.role_id = role.id \
             join permission on permission.id = role_permission.permission_id \
             where role.name = $1 and permission.name = 'schedules.manage')",
        )
        .bind(role)
        .fetch_one(&pool)
        .await
        .expect("role_permission is readable");
        assert_eq!(granted, expected, "role {role} schedules.manage grant");
    }
}

#[tokio::test]
async fn migration_is_idempotent_when_reapplied() {
    let url = common::database_url();

    urm_api::connect(&url).await.expect("the first migration run applies cleanly");
    let pool = urm_api::connect(&url).await.expect("a second run is a no-op");

    sqlx::query("select 1 from template_schedule limit 1")
        .fetch_optional(&pool)
        .await
        .expect("migration 0021 leaves `template_schedule` queryable");
}

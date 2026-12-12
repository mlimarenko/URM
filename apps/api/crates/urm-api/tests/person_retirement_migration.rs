//! Integration tests for the person-retirement migration
//! (`migrations/0001_init.sql`). The retirement columns, the
//! offboarding request table, its state vocabulary, its indexes and its
//! cascades are the schema half of the «Отключить» action; the routes are
//! covered by `person_retirement.rs` and `internal_offboarding.rs`. Follows
//! the shape of `template_schedule_migration.rs`.

use sqlx::Row as _;

mod common;

/// The three columns retirement adds to `person`.
const RETIREMENT_COLUMNS: [&str; 3] = ["retired_at", "retired_by_principal_id", "retire_reason"];

/// Every column `person_offboarding_request` must expose.
const OFFBOARDING_COLUMNS: [&str; 9] = [
    "id",
    "person_id",
    "requested_by_principal_id",
    "reason",
    "state",
    "error",
    "temporal_run_id",
    "created_at",
    "updated_at",
];

async fn insert_person(
    pool: &sqlx::PgPool,
    source_id: sqlx::types::Uuid,
    name: &str,
) -> sqlx::types::Uuid {
    sqlx::query("insert into person (primary_source_id, display_name) values ($1, $2) returning id")
        .bind(source_id)
        .bind(name)
        .fetch_one(pool)
        .await
        .expect("inserting a person succeeds")
        .get("id")
}

async fn insert_principal(pool: &sqlx::PgPool) -> sqlx::types::Uuid {
    let subject = format!("test-retirement-{}", common::unique_suffix());
    sqlx::query_scalar(
        "insert into principal (subject, display_name, last_login_at) values ($1, $1, now()) \
         returning id",
    )
    .bind(&subject)
    .fetch_one(pool)
    .await
    .expect("inserting a principal succeeds")
}

#[tokio::test]
async fn migration_adds_the_retirement_columns_to_person() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let columns: Vec<String> = sqlx::query_scalar(
        "select column_name from information_schema.columns \
         where table_schema = current_schema() and table_name = 'person'",
    )
    .fetch_all(&pool)
    .await
    .expect("information_schema.columns is readable");

    for expected in RETIREMENT_COLUMNS {
        assert!(columns.iter().any(|name| name == expected), "person must expose {expected}");
    }
}

#[tokio::test]
async fn migration_creates_the_offboarding_request_table_with_expected_columns() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let rows = sqlx::query(
        "select column_name from information_schema.columns \
         where table_schema = current_schema() and table_name = 'person_offboarding_request'",
    )
    .fetch_all(&pool)
    .await
    .expect("information_schema.columns is readable");

    let mut columns: Vec<String> = rows.iter().map(|row| row.get("column_name")).collect();
    columns.sort();
    let mut expected: Vec<String> =
        OFFBOARDING_COLUMNS.iter().map(|name| (*name).to_owned()).collect();
    expected.sort();
    assert_eq!(
        columns, expected,
        "person_offboarding_request must expose exactly its documented columns"
    );
}

#[tokio::test]
async fn a_fresh_request_defaults_to_pending() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let source_id =
        common::insert_source(&pool, &format!("test.retire.defaults.{}", common::unique_suffix()))
            .await;
    let person_id = insert_person(&pool, source_id, "Defaults Person").await;

    let row = sqlx::query(
        "insert into person_offboarding_request (person_id) values ($1) \
         returning state, created_at, updated_at",
    )
    .bind(person_id)
    .fetch_one(&pool)
    .await
    .expect("a request with only the required columns succeeds");

    assert_eq!(row.get::<String, _>("state"), "pending", "a fresh request is pending");
    let created: time::OffsetDateTime = row.get("created_at");
    let updated: time::OffsetDateTime = row.get("updated_at");
    assert_eq!(created, updated, "created_at and updated_at default to the same moment");
}

#[tokio::test]
async fn an_unknown_state_is_rejected() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let source_id =
        common::insert_source(&pool, &format!("test.retire.state.{}", common::unique_suffix()))
            .await;
    let person_id = insert_person(&pool, source_id, "State Person").await;

    let result = sqlx::query(
        "insert into person_offboarding_request (person_id, state) values ($1, 'guess')",
    )
    .bind(person_id)
    .execute(&pool)
    .await;

    let error = result.expect_err("state must be one of pending/running/completed/failed");
    assert_eq!(
        error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some("23514"),
        "the unknown state must be rejected by the check constraint: {error}"
    );
}

#[tokio::test]
async fn deleting_a_person_cascades_its_offboarding_requests() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let source_id =
        common::insert_source(&pool, &format!("test.retire.cascade.{}", common::unique_suffix()))
            .await;
    let person_id = insert_person(&pool, source_id, "Cascade Person").await;
    sqlx::query("insert into person_offboarding_request (person_id) values ($1)")
        .bind(person_id)
        .execute(&pool)
        .await
        .expect("inserting a request succeeds");

    sqlx::query("delete from person where id = $1")
        .bind(person_id)
        .execute(&pool)
        .await
        .expect("deleting the person succeeds once its requests cascade");

    let remaining: i64 =
        sqlx::query_scalar("select count(*) from person_offboarding_request where person_id = $1")
            .bind(person_id)
            .fetch_one(&pool)
            .await
            .expect("the count query succeeds");
    assert_eq!(remaining, 0, "a deleted person must take its requests with it");
}

#[tokio::test]
async fn deleting_the_requesting_principal_keeps_the_request() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let source_id =
        common::insert_source(&pool, &format!("test.retire.principal.{}", common::unique_suffix()))
            .await;
    let person_id = insert_person(&pool, source_id, "Principal Person").await;
    let principal_id = insert_principal(&pool).await;
    sqlx::query(
        "insert into person_offboarding_request (person_id, requested_by_principal_id) \
         values ($1, $2)",
    )
    .bind(person_id)
    .bind(principal_id)
    .execute(&pool)
    .await
    .expect("inserting a request naming its requester succeeds");

    sqlx::query("delete from principal where id = $1")
        .bind(principal_id)
        .execute(&pool)
        .await
        .expect("deleting the principal succeeds");

    let requester: Option<sqlx::types::Uuid> = sqlx::query_scalar(
        "select requested_by_principal_id from person_offboarding_request where person_id = $1",
    )
    .bind(person_id)
    .fetch_one(&pool)
    .await
    .expect("the request survives its requester");
    assert_eq!(requester, None, "a removed requester leaves the request, not the row");
}

#[tokio::test]
async fn the_retirement_partial_index_exists() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let indexdef: String = sqlx::query_scalar(
        "select indexdef from pg_indexes \
         where schemaname = current_schema() and indexname = 'person_retired_idx'",
    )
    .fetch_one(&pool)
    .await
    .expect("person_retired_idx must exist");
    assert!(
        indexdef.contains("retired_at") && indexdef.contains("IS NOT NULL"),
        "person_retired_idx must be partial on retired people: {indexdef}"
    );
}

#[tokio::test]
async fn the_offboarding_request_indexes_exist() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    for name in ["person_offboarding_request_pending_idx", "person_offboarding_request_person_idx"]
    {
        let exists: bool = sqlx::query_scalar(
            "select exists(select 1 from pg_indexes \
             where schemaname = current_schema() and indexname = $1)",
        )
        .bind(name)
        .fetch_one(&pool)
        .await
        .expect("pg_indexes is readable");
        assert!(exists, "{name} must exist");
    }
}

#[tokio::test]
async fn migration_reuses_the_people_manage_permission() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let count: i64 =
        sqlx::query_scalar("select count(*) from permission where name = 'people.manage'")
            .fetch_one(&pool)
            .await
            .expect("the permission catalog is readable");
    assert_eq!(count, 1, "retirement reuses the existing people.manage permission");
}

#[tokio::test]
async fn migration_is_idempotent_when_reapplied() {
    let url = common::database_url();

    urm_api::connect(&url).await.expect("the first migration run applies cleanly");
    let pool = urm_api::connect(&url).await.expect("a second run is a no-op");

    sqlx::query("select 1 from person_offboarding_request limit 1")
        .fetch_optional(&pool)
        .await
        .expect("migration 0022 leaves `person_offboarding_request` queryable");
}

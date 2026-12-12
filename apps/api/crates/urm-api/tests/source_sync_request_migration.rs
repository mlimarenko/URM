//! Integration tests for the on-demand sync request migration
//! (`migrations/0001_init.sql`). The request endpoint and the
//! worker are covered elsewhere; this file proves the schema itself — the
//! nullable stamp column and the partial drain index — applies on top of the
//! earlier migrations without touching them.

use sqlx::Row as _;

mod common;

#[tokio::test]
async fn migration_adds_a_nullable_sync_requested_at_column() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let row = sqlx::query(
        "select data_type, is_nullable, column_default from information_schema.columns \
         where table_name = 'source' and column_name = 'sync_requested_at'",
    )
    .fetch_optional(&pool)
    .await
    .expect("information_schema.columns is readable")
    .expect("source.sync_requested_at must exist after migration 0014");

    let data_type: String = row.get("data_type");
    let is_nullable: String = row.get("is_nullable");
    let column_default: Option<String> = row.get("column_default");

    assert_eq!(
        (data_type.as_str(), is_nullable.as_str(), column_default),
        ("timestamp with time zone", "YES", None),
        "a source at rest carries no request: the column is nullable with no default"
    );
}

#[tokio::test]
async fn a_source_is_inserted_with_no_pending_request() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let name = format!("test.sync_request.default.{}", common::unique_suffix());
    let source_id = common::insert_source(&pool, &name).await;

    let sync_requested_at: Option<time::OffsetDateTime> =
        sqlx::query_scalar("select sync_requested_at from source where id = $1")
            .bind(source_id)
            .fetch_one(&pool)
            .await
            .expect("the inserted source is readable");

    assert!(sync_requested_at.is_none(), "a fresh source has no pending sync request");
}

#[tokio::test]
async fn migration_adds_the_partial_drain_index() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let indexdef: String = sqlx::query_scalar(
        "select indexdef from pg_indexes \
         where schemaname = current_schema() and indexname = 'source_sync_requested_idx'",
    )
    .fetch_one(&pool)
    .await
    .expect("source_sync_requested_idx must exist");

    assert!(
        indexdef.contains("sync_requested_at") && indexdef.contains("IS NOT NULL"),
        "the drain index must be partial on pending requests: {indexdef}"
    );
}

#[tokio::test]
async fn migration_is_idempotent_when_reapplied() {
    let url = common::database_url();

    urm_api::connect(&url).await.expect("the first migration run applies cleanly");
    let pool = urm_api::connect(&url).await.expect("a second run is a no-op");

    sqlx::query("select sync_requested_at from source limit 1")
        .fetch_optional(&pool)
        .await
        .expect("migration 0014 leaves `source` queryable");
}

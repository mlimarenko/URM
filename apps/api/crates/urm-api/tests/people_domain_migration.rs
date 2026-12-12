//! Integration tests for the people/accounts/groups migration
//! (`migrations/0001_init.sql`). No route or
//! sync logic exists yet; this file only proves the
//! schema itself: it applies as part of the full chain, and it enforces the
//! uniqueness the sync-batch upsert will depend on.

use sqlx::Row as _;

mod common;

#[tokio::test]
async fn migration_creates_people_domain_tables() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    // Querying each table the migration creates is a real probe that
    // migration 0005 ran, not just an absence of an error from `connect` —
    // `sources_and_secrets_migration.rs` documents the stale-build-cache
    // failure mode this guards against. Four literal queries, not a
    // format!()-loop: `sqlx::query` requires a `'static str` so dynamic SQL
    // gets audited, not silently interpolated.
    sqlx::query("select 1 from person limit 1")
        .fetch_optional(&pool)
        .await
        .expect("migration 0005 must have created `person`");
    sqlx::query("select 1 from account limit 1")
        .fetch_optional(&pool)
        .await
        .expect("migration 0005 must have created `account`");
    sqlx::query("select 1 from directory_group limit 1")
        .fetch_optional(&pool)
        .await
        .expect("migration 0005 must have created `directory_group`");
    sqlx::query("select 1 from group_membership limit 1")
        .fetch_optional(&pool)
        .await
        .expect("migration 0005 must have created `group_membership`");
}

#[tokio::test]
async fn person_links_to_its_primary_source() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let source_id = common::insert_source(
        &pool,
        &format!("test.person_links_to_its_primary_source.{}", common::unique_suffix()),
    )
    .await;

    let person_id: sqlx::types::Uuid = sqlx::query(
        "insert into person (primary_source_id, display_name) values ($1, $2) returning id",
    )
    .bind(source_id)
    .bind("Test Person")
    .fetch_one(&pool)
    .await
    .expect("inserting a person referencing a real source succeeds")
    .get("id");

    let stored_source_id: sqlx::types::Uuid =
        sqlx::query("select primary_source_id from person where id = $1")
            .bind(person_id)
            .fetch_one(&pool)
            .await
            .expect("the inserted person is readable back")
            .get("primary_source_id");
    assert_eq!(stored_source_id, source_id);
}

#[tokio::test]
async fn account_external_id_is_unique_per_source() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let source_id = common::insert_source(
        &pool,
        &format!("test.account_external_id_is_unique_per_source.{}", common::unique_suffix()),
    )
    .await;
    let external_id = "cn=test,dc=example,dc=org";

    sqlx::query("insert into account (source_id, external_id) values ($1, $2)")
        .bind(source_id)
        .bind(external_id)
        .execute(&pool)
        .await
        .expect("the first insert with this (source_id, external_id) succeeds");

    let second_insert = sqlx::query("insert into account (source_id, external_id) values ($1, $2)")
        .bind(source_id)
        .bind(external_id)
        .execute(&pool)
        .await;
    assert!(second_insert.is_err(), "a duplicate (source_id, external_id) pair must be rejected");
}

#[tokio::test]
async fn directory_group_external_id_is_unique_per_source() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let source_id = common::insert_source(
        &pool,
        &format!(
            "test.directory_group_external_id_is_unique_per_source.{}",
            common::unique_suffix()
        ),
    )
    .await;
    let external_id = "cn=admins,dc=example,dc=org";

    sqlx::query("insert into directory_group (source_id, external_id) values ($1, $2)")
        .bind(source_id)
        .bind(external_id)
        .execute(&pool)
        .await
        .expect("the first insert with this (source_id, external_id) succeeds");

    let second_insert =
        sqlx::query("insert into directory_group (source_id, external_id) values ($1, $2)")
            .bind(source_id)
            .bind(external_id)
            .execute(&pool)
            .await;
    assert!(second_insert.is_err(), "a duplicate (source_id, external_id) pair must be rejected");
}

#[tokio::test]
async fn group_membership_pair_is_unique() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let source_id = common::insert_source(
        &pool,
        &format!("test.group_membership_pair_is_unique.{}", common::unique_suffix()),
    )
    .await;

    let account_id: sqlx::types::Uuid =
        sqlx::query("insert into account (source_id, external_id) values ($1, $2) returning id")
            .bind(source_id)
            .bind("cn=member,dc=example,dc=org")
            .fetch_one(&pool)
            .await
            .expect("inserting the account succeeds")
            .get("id");
    let group_id: sqlx::types::Uuid = sqlx::query(
        "insert into directory_group (source_id, external_id) values ($1, $2) returning id",
    )
    .bind(source_id)
    .bind("cn=members,dc=example,dc=org")
    .fetch_one(&pool)
    .await
    .expect("inserting the group succeeds")
    .get("id");

    sqlx::query("insert into group_membership (account_id, group_id) values ($1, $2)")
        .bind(account_id)
        .bind(group_id)
        .execute(&pool)
        .await
        .expect("the first membership insert succeeds");

    let second_insert =
        sqlx::query("insert into group_membership (account_id, group_id) values ($1, $2)")
            .bind(account_id)
            .bind(group_id)
            .execute(&pool)
            .await;
    assert!(second_insert.is_err(), "a duplicate membership pair must be rejected");
}

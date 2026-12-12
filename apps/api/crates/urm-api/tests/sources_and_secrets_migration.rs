//! Integration tests for the `source`/`secret` migration
//! (`migrations/0001_init.sql`). Encryption, CRUD and the
//! `/internal/*` worker API are out of scope here; this file only proves the
//! schema itself: it applies, is idempotent, and enforces the uniqueness the
//! domain depends on.

use sqlx::Row as _;

mod common;

#[tokio::test]
async fn migration_creates_source_and_secret_with_expected_defaults() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let secret_name = format!(
        "test.migration_creates_source_and_secret_with_expected_defaults.secret.{}",
        common::unique_suffix()
    );
    let secret_id: sqlx::types::Uuid = sqlx::query(
        "insert into secret (name, ciphertext, nonce) values ($1, $2, $3) returning id",
    )
    .bind(&secret_name)
    .bind(b"ciphertext".as_slice())
    .bind(b"nonce".as_slice())
    .fetch_one(&pool)
    .await
    .expect("inserting a secret with only the required columns succeeds")
    .get("id");

    let key_version: i32 = sqlx::query("select key_version from secret where id = $1")
        .bind(secret_id)
        .fetch_one(&pool)
        .await
        .expect("the inserted secret is readable back")
        .get("key_version");
    assert_eq!(key_version, 1, "key_version must default to 1 when not supplied");

    // `sqlx`'s `json` feature (typed `serde_json::Value` decoding) is not
    // enabled on this crate yet — it will be turned on when `config` first
    // needs real (de)serialization. Casting to `text` here keeps this leaf's
    // test independent of that later feature choice.
    let source_name = format!(
        "test.migration_creates_source_and_secret_with_expected_defaults.source.{}",
        common::unique_suffix()
    );
    let source_config: String =
        sqlx::query("insert into source (name, kind) values ($1, $2) returning config::text")
            .bind(&source_name)
            .bind("directory.ldap")
            .fetch_one(&pool)
            .await
            .expect("inserting a source with only the required columns succeeds")
            .get("config");
    assert_eq!(
        source_config, "{}",
        "config must default to an empty JSON object when not supplied"
    );
}

#[tokio::test]
async fn migration_is_idempotent_when_reapplied() {
    let url = common::database_url();

    urm_api::connect(&url).await.expect("the first migration run applies cleanly");
    let pool = urm_api::connect(&url)
        .await
        .expect("a second run against an already-migrated database does not fail");

    // `connect` returning `Ok` does not by itself prove migration 0004 ran —
    // once, locally, it did not: a stale build cache left `sqlx::migrate!()`
    // embedding only migrations 1-3, so both `connect` calls above still
    // succeeded against a database missing `secret`/`source` entirely. Querying
    // a table the migration creates is a real probe of that, not just an
    // absence of an error from `connect`.
    sqlx::query("select 1 from secret limit 1")
        .fetch_optional(&pool)
        .await
        .expect("migration 0004 must have created the `secret` table");
}

#[tokio::test]
async fn secret_name_is_unique() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let name = format!("test.secret_name_is_unique.{}", common::unique_suffix());

    sqlx::query("insert into secret (name, ciphertext, nonce) values ($1, $2, $3)")
        .bind(&name)
        .bind(b"ciphertext".as_slice())
        .bind(b"nonce".as_slice())
        .execute(&pool)
        .await
        .expect("the first insert with this name succeeds");

    let second_insert =
        sqlx::query("insert into secret (name, ciphertext, nonce) values ($1, $2, $3)")
            .bind(&name)
            .bind(b"other-ciphertext".as_slice())
            .bind(b"other-nonce".as_slice())
            .execute(&pool)
            .await;
    assert!(second_insert.is_err(), "a duplicate secret name must be rejected");
}

#[tokio::test]
async fn source_name_is_unique() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let name = format!("test.source_name_is_unique.{}", common::unique_suffix());

    sqlx::query("insert into source (name, kind) values ($1, $2)")
        .bind(&name)
        .bind("directory.ldap")
        .execute(&pool)
        .await
        .expect("the first insert with this name succeeds");

    let second_insert = sqlx::query("insert into source (name, kind) values ($1, $2)")
        .bind(&name)
        .bind("mail.stalwart")
        .execute(&pool)
        .await;
    assert!(second_insert.is_err(), "a duplicate source name must be rejected");
}

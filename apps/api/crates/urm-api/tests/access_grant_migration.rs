//! Integration tests for the access-grant migration
//! (`migrations/0001_init.sql`). No route exists yet: this file only
//! proves the schema and the permission catalog the guard will read — the
//! table, both indexes, the `access.read`/`access.manage` seed rows and the
//! role grants, exactly the chain a guard's `exists(...)` query walks.

use sqlx::Row as _;

mod common;

#[tokio::test]
async fn migration_creates_the_access_grant_table() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    // A real probe of the table, not just the absence of a `connect` error;
    // `sources_and_secrets_migration.rs` documents the stale-build-cache
    // failure mode this guards against.
    sqlx::query("select 1 from access_grant limit 1")
        .fetch_optional(&pool)
        .await
        .expect("migration 0009 must have created `access_grant`");
}

#[tokio::test]
async fn migration_creates_both_access_grant_indexes() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let person_index: String = sqlx::query("select indexdef from pg_indexes where indexname = $1")
        .bind("access_grant_person_granted_idx")
        .fetch_one(&pool)
        .await
        .map(|row| row.get("indexdef"))
        .expect("the person/granted index exists");
    assert!(
        person_index.contains("person_id") && person_index.contains("granted_at"),
        "the person index must cover (person_id, granted_at desc): {person_index}"
    );

    let expires_index: String = sqlx::query("select indexdef from pg_indexes where indexname = $1")
        .bind("access_grant_expires_idx")
        .fetch_one(&pool)
        .await
        .map(|row| row.get("indexdef"))
        .expect("the expires index exists");
    assert!(
        expires_index.contains("expires_at") && expires_index.contains("revoked_at IS NULL"),
        "the expires index must be partial on live grants: {expires_index}"
    );
}

/// Both permission names the module's guards use must be seeded — a guard
/// whose permission row is missing can never succeed (its `exists` is empty),
/// which would look like "nobody has this permission" rather than a bug.
#[tokio::test]
async fn migration_seeds_both_access_permissions() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let names: Vec<String> =
        sqlx::query_scalar("select name from permission where name in ($1, $2) order by name")
            .bind("access.read")
            .bind("access.manage")
            .fetch_all(&pool)
            .await
            .expect("the permission catalog is readable");
    assert_eq!(names, vec!["access.manage".to_owned(), "access.read".to_owned()]);
}

/// The role→permission grants the migration adds: admin gets both, operator
/// and auditor get only `access.read`. Asserting the absence of
/// `access.manage` for operator/auditor too keeps a future "grant everything
/// to everyone" edit from passing silently.
#[tokio::test]
async fn migration_grants_access_permissions_to_the_seeded_roles() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let granted: Vec<(String, String)> = sqlx::query_as(
        "select role.name, permission.name from role \
         join role_permission on role_permission.role_id = role.id \
         join permission on permission.id = role_permission.permission_id \
         where role.name in ('urm-admin', 'urm-operator', 'urm-readonly') \
         and permission.name in ('access.read', 'access.manage') \
         order by role.name, permission.name",
    )
    .fetch_all(&pool)
    .await
    .expect("role_permission is readable");

    let expected: Vec<(String, String)> = vec![
        ("urm-admin".to_owned(), "access.manage".to_owned()),
        ("urm-admin".to_owned(), "access.read".to_owned()),
        ("urm-operator".to_owned(), "access.read".to_owned()),
        ("urm-readonly".to_owned(), "access.read".to_owned()),
    ];
    assert_eq!(granted, expected);
}

/// `0027_indefinite_access_grants.sql` drops the `not null` on `expires_at`:
/// an indefinite grant carries no window and lives until it is revoked. The
/// column metadata is the schema fact; the integration tests prove a null row
/// round-trips through the routes.
#[tokio::test]
async fn migration_allows_a_null_expiry_for_an_indefinite_grant() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let nullable: String = sqlx::query_scalar(
        "select is_nullable from information_schema.columns \
         where table_name = 'access_grant' and column_name = 'expires_at'",
    )
    .fetch_one(&pool)
    .await
    .expect("the column metadata is readable");

    assert_eq!(nullable, "YES", "0027 must let an indefinite grant have no expires_at");
}

//! Integration tests for the RBAC domain migration and the `audit_event`
//! immutability trigger.
//!
//! Unlike `operational_endpoints.rs`, these need a reachable Postgres:
//! `URM_API_DATABASE_URL` must point at one that the calling role may migrate
//! (`quality:rust:test`/`:coverage` in CI carry the `postgres` service for
//! this; locally, point it at the `postgres` service from `deploy/compose`).

use sqlx::Row as _;

mod common;

#[tokio::test]
async fn migration_seeds_the_role_and_permission_catalog() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    // This migration seeds the three built-in roles. Other integration tests
    // legitimately add custom roles to the same database; a second workspace
    // run must still verify this migration without counting their rows.
    let roles: Vec<String> = sqlx::query(
        "select name from role where name in ('urm-admin', 'urm-operator', 'urm-readonly') order by name",
    )
    .fetch_all(&pool)
    .await
    .expect("role rows are readable")
    .into_iter()
    .map(|row| row.get::<String, _>("name"))
    .collect();
    assert_eq!(roles, vec!["urm-admin", "urm-operator", "urm-readonly"]);

    let permission_count: i64 = sqlx::query("select count(*) as count from permission")
        .fetch_one(&pool)
        .await
        .expect("permission rows are readable")
        .get("count");
    assert!(permission_count > 0, "the permission catalog must not be empty");

    let unassigned: Vec<String> = sqlx::query_scalar(
        "select p.name from permission p where not exists(\
         select 1 from role_permission rp join role r on r.id=rp.role_id \
         where r.name = 'urm-admin' and rp.permission_id=p.id) order by p.name",
    )
    .fetch_all(&pool)
    .await
    .expect("role_permission rows are readable");
    assert_eq!(
        unassigned,
        vec!["runs.data.cleanup"],
        "whole-run erasure requires an explicit grant; other seeded admin rights are unchanged"
    );
}

#[tokio::test]
async fn migration_is_idempotent_when_reapplied() {
    let url = common::database_url();

    urm_api::connect(&url).await.expect("the first migration run applies cleanly");
    urm_api::connect(&url)
        .await
        .expect("a second run against an already-migrated database does not fail");
}

#[tokio::test]
async fn audit_event_rejects_update_and_delete_even_for_the_owning_role() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let marker = "test.audit_event_rejects_update_and_delete_even_for_the_owning_role";

    // The change-history criterion asks for the prohibition "at the Postgres
    // level (`GRANT`/`REVOKE`)". The application role owns `audit_event`, and
    // Postgres lets a table owner bypass ACL checks, so a `REVOKE` would be a
    // no-op. The append-only trigger is the deliberate substitution
    // (`migrations/0001_init.sql`); asserting the ownership and
    // the trigger here is what keeps the criterion and the implementation
    // from disagreeing.
    let owner_is_the_calling_role: bool = sqlx::query_scalar(
        "select pg_catalog.pg_get_userbyid(relowner) = current_user \
         from pg_catalog.pg_class where oid = 'audit_event'::regclass",
    )
    .fetch_one(&pool)
    .await
    .expect("pg_class is readable");
    assert!(
        owner_is_the_calling_role,
        "the application role must own audit_event — that is why a REVOKE would be a no-op \
         and the trigger, not an ACL, is the enforcement"
    );

    let trigger_count: i64 = sqlx::query_scalar(
        "select count(*) from pg_catalog.pg_trigger \
         where tgrelid = 'audit_event'::regclass and tgname = 'audit_event_no_mutation'",
    )
    .fetch_one(&pool)
    .await
    .expect("pg_trigger is readable");
    assert_eq!(trigger_count, 1, "the append-only trigger must exist on audit_event");

    sqlx::query("insert into audit_event (action, target) values ($1, $2)")
        .bind(marker)
        .bind("test.target")
        .execute(&pool)
        .await
        .expect("inserting an audit event succeeds");

    let update_result = sqlx::query("update audit_event set action = 'changed' where action = $1")
        .bind(marker)
        .execute(&pool)
        .await;
    assert!(update_result.is_err(), "UPDATE on audit_event must be rejected");

    let delete_result =
        sqlx::query("delete from audit_event where action = $1").bind(marker).execute(&pool).await;
    assert!(delete_result.is_err(), "DELETE on audit_event must be rejected");
}

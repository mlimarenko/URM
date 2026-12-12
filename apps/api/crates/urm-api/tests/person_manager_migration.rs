//! Integration tests for the person-manager schema
//! (`migrations/0001_init.sql`, reshaped by
//! `migrations/0001_init.sql`). The schema owns the
//! one-current-row rule, the self-link guard, the cascades and the
//! directory-only shape — no `origin` column and a mandatory
//! `manager_person_id`. The sync writes only through it. Follows the shape of
//! `people_domain_migration.rs`.

use sqlx::Row as _;

mod common;

/// Inserts a person into `source_id` and returns its id — the fixture every
/// constraint below links.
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

#[tokio::test]
async fn migration_creates_the_person_manager_table() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    // A literal probe that the migration ran, not just the absence of an
    // error from `connect` (the stale-build-cache failure mode
    // `people_domain_migration.rs` documents).
    sqlx::query("select 1 from person_manager limit 1")
        .fetch_optional(&pool)
        .await
        .expect("`person_manager` must exist");
}

/// `0026` drops the `origin` concept: the column and the checks that encoded
/// it are gone, so no `manual` row can exist any more — the only surviving
/// shape is a directory link.
#[tokio::test]
async fn the_origin_column_is_gone() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let mut columns: Vec<String> = sqlx::query_scalar(
        "select column_name from information_schema.columns \
         where table_schema = current_schema() and table_name = 'person_manager'",
    )
    .fetch_all(&pool)
    .await
    .expect("information_schema.columns is readable");
    columns.sort();

    assert_eq!(
        columns,
        vec!["manager_person_id".to_owned(), "person_id".to_owned(), "updated_at".to_owned()],
        "`origin` must not survive migration 0026, so a manual link is unrepresentable"
    );
}

/// Every surviving row is a directory link, so it must name a manager.
#[tokio::test]
async fn manager_person_id_is_mandatory() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let nullable: String = sqlx::query_scalar(
        "select is_nullable from information_schema.columns \
         where table_schema = current_schema() and table_name = 'person_manager' \
           and column_name = 'manager_person_id'",
    )
    .fetch_one(&pool)
    .await
    .expect("the manager_person_id column exists");

    assert_eq!(nullable, "NO", "every person_manager row must name a manager");
}

/// A directory link round-trips: inserting the only surviving shape and
/// reading it back proves the new schema still stores links.
#[tokio::test]
async fn a_directory_link_round_trips() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let source_id = common::insert_source(
        &pool,
        &format!("test.person_manager_round_trip.{}", common::unique_suffix()),
    )
    .await;
    let person_id = insert_person(&pool, source_id, "Linked Person").await;
    let manager_id = insert_person(&pool, source_id, "Linked Manager").await;

    sqlx::query("insert into person_manager (person_id, manager_person_id) values ($1, $2)")
        .bind(person_id)
        .bind(manager_id)
        .execute(&pool)
        .await
        .expect("a directory link is a valid row");

    let stored: Option<sqlx::types::Uuid> =
        sqlx::query_scalar("select manager_person_id from person_manager where person_id = $1")
            .bind(person_id)
            .fetch_one(&pool)
            .await
            .expect("the link is readable");
    assert_eq!(stored, Some(manager_id));
}

#[tokio::test]
async fn a_self_link_is_rejected() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let source_id = common::insert_source(
        &pool,
        &format!("test.person_manager_self.{}", common::unique_suffix()),
    )
    .await;
    let person_id = insert_person(&pool, source_id, "Self Manager").await;

    let result =
        sqlx::query("insert into person_manager (person_id, manager_person_id) values ($1, $1)")
            .bind(person_id)
            .execute(&pool)
            .await;

    let error = result.expect_err("a person must not be their own manager");
    assert_eq!(
        error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some("23514"),
        "the self-link must be rejected by the check constraint: {error}"
    );
}

/// A row without a manager is the shape `0026` removed: the `not null`
/// constraint now rejects it.
#[tokio::test]
async fn a_link_without_a_manager_is_rejected() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let source_id = common::insert_source(
        &pool,
        &format!("test.person_manager_null.{}", common::unique_suffix()),
    )
    .await;
    let person_id = insert_person(&pool, source_id, "Unmanaged Person").await;

    let result =
        sqlx::query("insert into person_manager (person_id, manager_person_id) values ($1, null)")
            .bind(person_id)
            .execute(&pool)
            .await;

    let error = result.expect_err("a link must name a manager");
    assert_eq!(
        error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some("23502"),
        "a null manager must be rejected by the not-null constraint: {error}"
    );
}

#[tokio::test]
async fn deleting_either_person_cascades_the_link_away() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let source_id = common::insert_source(
        &pool,
        &format!("test.person_manager_cascade.{}", common::unique_suffix()),
    )
    .await;
    let person_id = insert_person(&pool, source_id, "Cascade Subject").await;
    let manager_id = insert_person(&pool, source_id, "Cascade Manager").await;

    let link_count = |pool: &sqlx::PgPool, subject: sqlx::types::Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>("select count(*) from person_manager where person_id = $1")
                .bind(subject)
                .fetch_one(&pool)
                .await
                .expect("the count query succeeds")
        }
    };

    sqlx::query("insert into person_manager (person_id, manager_person_id) values ($1, $2)")
        .bind(person_id)
        .bind(manager_id)
        .execute(&pool)
        .await
        .expect("linking succeeds");
    assert_eq!(link_count(&pool, person_id).await, 1);

    // Deleting the subject removes the link.
    sqlx::query("delete from person where id = $1")
        .bind(person_id)
        .execute(&pool)
        .await
        .expect("deleting the subject succeeds once the link cascades");
    assert_eq!(link_count(&pool, person_id).await, 0, "the subject's link must cascade away");

    // Re-link, then delete the manager: the same cascade must apply from the
    // other side.
    let second_manager = insert_person(&pool, source_id, "Second Manager").await;
    let second_subject = insert_person(&pool, source_id, "Second Subject").await;
    sqlx::query("insert into person_manager (person_id, manager_person_id) values ($1, $2)")
        .bind(second_subject)
        .bind(second_manager)
        .execute(&pool)
        .await
        .expect("linking succeeds");
    sqlx::query("delete from person where id = $1")
        .bind(second_manager)
        .execute(&pool)
        .await
        .expect("deleting the manager succeeds once the link cascades");
    assert_eq!(
        link_count(&pool, second_subject).await,
        0,
        "the manager's link must cascade away too"
    );
}

/// `people.manage` survives the removal of the manager endpoints: it still
/// guards retirement and offboarding, and only `urm-admin` carries it.
#[tokio::test]
async fn people_manage_is_granted_to_admin_only() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");

    let admin_has_it: bool = sqlx::query_scalar(
        "select exists (select 1 from role_permission rp \
         join role r on r.id = rp.role_id \
         join permission p on p.id = rp.permission_id \
         where r.name = 'urm-admin' and p.name = 'people.manage')",
    )
    .fetch_one(&pool)
    .await
    .expect("the permission catalog is readable");
    assert!(admin_has_it, "admin must be granted people.manage");

    let non_admin_count: i64 = sqlx::query_scalar(
        "select count(*) from role_permission rp \
         join role r on r.id = rp.role_id \
         join permission p on p.id = rp.permission_id \
         where p.name = 'people.manage' and r.name in ('urm-operator', 'urm-readonly')",
    )
    .fetch_one(&pool)
    .await
    .expect("the permission catalog is readable");
    assert_eq!(non_admin_count, 0, "only admin may carry people.manage");
}

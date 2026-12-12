//! The v1 directory identity boundary: the stored identity is the non-blank,
//! immutable backend id, unique inside its source. A locator is a readable
//! attribute, never an identity, and absence/retirement stay separate states
//! on that same identity.

use sqlx::types::Uuid;

async fn directory_source(pool: &sqlx::PgPool) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("insert into source(id,name,kind) values($1,$2,'directory.ldap')")
        .bind(id)
        .bind(format!("identity-boundary-{id}"))
        .execute(pool)
        .await
        .unwrap();
    id
}

#[sqlx::test]
async fn a_directory_identity_cannot_be_stored_without_an_external_id(pool: sqlx::PgPool) {
    let source = directory_source(&pool).await;
    let account = sqlx::query("insert into account(source_id) values($1)")
        .bind(source)
        .execute(&pool)
        .await
        .expect_err("a null account identity is refused by the column");
    assert!(account.to_string().contains("external_id"), "{account}");
    let group = sqlx::query("insert into directory_group(source_id) values($1)")
        .bind(source)
        .execute(&pool)
        .await
        .expect_err("a null group identity is refused by the column");
    assert!(group.to_string().contains("external_id"), "{group}");
}

#[sqlx::test]
async fn a_blank_directory_identity_is_refused(pool: sqlx::PgPool) {
    let source = directory_source(&pool).await;
    let account = sqlx::query("insert into account(source_id,external_id) values($1,'')")
        .bind(source)
        .execute(&pool)
        .await
        .expect_err("an empty account identity is refused");
    assert_eq!(
        account.as_database_error().and_then(sqlx::error::DatabaseError::constraint),
        Some("account_external_id_nonblank")
    );
    let group = sqlx::query("insert into directory_group(source_id,external_id) values($1,$2)")
        .bind(source)
        .bind(" \t\n ")
        .execute(&pool)
        .await
        .expect_err("a whitespace group identity is refused");
    assert_eq!(
        group.as_database_error().and_then(sqlx::error::DatabaseError::constraint),
        Some("directory_group_external_id_nonblank")
    );
}

#[sqlx::test]
async fn the_stored_directory_identity_is_immutable(pool: sqlx::PgPool) {
    let source = directory_source(&pool).await;
    let account: Uuid =
        sqlx::query_scalar("insert into account(source_id,external_id) values($1,$2) returning id")
            .bind(source)
            .bind(Uuid::new_v4().to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
    let group: Uuid = sqlx::query_scalar(
        "insert into directory_group(source_id,external_id) values($1,$2) returning id",
    )
    .bind(source)
    .bind(Uuid::new_v4().to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    let replacement = Uuid::new_v4().to_string();
    let account = sqlx::query("update account set external_id=$2 where id=$1")
        .bind(account)
        .bind(&replacement)
        .execute(&pool)
        .await
        .expect_err("the stored account identity cannot be replaced");
    assert!(account.to_string().contains("immutable"), "{account}");
    let group = sqlx::query("update directory_group set external_id=$2 where id=$1")
        .bind(group)
        .bind(&replacement)
        .execute(&pool)
        .await
        .expect_err("the stored group identity cannot be replaced");
    assert!(group.to_string().contains("immutable"), "{group}");
}

#[sqlx::test]
async fn one_identity_belongs_to_one_row_per_source(pool: sqlx::PgPool) {
    let source = directory_source(&pool).await;
    let external = Uuid::new_v4().to_string();
    sqlx::query("insert into account(source_id,external_id) values($1,$2)")
        .bind(source)
        .bind(&external)
        .execute(&pool)
        .await
        .unwrap();
    let refused = sqlx::query("insert into account(source_id,external_id) values($1,$2)")
        .bind(source)
        .bind(&external)
        .execute(&pool)
        .await
        .expect_err("a duplicate identity inside one source is refused");
    assert!(refused.to_string().contains("account_source_id_external_id_key"), "{refused}");
    let other = directory_source(&pool).await;
    sqlx::query("insert into account(source_id,external_id) values($1,$2)")
        .bind(other)
        .bind(&external)
        .execute(&pool)
        .await
        .expect("the same backend id in another source is a different identity");
}

#[sqlx::test]
async fn the_locator_is_not_the_identity(pool: sqlx::PgPool) {
    let source = directory_source(&pool).await;
    for _ in 0..2 {
        sqlx::query(
            "insert into account(source_id,external_id,locator_dn) values($1,$2,'cn=shared,dc=example')",
        )
        .bind(source)
        .bind(Uuid::new_v4().to_string())
        .execute(&pool)
        .await
        .expect("two backend ids may share a readable locator");
    }
    let rows: i64 = sqlx::query_scalar(
        "select count(*) from account where source_id=$1 and locator_dn='cn=shared,dc=example'",
    )
    .bind(source)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rows, 2);
}

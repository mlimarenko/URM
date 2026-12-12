//! Current v1 receipt/provenance fence: a stored grant always carries an
//! accepted provider receipt, and an unknown acquired write cannot be settled
//! without its effect and a proven outcome.

use sqlx::types::Uuid;

mod common;

async fn seed_target(pool: &sqlx::PgPool) -> (Uuid, Uuid, Uuid) {
    let source = Uuid::new_v4();
    let person = Uuid::new_v4();
    let account = Uuid::new_v4();
    let group = Uuid::new_v4();
    sqlx::query("insert into source(id,name,kind) values($1,$2,'directory.ldap')")
        .bind(source)
        .bind(format!("receipt-fence-{source}"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("insert into person(id,primary_source_id,display_name) values($1,$2,'Fence')")
        .bind(person)
        .bind(source)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("insert into account(id,source_id,person_id,external_id) values($1,$2,$3,$4)")
        .bind(account)
        .bind(source)
        .bind(person)
        .bind(Uuid::new_v4().to_string())
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("insert into directory_group(id,source_id,external_id) values($1,$2,$3)")
        .bind(group)
        .bind(source)
        .bind(Uuid::new_v4().to_string())
        .execute(pool)
        .await
        .unwrap();
    (person, account, group)
}

#[sqlx::test]
async fn a_grant_cannot_be_stored_without_an_accepted_receipt(pool: sqlx::PgPool) {
    let (person, account, group) = seed_target(&pool).await;
    let refused =
        sqlx::query("insert into access_grant(person_id,account_id,group_id) values($1,$2,$3)")
            .bind(person)
            .bind(account)
            .bind(group)
            .execute(&pool)
            .await;
    let message = refused.expect_err("receiptless insert must be refused");
    assert!(message.to_string().contains("accepted provider receipt required"), "{message}");
}

#[sqlx::test]
async fn a_stored_receipt_cannot_be_removed_or_replaced(pool: sqlx::PgPool) {
    let (person, account, group) = seed_target(&pool).await;
    let grant: Uuid = sqlx::query_scalar(
        "insert into access_grant(person_id,account_id,group_id,provider_receipt) \
         values($1,$2,$3,'{}') returning id",
    )
    .bind(person)
    .bind(account)
    .bind(group)
    .fetch_one(&pool)
    .await
    .expect("a receipted grant inserts");
    let cleared = sqlx::query("update access_grant set provider_receipt=null where id=$1")
        .bind(grant)
        .execute(&pool)
        .await;
    let message = cleared.expect_err("the receipt is immutable");
    assert!(message.to_string().contains("immutable"), "{message}");
    let replaced =
        sqlx::query("update access_grant set provider_receipt='{\"changed\":true}' where id=$1")
            .bind(grant)
            .execute(&pool)
            .await;
    let message = replaced.expect_err("the receipt cannot be replaced");
    assert!(message.to_string().contains("immutable"), "{message}");
}

#[sqlx::test]
async fn an_unknown_acquired_write_needs_its_effect_and_proven_outcome(pool: sqlx::PgPool) {
    let (person, account, group) = seed_target(&pool).await;
    let grant: Uuid = sqlx::query_scalar(
        "insert into access_grant(person_id,account_id,group_id,provider_receipt) \
         values($1,$2,$3,'{}') returning id",
    )
    .bind(person)
    .bind(account)
    .bind(group)
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(
        "update access_grant set write_operation_id=$2, write_kind='apply', \
         write_started_at=now() where id=$1",
    )
    .bind(grant)
    .bind(Uuid::new_v4())
    .execute(&pool)
    .await
    .unwrap();
    let settled = sqlx::query(
        "update access_grant set write_finished_at=now(), apply_state='applied', \
         applied_at=now(), ownership='urm' where id=$1",
    )
    .bind(grant)
    .execute(&pool)
    .await;
    let message = settled.expect_err("settlement without effect and outcome is fenced");
    assert!(message.to_string().contains("apply settlement requires its effect"), "{message}");
}

//! Fresh startup installs every canonical migration once and leaves each
//! receipt unchanged on the next connect.

mod common;

static MIGRATIONS: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

#[tokio::test]
async fn repeated_connect_preserves_the_baseline_receipts() {
    let url = common::database_url();
    let first = urm_api::connect(&url).await.expect("fresh baseline applies");
    let query =
        "select version, checksum, installed_on, success from _sqlx_migrations order by version";
    let before: Vec<(i64, Vec<u8>, time::OffsetDateTime, bool)> =
        sqlx::query_as(query).fetch_all(&first).await.expect("first migration receipt");
    assert_eq!(
        before.iter().map(|receipt| receipt.0).collect::<Vec<_>>(),
        MIGRATIONS.iter().map(|migration| migration.version).collect::<Vec<_>>(),
        "every canonical migration has one receipt"
    );
    assert_eq!(before[0].0, 1);
    assert!(before.iter().all(|receipt| receipt.3));
    let second = urm_api::connect(&url).await.expect("second connect is idempotent");
    let after: Vec<(i64, Vec<u8>, time::OffsetDateTime, bool)> =
        sqlx::query_as(query).fetch_all(&second).await.expect("second migration receipt");
    assert_eq!(before, after, "version, checksum and install stamp must not change");
    let removed: Vec<String> = sqlx::query_scalar(
        "select tablename from pg_tables where schemaname='public' and tablename in \
         ('schema_meta','reconciliation_request','reconciliation_report','reconciliation_finding', \
          'template_version','form_version')",
    )
    .fetch_all(&second)
    .await
    .expect("canonical table catalog");
    assert_eq!(removed, [] as [std::string::String; 0]);
    let cleanup_grants: i64 = sqlx::query_scalar(
        "select count(*) from role_permission rp join permission p on p.id=rp.permission_id \
         join role r on r.id=rp.role_id where p.name='runs.data.cleanup' and r.name in ('urm-admin','urm-operator','urm-readonly')",
    ).fetch_one(&second).await.expect("cleanup grant boundary");
    assert_eq!(cleanup_grants, 0, "cleanup requires an explicit grant");
}

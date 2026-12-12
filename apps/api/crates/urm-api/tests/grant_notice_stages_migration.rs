//! Fresh canonical notice schema and timestamp counts.
static MIGRATIONS: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

#[sqlx::test]
async fn canonical_notice_schema_has_expected_migration_and_timestamp_counts(pool: sqlx::PgPool) {
    let versions: Vec<i64> =
        sqlx::query_scalar("select version from _sqlx_migrations order by version")
            .fetch_all(&pool)
            .await
            .expect("applied versions");
    assert_eq!(versions, MIGRATIONS.iter().map(|migration| migration.version).collect::<Vec<_>>());
    let counts: Vec<(String, i64)> = sqlx::query_as(
        "select table_name, count(*) from information_schema.columns \
         where table_schema='public' and data_type='timestamp with time zone' \
         and table_name in ('grant_notice_window','notification_delivery','access_grant_renewal') \
         group by table_name order by table_name",
    )
    .fetch_all(&pool)
    .await
    .expect("canonical timestamp metadata");
    assert_eq!(
        counts,
        vec![
            ("access_grant_renewal".to_owned(), 3),
            ("grant_notice_window".to_owned(), 2),
            ("notification_delivery".to_owned(), 6)
        ]
    );
    let removed: i64 = sqlx::query_scalar(
        "select count(*) from information_schema.columns where table_schema='public' \
         and table_name='access_grant' and column_name in \
         ('notify_person_before_days','notify_manager_before_days','notice_source_id', \
          'person_reminder_sent_at','manager_reminder_sent_at','person_expiry_notified_at','manager_expiry_notified_at')",
    ).fetch_one(&pool).await.expect("obsolete columns metadata");
    assert_eq!(removed, 0);
}

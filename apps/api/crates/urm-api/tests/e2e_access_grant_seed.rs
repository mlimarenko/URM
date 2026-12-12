//! The browser fixture and this test use the same SQL to seed the four
//! report states, including their notice windows, on the current schema.

use serde_json::{Value, json};
use sqlx::{PgPool, types::Uuid};

mod common;

#[sqlx::test]
async fn report_seed_preserves_four_histories_and_empty_notice_windows(pool: PgPool) {
    let source = common::insert_source(&pool, &common::unique_suffix()).await;
    let person: Uuid = sqlx::query_scalar(
        "insert into person (primary_source_id, display_name) values ($1, 'Report fixture') returning id",
    ).bind(source).fetch_one(&pool).await.unwrap();
    let account: Uuid = sqlx::query_scalar(
        "insert into account (source_id, external_id, person_id) values ($1, 'fixture-holder', $2) returning id",
    ).bind(source).bind(person).fetch_one(&pool).await.unwrap();
    let group: Uuid = sqlx::query_scalar(
        "insert into directory_group (source_id, external_id) values ($1, 'fixture-group') returning id",
    ).bind(source).fetch_one(&pool).await.unwrap();

    for (expires, revoked, reason) in [
        ("2 days", None, None),
        ("-1 day", None, None),
        ("-2 days", Some("-1 day"), Some("expired")),
        ("10 days", Some("-1 hour"), Some("manual")),
    ] {
        sqlx::query(include_str!("../../../../web/e2e/oidc-fixtures/access-grant-report.sql"))
            .bind(person)
            .bind(account)
            .bind(group)
            .bind(expires)
            .bind(revoked)
            .bind(reason)
            .bind("recorded")
            .execute(&pool)
            .await
            .unwrap();
    }

    let windows: Vec<(Option<Value>, String, bool)> = sqlx::query_as(
        "select w.policy, w.delivery_semantics, \
         w.expires_at = g.expires_at as same_expiry from grant_notice_window w \
         join access_grant g on g.id=w.grant_id where g.person_id=$1 and w.current",
    )
    .bind(person)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(windows.len(), 4);
    for (policy, semantics, same_expiry) in windows {
        assert_eq!(policy, Some(json!({"stages":[]})));
        assert_eq!(semantics, "safe_retry");
        assert!(same_expiry);
    }
    let active: i64 = sqlx::query_scalar(
        "select count(*) as count from access_grant where person_id=$1 and revoked_at is null",
    )
    .bind(person)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(active, 2);
    let deliveries: i64 = sqlx::query_scalar("select count(*) from notification_delivery")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(deliveries, 0);
}

//! PostgreSQL lock barriers use the observed queue, not elapsed-time guesses.

use std::time::Duration;

use sqlx::PgPool;

pub(super) async fn blocked_writers(pool: &PgPool, blocker: i32, expected: i64) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let count: i64 = sqlx::query_scalar(
                "with recursive blocked(pid) as (
                    select pid from pg_stat_activity where $1=any(pg_blocking_pids(pid))
                    union select a.pid from pg_stat_activity a join blocked b on b.pid=any(pg_blocking_pids(a.pid))
                 ) select count(*) from blocked",
            ).bind(blocker).fetch_one(pool).await.expect("lock queue observation");
            if count >= expected { break; }
            tokio::task::yield_now().await;
        }
    }).await.expect("writers reach the parent-lock barrier");
}

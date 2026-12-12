//! Durable admission into the existing resource-operation queue.

use axum::http::StatusCode;
use sqlx::{PgPool, Postgres, Row as _, Transaction};
use uuid::Uuid;

use crate::{auth, execution_manifest, resource_operations};

const REFILL_BATCH_LIMIT: i64 = 100;

fn database_error(_: impl std::fmt::Display) -> StatusCode {
    StatusCode::INTERNAL_SERVER_ERROR
}

fn denial(status: StatusCode) -> Option<&'static str> {
    match status {
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => Some("invalid"),
        StatusCode::FORBIDDEN => Some("permission_denied"),
        StatusCode::NOT_FOUND => Some("not_found"),
        StatusCode::CONFLICT => Some("conflict"),
        // In particular, a 5xx is not a durable business decision.
        _ => None,
    }
}

/// Called by the existing operation drain; each candidate has its own transaction.
pub(crate) async fn refill(pool: &PgPool, auth: &auth::AuthState) -> Result<(), StatusCode> {
    let candidates: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "select b.id, b.source_id from resource_batch b \
         join resource_batch_round r on r.batch_id=b.id and r.state='confirmed' \
         where exists (select 1 from resource_batch_round_member m \
             join resource_batch_attempt a on a.id=m.attempt_id \
             where m.round_id=r.id and m.admission='pending' and a.planning_failure is not null) \
         or (exists (select 1 from resource_batch_round_member m where m.round_id=r.id and m.admission='pending') \
             and (select count(distinct o.id) from resource_batch_attempt a \
                  join resource_operation o on o.id=a.operation_id where a.batch_id=b.id \
                  and o.status in ('queued','running','unknown')) < b.concurrency) \
         or (not exists (select 1 from resource_batch_round_member m where m.round_id=r.id and m.admission='pending') \
             and not exists (select 1 from resource_batch_round_member m \
                  join resource_batch_attempt a on a.id=m.attempt_id \
                  join resource_operation o on o.id=a.operation_id \
                  where m.round_id=r.id and o.status in ('queued','running','unknown'))) \
         order by b.updated_at, b.id limit $1",
    )
    .bind(REFILL_BATCH_LIMIT)
    .fetch_all(pool)
    .await
    .map_err(database_error)?;

    for (batch_id, source_id) in candidates {
        let mut tx = pool.begin().await.map_err(database_error)?;
        execution_manifest::lock_publication(&mut tx).await.map_err(database_error)?;
        // Acquire the source and provider manifest before the batch. enqueue_owned
        // may re-read them, but must not first acquire either lock after batch.
        let source: Option<String> =
            sqlx::query_scalar("select kind from source where id=$1 for share")
                .bind(source_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(database_error)?;
        let Some(kind) = source else { return Err(StatusCode::INTERNAL_SERVER_ERROR) };
        sqlx::query("select 1 from plugin_manifest where kind='provider' and name=$1 for share")
            .bind(kind)
            .fetch_all(&mut *tx)
            .await
            .map_err(database_error)?;
        let locked: Option<Uuid> = sqlx::query_scalar(
            "select id from resource_batch where id=$1 and source_id=$2 for update skip locked",
        )
        .bind(batch_id)
        .bind(source_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(database_error)?;
        if locked.is_some() {
            admit_locked(&mut tx, auth, batch_id).await?;
        }
        tx.commit().await.map_err(database_error)?;
    }
    Ok(())
}

/// The caller holds publication, source/provider and batch locks, in that order.
pub(crate) async fn admit_locked(
    tx: &mut Transaction<'_, Postgres>,
    auth: &auth::AuthState,
    batch_id: Uuid,
) -> Result<(), StatusCode> {
    let batch =
        sqlx::query("select principal_id, source_id, concurrency from resource_batch where id=$1")
            .bind(batch_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(database_error)?
            .ok_or(StatusCode::NOT_FOUND)?;
    let principal: Uuid = batch.get("principal_id");
    let source: Uuid = batch.get("source_id");
    let source_name: String = sqlx::query_scalar("select name from source where id=$1")
        .bind(source)
        .fetch_one(&mut **tx)
        .await
        .map_err(database_error)?;
    let concurrency: i32 = batch.get("concurrency");
    let round: Option<Uuid> = sqlx::query_scalar(
        "select id from resource_batch_round where batch_id=$1 and state='confirmed'",
    )
    .bind(batch_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(database_error)?;
    let Some(round) = round else { return Ok(()) };

    let context = AdmissionContext {
        auth,
        batch_id,
        round,
        principal,
        source_name: &source_name,
        concurrency,
    };
    let changed = admit_round(tx, &context).await?;

    let completed = sqlx::query(
        "update resource_batch_round r set state='completed', completed_at=clock_timestamp() \
         where r.id=$1 and r.state='confirmed' \
         and not exists (select 1 from resource_batch_round_member m where m.round_id=r.id and m.admission='pending') \
         and not exists (select 1 from resource_batch_round_member m \
             join resource_batch_attempt a on a.id=m.attempt_id \
             join resource_operation o on o.id=a.operation_id \
             where m.round_id=r.id and o.status in ('queued','running','unknown'))",
    ).bind(round).execute(&mut **tx).await.map_err(database_error)?.rows_affected() != 0;
    if changed || completed {
        sqlx::query("update resource_batch set revision=revision+1, updated_at=clock_timestamp() where id=$1")
            .bind(batch_id).execute(&mut **tx).await.map_err(database_error)?;
    }
    Ok(())
}

struct AdmissionContext<'a> {
    auth: &'a auth::AuthState,
    batch_id: Uuid,
    round: Uuid,
    principal: Uuid,
    source_name: &'a str,
    concurrency: i32,
}

async fn admit_round(
    tx: &mut Transaction<'_, Postgres>,
    context: &AdmissionContext<'_>,
) -> Result<bool, StatusCode> {
    let mut occupied: i64 = sqlx::query_scalar(
        "select count(distinct o.id) from resource_batch_attempt a \
         join resource_operation o on o.id=a.operation_id \
         where a.batch_id=$1 and o.status in ('queued','running','unknown')",
    )
    .bind(context.batch_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(database_error)?;
    let members = sqlx::query(
        "select m.attempt_id, a.operation_id, a.planning_failure \
         from resource_batch_round_member m \
         join resource_batch_attempt a on a.id=m.attempt_id \
         join resource_batch_item i on i.id=m.item_id \
         where m.round_id=$1 and m.admission='pending' order by i.ordinal, a.ordinal, a.id",
    )
    .bind(context.round)
    .fetch_all(&mut **tx)
    .await
    .map_err(database_error)?;
    let mut changed = false;
    for member in members {
        let attempt: Uuid = member.get("attempt_id");
        let operation: Option<Uuid> = member.get("operation_id");
        let failure: Option<String> = member.get("planning_failure");
        if let Some(code) = failure {
            sqlx::query("update resource_batch_round_member set admission='denied', denial_code=$3, decided_at=clock_timestamp() where round_id=$1 and attempt_id=$2 and admission='pending'")
                .bind(context.round).bind(attempt).bind(code).execute(&mut **tx).await.map_err(database_error)?;
            changed = true;
            continue;
        }
        let operation = operation.ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
        if occupied >= i64::from(context.concurrency) {
            continue;
        }

        if admit_member(tx, context, attempt, operation).await? {
            occupied += 1;
        }
        changed = true;
    }

    Ok(changed)
}

async fn admit_member(
    tx: &mut Transaction<'_, Postgres>,
    context: &AdmissionContext<'_>,
    attempt: Uuid,
    operation: Uuid,
) -> Result<bool, StatusCode> {
    let mut admitted = false;
    sqlx::query("savepoint batch_admission").execute(&mut **tx).await.map_err(database_error)?;
    sqlx::query("update resource_batch_round_member set admission='admitted', decided_at=clock_timestamp() where round_id=$1 and attempt_id=$2 and admission='pending'")
        .bind(context.round).bind(attempt).execute(&mut **tx).await.map_err(database_error)?;
    match resource_operations::enqueue_owned(
        tx,
        context.auth,
        context.principal,
        context.source_name,
        operation,
    )
    .await
    .map_err(|error| super::store::operation_error(&error.code))
    {
        Ok(_) => {
            let status: String =
                sqlx::query_scalar("select status from resource_operation where id=$1")
                    .bind(operation)
                    .fetch_one(&mut **tx)
                    .await
                    .map_err(database_error)?;
            if !matches!(status.as_str(), "queued" | "running" | "unknown") {
                return Err(StatusCode::INTERNAL_SERVER_ERROR);
            }
            sqlx::query("release savepoint batch_admission")
                .execute(&mut **tx)
                .await
                .map_err(database_error)?;
            admitted = true;
        }
        Err(status) => {
            let Some(code) = denial(status) else { return Err(status) };
            sqlx::query("rollback to savepoint batch_admission")
                .execute(&mut **tx)
                .await
                .map_err(database_error)?;
            sqlx::query("release savepoint batch_admission")
                .execute(&mut **tx)
                .await
                .map_err(database_error)?;
            sqlx::query("update resource_batch_round_member set admission='denied', denial_code=$3, decided_at=clock_timestamp() where round_id=$1 and attempt_id=$2 and admission='pending'")
                .bind(context.round).bind(attempt).bind(code).execute(&mut **tx).await.map_err(database_error)?;
        }
    }
    Ok(admitted)
}

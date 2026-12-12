//! Durable batch state and its source-scoped projection.

use std::collections::HashMap;

use axum::http::StatusCode;
use serde_json::Value;
use sqlx::{Postgres, Row as _, Transaction};
use uuid::Uuid;

use super::model::{BatchAttempt, BatchItem, BatchRound, BatchRoundMember, BatchTicket};
use crate::{
    resource_contract::{ResourceCollectionRef, ResourceRef, ResourceTarget},
    resource_operations::owned_ticket,
};

pub(super) fn db(_: sqlx::Error) -> StatusCode {
    StatusCode::INTERNAL_SERVER_ERROR
}

pub(super) fn operation_error(code: &crate::resource_contract::ResourceErrorCode) -> StatusCode {
    use crate::resource_contract::ResourceErrorCode;
    match code {
        ResourceErrorCode::NotFound => StatusCode::NOT_FOUND,
        ResourceErrorCode::PermissionDenied => StatusCode::FORBIDDEN,
        ResourceErrorCode::Conflict => StatusCode::CONFLICT,
        ResourceErrorCode::Unsupported => StatusCode::UNPROCESSABLE_ENTITY,
        ResourceErrorCode::InvalidRequest
        | ResourceErrorCode::InvalidCursor
        | ResourceErrorCode::InvalidSecret => StatusCode::BAD_REQUEST,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

pub(super) async fn fingerprint(
    tx: &mut Transaction<'_, Postgres>,
    value: &Value,
) -> Result<Vec<u8>, StatusCode> {
    sqlx::query_scalar("select sha256(convert_to(($1::jsonb)::text, 'UTF8'))")
        .bind(value)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)
}

pub(super) async fn source(
    tx: &mut Transaction<'_, Postgres>,
    name: &str,
) -> Result<Uuid, StatusCode> {
    sqlx::query_scalar("select id from source where name=$1 for share")
        .bind(name)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?
        .ok_or(StatusCode::NOT_FOUND)
}

pub(super) async fn lock_owned(
    tx: &mut Transaction<'_, Postgres>,
    principal: Uuid,
    source_id: Uuid,
    batch_id: Uuid,
) -> Result<i64, StatusCode> {
    sqlx::query_scalar(
        "select revision from resource_batch where id=$1 and principal_id=$2 and source_id=$3 for update",
    )
    .bind(batch_id)
    .bind(principal)
    .bind(source_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?
    .ok_or(StatusCode::NOT_FOUND)
}

pub(super) async fn bump(
    tx: &mut Transaction<'_, Postgres>,
    batch_id: Uuid,
) -> Result<(), StatusCode> {
    let changed = sqlx::query(
        "update resource_batch set revision=revision+1, updated_at=greatest(updated_at, now()) where id=$1",
    )
    .bind(batch_id)
    .execute(&mut **tx)
    .await
    .map_err(db)?;
    if changed.rows_affected() != 1 {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(())
}

pub(super) fn safe_failure(status: StatusCode) -> Option<&'static str> {
    match status {
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => Some("invalid"),
        StatusCode::FORBIDDEN => Some("permission_denied"),
        StatusCode::NOT_FOUND => Some("not_found"),
        StatusCode::CONFLICT => Some("conflict"),
        _ => None,
    }
}

pub(super) async fn snapshot(
    tx: &mut Transaction<'_, Postgres>,
    principal: Uuid,
    source_id: Uuid,
    batch_id: Uuid,
) -> Result<BatchTicket, StatusCode> {
    // Batch mutations hold the exclusive lock, so all following reads describe
    // one durable membership/revision even at READ COMMITTED isolation.
    let batch = sqlx::query(
        "select revision, concurrency from resource_batch where id=$1 and principal_id=$2 and source_id=$3 for share",
    )
    .bind(batch_id)
    .bind(principal)
    .bind(source_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?
    .ok_or(StatusCode::NOT_FOUND)?;

    let source_name: String = sqlx::query_scalar("select name from source where id=$1")
        .bind(source_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;
    let items = snapshot_items(tx, principal, source_id, batch_id, &source_name).await?;
    let rounds = snapshot_rounds(tx, batch_id).await?;

    Ok(BatchTicket {
        id: batch_id,
        source_id,
        revision: batch.try_get("revision").map_err(db)?,
        concurrency: batch.try_get("concurrency").map_err(db)?,
        items,
        rounds,
    })
}

async fn snapshot_items(
    tx: &mut Transaction<'_, Postgres>,
    principal: Uuid,
    source_id: Uuid,
    batch_id: Uuid,
    source_name: &str,
) -> Result<Vec<BatchItem>, StatusCode> {
    let item_rows = sqlx::query(
        "select id, ordinal, target_kind, resource_type, external_id, operation from resource_batch_item where batch_id=$1 order by ordinal",
    )
    .bind(batch_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(db)?;
    let mut items = Vec::with_capacity(item_rows.len());
    let mut item_indexes = HashMap::with_capacity(item_rows.len());
    for row in item_rows {
        let id: Uuid = row.try_get("id").map_err(db)?;
        let kind: String = row.try_get("target_kind").map_err(db)?;
        let resource_type: String = row.try_get("resource_type").map_err(db)?;
        let external_id: Option<String> = row.try_get("external_id").map_err(db)?;
        let target = match (kind.as_str(), external_id) {
            ("object", Some(external_id)) => ResourceTarget::Object {
                r#ref: ResourceRef { source_id, resource_type, external_id },
            },
            ("collection", None) => ResourceTarget::Collection {
                r#ref: ResourceCollectionRef { source_id, resource_type },
            },
            _ => return Err(StatusCode::INTERNAL_SERVER_ERROR),
        };
        item_indexes.insert(id, items.len());
        items.push(BatchItem {
            id,
            ordinal: row.try_get("ordinal").map_err(db)?,
            target,
            operation: row.try_get("operation").map_err(db)?,
            attempts: Vec::new(),
        });
    }

    let attempt_rows = sqlx::query(
        "select a.id, a.item_id, a.ordinal, a.operation_id, a.planning_failure from resource_batch_attempt a join resource_batch_item i on i.batch_id=a.batch_id and i.id=a.item_id where a.batch_id=$1 order by i.ordinal, a.ordinal",
    )
    .bind(batch_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(db)?;
    for row in attempt_rows {
        let item_id: Uuid = row.try_get("item_id").map_err(db)?;
        let operation_id: Option<Uuid> = row.try_get("operation_id").map_err(db)?;
        let ticket = if let Some(operation_id) = operation_id {
            match owned_ticket(tx, principal, source_name, operation_id)
                .await
                .map_err(|error| operation_error(&error.code))
            {
                Ok(ticket) => Some(ticket.into()),
                Err(status) if status.is_client_error() => None,
                Err(status) => return Err(status),
            }
        } else {
            None
        };
        let index = *item_indexes.get(&item_id).ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
        items[index].attempts.push(BatchAttempt {
            id: row.try_get("id").map_err(db)?,
            ordinal: row.try_get("ordinal").map_err(db)?,
            operation_id,
            planning_failure: row.try_get("planning_failure").map_err(db)?,
            ticket,
        });
    }

    Ok(items)
}

async fn snapshot_rounds(
    tx: &mut Transaction<'_, Postgres>,
    batch_id: Uuid,
) -> Result<Vec<BatchRound>, StatusCode> {
    let round_rows = sqlx::query(
        "select id, ordinal, state from resource_batch_round where batch_id=$1 order by ordinal",
    )
    .bind(batch_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(db)?;
    let mut rounds = Vec::with_capacity(round_rows.len());
    let mut round_indexes = HashMap::with_capacity(round_rows.len());
    for row in round_rows {
        let id: Uuid = row.try_get("id").map_err(db)?;
        round_indexes.insert(id, rounds.len());
        rounds.push(BatchRound {
            id,
            ordinal: row.try_get("ordinal").map_err(db)?,
            state: row.try_get("state").map_err(db)?,
            members: Vec::new(),
        });
    }

    let member_rows = sqlx::query(
        "select m.round_id, m.item_id, m.attempt_id, m.admission, m.denial_code from resource_batch_round_member m join resource_batch_round r on r.batch_id=m.batch_id and r.id=m.round_id join resource_batch_item i on i.batch_id=m.batch_id and i.id=m.item_id where m.batch_id=$1 order by r.ordinal, i.ordinal",
    )
    .bind(batch_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(db)?;
    for row in member_rows {
        let round_id: Uuid = row.try_get("round_id").map_err(db)?;
        let index = *round_indexes.get(&round_id).ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
        rounds[index].members.push(BatchRoundMember {
            item_id: row.try_get("item_id").map_err(db)?,
            attempt_id: row.try_get("attempt_id").map_err(db)?,
            admission: row.try_get("admission").map_err(db)?,
            denial_code: row.try_get("denial_code").map_err(db)?,
        });
    }

    Ok(rounds)
}

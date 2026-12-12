//! Archival cannot replace a configured access-revocation process. This read
//! also protects retained retirement requests before mailbox offboarding.

use sqlx::{Executor, Postgres, Transaction, types::Uuid};

use crate::resource_contract::{
    ResourceEffect, ResourceOperationRequest, ResourceProviderSpec, ResourceRef, ResourceTarget,
};

pub(crate) async fn access_closed<'e, E>(executor: E, person: Uuid) -> Result<bool, sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    sqlx::query_scalar(
        "select not exists(select 1 from access_grant where person_id=$1 and \
         (revoked_at is null or \
          (write_operation_id is not null and write_finished_at is null) or \
          (ownership in ('urm','adopted') and membership_removed_at is null)))",
    )
    .bind(person)
    .fetch_one(executor)
    .await
}

/// A durable destructive directory intent excludes access obligations for the
/// same immutable target. Reads the persisted operation intent rather than a
/// provider snapshot: a planned or queued delete already reserves the target,
/// a running or unknown delete may already have applied, and an unreadable
/// retained intent fails closed. Call under the source snapshot barrier.
pub(crate) async fn delete_intent_blocks_access(
    tx: &mut Transaction<'_, Postgres>,
    source: Uuid,
    resource_type: &str,
    external_id: &str,
) -> Result<bool, sqlx::Error> {
    if !matches!(resource_type, "user" | "group")
        || !crate::directory_identity::canonical_directory_id(external_id)
    {
        return Ok(true);
    }
    let intents: Vec<(serde_json::Value, serde_json::Value)> = sqlx::query_as(
        "select o.request, o.resource_spec from resource_operation o \
         where o.source_id=$1 and o.status in ('planned', 'queued', 'running', 'unknown') \
           and o.request->'target'->>'kind' = 'object' \
           and o.request->'target'->'ref'->>'resource_type' = $2 \
           and o.request->'target'->'ref'->>'external_id' = $3",
    )
    .bind(source)
    .bind(resource_type)
    .bind(external_id)
    .fetch_all(&mut **tx)
    .await?;
    for (request, spec) in intents {
        let Ok(request) = serde_json::from_value::<ResourceOperationRequest>(request) else {
            return Ok(true);
        };
        let Ok(spec) = serde_json::from_value::<ResourceProviderSpec>(spec) else {
            return Ok(true);
        };
        if !matches!(&request.target, ResourceTarget::Object { r#ref }
            if r#ref.source_id == source
                && r#ref.resource_type == resource_type
                && r#ref.external_id == external_id)
        {
            return Ok(true);
        }
        match spec.operation_effect(&request.target, &request.operation) {
            Ok(ResourceEffect::Destructive) | Err(_) => return Ok(true),
            Ok(_) => {}
        }
    }
    Ok(false)
}

/// Evaluate access obligations for one exact directory identity. The caller
/// must already hold the exclusive source snapshot barrier until transaction
/// end. This is clearance only: the resource owner must atomically reserve its
/// object guard before committing, and must not treat this read as a lease.
pub(crate) async fn directory_delete_clearance(
    tx: &mut Transaction<'_, Postgres>,
    target: &ResourceRef,
) -> Result<bool, sqlx::Error> {
    if target.source_id.is_nil()
        || !crate::directory_identity::canonical_directory_id(&target.external_id)
        || !matches!(target.resource_type.as_str(), "user" | "group")
    {
        return Ok(false);
    }
    let query = match target.resource_type.as_str() {
        "user" => {
            "select exists(select 1 from account a where a.source_id=$1 and a.external_id=$2 and a.absent_since is null and a.directory_retired_at is null and not exists(select 1 from access_grant g where g.account_id=a.id and (g.revoked_at is null or g.apply_state='pending' or (g.write_operation_id is not null and g.write_finished_at is null) or (g.ownership in ('urm','adopted') and g.membership_removed_at is null))) and not exists(select 1 from access_process_effect e join access_grant g on g.id=e.grant_id or g.id=e.write_grant_id where g.account_id=a.id and (e.result is null or e.completed_at is null)))"
        }
        "group" => {
            "select exists(select 1 from directory_group d where d.source_id=$1 and d.external_id=$2 and d.absent_since is null and d.directory_retired_at is null and not exists(select 1 from access_grant g where g.group_id=d.id and (g.revoked_at is null or g.apply_state='pending' or (g.write_operation_id is not null and g.write_finished_at is null) or (g.ownership in ('urm','adopted') and g.membership_removed_at is null))) and not exists(select 1 from access_process_effect e join access_grant g on g.id=e.grant_id or g.id=e.write_grant_id where g.group_id=d.id and (e.result is null or e.completed_at is null)))"
        }
        _ => return Ok(false),
    };
    sqlx::query_scalar(query)
        .bind(target.source_id)
        .bind(&target.external_id)
        .fetch_one(&mut **tx)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::source_snapshot::{self, Access};

    #[sqlx::test]
    async fn directory_delete_clearance_requires_exact_live_resolved_identity(pool: sqlx::PgPool) {
        let source = Uuid::new_v4();
        let account = Uuid::new_v4().to_string();
        let group = Uuid::new_v4().to_string();
        sqlx::query("insert into source(id,name,kind) values($1,$2,'directory.ldap')")
            .bind(source)
            .bind(format!("clearance-{source}"))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("insert into account(source_id,external_id) values($1,$2)")
            .bind(source)
            .bind(&account)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("insert into directory_group(source_id,external_id) values($1,$2)")
            .bind(source)
            .bind(&group)
            .execute(&pool)
            .await
            .unwrap();
        let mut tx = pool.begin().await.unwrap();
        source_snapshot::lock(&mut tx, source, Access::Write).await.unwrap();
        let mut target = ResourceRef {
            source_id: source,
            resource_type: "user".to_owned(),
            external_id: account.clone(),
        };
        assert!(directory_delete_clearance(&mut tx, &target).await.unwrap());
        target.resource_type = "group".to_owned();
        assert!(!directory_delete_clearance(&mut tx, &target).await.unwrap());
        target.external_id = group;
        assert!(directory_delete_clearance(&mut tx, &target).await.unwrap());
        target.external_id = "cn=group,dc=example".to_owned();
        assert!(!directory_delete_clearance(&mut tx, &target).await.unwrap());
        target.resource_type = "ou".to_owned();
        assert!(!directory_delete_clearance(&mut tx, &target).await.unwrap());
        sqlx::query("update account set absent_since=now() where source_id=$1 and external_id=$2")
            .bind(source)
            .bind(&account)
            .execute(&mut *tx)
            .await
            .unwrap();
        target.resource_type = "user".to_owned();
        target.external_id = account;
        assert!(!directory_delete_clearance(&mut tx, &target).await.unwrap());
        tx.rollback().await.unwrap();
    }

    #[sqlx::test]
    async fn directory_retirement_rejects_unproven_operation(pool: sqlx::PgPool) {
        let source = Uuid::new_v4();
        let account = Uuid::new_v4();
        let person = Uuid::new_v4();
        let external = Uuid::new_v4().to_string();
        sqlx::query("insert into source(id,name,kind) values($1,$2,'directory.ldap')")
            .bind(source)
            .bind(format!("retirement-{source}"))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("insert into person(id,primary_source_id,display_name) values($1,$2,'owner')")
            .bind(person)
            .bind(source)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("insert into account(id,source_id,person_id,external_id) values($1,$2,$3,$4)")
            .bind(account)
            .bind(source)
            .bind(person)
            .bind(&external)
            .execute(&pool)
            .await
            .unwrap();
        let result = sqlx::query("update account set directory_retired_at=now(),directory_retirement_operation_id=$2,absent_since=now() where id=$1")
            .bind(account).bind(Uuid::new_v4()).execute(&pool).await;
        assert!(result.is_err());
        let retained: (Uuid, Uuid, String, Option<Uuid>, Option<time::OffsetDateTime>) = sqlx::query_as(
            "select id,person_id,external_id,directory_retirement_operation_id,directory_retired_at from account where id=$1",
        ).bind(account).fetch_one(&pool).await.unwrap();
        assert_eq!(retained, (account, person, external, None, None));
    }
}

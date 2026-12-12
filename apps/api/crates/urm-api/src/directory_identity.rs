//! Directory identity primitives shared by snapshot ingestion and access claims.

mod state;
pub(crate) use state::canonical_directory_id;

use axum::http::StatusCode;
use sqlx::{Postgres, Row as _, Transaction, types::Uuid};

use crate::resource_contract::{
    ResourceEffect, ResourceGuarantee, ResourceOperationRequest, ResourceOperationStatus,
    ResourceProviderSpec, ResourceRef, ResourceTarget,
};

/// A membership the caller selects by person, account, group and source. The
/// registry identities are resolved in the same transaction; a selector is
/// never treated as an identity.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MembershipSelection {
    pub(crate) person: Uuid,
    pub(crate) account: Uuid,
    pub(crate) group: Uuid,
    pub(crate) source: Uuid,
}

pub(crate) struct MembershipTargets {
    pub(crate) person_id: Uuid,
    pub(crate) account_id: Uuid,
    pub(crate) group_id: Uuid,
    pub(crate) member_ref: ResourceRef,
    pub(crate) group_ref: ResourceRef,
}

/// Caller must hold the source snapshot barrier in the same transaction before
/// resolving these persisted registry identities.
/// Locators are deliberately not used as identity or copied into resource refs.
pub(crate) async fn membership_targets(
    tx: &mut Transaction<'_, Postgres>,
    selection: MembershipSelection,
) -> Result<Option<MembershipTargets>, sqlx::Error> {
    let MembershipSelection {
        person: person_id,
        account: account_id,
        group: group_id,
        source: source_id,
    } = selection;
    let row: Option<(String, String)> = sqlx::query_as(
        "select a.external_id, d.external_id from account a \
         join directory_group d on d.id = $3 \
         where a.person_id = $1 and a.id = $2 and a.source_id = $4 and d.source_id = $4 \
         and a.absent_since is null and d.absent_since is null \
         and a.directory_retired_at is null and d.directory_retired_at is null",
    )
    .bind(person_id)
    .bind(account_id)
    .bind(group_id)
    .bind(source_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((member, group)) = row else {
        return Ok(None);
    };
    if !canonical_directory_id(&member) || !canonical_directory_id(&group) {
        return Ok(None);
    }
    if crate::access::retirement::delete_intent_blocks_access(tx, source_id, "user", &member)
        .await?
        || crate::access::retirement::delete_intent_blocks_access(tx, source_id, "group", &group)
            .await?
    {
        return Ok(None);
    }
    Ok(Some(MembershipTargets {
        person_id,
        account_id,
        group_id,
        member_ref: ResourceRef {
            source_id,
            resource_type: "user".to_owned(),
            external_id: member,
        },
        group_ref: ResourceRef { source_id, resource_type: "group".to_owned(), external_id: group },
    }))
}

/// Settle an already-persisted successful directory deletion. The resource
/// owner must hold the exclusive source snapshot barrier and invoke this in the
/// completion transaction before releasing the operation's object guard.
pub(crate) async fn settle_directory_delete(
    tx: &mut Transaction<'_, Postgres>,
    operation: Uuid,
    lease: Uuid,
) -> Result<(), StatusCode> {
    use crate::resource_operations::internal::{CompletionStatus, completion_from_row};

    let row = sqlx::query("select status,lease_id,request::text as request,resource_spec::text as spec,result::text as result,error::text as error,provider_kind from resource_operation where id=$1 and lease_id=$2 for update")
        .bind(operation).bind(lease).fetch_optional(&mut **tx).await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?.ok_or(StatusCode::CONFLICT)?;
    if row.get::<String, _>("provider_kind") != "directory.ldap" {
        return Err(StatusCode::CONFLICT);
    }
    let request: ResourceOperationRequest =
        serde_json::from_str(&row.get::<String, _>("request")).map_err(|_| StatusCode::CONFLICT)?;
    let spec: ResourceProviderSpec =
        serde_json::from_str(&row.get::<String, _>("spec")).map_err(|_| StatusCode::CONFLICT)?;
    if request.required_guarantee != ResourceGuarantee::BackendAtomic
        || !matches!(
            spec.operation_effect(&request.target, &request.operation),
            Ok(ResourceEffect::Destructive)
        )
    {
        return Err(StatusCode::CONFLICT);
    }
    let completion = completion_from_row(operation, lease, &row)?;
    if !matches!(completion.status, CompletionStatus::Succeeded)
        || !matches!(
            completion.result.as_ref().map(|result| &result.status),
            Some(ResourceOperationStatus::Applied)
        )
    {
        return Err(StatusCode::CONFLICT);
    }
    let ResourceTarget::Object { r#ref: target } = &request.target else {
        return Err(StatusCode::CONFLICT);
    };
    let Some(reference) = completion.r#ref else { return Err(StatusCode::CONFLICT) };
    if reference.source_id != target.source_id
        || reference.resource_type != target.resource_type
        || reference.external_id != target.external_id
        || !canonical_directory_id(&target.external_id)
    {
        return Err(StatusCode::CONFLICT);
    }
    let query = match target.resource_type.as_str() {
        "user" => {
            "update account set directory_retired_at=coalesce(directory_retired_at,now()),directory_retirement_operation_id=$3,absent_since=coalesce(absent_since,now()) where source_id=$1 and external_id=$2 and (directory_retirement_operation_id is null or directory_retirement_operation_id=$3)"
        }
        "group" => {
            "update directory_group set directory_retired_at=coalesce(directory_retired_at,now()),directory_retirement_operation_id=$3,absent_since=coalesce(absent_since,now()) where source_id=$1 and external_id=$2 and (directory_retirement_operation_id is null or directory_retirement_operation_id=$3)"
        }
        _ => return Err(StatusCode::CONFLICT),
    };
    let changed = sqlx::query(query)
        .bind(target.source_id)
        .bind(&target.external_id)
        .bind(operation)
        .execute(&mut **tx)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if changed.rows_affected() != 1 {
        return Err(StatusCode::CONFLICT);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::canonical_directory_id;

    #[test]
    fn canonical_directory_identity_rejects_nil_and_noncanonical_values() {
        assert!(!canonical_directory_id("00000000-0000-0000-0000-000000000000"));
        assert!(!canonical_directory_id("550E8400-E29B-41D4-A716-446655440000"));
        assert!(canonical_directory_id("550e8400-e29b-41d4-a716-446655440000"));
    }
}

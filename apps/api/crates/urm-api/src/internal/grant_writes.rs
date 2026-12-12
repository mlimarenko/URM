//! Single-use, non-expiring authorization for directory effects. A lost reply
//! or canceled LDAP thread retains the claim: a timeout is not proof of no effect.

use axum::{
    Json,
    extract::{Path, State},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Row as _, types::Uuid};

use super::{
    AcquiredGrantDirectoryWriteRecord, GrantDirectoryWriteRecord, InternalError, InternalState,
    grant_id_from_path, insert_system_audit_event,
};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WriteKind {
    Apply,
    Remove,
}

impl WriteKind {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Apply => "apply",
            Self::Remove => "remove",
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct WriteClaimInput {
    operation_id: Uuid,
    kind: WriteKind,
}

#[derive(Serialize)]
pub(super) struct WriteClaimAck {
    claimed: bool,
    record: Option<AcquiredGrantDirectoryWriteRecord>,
}

const ELIGIBLE: &str = "select g.id as grant_id, a.source_id, a.external_id as member_external_id, \
    dg.external_id as group_external_id, s.kind as source_kind, s.config::text as source_config \
    from access_grant g join account a on a.id = g.account_id \
    join person p on p.id = a.person_id join directory_group dg on dg.id = g.group_id \
    join source s on s.id = a.source_id \
    where g.id = $1 and g.person_id = $3 and g.account_id = $4 and g.group_id = $5 \
    and a.person_id = g.person_id and a.source_id = $6 \
    and a.external_id = $7 and dg.external_id = $8 \
    and g.provider_receipt = $9 \
    and a.absent_since is null and dg.absent_since is null \
    and a.source_id = dg.source_id \
    and not exists (select 1 from access_grant other where other.account_id = g.account_id \
        and other.group_id = g.group_id and other.write_operation_id is not null \
        and other.write_finished_at is null) \
    and (($2 = 'apply' and g.write_operation_id is null and g.apply_state = 'pending' \
        and p.retired_at is null and g.revoked_at is null \
        and (g.expires_at is null or g.expires_at > now())) \
    or ($2 = 'remove' and g.revoked_at is not null and g.apply_state = 'applied' \
        and g.ownership in ('urm', 'adopted') and g.membership_removed_at is null \
        and (g.write_operation_id is null or (g.write_kind = 'apply' and g.write_finished_at is not null)) \
        and not exists (select 1 from access_grant other where other.account_id = g.account_id \
             and other.group_id = g.group_id and other.revoked_at is null))) for update of g";

pub(super) async fn claim(
    State(state): State<InternalState>,
    Path(id): Path<String>,
    Json(input): Json<WriteClaimInput>,
) -> Result<Json<WriteClaimAck>, InternalError> {
    let grant_id = grant_id_from_path(&id)?;
    let mut tx = state.pool.begin().await?;
    let proof = if matches!(input.kind, WriteKind::Apply) {
        let Some(proof) = super::access_actions::authorize_apply(&mut tx, &state, grant_id).await?
        else {
            return Ok(Json(WriteClaimAck { claimed: false, record: None }));
        };
        Some(proof)
    } else {
        None
    };
    let Some(AdmittedMembership { targets, provider, receipt }) =
        admitted_membership(&mut tx, &state, grant_id, proof.as_ref()).await?
    else {
        return Ok(Json(WriteClaimAck { claimed: false, record: None }));
    };
    // Same lock as create: no other grant can overtake an unfinished effect.
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1::uuid::text || ':' || $2::uuid::text, 0))")
        .bind(targets.account_id).bind(targets.group_id).execute(&mut *tx).await?;
    let row = sqlx::query(ELIGIBLE)
        .bind(grant_id)
        .bind(input.kind.as_str())
        .bind(targets.person_id)
        .bind(targets.account_id)
        .bind(targets.group_id)
        .bind(targets.member_ref.source_id)
        .bind(&targets.member_ref.external_id)
        .bind(&targets.group_ref.external_id)
        .bind(&receipt)
        .fetch_optional(&mut *tx)
        .await?;
    if row.is_none() {
        return Ok(Json(WriteClaimAck { claimed: false, record: None }));
    }
    sqlx::query(
        "update access_grant set write_operation_id = $2, write_kind = $3, \
        write_started_at = now(), write_finished_at = null where id = $1",
    )
    .bind(grant_id)
    .bind(input.operation_id)
    .bind(input.kind.as_str())
    .execute(&mut *tx)
    .await?;
    super::access_actions::record_claim(&mut tx, grant_id, input.operation_id, input.kind.as_str())
        .await?;
    insert_system_audit_event(&mut tx, "access.grant.write_claimed", &id).await?;
    let record = AcquiredGrantDirectoryWriteRecord {
        record: GrantDirectoryWriteRecord {
            grant_id: grant_id.to_string(),
            member_ref: targets.member_ref,
            group_ref: targets.group_ref,
            source_kind: provider.kind,
            source_config: provider.config,
        },
        package: provider.package,
        content_digest: provider.digest,
        resource_spec: provider.spec,
    };
    tx.commit().await?;
    Ok(Json(WriteClaimAck { claimed: true, record: Some(record) }))
}

/// The admitted membership a claim proceeds on: the live registry rows, the
/// pinned provider and the grant's accepted receipt.
struct AdmittedMembership {
    targets: crate::directory_identity::MembershipTargets,
    provider: crate::resource_operations::ProviderPin,
    receipt: Value,
}

/// Claim-time admission: the caller's execution proof, the grant's accepted
/// receipt and the live registry rows must describe one membership that is still
/// manageable. `None` leaves the grant untouched and returns no record.
async fn admitted_membership(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    state: &InternalState,
    grant_id: Uuid,
    proof: Option<&crate::access::process::ExecutionProof>,
) -> Result<Option<AdmittedMembership>, InternalError> {
    let (person_id, account_id, group_id, source_id, receipt): (Uuid, Uuid, Uuid, Uuid, Value) = sqlx::query_as(
        "select g.person_id, g.account_id, g.group_id, a.source_id, g.provider_receipt from access_grant g join account a on a.id = g.account_id where g.id = $1",
    )
    .bind(grant_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(InternalError::GrantNotFound)?;
    let selection = crate::directory_identity::MembershipSelection {
        person: person_id,
        account: account_id,
        group: group_id,
        source: source_id,
    };
    let Some(provisional) = crate::directory_identity::membership_targets(tx, selection).await?
    else {
        return Ok(None);
    };
    if let Some(proof) = proof {
        crate::access::process::preflight_membership(
            tx,
            &state.auth,
            proof,
            None,
            selection,
            Some(&receipt),
        )
        .await?;
    }
    let provider =
        crate::access::process::validate_membership_receipt(tx, &receipt, &provisional).await?;
    let Some(targets) = crate::directory_identity::membership_targets(tx, selection).await? else {
        return Ok(None);
    };
    if targets.member_ref.external_id != provisional.member_ref.external_id
        || targets.group_ref.external_id != provisional.group_ref.external_id
        || !crate::sources::group_management_available(tx, group_id).await?
    {
        return Ok(None);
    }
    if proof.is_some() {
        let person: Option<Uuid> =
            sqlx::query_scalar("select id from person where id=$1 for share")
                .bind(targets.person_id)
                .fetch_optional(&mut **tx)
                .await?;
        if person.is_none() {
            return Ok(None);
        }
    }
    Ok(Some(AdmittedMembership { targets, provider, receipt }))
}

/// A result without its acquired operation cannot mutate a grant. Locking the
/// row makes acknowledgement idempotent, including concurrent contradictory replies.
pub(super) async fn validate_result(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    grant: Uuid,
    operation: Uuid,
    kind: &str,
    positive: bool,
) -> Result<(), InternalError> {
    let row = sqlx::query(
        "select write_operation_id, write_kind, write_started_at, provider_receipt from access_grant where id = $1 for update",
    )
    .bind(grant)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(InternalError::GrantNotFound)?;
    if row.get::<Option<Uuid>, _>("write_operation_id") != Some(operation)
        || row.get::<Option<String>, _>("write_kind").as_deref() != Some(kind)
    {
        return Err(InternalError::Conflict(
            "result does not match the acquired directory operation".to_owned(),
        ));
    }
    if positive {
        let receipt: Option<Value> = row.get("provider_receipt");
        let valid_receipt = receipt.is_some_and(|value| {
            serde_json::from_value::<crate::resource_operations::access_policy::ProviderReceipt>(
                value,
            )
            .is_ok()
        });
        let started: Option<time::OffsetDateTime> = row.get("write_started_at");
        if !valid_receipt || started.is_none() {
            return Err(InternalError::Conflict(
                "directory operation lacks accepted claim evidence".to_owned(),
            ));
        }
    }
    Ok(())
}

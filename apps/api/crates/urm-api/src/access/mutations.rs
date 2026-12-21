//! Canonical access mutations in a caller-owned transaction. This module never
//! commits, opens a pool transaction, returns HTTP responses or writes a provider.

use serde::Serialize;
use sqlx::{Row as _, postgres::PgRow, types::Uuid};
use time::OffsetDateTime;

use super::{
    AccessError,
    notices::{self, GrantNoticePolicy},
};
use crate::secrets::insert_audit_event;

type Transaction<'a> = sqlx::Transaction<'a, sqlx::Postgres>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GrantMode {
    Grant,
    Adopt,
}

/// Typed domain input. Transport owners must enforce their own required keys,
/// unknown-field rejection and adoption consent before constructing this value.
pub(crate) struct CreateGrant {
    pub(crate) person_id: Uuid,
    pub(crate) account_id: Uuid,
    pub(crate) group_id: Uuid,
    pub(crate) expires_at: Option<OffsetDateTime>,
    pub(crate) notice_policy: GrantNoticePolicy,
    pub(crate) mode: GrantMode,
}

/// `None` retains the current policy for the existing public adapter. A process
/// action must supply its complete policy as `Some`, never infer a configuration.
pub(crate) struct RenewGrant {
    pub(crate) person_id: Uuid,
    pub(crate) grant_id: Uuid,
    pub(crate) expires_at: OffsetDateTime,
    pub(crate) notice_policy: Option<GrantNoticePolicy>,
}

/// Immutable domain IDs for the caller's mutation receipt/provenance. The
/// serialization is for durable command receipts, not a public inventory view.
/// No-op renewals expose the existing window and no fabricated renewal history.
#[derive(Debug, Serialize)]
pub(crate) struct GrantMutation {
    pub(crate) grant_id: Uuid,
    pub(crate) changed: bool,
    pub(crate) notice_window_id: Uuid,
    pub(crate) renewal_id: Option<Uuid>,
}

pub(crate) async fn create(
    tx: &mut Transaction<'_>,
    actor: Uuid,
    input: &CreateGrant,
    origin: Uuid,
    receipt: &crate::resource_operations::access_policy::ProviderReceipt,
) -> Result<GrantMutation, AccessError> {
    input.notice_policy.validate()?;
    if input.expires_at.is_none() && !input.notice_policy.stages.is_empty() {
        return Err(AccessError::InvalidInput(
            "the notice policy is only allowed on a time-limited grant".to_owned(),
        ));
    }
    if let Some(expires_at) = input.expires_at
        && expires_at <= OffsetDateTime::now_utc()
    {
        return Err(AccessError::InvalidInput("expires_at must be in the future".to_owned()));
    }
    // Person → pair → grant agrees with process commands and fresh apply claims.
    ensure_person_not_retired(tx, input.person_id).await?;
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1::uuid::text || ':' || $2::uuid::text, 0))")
        .bind(input.account_id).bind(input.group_id).execute(&mut **tx).await?;
    validate_grant_target(tx, input.person_id, input.account_id, input.group_id).await?;
    let plan = resolve_creation(tx, input.mode, input.account_id, input.group_id).await?;
    input.notice_policy.validate_sources(tx).await?;
    let grant_id: Uuid = sqlx::query_scalar(
        "insert into access_grant (person_id, account_id, group_id, granted_by_principal_id, \
         expires_at, apply_state, ownership, applied_at, process_command_id, provider_receipt) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) returning id",
    )
    .bind(input.person_id)
    .bind(input.account_id)
    .bind(input.group_id)
    .bind(actor)
    .bind(input.expires_at)
    .bind(plan.apply_state)
    .bind(plan.ownership)
    .bind(plan.applied_at)
    .bind(origin)
    .bind(serde_json::to_value(receipt).map_err(|error| AccessError::Database(error.to_string()))?)
    .fetch_one(&mut **tx)
    .await?;
    let notice_window_id =
        notices::create_window(tx, grant_id, input.expires_at, &input.notice_policy, origin)
            .await?;
    let action =
        if input.mode == GrantMode::Adopt { "access.grant.adopt" } else { "access.grant.create" };
    insert_audit_event(tx, actor, action, &grant_id.to_string())
        .await
        .map_err(|error| AccessError::Database(error.to_string()))?;
    Ok(GrantMutation { grant_id, changed: true, notice_window_id, renewal_id: None })
}

const REVOKE_ACTIVE_GRANTS_QUERY: &str = "update access_grant set revoked_at = now(), \
         revoked_by_principal_id = $2, revoke_reason = 'manual', \
         apply_state = case when apply_state = 'pending' then 'recorded' else apply_state end \
     where person_id = $1 and revoked_at is null and ($3::uuid is null or id = $3) returning id";

/// One update owner for a grant or all live grants of a person. This primitive
/// preserves the process or cancellation caller's audit ownership; it does not
/// invent an initiating principal or a standalone mutation route.
pub(crate) async fn revoke_active_grants(
    tx: &mut Transaction<'_>,
    person_id: Uuid,
    actor: Option<Uuid>,
    grant_id: Option<Uuid>,
) -> Result<Vec<Uuid>, sqlx::Error> {
    let mut updated = sqlx::query_scalar::<_, Uuid>(REVOKE_ACTIVE_GRANTS_QUERY)
        .bind(person_id)
        .bind(actor)
        .bind(grant_id)
        .fetch_all(&mut **tx)
        .await?;
    for id in &updated {
        crate::notifications::invalidate_grant_notices(tx, *id).await?;
    }
    updated.sort_unstable();
    Ok(updated)
}

/// A single explicit revocation retains the existing missing/already-revoked
/// distinction and audit action, without loading a public inventory response.
pub(crate) async fn revoke(
    tx: &mut Transaction<'_>,
    actor: Uuid,
    person_id: Uuid,
    grant_id: Uuid,
) -> Result<Uuid, AccessError> {
    let updated = revoke_active_grants(tx, person_id, Some(actor), Some(grant_id)).await?;
    if updated.is_empty() {
        let already_revoked: Option<bool> = sqlx::query_scalar(
            "select revoked_at is not null from access_grant where id = $1 and person_id = $2",
        )
        .bind(grant_id)
        .bind(person_id)
        .fetch_optional(&mut **tx)
        .await?;
        return match already_revoked {
            Some(true) => Err(AccessError::AlreadyRevoked),
            _ => Err(AccessError::NotFound("no grant with this id")),
        };
    }
    insert_audit_event(tx, actor, "access.grant.revoke", &grant_id.to_string())
        .await
        .map_err(|error| AccessError::Database(error.to_string()))?;
    Ok(grant_id)
}

pub(crate) async fn revoke_person(
    tx: &mut Transaction<'_>,
    actor: Uuid,
    person_id: Uuid,
) -> Result<Vec<Uuid>, AccessError> {
    sqlx::query("select id from person where id=$1 for update")
        .bind(person_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(AccessError::NotFound("no person with this id"))?;
    let grants = revoke_active_grants(tx, person_id, Some(actor), None).await?;
    for grant in &grants {
        insert_audit_event(tx, actor, "access.grant.revoke", &grant.to_string())
            .await
            .map_err(|error| AccessError::Database(error.to_string()))?;
    }
    Ok(grants)
}

pub(crate) async fn renew(
    tx: &mut Transaction<'_>,
    actor: Uuid,
    input: &RenewGrant,
    origin: Uuid,
) -> Result<GrantMutation, AccessError> {
    if input.notice_policy.is_none() {
        return Err(AccessError::InvalidInput(
            "process renewal requires a complete notice_policy".to_owned(),
        ));
    }
    if let Some(policy) = &input.notice_policy {
        policy.validate()?;
    }
    // Retirement locks the person before the grant; preserve that ordering.
    let retired = person_is_retired(tx, input.person_id).await?;
    let current = lock_current_grant(tx, input.grant_id, input.person_id).await?;
    let (account_id, group_id): (Uuid, Uuid) = sqlx::query_as(
        "select account_id, group_id from access_grant where id = $1 and person_id = $2",
    )
    .bind(input.grant_id)
    .bind(input.person_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(AccessError::NotFound("no grant with this id"))?;
    require_live_target(tx, input.person_id, account_id, group_id).await?;
    let renewal = renewal_outcome(&current, retired, input, OffsetDateTime::now_utc())?;
    let (support, kind, config_text, external_id): (Option<String>, String, String, String) =
        sqlx::query_as(
            "select g.attributes->>'membership_support', s.kind, s.config::text, g.external_id \
             from directory_group g \
             join access_grant a on a.group_id = g.id \
             join source s on s.id = g.source_id where a.id = $1",
        )
        .bind(input.grant_id)
        .fetch_one(&mut **tx)
        .await?;
    let config: serde_json::Value = serde_json::from_str(&config_text).map_err(|error| {
        AccessError::Database(format!("stored config is not valid JSON: {error}"))
    })?;
    let writable = if kind == "idp.keycloak" {
        crate::sources::valid_managed_group_ids(&config)
            && crate::sources::managed_group_allowed(&config, &external_id)
            && support.as_deref() == Some("keycloak_direct")
            && crate::sources::source_allows_writes(&config)
            && config.get("sync_memberships").and_then(serde_json::Value::as_bool) == Some(true)
    } else {
        support.as_deref() == Some("member_dn")
    };
    if !writable {
        return Err(AccessError::Unprocessable(
            "this group's membership cannot be managed by URM".to_owned(),
        ));
    }
    match renewal {
        Renewal::NoOp => Ok(GrantMutation {
            grant_id: input.grant_id,
            changed: false,
            notice_window_id: current.window_id,
            renewal_id: None,
        }),
        Renewal::Apply(plan) => {
            plan.notice_policy.validate_sources(tx).await?;
            apply_renewal(tx, input.grant_id, actor, &current, &plan, origin).await
        }
    }
}

async fn ensure_person_not_retired(
    tx: &mut Transaction<'_>,
    person_id: Uuid,
) -> Result<(), AccessError> {
    let retired: bool =
        sqlx::query_scalar("select retired_at is not null from person where id = $1 for share")
            .bind(person_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(AccessError::NotFound("no person with this id"))?;
    if retired {
        return Err(AccessError::Retired);
    }
    Ok(())
}

async fn validate_grant_target(
    tx: &mut Transaction<'_>,
    person_id: Uuid,
    account_id: Uuid,
    group_id: Uuid,
) -> Result<(), AccessError> {
    require_live_target(tx, person_id, account_id, group_id).await?;
    if !crate::sources::group_management_available(tx, group_id).await? {
        return Err(AccessError::Unprocessable(
            "this group's membership cannot be managed by URM".to_owned(),
        ));
    }
    Ok(())
}

/// A new or renewed obligation starts only on live, resolved, non-retired
/// registry identities without a durable destructive intent. A pending or
/// unknown delete fails closed before the grant row or renewal history exists.
async fn require_live_target(
    tx: &mut Transaction<'_>,
    person_id: Uuid,
    account_id: Uuid,
    group_id: Uuid,
) -> Result<Uuid, AccessError> {
    let row = sqlx::query(
        "select a.source_id, a.person_id, a.absent_since, a.external_id as account_external, \
           a.directory_retired_at as account_retired, \
           d.source_id as group_source, d.absent_since as group_absent, \
           d.external_id as group_external, \
           d.directory_retired_at as group_retired \
         from account a left join directory_group d on d.id = $3 where a.id = $2",
    )
    .bind(person_id)
    .bind(account_id)
    .bind(group_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Err(AccessError::InvalidInput(
            "account_id does not belong to this person".to_owned(),
        ));
    };
    if row.get::<Option<Uuid>, _>("person_id") != Some(person_id) {
        return Err(AccessError::InvalidInput(
            "account_id does not belong to this person".to_owned(),
        ));
    }
    if row.get::<Option<OffsetDateTime>, _>("absent_since").is_some() {
        return Err(AccessError::Unprocessable("the account is absent from its source".to_owned()));
    }
    let source_id: Uuid = row.get("source_id");
    if row.get::<Option<Uuid>, _>("group_source") != Some(source_id)
        || row.get::<Option<OffsetDateTime>, _>("group_absent").is_some()
    {
        return Err(AccessError::InvalidInput(
            "group_id must belong to the account's source and be present".to_owned(),
        ));
    }
    if row.get::<Option<OffsetDateTime>, _>("account_retired").is_some() {
        return Err(AccessError::Unprocessable(
            "the account is retired from its directory".to_owned(),
        ));
    }
    if row.get::<Option<OffsetDateTime>, _>("group_retired").is_some() {
        return Err(AccessError::Unprocessable(
            "the group is retired from its directory".to_owned(),
        ));
    }
    let account_external: String = row.get("account_external");
    let group_external: String = row.get("group_external");
    for (resource_type, external_id) in
        [("user", account_external.as_str()), ("group", group_external.as_str())]
    {
        if crate::access::retirement::delete_intent_blocks_access(
            tx,
            source_id,
            resource_type,
            external_id,
        )
        .await?
        {
            return Err(AccessError::Conflict(
                "a directory deletion is in progress for this account or group".to_owned(),
            ));
        }
    }
    Ok(source_id)
}

struct CreationPlan {
    ownership: &'static str,
    apply_state: &'static str,
    applied_at: Option<OffsetDateTime>,
}

async fn resolve_creation(
    tx: &mut Transaction<'_>,
    mode: GrantMode,
    account_id: Uuid,
    group_id: Uuid,
) -> Result<CreationPlan, AccessError> {
    let duplicate: bool = sqlx::query_scalar(
        "select exists(select 1 from access_grant where account_id = $1 and group_id = $2 \
         and (revoked_at is null or apply_state = 'pending' \
              or (write_operation_id is not null and write_finished_at is null) \
              or (ownership in ('urm', 'adopted') and membership_removed_at is null)))",
    )
    .bind(account_id)
    .bind(group_id)
    .fetch_one(&mut **tx)
    .await?;
    if duplicate {
        return Err(AccessError::Conflict("an active grant or unfinished directory operation already exists for this account and group".to_owned()));
    }
    let observed: bool = sqlx::query_scalar(
        "select exists(select 1 from group_membership where account_id = $1 and group_id = $2)",
    )
    .bind(account_id)
    .bind(group_id)
    .fetch_one(&mut **tx)
    .await?;
    if mode == GrantMode::Grant && observed {
        return Err(AccessError::Conflict(
            "the membership already exists; use explicit adoption".to_owned(),
        ));
    }
    if mode == GrantMode::Adopt && !observed {
        return Err(AccessError::Unprocessable(
            "there is no observed membership to adopt".to_owned(),
        ));
    }
    Ok(match mode {
        GrantMode::Grant => {
            CreationPlan { ownership: "unknown", apply_state: "pending", applied_at: None }
        }
        GrantMode::Adopt => {
            CreationPlan { ownership: "adopted", apply_state: "applied", applied_at: None }
        }
    })
}

const LOCK_GRANT_QUERY: &str = "select access_grant.expires_at, access_grant.revoked_at, \
    (select policy from grant_notice_window where grant_id = access_grant.id and current) as notice_policy, \
    (select id from grant_notice_window where grant_id = access_grant.id and current) as window_id, \
    access_grant.apply_state from access_grant where id = $1 and person_id = $2 for update";

const INSERT_RENEWAL_QUERY: &str = "insert into access_grant_renewal \
    (grant_id, renewed_by_principal_id, previous_expires_at, new_expires_at, \
     previous_notice_policy, new_notice_policy, previous_notice_window_id, new_notice_window_id, process_command_id) \
     values ($1,$2,$3,$4,$5,$6,$7,$8,$9) returning id";

struct CurrentGrant {
    expires_at: Option<OffsetDateTime>,
    revoked_at: Option<OffsetDateTime>,
    notice_policy: sqlx::types::Json<GrantNoticePolicy>,
    window_id: Uuid,
    apply_state: String,
}

impl CurrentGrant {
    fn from_row(row: &PgRow) -> Self {
        Self {
            expires_at: row.get("expires_at"),
            revoked_at: row.get("revoked_at"),
            notice_policy: row.get("notice_policy"),
            window_id: row.get("window_id"),
            apply_state: row.get("apply_state"),
        }
    }
}

enum Renewal {
    NoOp,
    Apply(RenewalPlan),
}

struct RenewalPlan {
    previous_expires_at: OffsetDateTime,
    expires_at: OffsetDateTime,
    notice_policy: GrantNoticePolicy,
}

async fn lock_current_grant(
    tx: &mut Transaction<'_>,
    grant_id: Uuid,
    person_id: Uuid,
) -> Result<CurrentGrant, AccessError> {
    let row = sqlx::query(LOCK_GRANT_QUERY)
        .bind(grant_id)
        .bind(person_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(AccessError::NotFound("no grant with this id"))?;
    Ok(CurrentGrant::from_row(&row))
}

async fn person_is_retired(tx: &mut Transaction<'_>, person_id: Uuid) -> Result<bool, AccessError> {
    let retired_at: Option<OffsetDateTime> =
        sqlx::query_scalar("select retired_at from person where id = $1 for update")
            .bind(person_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(AccessError::NotFound("no person with this id"))?;
    Ok(retired_at.is_some())
}

fn renewal_outcome(
    current: &CurrentGrant,
    retired: bool,
    input: &RenewGrant,
    now: OffsetDateTime,
) -> Result<Renewal, AccessError> {
    if retired {
        return Err(AccessError::Retired);
    }
    if current.revoked_at.is_some() {
        return Err(AccessError::NotRenewable("this grant is revoked and cannot be renewed"));
    }
    let Some(current_expires_at) = current.expires_at else {
        return Err(AccessError::NotRenewable("an indefinite grant cannot be renewed"));
    };
    if current_expires_at <= now {
        return Err(AccessError::NotRenewable("this grant has expired and cannot be renewed"));
    }
    if current.apply_state == "failed" {
        return Err(AccessError::NotRenewable(
            "this grant's directory write failed and it cannot be renewed",
        ));
    }
    let notice_policy =
        input.notice_policy.clone().unwrap_or_else(|| current.notice_policy.0.clone());
    notice_policy.validate()?;
    let expires_at = postgres_timestamp(input.expires_at);
    if expires_at <= now {
        return Err(AccessError::InvalidInput("expires_at must be in the future".to_owned()));
    }
    if expires_at == current_expires_at {
        if notice_policy == current.notice_policy.0 {
            return Ok(Renewal::NoOp);
        }
        return Err(AccessError::InvalidInput(
            "a renewal that keeps the expiry must keep its notice policy".to_owned(),
        ));
    }
    if expires_at < current_expires_at {
        return Err(AccessError::InvalidInput(
            "a renewal must move the expiry strictly later".to_owned(),
        ));
    }
    Ok(Renewal::Apply(RenewalPlan {
        previous_expires_at: current_expires_at,
        expires_at,
        notice_policy,
    }))
}

fn postgres_timestamp(value: OffsetDateTime) -> OffsetDateTime {
    let utc = value.to_offset(time::UtcOffset::UTC);
    utc.replace_nanosecond(utc.nanosecond() / 1_000 * 1_000)
        .expect("microsecond fraction is always a valid nanosecond")
}

async fn apply_renewal(
    tx: &mut Transaction<'_>,
    grant_id: Uuid,
    actor: Uuid,
    current: &CurrentGrant,
    plan: &RenewalPlan,
    origin: Uuid,
) -> Result<GrantMutation, AccessError> {
    sqlx::query("update access_grant set expires_at = $1 where id = $2")
        .bind(plan.expires_at)
        .bind(grant_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("update grant_notice_window set current = false where id = $1")
        .bind(current.window_id)
        .execute(&mut **tx)
        .await?;
    let notice_window_id =
        notices::create_window(tx, grant_id, Some(plan.expires_at), &plan.notice_policy, origin)
            .await?;
    crate::notifications::invalidate_grant_notices(tx, grant_id).await?;
    let renewal_id: Uuid = sqlx::query_scalar(INSERT_RENEWAL_QUERY)
        .bind(grant_id)
        .bind(actor)
        .bind(plan.previous_expires_at)
        .bind(plan.expires_at)
        .bind(&current.notice_policy)
        .bind(sqlx::types::Json(&plan.notice_policy))
        .bind(current.window_id)
        .bind(notice_window_id)
        .bind(origin)
        .fetch_one(&mut **tx)
        .await?;
    insert_audit_event(tx, actor, "access.grant.renew", &grant_id.to_string())
        .await
        .map_err(|error| AccessError::Database(error.to_string()))?;
    Ok(GrantMutation { grant_id, changed: true, notice_window_id, renewal_id: Some(renewal_id) })
}

#[cfg(test)]
mod tests {
    use super::{
        AccessError, CurrentGrant, GrantMutation, GrantNoticePolicy, RenewGrant, Renewal, Uuid,
        postgres_timestamp, renewal_outcome,
    };
    use time::{OffsetDateTime, UtcOffset, macros::datetime};

    #[test]
    fn postgres_precision_normalizes_the_instant_across_offsets() {
        let utc = datetime!(2027-01-02 00:00:00.123456789 UTC);
        let local = utc.to_offset(UtcOffset::from_hms(-5, 0, 0).unwrap());
        assert_eq!(postgres_timestamp(local), datetime!(2027-01-02 00:00:00.123456 UTC));
        assert_eq!(postgres_timestamp(local), postgres_timestamp(utc));
    }

    #[test]
    fn receipt_keeps_exact_immutable_ids_and_no_op_history_absence() {
        let grant_id = Uuid::new_v4();
        let notice_window_id = Uuid::new_v4();
        let receipt =
            GrantMutation { grant_id, changed: false, notice_window_id, renewal_id: None };
        let value = serde_json::to_value(receipt).unwrap();
        assert_eq!(value["grant_id"], grant_id.to_string());
        assert_eq!(value["notice_window_id"], notice_window_id.to_string());
        assert_eq!(value["changed"], false);
        assert!(value["renewal_id"].is_null());
    }

    fn current() -> CurrentGrant {
        CurrentGrant {
            expires_at: Some(datetime!(2027-01-02 00:00:00 UTC)),
            revoked_at: None,
            notice_policy: sqlx::types::Json(GrantNoticePolicy::default()),
            window_id: Uuid::nil(),
            apply_state: "applied".to_owned(),
        }
    }

    fn input(expires_at: OffsetDateTime) -> RenewGrant {
        RenewGrant {
            person_id: Uuid::nil(),
            grant_id: Uuid::nil(),
            expires_at,
            notice_policy: Some(GrantNoticePolicy::default()),
        }
    }

    #[test]
    fn renewal_retains_or_disables_policy_and_preserves_noop_rules() {
        let now = datetime!(2027-01-01 00:00 UTC);
        let expiry = datetime!(2027-01-02 00:00 UTC);
        let mut current = current();
        current.notice_policy = sqlx::types::Json(
            serde_json::from_value(serde_json::json!({
                "stages":[{"id":"before", "timing":{"kind":"before_expiry","offset_seconds":86400},
                    "source_id":Uuid::nil(),"recipients":{"kind":"holder"},
                    "subject":"Expiry {days}","body":"{person_display_name}"}]
            }))
            .unwrap(),
        );
        let mut request = input(expiry);
        request.notice_policy = None;
        assert!(matches!(renewal_outcome(&current, false, &request, now).unwrap(), Renewal::NoOp));
        request.notice_policy = Some(GrantNoticePolicy::default());
        assert!(renewal_outcome(&current, false, &request, now).is_err());
        request.expires_at = expiry + time::Duration::hours(1);
        request.notice_policy = None;
        let Renewal::Apply(plan) = renewal_outcome(&current, false, &request, now).unwrap() else {
            panic!("renewal must apply")
        };
        assert_eq!(plan.notice_policy, current.notice_policy.0);
        request.notice_policy = Some(GrantNoticePolicy::default());
        let Renewal::Apply(plan) = renewal_outcome(&current, false, &request, now).unwrap() else {
            panic!("renewal must apply")
        };
        assert_eq!(plan.notice_policy.stages, Vec::new());
    }

    #[test]
    fn renewal_same_persisted_instant_is_a_no_op() {
        let value = input(datetime!(2027-01-02 00:00:00.000000999 UTC));
        assert!(matches!(
            renewal_outcome(&current(), false, &value, datetime!(2027-01-01 00:00:00 UTC)).unwrap(),
            Renewal::NoOp
        ));
    }

    #[test]
    fn renewal_preserves_all_nonrenewable_guards() {
        let now = datetime!(2027-01-01 00:00:00 UTC);
        let value = input(datetime!(2027-01-03 00:00:00 UTC));
        assert!(matches!(
            renewal_outcome(&current(), true, &value, now),
            Err(AccessError::Retired)
        ));
        for case in ["revoked", "expired", "indefinite", "failed"] {
            let mut grant = current();
            match case {
                "revoked" => grant.revoked_at = Some(now),
                "expired" => grant.expires_at = Some(now),
                "indefinite" => grant.expires_at = None,
                "failed" => grant.apply_state = "failed".to_owned(),
                _ => unreachable!(),
            }
            assert!(
                matches!(
                    renewal_outcome(&grant, false, &value, now),
                    Err(AccessError::NotRenewable(_))
                ),
                "{case}"
            );
        }
    }

    #[test]
    fn renewal_rejects_shortening_and_nonfuture_expiry() {
        let now = datetime!(2027-01-01 00:00:00 UTC);
        for expiry in [now, datetime!(2027-01-01 12:00:00 UTC)] {
            assert!(matches!(
                renewal_outcome(&current(), false, &input(expiry), now),
                Err(AccessError::InvalidInput(_))
            ));
        }
    }

    #[test]
    fn renewal_retains_policy_only_when_the_adapter_requests_retention() {
        let mut grant = current();
        grant.notice_policy.0 = serde_json::from_value(serde_json::json!({"stages":[{
            "id":"expiry","timing":{"kind":"expired"},"source_id":Uuid::nil(),
            "recipients":{"kind":"holder"},"subject":"Expiry","body":"Access expires"
        }]}))
        .unwrap();
        let mut value = input(datetime!(2027-01-03 00:00:00 UTC));
        value.notice_policy = None;
        let Renewal::Apply(plan) =
            renewal_outcome(&grant, false, &value, datetime!(2027-01-01 00:00:00 UTC)).unwrap()
        else {
            panic!("expiry moves");
        };
        assert_eq!(plan.notice_policy, grant.notice_policy.0);
        value.notice_policy = Some(GrantNoticePolicy::default());
        let Renewal::Apply(plan) =
            renewal_outcome(&grant, false, &value, datetime!(2027-01-01 00:00:00 UTC)).unwrap()
        else {
            panic!("expiry moves");
        };
        assert!(plan.notice_policy.stages.is_empty(), "explicit empty policy disables mail");
        value.expires_at = grant.expires_at.unwrap();
        assert!(matches!(
            renewal_outcome(&grant, false, &value, datetime!(2027-01-01 00:00:00 UTC)),
            Err(AccessError::InvalidInput(_))
        ));
    }
}

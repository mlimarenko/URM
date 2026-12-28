//! Proved process commands and immutable effect receipts. A bearer transports
//! execution identity; only the immutable request and live principal authorise it.

use axum::{
    Json,
    extract::{Path, Query, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row as _, types::Uuid};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use super::{InternalError, InternalState};
use crate::{
    access::{
        AccessError, mutations,
        notices::GrantNoticePolicy,
        process::{self, ExecutionProof},
    },
    resource_operations::access_policy::managed_access_authority,
};

type Transaction<'a> = sqlx::Transaction<'a, sqlx::Postgres>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CommandInput {
    step_id: Uuid,
    attempt: i32,
    pin: Value,
    inputs: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadInput {
    step_id: Uuid,
    attempt: i32,
}

#[derive(Clone, Serialize, Deserialize)]
struct GrantReceipt {
    id: Uuid,
    state: String,
    apply_state: String,
    ownership: String,
    #[serde(with = "time::serde::rfc3339::option")]
    expires_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    applied_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    revoked_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    membership_removed_at: Option<OffsetDateTime>,
    write_in_flight: bool,
    required_write: Option<String>,
    effect_state: String,
    reason_code: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Target {
    #[serde(rename = "grant_id")]
    grant: Uuid,
    #[serde(rename = "person_id")]
    person: Uuid,
    #[serde(rename = "account_id")]
    account: Uuid,
    #[serde(rename = "group_id")]
    group: Uuid,
}

#[derive(Serialize, Deserialize)]
struct MutationReceipt {
    grants: Vec<GrantReceipt>,
    targets: Vec<Target>,
}

#[derive(Debug, Clone, PartialEq)]
struct DiscoveredTarget {
    grant: Option<Uuid>,
    person: Uuid,
    account: Uuid,
    group: Uuid,
    source: Uuid,
    original: Option<Value>,
}

struct AdmittedTarget {
    discovered: DiscoveredTarget,
    receipt: crate::resource_operations::access_policy::ProviderReceipt,
}

async fn discover_targets(
    tx: &mut Transaction<'_>,
    action: &str,
    inputs: &Value,
    replay: Option<&MutationReceipt>,
) -> Result<Vec<DiscoveredTarget>, InternalError> {
    let person = uuid(inputs, "person_id")?;
    if replay.is_none() && matches!(action, "access.grant" | "access.adopt") {
        let account = uuid(inputs, "account_id")?;
        let group = uuid(inputs, "group_id")?;
        let source: Uuid = sqlx::query_scalar("select source_id from account where id=$1")
            .bind(account)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(|| conflict("access target identity unavailable"))?;
        return Ok(vec![DiscoveredTarget {
            grant: None,
            person,
            account,
            group,
            source,
            original: None,
        }]);
    }
    let replay_ids: Option<Vec<Uuid>> =
        replay.map(|receipt| receipt.targets.iter().map(|target| target.grant).collect());
    let single = if replay.is_none() && (action == "access.renew" || inputs["scope"] == "grant") {
        Some(uuid(inputs, "grant_id")?)
    } else {
        None
    };
    let rows = sqlx::query(
        "select g.id, g.person_id, g.account_id, g.group_id, a.source_id, g.provider_receipt \
         from access_grant g join account a on a.id=g.account_id \
         where g.person_id=$1 and ($2::uuid is null or g.id=$2) \
         and ($3::uuid[] is null or g.id=any($3)) \
         and ($3::uuid[] is not null or $2::uuid is not null or g.revoked_at is null) \
         order by a.source_id, g.id",
    )
    .bind(person)
    .bind(single)
    .bind(&replay_ids)
    .fetch_all(&mut **tx)
    .await?;
    let targets: Vec<_> = rows
        .iter()
        .map(|row| DiscoveredTarget {
            grant: Some(row.get("id")),
            person: row.get("person_id"),
            account: row.get("account_id"),
            group: row.get("group_id"),
            source: row.get("source_id"),
            original: Some(row.get("provider_receipt")),
        })
        .collect();
    if single.is_some() && targets.len() != 1
        || replay_ids.as_ref().is_some_and(|ids| ids.len() != targets.len())
    {
        return Err(conflict("access grant target changed"));
    }
    if let Some(receipt) = replay {
        for target in &targets {
            if !receipt.targets.iter().any(|saved| {
                Some(saved.grant) == target.grant
                    && saved.person == target.person
                    && saved.account == target.account
                    && saved.group == target.group
            }) {
                return Err(conflict("access command target changed"));
            }
        }
    }
    Ok(targets)
}

async fn admit_targets(
    tx: &mut Transaction<'_>,
    state: &InternalState,
    proof: &ExecutionProof,
    inputs: &Value,
    discovered: Vec<DiscoveredTarget>,
) -> Result<Vec<AdmittedTarget>, InternalError> {
    let mut admitted = Vec::with_capacity(discovered.len());
    for target in discovered {
        let receipt = process::preflight_membership(
            tx,
            &state.auth,
            proof,
            Some(inputs),
            crate::directory_identity::MembershipSelection {
                person: target.person,
                account: target.account,
                group: target.group,
                source: target.source,
            },
            target.original.as_ref(),
        )
        .await?;
        admitted.push(AdmittedTarget { discovered: target, receipt });
    }
    Ok(admitted)
}

#[derive(Serialize)]
pub(super) struct CommandResult {
    command_id: Uuid,
    action: String,
    grant_ids: Vec<Uuid>,
    command_state: String,
    grants: Vec<GrantReceipt>,
}

fn invalid() -> InternalError {
    InternalError::InvalidInput("invalid process access command payload".to_owned())
}

fn conflict(message: &str) -> InternalError {
    InternalError::Conflict(message.to_owned())
}

fn domain_error(error: AccessError) -> InternalError {
    match error {
        AccessError::Database(detail) => InternalError::Database(detail),
        AccessError::InvalidInput(_) => invalid(),
        AccessError::NotFound(_) => InternalError::GrantNotFound,
        _ => conflict("access domain precondition refused the command"),
    }
}

fn mutation_error(error: AccessError) -> InternalError {
    match error {
        AccessError::Database(detail) => InternalError::Database(detail),
        _ => InternalError::AccessAdmissionRefused,
    }
}

fn uuid(inputs: &Value, name: &str) -> Result<Uuid, InternalError> {
    inputs.get(name).and_then(Value::as_str).ok_or_else(invalid)?.parse().map_err(|_| invalid())
}

fn expiry(inputs: &Value, nullable: bool) -> Result<Option<OffsetDateTime>, InternalError> {
    match inputs.get("expires_at") {
        Some(Value::Null) if nullable => Ok(None),
        Some(Value::String(text)) => OffsetDateTime::parse(text, &Rfc3339)
            .map(|at| Some(crate::run_journal::micros(at).to_offset(time::UtcOffset::UTC)))
            .map_err(|_| invalid()),
        _ => Err(invalid()),
    }
}

/// Explicit key sets close unknown-field and required-nullable gaps even when a
/// installed pin's schema is permissive. Fingerprints use semantic UUID/instants.
fn normalize(action: &str, inputs: &Value) -> Result<Value, InternalError> {
    let object = inputs.as_object().ok_or_else(invalid)?;
    let keys: &[&str] = match action {
        "access.grant" => &["person_id", "account_id", "group_id", "expires_at", "notice_policy"],
        "access.adopt" => &[
            "person_id",
            "account_id",
            "group_id",
            "expires_at",
            "notice_policy",
            "accept_management",
        ],
        "access.renew" => &["person_id", "grant_id", "expires_at", "notice_policy"],
        "access.revoke" => match inputs.get("scope").and_then(Value::as_str) {
            Some("grant") => &["person_id", "scope", "grant_id"],
            Some("person") => &["person_id", "scope"],
            _ => return Err(invalid()),
        },
        _ => return Err(invalid()),
    };
    if object.len() != keys.len() || keys.iter().any(|key| !object.contains_key(*key)) {
        return Err(invalid());
    }
    let mut normalized = inputs.clone();
    for name in ["person_id", "account_id", "group_id", "grant_id"] {
        if object.contains_key(name) {
            normalized[name] = json!(uuid(inputs, name)?);
        }
    }
    if action == "access.adopt" && inputs["accept_management"] != true {
        return Err(invalid());
    }
    if action != "access.revoke" {
        if action == "access.renew" && inputs["notice_policy"] == "retain" {
            let at = expiry(inputs, false)?.ok_or_else(invalid)?;
            normalized["expires_at"] = Value::String(at.format(&Rfc3339).map_err(|_| invalid())?);
            return Ok(normalized);
        }
        let policy: GrantNoticePolicy =
            serde_json::from_value(inputs["notice_policy"].clone()).map_err(|_| invalid())?;
        policy.validate().map_err(domain_error)?;
        let at = expiry(inputs, action != "access.renew")?;
        if at.is_none() && !policy.stages.is_empty() {
            return Err(invalid());
        }
        normalized["expires_at"] = at.map_or(Ok(Value::Null), |at| {
            at.format(&Rfc3339).map(Value::String).map_err(|_| invalid())
        })?;
        normalized["notice_policy"] = serde_json::to_value(policy).map_err(|_| invalid())?;
    }
    Ok(normalized)
}

fn validate_pin(pin: &Value) -> Result<(), InternalError> {
    let object = pin.as_object().ok_or_else(invalid)?;
    let keys = [
        "name",
        "package",
        "content_digest",
        "inputs_schema",
        "outputs_schema",
        "undo",
        "form_check",
    ];
    if object.len() != keys.len()
        || keys.iter().any(|key| !object.contains_key(*key))
        || !pin["name"].is_string()
        || !pin["package"].is_string()
        || !pin["inputs_schema"].is_object()
        || !pin["outputs_schema"].is_object()
        || pin["form_check"] != Value::Bool(false)
        || !pin["undo"].is_null()
    {
        return Err(invalid());
    }
    let digest = pin["content_digest"].as_str().ok_or_else(invalid)?;
    if !digest.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }) {
        return Err(invalid());
    }
    Ok(())
}

pub(super) async fn post(
    State(state): State<InternalState>,
    Path(temporal): Path<String>,
    payload: Result<Json<CommandInput>, JsonRejection>,
) -> Result<Response, InternalError> {
    let Json(input) = payload.map_err(|_| invalid())?;
    validate_pin(&input.pin)?;
    let mut tx = state.pool.begin().await?;
    let proof =
        process::lock_execution(&mut tx, &temporal, input.step_id, input.attempt, true).await?;
    process::require_request_authority(
        &mut tx,
        state.auth.authorization_context(),
        proof.request_id,
    )
    .await?;
    process::validate_command_inputs(&proof, &input.pin, &input.inputs)?;
    let inputs = normalize(&proof.action, &input.inputs)?;
    let fingerprint = inputs.to_string();
    let existing = sqlx::query("select *, input_fingerprint=sha256(convert_to($2,'UTF8')) as identical from access_process_command where step_id=$1")
        .bind(proof.step_id).bind(&fingerprint).fetch_optional(&mut *tx).await?;
    let command = if let Some(row) = existing {
        check_identity(&row, &proof)?;
        if !row.get::<bool, _>("identical") {
            return Err(conflict("access command inputs changed on retry"));
        }
        let receipt: MutationReceipt = serde_json::from_value(row.get("mutation_result"))
            .map_err(|_| conflict("access command receipt is invalid"))?;
        let targets = discover_targets(&mut tx, &proof.action, &inputs, Some(&receipt)).await?;
        let admitted = admit_targets(&mut tx, &state, &proof, &inputs, targets.clone()).await?;
        if discover_targets(&mut tx, &proof.action, &inputs, Some(&receipt)).await? != targets
            || admitted.len() != receipt.targets.len()
        {
            return Err(conflict("access command targets changed"));
        }
        current_targets(&mut tx, &receipt.targets).await?;
        let id: Uuid = row.get("id");
        sqlx::query("update access_process_command set authorized_attempt=greatest(authorized_attempt,$2) where id=$1")
            .bind(id).bind(proof.attempt).execute(&mut *tx).await?;
        id
    } else {
        let fresh = async {
            let targets = discover_targets(&mut tx, &proof.action, &inputs, None).await?;
            let admitted = admit_targets(&mut tx, &state, &proof, &inputs, targets).await?;
            accept_command(&mut tx, &proof, &inputs, &fingerprint, &admitted).await
        }
        .await;
        match fresh {
            Ok(id) => id,
            Err(InternalError::AccessAdmissionRefused) => {
                tx.rollback().await?;
                return Ok((
                    StatusCode::CONFLICT,
                    Json(json!({
                        "code":"access_admission_rejected",
                        "temporal_run_id":temporal,
                        "step_id":proof.step_id,
                        "attempt":proof.attempt,
                        "action":proof.action,
                    })),
                )
                    .into_response());
            }
            Err(error) => return Err(error),
        }
    };
    let result = project(&mut tx, command).await?;
    tx.commit().await?;
    Ok(Json(result).into_response())
}

fn check_identity(
    row: &sqlx::postgres::PgRow,
    proof: &ExecutionProof,
) -> Result<(), InternalError> {
    if row.get::<Uuid, _>("request_id") != proof.request_id
        || row.get::<Uuid, _>("run_id") != proof.run_id
        || row.get::<Uuid, _>("step_id") != proof.step_id
        || row.get::<Uuid, _>("actor_id") != proof.actor_id
        || row.get::<String, _>("action") != proof.action
    {
        return Err(conflict("access command does not belong to this execution"));
    }
    Ok(())
}

pub(super) async fn get(
    State(state): State<InternalState>,
    Path((temporal, command)): Path<(String, Uuid)>,
    Query(input): Query<ReadInput>,
) -> Result<Json<CommandResult>, InternalError> {
    let mut tx = state.pool.begin().await?;
    let proof =
        process::lock_execution(&mut tx, &temporal, input.step_id, input.attempt, false).await?;
    let row = sqlx::query("select * from access_process_command where id=$1")
        .bind(command)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| conflict("access command not found"))?;
    check_identity(&row, &proof)?;
    let result = project(&mut tx, command).await?;
    tx.commit().await?;
    Ok(Json(result))
}

async fn accept_command(
    tx: &mut Transaction<'_>,
    proof: &ExecutionProof,
    inputs: &Value,
    fingerprint: &str,
    admitted: &[AdmittedTarget],
) -> Result<Uuid, InternalError> {
    let command = Uuid::new_v4();
    let person = uuid(inputs, "person_id")?;
    let exists: bool = sqlx::query_scalar("select true from person where id=$1 for update")
        .bind(person)
        .fetch_optional(&mut **tx)
        .await?
        .unwrap_or(false);
    if !exists {
        return Err(InternalError::GrantNotFound);
    }
    let expected: Vec<_> = admitted.iter().map(|item| item.discovered.clone()).collect();
    if discover_targets(tx, &proof.action, inputs, None).await? != expected {
        return Err(conflict("access command targets changed"));
    }
    let grants = mutate(tx, proof, inputs, command, admitted).await?;
    let mut receipt = MutationReceipt { grants: Vec::new(), targets: Vec::new() };
    for grant in &grants {
        let (snapshot, target) = snapshot(tx, *grant, &proof.action).await?;
        receipt.grants.push(snapshot);
        receipt.targets.push(target);
    }
    current_targets(tx, &receipt.targets).await?;
    let value = serde_json::to_value(receipt).map_err(|_| invalid())?;
    sqlx::query("insert into access_process_command(id,request_id,run_id,step_id,actor_id,action,initiating_attempt,authorized_attempt,input_fingerprint,grant_ids,mutation_result) values($1,$2,$3,$4,$5,$6,$7,$7,sha256(convert_to($8,'UTF8')),$9,$10)")
        .bind(command).bind(proof.request_id).bind(proof.run_id).bind(proof.step_id).bind(proof.actor_id)
        .bind(&proof.action).bind(proof.attempt).bind(fingerprint).bind(&grants).bind(value).execute(&mut **tx).await?;
    record_dependencies(tx, command).await?;
    Ok(command)
}

async fn mutate(
    tx: &mut Transaction<'_>,
    proof: &ExecutionProof,
    inputs: &Value,
    command: Uuid,
    admitted: &[AdmittedTarget],
) -> Result<Vec<Uuid>, InternalError> {
    let person_id = uuid(inputs, "person_id")?;
    match proof.action.as_str() {
        "access.grant" | "access.adopt" => {
            let input = mutations::CreateGrant {
                person_id,
                account_id: uuid(inputs, "account_id")?,
                group_id: uuid(inputs, "group_id")?,
                expires_at: expiry(inputs, true)?,
                notice_policy: serde_json::from_value(inputs["notice_policy"].clone())
                    .map_err(|_| invalid())?,
                mode: if proof.action == "access.adopt" {
                    mutations::GrantMode::Adopt
                } else {
                    mutations::GrantMode::Grant
                },
            };
            let [target] = admitted else {
                return Err(conflict("access target missing"));
            };
            let result = mutations::create(tx, proof.actor_id, &input, command, &target.receipt)
                .await
                .map_err(mutation_error)?;
            Ok(vec![result.grant_id])
        }
        "access.renew" => {
            let input = mutations::RenewGrant {
                person_id,
                grant_id: uuid(inputs, "grant_id")?,
                expires_at: expiry(inputs, false)?.ok_or_else(invalid)?,
                // The built-in date-only action retains the policy under the grant lock.
                notice_policy: if inputs["notice_policy"] == "retain" {
                    None
                } else {
                    Some(
                        serde_json::from_value(inputs["notice_policy"].clone())
                            .map_err(|_| invalid())?,
                    )
                },
            };
            let result = mutations::renew(tx, proof.actor_id, &input, command)
                .await
                .map_err(mutation_error)?;
            Ok(vec![result.grant_id])
        }
        "access.revoke" => {
            let grant =
                if inputs["scope"] == "grant" { Some(uuid(inputs, "grant_id")?) } else { None };
            lock_revoke_pairs(tx, person_id, grant).await?;
            let ids = if let Some(grant) = grant {
                vec![
                    mutations::revoke(tx, proof.actor_id, person_id, grant)
                        .await
                        .map_err(mutation_error)?,
                ]
            } else {
                mutations::revoke_person(tx, proof.actor_id, person_id)
                    .await
                    .map_err(mutation_error)?
            };
            Ok(ids)
        }
        _ => Err(invalid()),
    }
}

async fn lock_revoke_pairs(
    tx: &mut Transaction<'_>,
    person: Uuid,
    grant: Option<Uuid>,
) -> Result<(), InternalError> {
    let pairs: Vec<(Uuid,Uuid)> = sqlx::query_as("select distinct account_id,group_id from access_grant where person_id=$1 and ($2::uuid is null or id=$2) and ($2::uuid is not null or revoked_at is null) order by account_id,group_id")
        .bind(person).bind(grant).fetch_all(&mut **tx).await?;
    for (account, group) in pairs {
        sqlx::query("select pg_advisory_xact_lock(hashtextextended($1::uuid::text || ':' || $2::uuid::text,0))")
            .bind(account).bind(group).execute(&mut **tx).await?;
        if !crate::sources::group_management_available(tx, group).await? {
            return Err(conflict("access target is not currently manageable"));
        }
    }
    Ok(())
}

async fn current_targets(
    tx: &mut Transaction<'_>,
    targets: &[Target],
) -> Result<(), InternalError> {
    for target in targets {
        let present: bool = sqlx::query_scalar("select exists(select 1 from account a join directory_group g on g.source_id=a.source_id where a.id=$1 and a.person_id=$2 and g.id=$3 and a.absent_since is null and g.absent_since is null)")
            .bind(target.account).bind(target.person).bind(target.group).fetch_one(&mut **tx).await?;
        if !present || !crate::sources::group_management_available(tx, target.group).await? {
            return Err(conflict("access target is not currently manageable"));
        }
    }
    Ok(())
}

async fn snapshot(
    tx: &mut Transaction<'_>,
    grant: Uuid,
    action: &str,
) -> Result<(GrantReceipt, Target), InternalError> {
    let row = sqlx::query("select g.*, exists(select 1 from access_grant other where other.account_id=g.account_id and other.group_id=g.group_id and other.id<>g.id and other.revoked_at is null) as other_live from access_grant g where g.id=$1")
        .bind(grant).fetch_one(&mut **tx).await?;
    let expires_at: Option<OffsetDateTime> = row.get("expires_at");
    let revoked_at: Option<OffsetDateTime> = row.get("revoked_at");
    let in_flight = row.get::<Option<Uuid>, _>("write_operation_id").is_some()
        && row.get::<Option<OffsetDateTime>, _>("write_finished_at").is_none();
    let mut receipt = GrantReceipt {
        id: grant,
        state: if revoked_at.is_some() {
            "revoked"
        } else if expires_at.is_some_and(|at| at <= OffsetDateTime::now_utc()) {
            "expired"
        } else {
            "active"
        }
        .to_owned(),
        apply_state: row.get("apply_state"),
        ownership: row.get("ownership"),
        expires_at,
        applied_at: row.get("applied_at"),
        revoked_at,
        membership_removed_at: row.get("membership_removed_at"),
        write_in_flight: in_flight,
        required_write: None,
        effect_state: "complete".to_owned(),
        reason_code: None,
    };
    match action {
        "access.grant" => {
            receipt.required_write = Some("apply".to_owned());
            "pending".clone_into(&mut receipt.effect_state);
        }
        "access.revoke" => {
            if in_flight {
                "uncertain".clone_into(&mut receipt.effect_state);
                receipt.reason_code = Some("write_unreconciled".to_owned());
            } else if !matches!(receipt.ownership.as_str(), "urm" | "adopted")
                || receipt.apply_state != "applied"
            {
                receipt.reason_code = Some("membership_unowned".to_owned());
            } else if receipt.membership_removed_at.is_none() {
                if row.get::<bool, _>("other_live") {
                    receipt.reason_code = Some("other_live_grant".to_owned());
                } else {
                    receipt.required_write = Some("remove".to_owned());
                    "pending".clone_into(&mut receipt.effect_state);
                }
            }
        }
        _ => {}
    }
    Ok((
        receipt,
        Target {
            grant,
            person: row.get("person_id"),
            account: row.get("account_id"),
            group: row.get("group_id"),
        },
    ))
}

async fn project(tx: &mut Transaction<'_>, command: Uuid) -> Result<CommandResult, InternalError> {
    let row = sqlx::query(
        "select action,grant_ids,mutation_result from access_process_command where id=$1",
    )
    .bind(command)
    .fetch_one(&mut **tx)
    .await?;
    let mut receipt: MutationReceipt = serde_json::from_value(row.get("mutation_result"))
        .map_err(|_| conflict("access command receipt is invalid"))?;
    let effects =
        sqlx::query("select grant_id,result from access_process_effect where command_id=$1 order by case kind when 'apply' then 0 else 1 end,grant_id")
            .bind(command)
            .fetch_all(&mut **tx)
            .await?;
    for effect in effects {
        let id: Uuid = effect.get("grant_id");
        let grant = receipt
            .grants
            .iter_mut()
            .find(|grant| grant.id == id)
            .ok_or_else(|| conflict("access effect has no accepted grant"))?;
        if let Some(value) = effect.get::<Option<Value>, _>("result") {
            let completed: GrantReceipt = serde_json::from_value(value)
                .map_err(|_| conflict("access effect receipt is invalid"))?;
            grant.apply_state = completed.apply_state;
            grant.ownership = completed.ownership;
            grant.applied_at = completed.applied_at;
            grant.membership_removed_at = completed.membership_removed_at;
            grant.write_in_flight = completed.write_in_flight;
            grant.required_write = completed.required_write;
            grant.effect_state = completed.effect_state;
            grant.reason_code = completed.reason_code;
        } else {
            grant.write_in_flight = true;
            grant.required_write = None;
            "uncertain".clone_into(&mut grant.effect_state);
            grant.reason_code = Some("write_unreconciled".to_owned());
        }
    }
    let command_state = aggregate(receipt.grants.iter().map(|grant| grant.effect_state.as_str()))?;
    Ok(CommandResult {
        command_id: command,
        action: row.get("action"),
        grant_ids: row.get("grant_ids"),
        command_state,
        grants: receipt.grants,
    })
}

fn aggregate<'a>(states: impl Iterator<Item = &'a str>) -> Result<String, InternalError> {
    let mut result = (0, "complete");
    for state in states {
        let rank = match state {
            "complete" => 0,
            "pending" => 1,
            "failed" => 2,
            "uncertain" => 3,
            _ => return Err(conflict("access receipt contains an invalid effect state")),
        };
        if rank > result.0 {
            result = (rank, state);
        }
    }
    Ok(result.1.to_owned())
}

/// Validate execution authority before downstream locks. The caller must lock
/// the snapshot and person before pair/grant locks. Removal remains independently
/// authorised by owned expiry; an apply without process origin has no actor.
pub(super) async fn authorize_apply(
    tx: &mut Transaction<'_>,
    state: &InternalState,
    grant: Uuid,
) -> Result<Option<ExecutionProof>, InternalError> {
    let row = sqlx::query("select c.*,r.temporal_run_id from access_grant g join access_process_command c on c.id=g.process_command_id join run r on r.id=c.run_id where g.id=$1")
        .bind(grant).fetch_optional(&mut **tx).await?;
    let Some(row) = row else { return Ok(None) };
    let proof = process::lock_execution(
        tx,
        &row.get::<String, _>("temporal_run_id"),
        row.get("step_id"),
        row.get("authorized_attempt"),
        true,
    )
    .await?;
    check_identity(&row, &proof)?;
    let authorized: i32 =
        sqlx::query_scalar("select authorized_attempt from access_process_command where id=$1")
            .bind(row.get::<Uuid, _>("id"))
            .fetch_one(&mut **tx)
            .await?;
    if authorized != proof.attempt {
        return Err(conflict("access command attempt changed before claim"));
    }
    let actor = process::require_request_authority(
        tx,
        state.auth.authorization_context(),
        proof.request_id,
    )
    .await?;
    let provider_receipt: Value =
        sqlx::query_scalar("select provider_receipt from access_grant where id=$1")
            .bind(grant)
            .fetch_one(&mut **tx)
            .await?;
    let permission = provider_receipt
        .pointer("/admission/permission")
        .and_then(Value::as_str)
        .ok_or_else(|| conflict("access provider permission unavailable"))?;
    if actor.principal_id != proof.actor_id
        || managed_access_authority(&actor, &proof.action, permission, true).is_none()
    {
        return Err(InternalError::Unprocessable(
            "access provider permission unavailable".to_owned(),
        ));
    }
    let receipt: MutationReceipt = serde_json::from_value(row.get("mutation_result"))
        .map_err(|_| conflict("access command receipt is invalid"))?;
    if proof.action != "access.grant"
        || !receipt
            .grants
            .iter()
            .any(|item| item.id == grant && item.required_write.as_deref() == Some("apply"))
    {
        return Ok(None);
    }
    current_targets(tx, &receipt.targets).await?;
    Ok(Some(proof))
}

/// The mutation snapshot retains its original uncertain state. A separate
/// immutable effect identifies the already acquired write it must await.
async fn record_dependencies(tx: &mut Transaction<'_>, command: Uuid) -> Result<(), InternalError> {
    sqlx::query("insert into access_process_effect(command_id,grant_id,write_grant_id,operation_id,kind,step_id,attempt) select c.id,g.id,g.id,g.write_operation_id,g.write_kind,c.step_id,c.authorized_attempt from access_process_command c join access_grant g on g.id=any(c.grant_ids) where c.id=$1 and c.action='access.revoke' and g.write_operation_id is not null and g.write_finished_at is null on conflict do nothing")
        .bind(command).execute(&mut **tx).await?;
    Ok(())
}

pub(super) async fn record_claim(
    tx: &mut Transaction<'_>,
    grant: Uuid,
    operation: Uuid,
    kind: &str,
) -> Result<(), InternalError> {
    if kind == "apply" {
        sqlx::query("insert into access_process_effect(command_id,grant_id,write_grant_id,operation_id,kind,step_id,attempt) select c.id,g.id,g.id,$2,'apply',c.step_id,c.authorized_attempt from access_grant g join access_process_command c on c.id=g.process_command_id where g.id=$1 on conflict do nothing")
            .bind(grant).bind(operation).execute(&mut **tx).await?;
    } else {
        // A removal is evidence only for the grant whose operation was acquired.
        sqlx::query("insert into access_process_effect(command_id,grant_id,write_grant_id,operation_id,kind,step_id,attempt) select c.id,g.id,g.id,$2,'remove',c.step_id,c.authorized_attempt from access_process_command c cross join lateral jsonb_array_elements(c.mutation_result->'grants') receipt join access_grant g on g.id=(receipt->>'id')::uuid and g.id=$1 where c.action='access.revoke' and (receipt->>'required_write'='remove' or exists(select 1 from access_process_effect dependency where dependency.command_id=c.id and dependency.grant_id=g.id and dependency.kind='apply' and dependency.result->>'required_write'='remove')) and g.revoked_at is not null on conflict do nothing")
            .bind(grant).bind(operation).execute(&mut **tx).await?;
    }
    Ok(())
}

/// Called in the same lifecycle-result transaction, after ownership/removal
/// reconciliation. Only the acquired operation can complete its immutable receipt.
pub(super) async fn finish_effect(
    tx: &mut Transaction<'_>,
    write_grant: Uuid,
    operation: Uuid,
    kind: &str,
) -> Result<(), InternalError> {
    // A negative acknowledgement retains the acquired write. It is not a
    // terminal effect, including for other revoked grants sharing the pair.
    let finished: bool = sqlx::query_scalar("select exists(select 1 from access_grant where id=$1 and write_operation_id=$2 and write_kind=$3 and write_finished_at is not null)")
        .bind(write_grant).bind(operation).bind(kind).fetch_one(&mut **tx).await?;
    if !finished {
        return Ok(());
    }
    let rows = sqlx::query("select e.command_id,e.grant_id,c.action from access_process_effect e join access_process_command c on c.id=e.command_id where e.operation_id=$1 and e.kind=$2 and e.write_grant_id=$3 and e.grant_id=$3 and e.result is null for update of e")
        .bind(operation).bind(kind).bind(write_grant).fetch_all(&mut **tx).await?;
    for row in rows {
        let grant: Uuid = row.get("grant_id");
        let action: String = row.get("action");
        let (mut receipt, _) = snapshot(tx, grant, &action).await?;
        if action != "access.revoke" || kind == "remove" {
            terminal_effect(&mut receipt, kind);
        }
        sqlx::query("update access_process_effect set result=$3,completed_at=clock_timestamp() where command_id=$1 and grant_id=$2 and kind=$4 and operation_id=$5 and result is null")
            .bind(row.get::<Uuid,_>("command_id")).bind(grant).bind(serde_json::to_value(receipt).map_err(|_| invalid())?).bind(kind).bind(operation).execute(&mut **tx).await?;
    }
    Ok(())
}

fn terminal_effect(receipt: &mut GrantReceipt, kind: &str) {
    receipt.required_write = None;
    let complete =
        (kind == "apply" && receipt.apply_state == "applied" && receipt.ownership == "urm")
            || (kind == "remove" && receipt.membership_removed_at.is_some());
    (if complete { "complete" } else { "failed" }).clone_into(&mut receipt.effect_state);
    receipt.reason_code = if complete {
        None
    } else {
        Some(
            (if kind == "apply" { "ownership_unproven" } else { "removal_unconfirmed" }).to_owned(),
        )
    };
}

#[cfg(test)]
mod tests {
    use super::{aggregate, normalize};
    use serde_json::json;

    #[sqlx::test]
    async fn overlapping_owned_grant_retains_membership(pool: sqlx::PgPool) {
        let source: uuid::Uuid = sqlx::query_scalar("insert into source(name,kind,config) values('historical-overlap','directory.ldap','{}') returning id").fetch_one(&pool).await.unwrap();
        let person: uuid::Uuid = sqlx::query_scalar("insert into person(primary_source_id,display_name) values($1,'Historical') returning id").bind(source).fetch_one(&pool).await.unwrap();
        let account: uuid::Uuid = sqlx::query_scalar("insert into account(source_id,person_id,external_id,locator_dn) values($1,$2,'historical','uid=historical,dc=test') returning id").bind(source).bind(person).fetch_one(&pool).await.unwrap();
        let group: uuid::Uuid = sqlx::query_scalar("insert into directory_group(source_id,external_id,locator_dn) values($1,'historical','cn=historical,dc=test') returning id").bind(source).fetch_one(&pool).await.unwrap();
        let revoked: uuid::Uuid = sqlx::query_scalar("insert into access_grant(person_id,account_id,group_id,provider_receipt,apply_state,ownership,revoked_at) values($1,$2,$3,'{}','applied','adopted',now()) returning id").bind(person).bind(account).bind(group).fetch_one(&pool).await.unwrap();
        sqlx::query("insert into access_grant(person_id,account_id,group_id,provider_receipt,apply_state,ownership) values($1,$2,$3,'{}','applied','adopted')").bind(person).bind(account).bind(group).execute(&pool).await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        let (receipt, _) = super::snapshot(&mut tx, revoked, "access.revoke").await.unwrap();
        assert_eq!(receipt.reason_code.as_deref(), Some("other_live_grant"));
        assert!(receipt.required_write.is_none());
        assert_eq!(receipt.effect_state, "complete");
        tx.rollback().await.unwrap();
    }

    #[test]
    fn wire_requires_explicit_nullable_expiry_and_exact_revoke_scope() {
        let id = "00000000-0000-0000-0000-000000000001";
        let mut input = json!({"person_id":id,"account_id":id,"group_id":id,"expires_at":null,"notice_policy":{"stages":[]}});
        assert!(normalize("access.grant", &input).is_ok());
        input.as_object_mut().unwrap().remove("expires_at");
        assert!(normalize("access.grant", &input).is_err());
        assert!(
            normalize("access.revoke", &json!({"person_id":id,"scope":"person","grant_id":id}))
                .is_err()
        );
        assert!(normalize("access.revoke", &json!({"person_id":id,"scope":"grant"})).is_err());
    }

    #[test]
    fn all_policy_actions_require_literal_policy_and_reject_removed_flat_inputs() {
        let id = "00000000-0000-0000-0000-000000000001";
        for action in ["access.grant", "access.adopt", "access.renew"] {
            let valid = if action == "access.renew" {
                json!({"person_id":id,"grant_id":id,
                    "expires_at":"2027-01-02T00:00:00Z","notice_policy":{"stages":[]}})
            } else {
                let mut value = json!({"person_id":id,"account_id":id,"group_id":id,
                    "expires_at":null,"notice_policy":{"stages":[]}});
                if action == "access.adopt" {
                    value["accept_management"] = json!(true);
                }
                value
            };
            assert!(normalize(action, &valid).is_ok());
            let mut omitted = valid.clone();
            omitted.as_object_mut().unwrap().remove("notice_policy");
            assert!(normalize(action, &omitted).is_err());
            for policy in [json!(null), json!("{{ form.policy }}")] {
                let mut input = valid.clone();
                input["notice_policy"] = policy;
                assert!(normalize(action, &input).is_err());
            }
            let mut flat = valid;
            flat["notify_person_before_days"] = json!(3);
            assert!(normalize(action, &flat).is_err());
        }
    }

    #[test]
    fn aggregate_uncertain_failed_pending_complete_and_rejects_unknown() {
        assert_eq!(
            aggregate(["complete", "pending", "failed", "uncertain"].into_iter()).unwrap(),
            "uncertain"
        );
        assert_eq!(aggregate(["complete", "pending", "failed"].into_iter()).unwrap(), "failed");
        assert_eq!(aggregate(["complete", "pending"].into_iter()).unwrap(), "pending");
        assert!(aggregate(["unknown"].into_iter()).is_err());
    }
}

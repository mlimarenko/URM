//! An execution-bound lookup over the canonical source snapshot. The resolver
//! neither creates an account nor implements person matching.

use axum::{
    Json,
    extract::{Path, State, rejection::JsonRejection},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Row as _, types::Uuid};

use super::{InternalError, InternalState, source_snapshot};
use crate::access::process;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ResolutionInputs {
    selector: AccountSelector,
}

/// The declared subject of a resolution. The tag is explicit; the historical
/// `{source_id, external_id}` body is rejected rather than reinterpreted.
#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", deny_unknown_fields, rename_all = "snake_case")]
enum AccountSelector {
    External { source_id: Uuid, external_id: String },
    Registry { account_id: Uuid, person_id: Uuid, source_id: Uuid },
}

impl AccountSelector {
    fn kind(&self) -> &'static str {
        match self {
            Self::External { .. } => "external",
            Self::Registry { .. } => "registry",
        }
    }

    fn source_id(&self) -> Uuid {
        match self {
            Self::External { source_id, .. } | Self::Registry { source_id, .. } => *source_id,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ResolutionRequest {
    step_id: Uuid,
    attempt: i32,
    pin: Value,
    inputs: ResolutionInputs,
}

#[derive(Serialize)]
pub(super) struct ResolutionResult {
    source_id: Uuid,
    account: Option<ResolvedAccount>,
}

#[derive(Serialize)]
struct ResolvedAccount {
    #[serde(rename = "source_id")]
    source: Uuid,
    #[serde(rename = "person_id")]
    person: Uuid,
    #[serde(rename = "account_id")]
    account: Uuid,
    external_id: String,
}

fn unavailable_directory() -> InternalError {
    InternalError::Unprocessable("configured directory source is unavailable".to_owned())
}

async fn lock_directory_snapshot(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    source_id: Uuid,
) -> Result<Uuid, InternalError> {
    // Wait before any inventory row lock; verify kind after the snapshot barrier.
    source_snapshot::lock(tx, source_id, source_snapshot::Access::Read).await?;
    sqlx::query_scalar::<_, Uuid>(
        "select id from source where id=$1 \
           and (kind='directory.ldap' or (kind='idp.keycloak' \
                and config->'sync_memberships'='true'::jsonb)) for share",
    )
    .bind(source_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(unavailable_directory)
}

pub(super) async fn resolve_account(
    State(state): State<InternalState>,
    Path(temporal): Path<String>,
    payload: Result<Json<ResolutionRequest>, JsonRejection>,
) -> Result<Json<ResolutionResult>, InternalError> {
    let Json(input) = payload.map_err(|_| {
        InternalError::InvalidInput("invalid access account resolution request".to_owned())
    })?;
    if let AccountSelector::External { external_id, .. } = &input.inputs.selector
        && !crate::directory_identity::canonical_directory_id(external_id)
    {
        return Err(InternalError::InvalidInput("external_id must be a canonical UUID".to_owned()));
    }
    let mut tx = state.pool.begin().await?;
    let proof =
        process::lock_execution(&mut tx, &temporal, input.step_id, input.attempt, true).await?;
    if proof.action != "access.resolve_account" {
        return Err(InternalError::Conflict("step is not an account resolution action".to_owned()));
    }
    if proof.node_inputs.get("source_name").is_some()
        || proof.pin.pointer("/inputs_schema/properties/source_name").is_some()
    {
        return Err(InternalError::Conflict(
            "source_name resolution pins are no longer executable".to_owned(),
        ));
    }
    let values = serde_json::to_value(&input.inputs)
        .map_err(|_| InternalError::InvalidInput("invalid resolution inputs".to_owned()))?;
    process::validate_command_inputs(&proof, &input.pin, &values)?;
    // A literal tag in the immutable node is a declaration the materialised
    // selector must match; the branch permission is decided by the selector
    // that actually executes, not by the declared one.
    let declared_kind = proof.node_inputs.get("selector").and_then(|selector| selector.get("kind"));
    if let Some(kind) = declared_kind {
        // An authored expression (`{{ }}` or `{% %}`) is not proof of a kind:
        // admission already required both permissions for it, and the executable
        // permission comes from the materialised selector below. Only a literal
        // is compared.
        if !crate::access::process::has_expression(kind)
            && kind.as_str() != Some(input.inputs.selector.kind())
        {
            return Err(InternalError::Conflict(
                "selector kind differs from the pinned node".to_owned(),
            ));
        }
    }
    let actor = process::require_request_authority(
        &mut tx,
        state.auth.authorization_context(),
        proof.request_id,
    )
    .await?;
    // The selector enum is closed: an unknown kind is rejected at the boundary,
    // so every executable branch names its own permission.
    match &input.inputs.selector {
        AccountSelector::External { .. } if !actor.holds("sources.manage") => {
            return Err(InternalError::Unprocessable(
                "external account resolution requires sources.manage".to_owned(),
            ));
        }
        AccountSelector::Registry { .. } if !actor.holds("people.read") => {
            return Err(InternalError::Unprocessable(
                "registry account resolution requires people.read".to_owned(),
            ));
        }
        _ => {}
    }
    let source_id = lock_directory_snapshot(&mut tx, input.inputs.selector.source_id()).await?;
    let fingerprint = serde_json::to_string(&input.inputs)
        .map_err(|_| InternalError::InvalidInput("invalid resolution inputs".to_owned()))?;
    record_resolution(&mut tx, &proof, source_id, &fingerprint).await?;
    let account = match &input.inputs.selector {
        AccountSelector::External { external_id, .. } => {
            resolve_external(&mut tx, source_id, external_id).await?
        }
        AccountSelector::Registry { account_id, person_id, .. } => {
            Some(resolve_registry(&mut tx, source_id, *account_id, *person_id).await?)
        }
    };
    tx.commit().await?;
    Ok(Json(ResolutionResult { source_id, account }))
}

/// The external branch keeps the recorded `(source_id, external_id)` lookup: an
/// account the directory has not synchronised yet is absent, not invented. Its
/// `external_id` is the canonical selector value that selected the row.
async fn resolve_external(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    source_id: Uuid,
    external_id: &str,
) -> Result<Option<ResolvedAccount>, InternalError> {
    let rows = sqlx::query(
        "select a.id, a.person_id, a.absent_since, p.retired_at \
         from account a left join person p on p.id=a.person_id \
         where a.source_id=$1 and a.external_id=$2 and a.directory_retired_at is null for share of a",
    )
    .bind(source_id)
    .bind(external_id)
    .fetch_all(&mut **tx)
    .await?;
    let account = match rows.as_slice() {
        [] => None,
        [row] => {
            if row.get::<Option<time::OffsetDateTime>, _>("retired_at").is_some() {
                return Err(InternalError::Conflict("resolved person is retired".to_owned()));
            }
            let person_id = row.get::<Option<Uuid>, _>("person_id");
            if row.get::<Option<time::OffsetDateTime>, _>("absent_since").is_some() {
                None
            } else {
                person_id.map(|person| ResolvedAccount {
                    source: source_id,
                    person,
                    account: row.get("id"),
                    external_id: external_id.to_owned(),
                })
            }
        }
        _ => return Err(InternalError::Conflict("account identity is ambiguous".to_owned())),
    };
    Ok(account)
}

/// The registry branch reads one already-resolved inventory row and never
/// synchronises. Anything but exactly the selected usable identity is a
/// refusal, so this branch never answers with `account: null`.
async fn resolve_registry(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    source_id: Uuid,
    account_id: Uuid,
    person_id: Uuid,
) -> Result<ResolvedAccount, InternalError> {
    let rows = sqlx::query(
        "select a.id, a.person_id, a.external_id \
         from account a join person p on p.id=a.person_id \
         where a.id=$1 and a.person_id=$2 and a.source_id=$3 \
           and a.directory_retired_at is null and a.absent_since is null \
           and p.id=$2 and p.retired_at is null \
         for share of a",
    )
    .bind(account_id)
    .bind(person_id)
    .bind(source_id)
    .fetch_all(&mut **tx)
    .await?;
    let row = match rows.as_slice() {
        [row] => row,
        [] => {
            return Err(InternalError::Unprocessable(
                "registry selector does not identify a usable account".to_owned(),
            ));
        }
        _ => return Err(InternalError::Conflict("account identity is ambiguous".to_owned())),
    };
    let Some(external_id) = row
        .get::<Option<String>, _>("external_id")
        .filter(|value| crate::directory_identity::canonical_directory_id(value))
    else {
        return Err(InternalError::Conflict(
            "resolved account identity is not canonical".to_owned(),
        ));
    };
    Ok(ResolvedAccount { source: source_id, person: person_id, account: account_id, external_id })
}

/// Record this step's resolution inputs, then confirm the recorded row still
/// describes this exact execution: a repeated step must not resolve different
/// inputs under the same recorded identity.
async fn record_resolution(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    proof: &process::ExecutionProof,
    source_id: Uuid,
    fingerprint: &str,
) -> Result<(), InternalError> {
    sqlx::query(
        "insert into access_account_resolution \
         (step_id,request_id,run_id,actor_id,source_id,input_fingerprint) \
         values ($1,$2,$3,$4,$5,sha256(convert_to($6,'UTF8'))) on conflict (step_id) do nothing",
    )
    .bind(proof.step_id)
    .bind(proof.request_id)
    .bind(proof.run_id)
    .bind(proof.actor_id)
    .bind(source_id)
    .bind(fingerprint)
    .execute(&mut **tx)
    .await?;
    let same: bool = sqlx::query_scalar(
        "select source_id=$2 and request_id=$3 and run_id=$4 and actor_id=$5 \
         and input_fingerprint=sha256(convert_to($6,'UTF8')) \
         from access_account_resolution where step_id=$1 for update",
    )
    .bind(proof.step_id)
    .bind(source_id)
    .bind(proof.request_id)
    .bind(proof.run_id)
    .bind(proof.actor_id)
    .bind(fingerprint)
    .fetch_one(&mut **tx)
    .await?;
    if !same {
        return Err(InternalError::Conflict(
            "resolution inputs or source identity differ from the recorded step".to_owned(),
        ));
    }
    Ok(())
}

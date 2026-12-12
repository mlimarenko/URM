//! Admission adapter for persisted directory-owned person requests.

use std::collections::BTreeMap;

use axum::{
    Json,
    extract::{Path, State},
};
use serde::{Deserialize, Serialize};
use sqlx::{Row as _, types::Uuid};

use super::InternalState;
use crate::{
    resource_contract::{
        ResourceCollectionRef, ResourceErrorCode, ResourceGuarantee, ResourceIntentValue,
        ResourceOperationIntent, ResourceTarget,
    },
    resource_operations::{
        OperationStatus, OperationTicket, ResourceOperationError,
        internal::CompletionStatus,
        person_create::{
            PersonCreateOperationReceipt, admit_person_create, lock_person_create_origin,
            person_create_receipt,
        },
    },
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AdmissionInput {}

#[derive(Serialize)]
pub(super) struct PendingPersonCreate {
    request_id: Uuid,
}

pub(super) async fn pending(
    State(state): State<InternalState>,
) -> Result<Json<Vec<PendingPersonCreate>>, ResourceOperationError> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "select id from person_create_request where state='pending' order by created_at,id",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|_| ResourceErrorCode::Unavailable)?;
    Ok(Json(ids.into_iter().map(|request_id| PendingPersonCreate { request_id }).collect()))
}

#[derive(Serialize)]
pub(super) struct Settlement {
    request_id: Uuid,
    state: String,
}

pub(super) async fn settle(
    State(state): State<InternalState>,
    Path(request_id): Path<Uuid>,
    Json(_input): Json<AdmissionInput>,
) -> Result<Json<Settlement>, ResourceOperationError> {
    let mut tx = state.pool.begin().await.map_err(|_| ResourceErrorCode::Unavailable)?;
    let row = sqlx::query("select state,source_id,person_id,login,given_name,surname,mail from person_create_request where id=$1 for update")
        .bind(request_id).fetch_optional(&mut *tx).await.map_err(|_| ResourceErrorCode::Unavailable)?
        .ok_or(ResourceErrorCode::NotFound)?;
    let current: String = row.get("state");
    if current != "pending" {
        tx.commit().await.map_err(|_| ResourceErrorCode::Unavailable)?;
        return Ok(Json(Settlement { request_id, state: current }));
    }
    let receipt = match person_create_receipt(&mut tx, request_id).await {
        Ok(receipt) => receipt,
        Err(error) if matches!(error.code, ResourceErrorCode::NotFound) => {
            tx.commit().await.map_err(|_| ResourceErrorCode::Unavailable)?;
            return Ok(Json(Settlement { request_id, state: current }));
        }
        Err(error) => return Err(error),
    };
    let outcome = settle_receipt(&mut tx, request_id, &row, receipt).await?;
    tx.commit().await.map_err(|_| ResourceErrorCode::Unavailable)?;
    Ok(Json(Settlement { request_id, state: outcome.to_owned() }))
}

async fn settle_receipt(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    request_id: Uuid,
    row: &sqlx::postgres::PgRow,
    receipt: PersonCreateOperationReceipt,
) -> Result<&'static str, ResourceOperationError> {
    let (outcome, audit) = match receipt.completion {
        Some(completion) if matches!(completion.status, CompletionStatus::Succeeded) => {
            let reference = completion.r#ref.ok_or(ResourceErrorCode::Conflict)?;
            settle_created(tx, request_id, row, &reference).await?;
            ("created", "person.create")
        }
        completion
            if completion
                .as_ref()
                .map_or(receipt.ticket.status == OperationStatus::Failed, |completion| {
                    matches!(completion.status, CompletionStatus::Failed)
                }) =>
        {
            settle_failed(tx, request_id, receipt.ticket.error.as_ref().map(|error| &error.code))
                .await?;
            ("failed", "person.create.failed")
        }
        _ => return Ok("pending"),
    };
    crate::secrets::release_person_create_secret(tx, request_id)
        .await
        .map_err(|_| ResourceErrorCode::Unavailable)?;
    super::insert_system_audit_event(tx, audit, &request_id.to_string())
        .await
        .map_err(|_| ResourceErrorCode::Unavailable)?;
    Ok(outcome)
}

async fn settle_failed(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    request_id: Uuid,
    failure: Option<&ResourceErrorCode>,
) -> Result<(), ResourceOperationError> {
    let code = failure
        .and_then(|code| serde_json::to_value(code).ok())
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "failed".to_owned());
    sqlx::query("update person_create_request set state='failed',error=$2,password_ciphertext=null,password_nonce=null,password_key_version=null,updated_at=now() where id=$1")
        .bind(request_id).bind(&code).execute(&mut **tx).await.map_err(|_| ResourceErrorCode::Unavailable)?;
    sqlx::query("update person_request set state='failed',error=$2,updated_at=now() where source_request_id=$1")
        .bind(request_id).bind(&code).execute(&mut **tx).await.map_err(|_| ResourceErrorCode::Unavailable)?;
    Ok(())
}

/// A succeeded provider completion must name the row's exact canonical account.
/// The person is created only when the request has none, and the idempotent
/// account insert is accepted only for that same person.
async fn settle_created(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    request_id: Uuid,
    row: &sqlx::postgres::PgRow,
    reference: &crate::resource_contract::ResourceRef,
) -> Result<(), ResourceOperationError> {
    let source: Uuid = row.get("source_id");
    if reference.source_id != source
        || reference.resource_type != "user"
        || !crate::directory_identity::canonical_directory_id(&reference.external_id)
    {
        return Err(ResourceErrorCode::IdentityMismatch.into());
    }
    let existing: Option<Uuid> = row.get("person_id");
    let person = if let Some(person) = existing {
        person
    } else {
        let display =
            format!("{} {}", row.get::<String, _>("given_name"), row.get::<String, _>("surname"));
        sqlx::query_scalar(
            "insert into person(primary_source_id,display_name) values($1,$2) returning id",
        )
        .bind(source)
        .bind(display)
        .fetch_one(&mut **tx)
        .await
        .map_err(|_| ResourceErrorCode::Unavailable)?
    };
    let attrs = serde_json::json!({"login":row.get::<String,_>("login"),"mail":row.get::<String,_>("mail")});
    let owner: Option<Uuid> = sqlx::query_scalar(
        "insert into account(source_id,external_id,person_id,attributes) values($1,$2,$3,$4) on conflict(source_id,external_id) do nothing returning person_id",
    ).bind(source).bind(&reference.external_id).bind(person).bind(attrs)
        .fetch_optional(&mut **tx).await.map_err(|_| ResourceErrorCode::Unavailable)?;
    if owner != Some(person) {
        return Err(ResourceErrorCode::Conflict.into());
    }
    sqlx::query("update person_create_request set state='created',person_id=$2,error=null,password_ciphertext=null,password_nonce=null,password_key_version=null,updated_at=now() where id=$1")
        .bind(request_id).bind(person).execute(&mut **tx).await.map_err(|_| ResourceErrorCode::Unavailable)?;
    sqlx::query("update person_request set state='created',error=null,updated_at=now() where source_request_id=$1")
        .bind(request_id).execute(&mut **tx).await.map_err(|_| ResourceErrorCode::Unavailable)?;
    Ok(())
}

/// The request identity is the only input; origin and values are server-owned.
pub(super) async fn admit(
    State(state): State<InternalState>,
    Path(request_id): Path<Uuid>,
    Json(_input): Json<AdmissionInput>,
) -> Result<Json<OperationTicket>, ResourceOperationError> {
    let mut tx = state.pool.begin().await.map_err(|_| ResourceErrorCode::Unavailable)?;
    let origin = lock_person_create_origin(&mut tx, request_id).await?;
    let source = sqlx::query("select kind from source where id=$1")
        .bind(origin.source_id())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| ResourceErrorCode::Unavailable)?
        .ok_or(ResourceErrorCode::NotFound)?;
    if source.get::<String, _>("kind") != "directory.ldap" {
        return Err(ResourceErrorCode::Unsupported.into());
    }
    let values = BTreeMap::from([
        ("login_names".to_owned(), ResourceIntentValue::StringList(vec![origin.login.clone()])),
        (
            "given_names".to_owned(),
            ResourceIntentValue::StringList(vec![origin.given_name.clone()]),
        ),
        ("surnames".to_owned(), ResourceIntentValue::StringList(vec![origin.surname.clone()])),
        ("mail_addresses".to_owned(), ResourceIntentValue::StringList(vec![origin.mail.clone()])),
    ]);
    let mut secret_refs = BTreeMap::new();
    if let Some(reference) = origin.secret_ref() {
        secret_refs.insert("password".to_owned(), reference);
    }
    let intent = ResourceOperationIntent {
        target: ResourceTarget::Collection {
            r#ref: ResourceCollectionRef {
                source_id: origin.source_id(),
                resource_type: "user".to_owned(),
            },
        },
        operation: "create".to_owned(),
        required_guarantee: ResourceGuarantee::Create,
        values,
        secret_refs,
        version: None,
        destination: None,
    };
    let ticket = admit_person_create(&mut tx, &state.auth, origin, &intent).await?;
    tx.commit().await.map_err(|_| ResourceErrorCode::Unavailable)?;
    Ok(Json(ticket))
}

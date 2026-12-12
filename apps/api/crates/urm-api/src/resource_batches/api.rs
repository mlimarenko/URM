use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde_json::json;
use sqlx::{Postgres, Row as _, Transaction};
use uuid::Uuid;

use super::{
    model::{
        BatchRoundAction, BatchSelection, BatchTicket, CreateBatchInput, RetryBatchInput,
        RetryBatchItem,
    },
    runtime,
    store::{self, db},
};
use crate::{
    AppState, auth, execution_manifest,
    rbac::{Guard, SourcesManage},
    resource_contract::{ResourceCollectionRef, ResourceRef, ResourceTarget},
    resource_operations::{
        self, OperationCaller, OperationStatus, ResourceObservation, ResourcePlanningCommand,
        SecretReferenceOrigin,
    },
};

type Tx<'a> = Transaction<'a, Postgres>;

/// Source-side identity every attempt of one batch transaction is planned under.
struct SourceContext<'a> {
    auth: &'a auth::AuthState,
    guard: &'a Guard<SourcesManage>,
    name: &'a str,
    source: Uuid,
}

/// One attempt of one item: its batch, the item, the attempt ordinal and the
/// selection the attempt has to resolve.
struct AttemptPlan<'a> {
    batch: Uuid,
    item: Uuid,
    attempt_ordinal: i32,
    selection: &'a BatchSelection,
}

async fn scope(tx: &mut Tx<'_>, name: &str) -> Result<Uuid, StatusCode> {
    execution_manifest::lock_publication(tx)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let source = store::source(tx, name).await?;
    // Admission and owner services take these locks before any batch/operation.
    sqlx::query("select 1 from plugin_manifest m join source s on s.kind=m.name where s.id=$1 and m.kind='provider' for share of m")
        .bind(source).fetch_all(&mut **tx).await.map_err(db)?;
    Ok(source)
}

fn target_parts(target: &ResourceTarget) -> (&str, Uuid, &str, Option<&str>) {
    match target {
        ResourceTarget::Object { r#ref } => {
            ("object", r#ref.source_id, &r#ref.resource_type, Some(&r#ref.external_id))
        }
        ResourceTarget::Collection { r#ref } => {
            ("collection", r#ref.source_id, &r#ref.resource_type, None)
        }
    }
}

async fn create_attempt(
    tx: &mut Tx<'_>,
    context: &SourceContext<'_>,
    plan: &AttemptPlan<'_>,
) -> Result<Uuid, StatusCode> {
    let attempt = Uuid::new_v4();
    sqlx::query("savepoint batch_plan").execute(&mut **tx).await.map_err(db)?;
    let planned = resolve_selection(tx, context, plan).await;
    let attached = match planned {
        Ok(operation) => sqlx::query("insert into resource_batch_attempt(id,batch_id,item_id,ordinal,operation_id) values($1,$2,$3,$4,$5)")
            .bind(attempt).bind(plan.batch).bind(plan.item).bind(plan.attempt_ordinal).bind(operation)
            .execute(&mut **tx).await.map(|_| ()).map_err(|error| {
                if error.as_database_error().is_some_and(|error| {
                    error.code().is_some_and(|code| code == "23505" || code == "P0001")
                }) { StatusCode::CONFLICT } else { db(error) }
            }),
        Err(status) => Err(status),
    };
    if let Err(status) = attached {
        let Some(code) = store::safe_failure(status) else { return Err(status) };
        sqlx::query("rollback to savepoint batch_plan").execute(&mut **tx).await.map_err(db)?;
        sqlx::query("insert into resource_batch_attempt(id,batch_id,item_id,ordinal,planning_failure) values($1,$2,$3,$4,$5)")
            .bind(attempt).bind(plan.batch).bind(plan.item).bind(plan.attempt_ordinal).bind(code)
            .execute(&mut **tx).await.map_err(db)?;
    }
    sqlx::query("release savepoint batch_plan").execute(&mut **tx).await.map_err(db)?;
    Ok(attempt)
}

async fn resolve_selection(
    tx: &mut Tx<'_>,
    context: &SourceContext<'_>,
    plan: &AttemptPlan<'_>,
) -> Result<Uuid, StatusCode> {
    let operation_id = match plan.selection {
        BatchSelection::Ticket { operation_id, .. } => *operation_id,
        BatchSelection::Request { request, observation_id } => {
            let id = Uuid::new_v4();
            let caller = OperationCaller::from_http(
                context.guard,
                context.name.to_owned(),
                Some(format!("batch:{}:{}", plan.item, plan.attempt_ordinal)),
            );
            let command = ResourcePlanningCommand {
                operation_id: Some(id),
                source_name: context.name.to_owned(),
                request: request.clone(),
                observation: ResourceObservation::ExistingTicket(*observation_id),
                secret_origin: SecretReferenceOrigin::Caller { run_form_request_id: None },
            };
            resource_operations::plan_operation(tx, context.auth, &caller, &command)
                .await
                .map_err(|error| store::operation_error(&error.code))?;
            id
        }
    };
    let ticket = resource_operations::owned_ticket(
        tx,
        context.guard.principal_id,
        context.name,
        operation_id,
    )
    .await
    .map_err(|error| store::operation_error(&error.code))?;
    let (target, operation) = plan.selection.identity();
    if ticket.source_id != context.source
        || !matches!(ticket.status, OperationStatus::Planned)
        || target_parts(&ticket.target) != target_parts(target)
        || ticket.operation != operation
    {
        return Err(StatusCode::CONFLICT);
    }
    Ok(ticket.id)
}

async fn new_round(
    tx: &mut Tx<'_>,
    batch: Uuid,
    attempts: &[(Uuid, Uuid)],
) -> Result<Uuid, StatusCode> {
    let round = Uuid::new_v4();
    sqlx::query("insert into resource_batch_round(id,batch_id,ordinal) select $1,$2,coalesce(max(ordinal)+1,0) from resource_batch_round where batch_id=$2")
        .bind(round).bind(batch).execute(&mut **tx).await.map_err(db)?;
    for (item, attempt) in attempts {
        sqlx::query("insert into resource_batch_round_member(batch_id,round_id,item_id,attempt_id) values($1,$2,$3,$4)")
            .bind(batch).bind(round).bind(item).bind(attempt).execute(&mut **tx).await.map_err(db)?;
    }
    Ok(round)
}

#[utoipa::path(post, path="/api/sources/{name}/resources/batches", tag="sources", security(("session"=[])), params(("name"=String, Path)), request_body=CreateBatchInput, responses((status=201,body=BatchTicket),(status=400),(status=403),(status=409),(status=500)))]
pub(crate) async fn create(
    State(state): State<AppState>,
    guard: Guard<SourcesManage>,
    Path(name): Path<String>,
    Json(input): Json<CreateBatchInput>,
) -> Result<(StatusCode, Json<BatchTicket>), StatusCode> {
    let mut tx = state.pool.begin().await.map_err(db)?;
    let source = scope(&mut tx, &name).await?;
    input.validate(source)?;
    let fingerprint = store::fingerprint(&mut tx, &json!(input)).await?;
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("resource-batch:{}:{}", guard.principal_id, input.idempotency_key))
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    if let Some(ticket) =
        replay_create(&mut tx, guard.principal_id, source, &input, &fingerprint).await?
    {
        tx.commit().await.map_err(db)?;
        return Ok((StatusCode::CREATED, Json(ticket)));
    }
    let batch = Uuid::new_v4();
    sqlx::query("insert into resource_batch(id,principal_id,source_id,idempotency_key,input_fingerprint,concurrency) values($1,$2,$3,$4,$5,$6)")
        .bind(batch).bind(guard.principal_id).bind(source).bind(&input.idempotency_key).bind(fingerprint).bind(input.concurrency)
        .execute(&mut *tx).await.map_err(db)?;
    let context = SourceContext { auth: &state.auth, guard: &guard, name: &name, source };
    let attempts = insert_items(&mut tx, &context, batch, &input.items).await?;
    new_round(&mut tx, batch, &attempts).await?;
    let ticket = store::snapshot(&mut tx, guard.principal_id, source, batch).await?;
    tx.commit().await.map_err(db)?;
    Ok((StatusCode::CREATED, Json(ticket)))
}

/// One item row and its first attempt per selection, in caller order.
async fn insert_items(
    tx: &mut Tx<'_>,
    context: &SourceContext<'_>,
    batch: Uuid,
    items: &[BatchSelection],
) -> Result<Vec<(Uuid, Uuid)>, StatusCode> {
    let mut attempts = Vec::with_capacity(items.len());
    for (ordinal, selection) in items.iter().enumerate() {
        let ordinal = i32::try_from(ordinal).map_err(|_| StatusCode::BAD_REQUEST)?;
        let item = Uuid::new_v4();
        let (target, operation) = selection.identity();
        let (kind, _, resource_type, external_id) = target_parts(target);
        let selection_fingerprint = store::fingerprint(tx, &json!(selection)).await?;
        sqlx::query("insert into resource_batch_item(id,batch_id,ordinal,selection_fingerprint,target_kind,resource_type,external_id,operation) values($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(item).bind(batch).bind(ordinal).bind(selection_fingerprint).bind(kind).bind(resource_type).bind(external_id).bind(operation)
            .execute(&mut **tx).await.map_err(db)?;
        // The first attempt of every item is attempt zero of that item, not the
        // item's own ordinal.
        let plan = AttemptPlan { batch, item, attempt_ordinal: 0, selection };
        attempts.push((item, create_attempt(tx, context, &plan).await?));
    }
    Ok(attempts)
}

/// The ticket of an older batch with this principal's idempotency key, if any.
async fn replay_create(
    tx: &mut Tx<'_>,
    principal: Uuid,
    source: Uuid,
    input: &CreateBatchInput,
    fingerprint: &[u8],
) -> Result<Option<BatchTicket>, StatusCode> {
    let previous = sqlx::query("select id,source_id,input_fingerprint from resource_batch where principal_id=$1 and idempotency_key=$2 for update")
        .bind(principal).bind(&input.idempotency_key).fetch_optional(&mut **tx).await.map_err(db)?;
    let Some(previous) = previous else { return Ok(None) };
    let id: Uuid = previous.get("id");
    if previous.get::<Uuid, _>("source_id") != source
        || previous.get::<Vec<u8>, _>("input_fingerprint").as_slice() != fingerprint
    {
        return Err(StatusCode::CONFLICT);
    }
    Ok(Some(store::snapshot(tx, principal, source, id).await?))
}

#[utoipa::path(get, path="/api/sources/{name}/resources/batches/{id}", operation_id="get_resource_batch", tag="sources", security(("session"=[])), params(("name"=String, Path),("id"=Uuid,Path)), responses((status=200,body=BatchTicket),(status=403),(status=404)))]
pub(crate) async fn fetch(
    State(state): State<AppState>,
    guard: Guard<SourcesManage>,
    Path((name, id)): Path<(String, Uuid)>,
) -> Result<Json<BatchTicket>, StatusCode> {
    let mut tx = state.pool.begin().await.map_err(db)?;
    let source = scope(&mut tx, &name).await?;
    let ticket = store::snapshot(&mut tx, guard.principal_id, source, id).await?;
    tx.commit().await.map_err(db)?;
    Ok(Json(ticket))
}

/// The round row a confirm or stop acts on, read under the batch lock.
struct RoundSnapshot {
    batch: Uuid,
    batch_revision: i64,
    status: String,
    confirmed_at: Option<time::OffsetDateTime>,
}

/// A round action names the state it writes, so the shared transition reads it
/// once instead of re-deriving it from a boolean flag.
#[derive(Clone, Copy)]
enum RoundTransition {
    Confirm,
    Stop,
}

impl RoundSnapshot {
    fn settled(&self, transition: RoundTransition) -> bool {
        match transition {
            RoundTransition::Confirm => self.confirmed_at.is_some(),
            RoundTransition::Stop => self.status == "stopped",
        }
    }

    fn accepts(&self, transition: RoundTransition) -> bool {
        match transition {
            RoundTransition::Confirm => self.status == "planned",
            RoundTransition::Stop => matches!(self.status.as_str(), "planned" | "confirmed"),
        }
    }
}

async fn transition_round(
    tx: &mut Tx<'_>,
    auth: &auth::AuthState,
    snapshot: &RoundSnapshot,
    input: &BatchRoundAction,
    transition: RoundTransition,
) -> Result<(), StatusCode> {
    if snapshot.settled(transition) {
        return Ok(());
    }
    if snapshot.batch_revision != input.revision || !snapshot.accepts(transition) {
        return Err(StatusCode::CONFLICT);
    }
    let update = match transition {
        RoundTransition::Confirm => {
            "update resource_batch_round set state='confirmed',confirmed_at=clock_timestamp() where id=$1"
        }
        RoundTransition::Stop => {
            "update resource_batch_round set state='stopped',stopped_at=clock_timestamp() where id=$1"
        }
    };
    sqlx::query(update).bind(input.round_id).execute(&mut **tx).await.map_err(db)?;
    store::bump(tx, snapshot.batch).await?;
    if matches!(transition, RoundTransition::Confirm) {
        runtime::admit_locked(tx, auth, snapshot.batch).await?;
    }
    Ok(())
}

async fn round_action(
    state: &AppState,
    principal: Uuid,
    name: &str,
    id: Uuid,
    input: BatchRoundAction,
    transition: RoundTransition,
) -> Result<BatchTicket, StatusCode> {
    if input.revision < 1 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut tx = state.pool.begin().await.map_err(db)?;
    let source = scope(&mut tx, name).await?;
    let revision = store::lock_owned(&mut tx, principal, source, id).await?;
    let round = sqlx::query(
        "select state,confirmed_at from resource_batch_round where id=$1 and batch_id=$2",
    )
    .bind(input.round_id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?
    .ok_or(StatusCode::NOT_FOUND)?;
    let snapshot = RoundSnapshot {
        batch: id,
        batch_revision: revision,
        status: round.get("state"),
        confirmed_at: round.get("confirmed_at"),
    };
    transition_round(&mut tx, &state.auth, &snapshot, &input, transition).await?;
    let ticket = store::snapshot(&mut tx, principal, source, id).await?;
    tx.commit().await.map_err(db)?;
    Ok(ticket)
}

#[utoipa::path(post, path="/api/sources/{name}/resources/batches/{id}/confirm", tag="sources", security(("session"=[])), params(("name"=String, Path),("id"=Uuid,Path)), request_body=BatchRoundAction, responses((status=202,body=BatchTicket),(status=403),(status=404),(status=409)))]
pub(crate) async fn confirm(
    State(state): State<AppState>,
    guard: Guard<SourcesManage>,
    Path((name, id)): Path<(String, Uuid)>,
    Json(input): Json<BatchRoundAction>,
) -> Result<(StatusCode, Json<BatchTicket>), StatusCode> {
    Ok((
        StatusCode::ACCEPTED,
        Json(
            round_action(&state, guard.principal_id, &name, id, input, RoundTransition::Confirm)
                .await?,
        ),
    ))
}

#[utoipa::path(post, path="/api/sources/{name}/resources/batches/{id}/stop", tag="sources", security(("session"=[])), params(("name"=String, Path),("id"=Uuid,Path)), request_body=BatchRoundAction, responses((status=200,body=BatchTicket),(status=403),(status=404),(status=409)))]
pub(crate) async fn stop(
    State(state): State<AppState>,
    guard: Guard<SourcesManage>,
    Path((name, id)): Path<(String, Uuid)>,
    Json(input): Json<BatchRoundAction>,
) -> Result<Json<BatchTicket>, StatusCode> {
    Ok(Json(
        round_action(&state, guard.principal_id, &name, id, input, RoundTransition::Stop).await?,
    ))
}

async fn retry_attempt(
    tx: &mut Tx<'_>,
    context: &SourceContext<'_>,
    batch: Uuid,
    input: &RetryBatchItem,
) -> Result<Uuid, StatusCode> {
    let item = sqlx::query("select target_kind,resource_type,external_id,operation,selection_fingerprint from resource_batch_item where id=$1 and batch_id=$2")
        .bind(input.item_id).bind(batch).fetch_optional(&mut **tx).await.map_err(db)?.ok_or(StatusCode::NOT_FOUND)?;
    let target = match item.get::<String, _>("target_kind").as_str() {
        "object" => ResourceTarget::Object {
            r#ref: ResourceRef {
                source_id: context.source,
                resource_type: item.get("resource_type"),
                external_id: item.get("external_id"),
            },
        },
        "collection" => ResourceTarget::Collection {
            r#ref: ResourceCollectionRef {
                source_id: context.source,
                resource_type: item.get("resource_type"),
            },
        },
        _ => return Err(StatusCode::INTERNAL_SERVER_ERROR),
    };
    let operation: String = item.get("operation");
    let latest = sqlx::query("select id,ordinal,operation_id from resource_batch_attempt where batch_id=$1 and item_id=$2 order by ordinal desc limit 1")
        .bind(batch).bind(input.item_id).fetch_one(&mut **tx).await.map_err(db)?;
    let attempt: Uuid = latest.get("id");
    let ordinal = latest.get::<i32, _>("ordinal").checked_add(1).ok_or(StatusCode::CONFLICT)?;
    let previous: Option<Uuid> = latest.get("operation_id");
    let selection = if let Some(previous) = previous {
        let ticket = resource_operations::owned_ticket(
            tx,
            context.guard.principal_id,
            context.name,
            previous,
        )
        .await
        .map_err(|error| store::operation_error(&error.code))?;
        match ticket.status {
            OperationStatus::Planned if input.planning.is_none() => {
                let admitted:bool = sqlx::query_scalar("select exists(select 1 from resource_batch_round_member where attempt_id=$1 and admission='admitted')")
                    .bind(attempt).fetch_one(&mut **tx).await.map_err(db)?;
                if admitted {
                    return Err(StatusCode::CONFLICT);
                }
                if input.replacement_operation_id.is_none() {
                    return Ok(attempt);
                }
            }
            OperationStatus::Failed if input.planning.is_none() => {}
            _ => return Err(StatusCode::CONFLICT),
        }
        let replacement = input.replacement_operation_id.ok_or(StatusCode::BAD_REQUEST)?;
        resource_operations::validate_retry_replacement(
            tx,
            context.auth,
            context.guard.principal_id,
            context.name,
            previous,
            replacement,
        )
        .await
        .map_err(|error| store::operation_error(&error.code))?;
        BatchSelection::Ticket { operation_id: replacement, target, operation }
    } else {
        let selection = if let Some(planning) = &input.planning {
            BatchSelection::Request {
                request: planning.request.clone(),
                observation_id: planning.observation_id,
            }
        } else {
            BatchSelection::Ticket {
                operation_id: input.replacement_operation_id.ok_or(StatusCode::BAD_REQUEST)?,
                target,
                operation,
            }
        };
        if store::fingerprint(tx, &json!(selection)).await?
            != item.get::<Vec<u8>, _>("selection_fingerprint")
        {
            return Err(StatusCode::CONFLICT);
        }
        selection
    };
    let plan =
        AttemptPlan { batch, item: input.item_id, attempt_ordinal: ordinal, selection: &selection };
    create_attempt(tx, context, &plan).await
}

/// A batch mutation already acknowledged for this idempotency key, if any.
async fn replay_retry(
    tx: &mut Tx<'_>,
    principal: Uuid,
    source: Uuid,
    batch: Uuid,
    input: &RetryBatchInput,
    fingerprint: &[u8],
) -> Result<Option<BatchTicket>, StatusCode> {
    let previous = sqlx::query_scalar::<_,Vec<u8>>("select input_fingerprint from resource_batch_retry_request where batch_id=$1 and idempotency_key=$2")
        .bind(batch).bind(&input.idempotency_key).fetch_optional(&mut **tx).await.map_err(db)?;
    let Some(previous) = previous else { return Ok(None) };
    if previous.as_slice() != fingerprint {
        return Err(StatusCode::CONFLICT);
    }
    Ok(Some(store::snapshot(tx, principal, source, batch).await?))
}

/// Only the stored revision of a finished round may be retried.
async fn ensure_retryable(
    tx: &mut Tx<'_>,
    batch: Uuid,
    revision: i64,
    requested: i64,
) -> Result<(), StatusCode> {
    if revision != requested {
        return Err(StatusCode::CONFLICT);
    }
    let current: Option<String> = sqlx::query_scalar(
        "select state from resource_batch_round where batch_id=$1 order by ordinal desc limit 1",
    )
    .bind(batch)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?;
    if !matches!(current.as_deref(), Some("stopped" | "completed")) {
        return Err(StatusCode::CONFLICT);
    }
    Ok(())
}

#[utoipa::path(post, path="/api/sources/{name}/resources/batches/{id}/retry", tag="sources", security(("session"=[])), params(("name"=String, Path),("id"=Uuid,Path)), request_body=RetryBatchInput, responses((status=201,body=BatchTicket),(status=400),(status=403),(status=404),(status=409)))]
pub(crate) async fn retry(
    State(state): State<AppState>,
    guard: Guard<SourcesManage>,
    Path((name, id)): Path<(String, Uuid)>,
    Json(input): Json<RetryBatchInput>,
) -> Result<(StatusCode, Json<BatchTicket>), StatusCode> {
    input.validate()?;
    let mut tx = state.pool.begin().await.map_err(db)?;
    let source = scope(&mut tx, &name).await?;
    let revision = store::lock_owned(&mut tx, guard.principal_id, source, id).await?;
    let fingerprint = store::fingerprint(&mut tx, &json!(input)).await?;
    if let Some(ticket) =
        replay_retry(&mut tx, guard.principal_id, source, id, &input, &fingerprint).await?
    {
        tx.commit().await.map_err(db)?;
        return Ok((StatusCode::CREATED, Json(ticket)));
    }
    ensure_retryable(&mut tx, id, revision, input.revision).await?;
    let context = SourceContext { auth: &state.auth, guard: &guard, name: &name, source };
    let mut attempts = Vec::with_capacity(input.items.len());
    for item in &input.items {
        let attempt = retry_attempt(&mut tx, &context, id, item).await?;
        attempts.push((item.item_id, attempt));
    }
    let round = new_round(&mut tx, id, &attempts).await?;
    sqlx::query("insert into resource_batch_retry_request(batch_id,idempotency_key,input_fingerprint,round_id) values($1,$2,$3,$4)")
        .bind(id).bind(&input.idempotency_key).bind(fingerprint).bind(round).execute(&mut *tx).await.map_err(db)?;
    store::bump(&mut tx, id).await?;
    let ticket = store::snapshot(&mut tx, guard.principal_id, source, id).await?;
    tx.commit().await.map_err(db)?;
    Ok((StatusCode::CREATED, Json(ticket)))
}

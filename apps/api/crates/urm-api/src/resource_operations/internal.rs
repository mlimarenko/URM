//! Worker transport for the single resource operation owner.

use super::*;
use crate::internal::InternalState;
use axum::{
    extract::{Path, State},
    routing::{get, post},
};

pub(super) fn router() -> Router<InternalState> {
    Router::new()
        .route("/internal/resource-operations/pending", get(pending))
        .route("/internal/resource-operations/{id}/bind", post(bind))
        .route(
            "/internal/runs/{temporal_run_id}/resource-operations/plan",
            post(super::materialization::materialize),
        )
        .route("/internal/runs/{temporal_run_id}/resource-operations/claim", post(claim))
        .route(
            "/internal/runs/{temporal_run_id}/resource-operations/{id}/secret",
            post(scoped_secret),
        )
        .route("/internal/people/{request_id}/resource-operation", get(person_receipt))
        .route("/internal/resource-operations/{id}/complete", post(complete))
}

pub(super) async fn expire(tx: &mut Tx<'_>, id: Option<Uuid>) -> Result<(), ApiError> {
    let queued = sqlx::query("update resource_operation set status='failed',error='{\"code\":\"timeout\"}'::jsonb,completed_at=clock_timestamp(),updated_at=clock_timestamp() where status='queued' and lease_id is null and updated_at <= clock_timestamp() - interval '2 minutes' and ($1::uuid is null or id=$1) returning id,source_id,requested_by_principal_id,request::text as request")
        .bind(id).fetch_all(&mut **tx).await.map_err(db)?;
    for row in queued {
        audit(tx, &row, "resource.operation.failed").await?;
    }
    let rows = sqlx::query("update resource_operation set status='unknown',error='{\"code\":\"effect_unknown\"}'::jsonb,completed_at=clock_timestamp(),updated_at=clock_timestamp() where status='running' and lease_expires_at <= clock_timestamp() and ($1::uuid is null or id=$1) returning id,source_id,requested_by_principal_id,request::text as request")
        .bind(id).fetch_all(&mut **tx).await.map_err(db)?;
    for row in rows {
        let operation_id: Uuid = row.get("id");
        sqlx::query("update resource_object_effect_guard set status='unknown' where operation_id=$1 and status='running'")
            .bind(operation_id).execute(&mut **tx).await.map_err(db)?;
        audit(tx, &row, "resource.operation.unknown").await?;
    }
    Ok(())
}

// Lock order: resource_operation row first, then its object guard. The unique
// object key serializes different operations without holding a provider lock.
struct GuardIdentity<'a> {
    source_id: Uuid,
    resource_type: &'a str,
    external_id: &'a str,
}

fn guard_identity(
    request: &ResourceOperationRequest,
) -> Result<Option<GuardIdentity<'_>>, ApiError> {
    use crate::resource_contract::ResourceGuarantee;
    if !matches!(
        request.required_guarantee,
        ResourceGuarantee::BackendAtomic | ResourceGuarantee::ObservedPrecondition
    ) {
        return Ok(None);
    }
    match &request.target {
        ResourceTarget::Object { r#ref } => Ok(Some(GuardIdentity {
            source_id: r#ref.source_id,
            resource_type: &r#ref.resource_type,
            external_id: &r#ref.external_id,
        })),
        ResourceTarget::Collection { .. } => Err(StatusCode::CONFLICT),
    }
}

async fn acquire_object_guard(
    tx: &mut Tx<'_>,
    operation_id: Uuid,
    lease_id: Uuid,
    request: &ResourceOperationRequest,
) -> Result<(), ApiError> {
    if let Some(identity) = guard_identity(request)? {
        let inserted = sqlx::query("insert into resource_object_effect_guard (source_id,resource_type,external_id,identity_digest,operation_id,lease_id,status) values ($1,$2,$3,sha256(convert_to($2,'UTF8') || decode('00','hex') || convert_to($3,'UTF8')),$4,$5,'running') on conflict do nothing")
            .bind(identity.source_id).bind(identity.resource_type).bind(identity.external_id).bind(operation_id).bind(lease_id).execute(&mut **tx).await.map_err(db)?;
        if inserted.rows_affected() != 1 {
            return Err(StatusCode::CONFLICT);
        }
    }
    Ok(())
}

/// Recognise one destructive delete of a managed directory identity. The
/// effect comes from the pinned capability, never from an operation name or a
/// worker flag, and only the two registry identities carry retirement state
/// (`account`, `directory_group`): an organizational unit has no row to clear
/// or settle, and its empty-container precondition lives in the provider.
fn destructive_directory_identity<'a>(
    kind: &str,
    spec: &ResourceProviderSpec,
    request: &'a ResourceOperationRequest,
) -> Option<&'a crate::resource_contract::ResourceRef> {
    use crate::resource_contract::ResourceEffect;
    if kind != "directory.ldap" {
        return None;
    }
    let ResourceTarget::Object { r#ref } = &request.target else {
        return None;
    };
    if !matches!(r#ref.resource_type.as_str(), "user" | "group") {
        return None;
    }
    matches!(
        spec.operation_effect(&request.target, &request.operation),
        Ok(ResourceEffect::Destructive)
    )
    .then_some(r#ref)
}

async fn audit(tx: &mut Tx<'_>, row: &sqlx::postgres::PgRow, event: &str) -> Result<(), ApiError> {
    let request: ResourceOperationRequest = decode(row, "request")?;
    let actor: Uuid = row.get("requested_by_principal_id");
    let source: Uuid = row.get("source_id");
    let id: Uuid = row.get("id");
    crate::secrets::insert_audit_event(
        tx,
        actor,
        event,
        &format!("{source}:{id}:{}", request.operation),
    )
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

#[derive(Serialize)]
struct PendingItem {
    id: Uuid,
}
#[derive(Serialize)]
struct Pending {
    items: Vec<PendingItem>,
}

async fn pending(State(state): State<InternalState>) -> Result<Json<Pending>, ApiError> {
    let mut tx = state.pool.begin().await.map_err(db)?;
    expire(&mut tx, None).await?;
    tx.commit().await.map_err(db)?;
    crate::resource_batches::runtime::refill(&state.pool, &state.auth).await?;
    let ids: Vec<Uuid> = sqlx::query_scalar("select id from resource_operation where status='queued' and temporal_run_id is null order by created_at,id limit 10")
        .fetch_all(&state.pool).await.map_err(db)?;
    Ok(Json(Pending { items: ids.into_iter().map(|id| PendingItem { id }).collect() }))
}

const OPERATION_ROW: &str = "id,source_id,requested_by_principal_id,status,source_updated_at,provider_package,provider_kind,content_digest,resource_spec::text as resource_spec,request::text as request,action_pin::text as action_pin,wrapper_pin::text as wrapper_pin,result::text as result,temporal_run_id,temporal_workflow_id,execution_step_id";

async fn authorize(
    tx: &mut Tx<'_>,
    state: &InternalState,
    row: &sqlx::postgres::PgRow,
) -> Result<(ProviderPin, ResourceOperationRequest, Value, Value), ApiError> {
    authorize_operation(tx, &state.auth, row).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindInput {
    temporal_run_id: String,
    temporal_workflow_id: String,
}

#[derive(Serialize)]
struct Bound {
    id: Uuid,
    source_id: Uuid,
    pin: Value,
    inputs: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopedSecretInput {
    lease_id: Uuid,
    name: String,
}

#[derive(Serialize)]
struct ScopedSecretValue {
    name: String,
    value: String,
}

async fn person_receipt(
    State(state): State<InternalState>,
    Path(request_id): Path<Uuid>,
) -> Result<Json<super::person_create::PersonCreateOperationReceipt>, ResourceOperationError> {
    let mut tx = state.pool.begin().await.map_err(db)?;
    let receipt = super::person_create::person_create_receipt(&mut tx, request_id).await?;
    tx.commit().await.map_err(db)?;
    Ok(Json(receipt))
}

async fn scoped_secret(
    State(state): State<InternalState>,
    Path((temporal, id)): Path<(String, Uuid)>,
    Json(input): Json<ScopedSecretInput>,
) -> Result<Json<ScopedSecretValue>, ApiError> {
    if input.name.is_empty()
        || input.name.len() > 512
        || temporal.is_empty()
        || temporal.len() > 256
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let value = crate::internal::resolve_operation_scoped_secret(
        &state,
        id,
        input.lease_id,
        &temporal,
        &input.name,
    )
    .await?;
    Ok(Json(ScopedSecretValue { name: input.name, value }))
}

fn binding_error(error: &crate::internal::InternalError) -> ApiError {
    match error {
        crate::internal::InternalError::PayloadRemoved => StatusCode::GONE,
        crate::internal::InternalError::Conflict(_) => StatusCode::CONFLICT,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// The queued operation row under its own lock, read after every outer lock.
async fn lock_operation_row(tx: &mut Tx<'_>, id: Uuid) -> Result<sqlx::postgres::PgRow, ApiError> {
    let query = format!("select {OPERATION_ROW} from resource_operation where id=$1 for update");
    // Only the fixed OPERATION_ROW constant is interpolated; the ID is bound.
    sqlx::query(sqlx::AssertSqlSafe(query))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?
        .ok_or(StatusCode::NOT_FOUND)
}

/// Publication, provider, person and run locks a binding takes before the
/// operation row, in claim's order.
async fn lock_binding_scope(
    tx: &mut Tx<'_>,
    state: &InternalState,
    id: Uuid,
    temporal_run_id: &str,
) -> Result<Uuid, ApiError> {
    crate::execution_manifest::lock_publication(tx)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let source_id: Uuid =
        sqlx::query_scalar("select source_id from resource_operation where id=$1")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db)?
            .ok_or(StatusCode::NOT_FOUND)?;
    lock_source_provider(tx, source_id).await?;
    let person_origin = super::person_create::lock_operation_origin(tx, id)
        .await
        .map_err(|_| StatusCode::FORBIDDEN)?;
    if person_origin.is_some() {
        super::person_create::authorize_person_effect(tx, &state.auth, id)
            .await
            .map_err(|_| StatusCode::FORBIDDEN)?;
    }
    crate::run_payloads::lock_resource_binding(tx, temporal_run_id)
        .await
        .map_err(|error| binding_error(&error))?;
    expire(tx, Some(id)).await?;
    Ok(source_id)
}

async fn require_bindable(
    tx: &mut Tx<'_>,
    id: Uuid,
    row: &sqlx::postgres::PgRow,
    input: &BindInput,
) -> Result<(), ApiError> {
    require_batch_admission(tx, id).await?;
    let old_run: Option<String> = row.get("temporal_run_id");
    let old_workflow: Option<String> = row.get("temporal_workflow_id");
    if old_run.as_deref().is_some_and(|run| run != input.temporal_run_id)
        || old_workflow.as_deref().is_some_and(|workflow| workflow != input.temporal_workflow_id)
    {
        return Err(StatusCode::CONFLICT);
    }
    Ok(())
}

/// Whether a refusal was already persisted as the operation's pre-effect
/// failure. A persisted refusal must be committed; any other error rolls the
/// transaction back.
#[derive(Clone, Copy)]
enum Refusal {
    Persisted,
    RolledBack,
}

async fn authorize_binding(
    tx: &mut Tx<'_>,
    state: &InternalState,
    row: &sqlx::postgres::PgRow,
    id: Uuid,
) -> Result<(ProviderPin, Value), (ApiError, Refusal)> {
    match authorize(tx, state, row).await {
        Ok((provider, _, _, wrapper)) => Ok((provider, wrapper)),
        Err(error)
            if matches!(
                error,
                StatusCode::FORBIDDEN | StatusCode::CONFLICT | StatusCode::NOT_FOUND
            ) =>
        {
            fail_pre_effect(tx, id, error).await.map_err(|error| (error, Refusal::RolledBack))?;
            Err((error, Refusal::Persisted))
        }
        Err(error) => Err((error, Refusal::RolledBack)),
    }
}

async fn bind(
    State(state): State<InternalState>,
    Path(id): Path<Uuid>,
    Json(input): Json<BindInput>,
) -> Result<Json<Bound>, ApiError> {
    if input.temporal_workflow_id != format!("resource-operation/{id}")
        || input.temporal_run_id.trim().is_empty()
        || input.temporal_run_id.len() > 256
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut tx = state.pool.begin().await.map_err(db)?;
    lock_binding_scope(&mut tx, &state, id, &input.temporal_run_id).await?;
    let row = lock_operation_row(&mut tx, id).await?;
    if row.get::<String, _>("status") != "queued" {
        tx.commit().await.map_err(db)?;
        return Err(StatusCode::CONFLICT);
    }
    require_bindable(&mut tx, id, &row, &input).await?;
    let (provider, wrapper) = match authorize_binding(&mut tx, &state, &row, id).await {
        Ok(value) => value,
        Err((error, refusal)) => {
            if matches!(refusal, Refusal::Persisted) {
                // The refusal record commits; the binding itself does not.
                tx.commit().await.map_err(db)?;
            }
            return Err(error);
        }
    };
    sqlx::query("update resource_operation set temporal_run_id=$2,temporal_workflow_id=$3,updated_at=clock_timestamp() where id=$1")
        .bind(id).bind(input.temporal_run_id).bind(input.temporal_workflow_id).execute(&mut *tx).await.map_err(db)?;
    tx.commit().await.map_err(db)?;
    Ok(Json(Bound {
        id,
        source_id: provider.source_id,
        pin: wrapper,
        inputs: json!({"operation_id":id}),
    }))
}

/// Persist a pre-effect refusal with an explicit code. The schema accepts
/// `permission_denied`, `identity_mismatch` and `conflict` for a planned or
/// queued operation without a lease, so the caller states which refusal it is
/// instead of overloading one code for unrelated causes.
async fn fail_pre_effect_code(tx: &mut Tx<'_>, id: Uuid, code: &str) -> Result<(), ApiError> {
    let row = sqlx::query("update resource_operation set status='failed',error=jsonb_build_object('code',$2::text),completed_at=clock_timestamp(),updated_at=clock_timestamp() where id=$1 and status in ('planned','queued') and lease_id is null returning id,source_id,requested_by_principal_id,request::text as request")
        .bind(id).bind(code).fetch_optional(&mut **tx).await.map_err(db)?;
    if let Some(row) = row {
        audit(tx, &row, "resource.operation.failed").await?;
    }
    Ok(())
}

async fn fail_pre_effect(tx: &mut Tx<'_>, id: Uuid, reason: StatusCode) -> Result<(), ApiError> {
    let code = if reason == StatusCode::FORBIDDEN {
        "permission_denied"
    } else if matches!(reason, StatusCode::NOT_FOUND | StatusCode::CONFLICT) {
        "identity_mismatch"
    } else {
        "conflict"
    };
    fail_pre_effect_code(tx, id, code).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimInput {
    operation_id: Uuid,
    step_id: Uuid,
    attempt: i32,
    pin: Value,
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum ClaimResponse {
    Execute {
        operation_id: Uuid,
        lease_id: Uuid,
        source_id: Uuid,
        kind: String,
        config: Value,
        content_digest: String,
        resource_spec: ResourceProviderSpec,
        request: ResourceOperationRequest,
        action: Value,
    },
    Completed {
        result: ResourceOperationResult,
        r#ref: crate::resource_contract::ResourceRef,
    },
}

/// The immutable identity columns claim reads before it takes any lock.
struct OperationIdentity {
    source_id: Uuid,
    provider_kind: String,
    request: String,
    spec: String,
}

/// Facts a claim has proven about its own row before any authorization runs.
struct ClaimedAttempt {
    actor: Uuid,
    wrapper: Value,
}

async fn read_operation_identity(tx: &mut Tx<'_>, id: Uuid) -> Result<OperationIdentity, ApiError> {
    let (source_id, provider_kind, request, spec): (Uuid, String, String, String) = sqlx::query_as(
        "select source_id, provider_kind, request::text as request, resource_spec::text as spec \
         from resource_operation where id=$1",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?
    .ok_or(StatusCode::NOT_FOUND)?;
    Ok(OperationIdentity { source_id, provider_kind, request, spec })
}

/// Whether this operation settles a managed directory identity. The decision
/// uses the operation's immutable identity columns.
fn retirement_target(identity: &OperationIdentity) -> bool {
    match (
        serde_json::from_str::<ResourceOperationRequest>(&identity.request),
        serde_json::from_str::<ResourceProviderSpec>(&identity.spec),
    ) {
        (Ok(request), Ok(spec)) => {
            destructive_directory_identity(&identity.provider_kind, &spec, &request).is_some()
        }
        _ => false,
    }
}

async fn authorize_person_origin(
    tx: &mut Tx<'_>,
    state: &InternalState,
    id: Uuid,
) -> Result<(), ApiError> {
    let person_origin = super::person_create::lock_operation_origin(tx, id)
        .await
        .map_err(|_| StatusCode::FORBIDDEN)?;
    if person_origin.is_some() {
        super::person_create::authorize_person_effect(tx, &state.auth, id)
            .await
            .map_err(|_| StatusCode::FORBIDDEN)?;
    }
    Ok(())
}

/// Step, attempt and run-request locks of one claim, taken before the operation
/// row so that every snapshot reader keeps the same order.
async fn lock_claim_step(
    tx: &mut Tx<'_>,
    input: &ClaimInput,
) -> Result<(Uuid, Option<Uuid>), ApiError> {
    let request_id: Option<Uuid> = sqlx::query_scalar("select r.template_run_request_id from run_step s join run r on r.id=s.run_id where s.id=$1")
        .bind(input.step_id).fetch_optional(&mut **tx).await.map_err(db)?.flatten();
    if let Some(id) = request_id {
        sqlx::query("select id from template_run_request where id=$1 for update")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db)?
            .ok_or(StatusCode::CONFLICT)?;
    }
    let run_id =
        crate::run_journal::lock_step(tx, input.step_id).await.map_err(|_| StatusCode::CONFLICT)?;
    let attempt = crate::run_journal::lock_attempt(tx, input.step_id, input.attempt)
        .await
        .map_err(|_| StatusCode::CONFLICT)?;
    if attempt.get::<String, _>("status") != "running" {
        return Err(StatusCode::CONFLICT);
    }
    let recorded: Option<String> = attempt.get("inputs");
    if !recorded_operation_matches(recorded.as_deref(), input.operation_id) {
        return Err(StatusCode::CONFLICT);
    }
    Ok((run_id, request_id))
}

async fn read_claim_run(
    tx: &mut Tx<'_>,
    run_id: Uuid,
    input: &ClaimInput,
    temporal: &str,
) -> Result<sqlx::postgres::PgRow, ApiError> {
    let run = sqlx::query("select r.temporal_run_id,r.temporal_workflow_id,r.workflow_type,r.status,r.cancel_requested_at,r.is_dry_run,r.source_id,s.node_id,s.phase,s.name from run r join run_step s on s.run_id=r.id where r.id=$1 and s.id=$2")
        .bind(run_id).bind(input.step_id).fetch_one(&mut **tx).await.map_err(db)?;
    if run.get::<String, _>("temporal_run_id") != temporal
        || run.get::<String, _>("status") != "running"
        || run.get::<Option<time::OffsetDateTime>, _>("cancel_requested_at").is_some()
        || run.get::<bool, _>("is_dry_run")
        || run.get::<Option<String>, _>("phase").as_deref() != Some("execution")
    {
        return Err(StatusCode::CONFLICT);
    }
    Ok(run)
}

/// Barrier, provider, operation-row and admission locks of one claim, in the
/// order completion and settlement expect.
async fn lock_claim_operation(
    tx: &mut Tx<'_>,
    identity: &OperationIdentity,
    temporal: &str,
    retirement: bool,
    id: Uuid,
) -> Result<sqlx::postgres::PgRow, ApiError> {
    crate::run_payloads::lock_resource_binding(tx, temporal)
        .await
        .map_err(|error| binding_error(&error))?;
    if retirement {
        // Clearance reads this source's obligations and must keep the exclusive
        // source snapshot barrier until commit. Order is what makes it safe:
        // run/step/binding locks first (every other snapshot reader, including
        // `access.resolve_account`, takes them before the barrier), then the
        // barrier, and only then the source/provider rows — `begin_sync` holds
        // this barrier while it rewrites the source row, so taking the source
        // row first would deadlock the sync writer. The operation row is locked
        // after all of it, the same way completion orders its barrier.
        crate::internal::source_snapshot::lock(
            tx,
            identity.source_id,
            crate::internal::source_snapshot::Access::Write,
        )
        .await
        .map_err(db)?;
    }
    lock_source_provider(tx, identity.source_id).await?;
    expire(tx, Some(id)).await?;
    let row = lock_operation_row(tx, id).await?;
    require_batch_admission(tx, id).await?;
    Ok(row)
}

/// The stored operation must belong to this step and run, and its pin must
/// match the one the caller presented.
async fn verify_claim_row(
    tx: &mut Tx<'_>,
    row: &sqlx::postgres::PgRow,
    input: &ClaimInput,
    temporal: &str,
    run_id: Uuid,
) -> Result<ClaimedAttempt, ApiError> {
    let actor: Uuid = row.get("requested_by_principal_id");
    super::materialization::check_execution_origin(tx, input.operation_id, Some(run_id))
        .await
        .map_err(|_| StatusCode::CONFLICT)?;
    if row.get::<Option<Uuid>, _>("execution_step_id").is_some_and(|id| id != input.step_id)
        || row
            .get::<Option<String>, _>("temporal_run_id")
            .as_deref()
            .is_some_and(|id| id != temporal)
    {
        return Err(StatusCode::CONFLICT);
    }
    let wrapper: Value = decode(row, "wrapper_pin")?;
    if input.pin != wrapper {
        return Err(StatusCode::CONFLICT);
    }
    Ok(ClaimedAttempt { actor, wrapper })
}

/// The graph request behind an operation must still be the attempt's own
/// pending or started run, executing this operation's node and pinned action.
async fn verify_graph_claim(
    tx: &mut Tx<'_>,
    run: &sqlx::postgres::PgRow,
    input: &ClaimInput,
    temporal: &str,
    claimed: &ClaimedAttempt,
    request_id: Uuid,
) -> Result<(), ApiError> {
    let request = sqlx::query("select requested_by_principal_id,execution_manifest::text as manifest,body::text as body,dry_run,status,temporal_run_id from template_run_request where id=$1")
        .bind(request_id).fetch_one(&mut **tx).await.map_err(db)?;
    if request.get::<Uuid, _>("requested_by_principal_id") != claimed.actor
        || request.get::<bool, _>("dry_run")
        || !matches!(request.get::<String, _>("status").as_str(), "pending" | "started")
        || request.get::<Option<String>, _>("temporal_run_id").as_deref() != Some(temporal)
        || run.get::<String, _>("temporal_workflow_id") != format!("template-run-{request_id}")
    {
        return Err(StatusCode::CONFLICT);
    }
    let manifest: Value = decode(&request, "manifest")?;
    let body: Value = decode(&request, "body")?;
    let node_id: Option<String> = run.get("node_id");
    let node = body
        .get("nodes")
        .and_then(Value::as_array)
        .and_then(|nodes| {
            nodes.iter().find(|node| node.get("id").and_then(Value::as_str) == node_id.as_deref())
        })
        .ok_or(StatusCode::CONFLICT)?;
    if node.get("type").and_then(Value::as_str) != Some("action")
        || node.get("action").and_then(Value::as_str) != Some("resource.execute")
    {
        return Err(StatusCode::CONFLICT);
    }
    let authored =
        node.pointer("/inputs/operation_id").and_then(Value::as_str).ok_or(StatusCode::CONFLICT)?;
    if authored.parse::<Uuid>().is_ok_and(|id| id != input.operation_id) {
        return Err(StatusCode::CONFLICT);
    }
    let pins: Vec<_> = manifest
        .get("actions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|pin| pin.get("name").and_then(Value::as_str) == Some("resource.execute"))
        .collect();
    if !crate::execution_manifest::is_pinned(&manifest)
        || pins.len() != 1
        || pins[0] != &claimed.wrapper
    {
        return Err(StatusCode::CONFLICT);
    }
    Ok(())
}

/// A standalone operation must run under its own single-use workflow.
fn verify_standalone_claim(
    run: &sqlx::postgres::PgRow,
    row: &sqlx::postgres::PgRow,
    input: &ClaimInput,
    temporal: &str,
    request_id: Option<Uuid>,
) -> Result<(), ApiError> {
    if run.get::<String, _>("workflow_type") != "urm.resource-operation"
        || request_id.is_some()
        || row.get::<Option<String>, _>("temporal_run_id").as_deref() != Some(temporal)
        || row.get::<Option<String>, _>("temporal_workflow_id").as_deref()
            != Some(format!("resource-operation/{}", input.operation_id).as_str())
        || run.get::<String, _>("temporal_workflow_id")
            != format!("resource-operation/{}", input.operation_id)
        || run.get::<Option<Uuid>, _>("source_id") != Some(row.get("source_id"))
        || run.get::<Option<String>, _>("node_id").as_deref() != Some("operation")
        || run.get::<String, _>("name") != "resource.execute"
    {
        return Err(StatusCode::CONFLICT);
    }
    Ok(())
}

/// A graph operation authorizes its own credential at claim time.
async fn authorize_claim_credential(
    tx: &mut Tx<'_>,
    state: &InternalState,
    claimed: &ClaimedAttempt,
    request_id: Uuid,
    spec: &ResourceProviderSpec,
    request: &ResourceOperationRequest,
) -> Result<(), ApiError> {
    let permission = spec.operation_permission(request).ok_or(StatusCode::FORBIDDEN)?;
    current_request_authority(tx, &state.auth, request_id, claimed.actor, permission).await?;
    authorize_secret_references(
        tx,
        &state.auth,
        claimed.actor,
        spec,
        request,
        SecretReferenceOrigin::Caller { run_form_request_id: Some(request_id) },
    )
    .await
}

/// The states a claim may continue from, per workflow shape.
fn claimable(status: &str, graph: bool) -> bool {
    matches!((graph, status), (_, "succeeded") | (false, "queued") | (true, "planned"))
}

async fn authorize_claim(
    tx: &mut Tx<'_>,
    state: &InternalState,
    row: &sqlx::postgres::PgRow,
    id: Uuid,
    status: &str,
) -> Result<(ProviderPin, ResourceOperationRequest, Value), (ApiError, Refusal)> {
    match authorize(tx, state, row).await {
        Ok((provider, request, action, _)) => Ok((provider, request, action)),
        Err(error)
            if matches!(
                error,
                StatusCode::FORBIDDEN | StatusCode::CONFLICT | StatusCode::NOT_FOUND
            ) && status != "succeeded" =>
        {
            fail_pre_effect(tx, id, error).await.map_err(|error| (error, Refusal::RolledBack))?;
            Err((error, Refusal::Persisted))
        }
        Err(error) => Err((error, Refusal::RolledBack)),
    }
}

/// Whether this claim must refuse instead of clearing a deleted identity. A
/// refused clearance is a conflict about the target's obligations, not an
/// identity mismatch, so it gets its own persisted code.
async fn clearance_refused(
    tx: &mut Tx<'_>,
    target: Option<&crate::resource_contract::ResourceRef>,
    retirement: bool,
) -> Result<bool, ApiError> {
    let Some(target) = target else { return Ok(retirement) };
    if !retirement {
        // Refuse rather than clearing without the exclusive source barrier.
        return Ok(true);
    }
    match crate::access::retirement::directory_delete_clearance(tx, target).await {
        Ok(cleared) => Ok(!cleared),
        // A genuine database failure is not a business refusal.
        Err(error) => Err(db(error)),
    }
}

/// Write the lease and the running state of the attempt in one statement.
async fn start_lease(
    tx: &mut Tx<'_>,
    claim: &ClaimedOperation<'_>,
    temporal: &str,
    request: &ResourceOperationRequest,
) -> Result<Uuid, ApiError> {
    let input = claim.input;
    let lease_id = Uuid::new_v4();
    acquire_object_guard(tx, input.operation_id, lease_id, request).await?;
    sqlx::query("update resource_operation set status='running',lease_id=$2,lease_expires_at=clock_timestamp()+interval '2 minutes',updated_at=clock_timestamp(),execution_step_id=$3,temporal_run_id=$4,temporal_workflow_id=$5 where id=$1 and status in ('planned','queued')")
        .bind(input.operation_id).bind(lease_id).bind(input.step_id).bind(temporal)
        .bind(&claim.temporal_workflow_id).execute(&mut **tx).await.map_err(db)?;
    audit(tx, &claim.row, "resource.operation.running").await?;
    Ok(lease_id)
}

/// One claim's locked row and the facts proven about it before authorization.
struct ClaimedOperation<'a> {
    input: &'a ClaimInput,
    temporal_workflow_id: String,
    retirement: bool,
    row: sqlx::postgres::PgRow,
    attempt: ClaimedAttempt,
    graph_request: Option<Uuid>,
}

impl ClaimedOperation<'_> {
    /// The second credential check reads the provider that authorization just
    /// returned, so the pre-effect snapshot alone is not enough to skip it.
    async fn authorize_selected_credential(
        &self,
        tx: &mut Tx<'_>,
        state: &InternalState,
        spec: &ResourceProviderSpec,
        request: &ResourceOperationRequest,
    ) -> Result<(), ApiError> {
        let Some(request_id) = self.graph_request else { return Ok(()) };
        authorize_claim_credential(tx, state, &self.attempt, request_id, spec, request).await
    }

    /// Clearance runs after authorization and before any lease or object guard
    /// exists: an outstanding or unproven access obligation fails the operation
    /// pre-effect, so the worker never receives a secret, a credential or a lease
    /// for this target. The transaction owner commits the refusal.
    async fn record_clearance_refusal(
        &self,
        tx: &mut Tx<'_>,
        provider: &ProviderPin,
        request: &ResourceOperationRequest,
    ) -> Result<bool, ApiError> {
        let clearance = destructive_directory_identity(&provider.kind, &provider.spec, request);
        if !clearance_refused(tx, clearance, self.retirement).await? {
            return Ok(false);
        }
        fail_pre_effect_code(tx, self.input.operation_id, "conflict").await?;
        Ok(true)
    }
}

/// Lock every scope a claim orders and prove this attempt owns the operation
/// before any authorization runs.
async fn lock_claimed_operation<'a>(
    tx: &mut Tx<'_>,
    state: &InternalState,
    identity: &OperationIdentity,
    input: &'a ClaimInput,
    temporal: &str,
    retirement: bool,
) -> Result<ClaimedOperation<'a>, ApiError> {
    let (run_id, request_id) = lock_claim_step(tx, input).await?;
    let run = read_claim_run(tx, run_id, input, temporal).await?;
    let row = lock_claim_operation(tx, identity, temporal, retirement, input.operation_id).await?;
    let attempt = verify_claim_row(tx, &row, input, temporal, run_id).await?;
    let graph_request =
        if run.get::<String, _>("workflow_type") == crate::template_runs::WORKFLOW_TYPE {
            let request_id = request_id.ok_or(StatusCode::CONFLICT)?;
            verify_graph_claim(tx, &run, input, temporal, &attempt, request_id).await?;
            Some(request_id)
        } else {
            verify_standalone_claim(&run, &row, input, temporal, request_id)?;
            None
        };
    // A graph must authorize its own credential before any failure path can
    // expire or terminalize a standalone operation owned by the same principal.
    if let Some(request_id) = graph_request {
        let request: ResourceOperationRequest = decode(&row, "request")?;
        let spec: ResourceProviderSpec = decode(&row, "resource_spec")?;
        authorize_claim_credential(tx, state, &attempt, request_id, &spec, &request).await?;
    }
    Ok(ClaimedOperation {
        input,
        temporal_workflow_id: run.get("temporal_workflow_id"),
        retirement,
        row,
        attempt,
        graph_request,
    })
}

async fn claim(
    State(state): State<InternalState>,
    Path(temporal): Path<String>,
    Json(input): Json<ClaimInput>,
) -> Result<Json<ClaimResponse>, ApiError> {
    if input.attempt < 1 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut tx = state.pool.begin().await.map_err(db)?;
    crate::execution_manifest::lock_publication(&mut tx)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let identity = read_operation_identity(&mut tx, input.operation_id).await?;
    // The identity columns are immutable, so this unlocked read decides whether the exclusive source
    // snapshot barrier is needed; every authorization fact is re-read below
    // under the operation row lock.
    let retirement = retirement_target(&identity);
    // `lock_source_provider` is deliberately taken after the snapshot barrier
    // below: `begin_sync` holds the barrier and then rewrites the source row, so
    // acquiring the source row here first would deadlock the sync writer.
    authorize_person_origin(&mut tx, &state, input.operation_id).await?;
    let claim =
        lock_claimed_operation(&mut tx, &state, &identity, &input, &temporal, retirement).await?;
    let status: String = claim.row.get("status");
    if status == "running" {
        expire(&mut tx, Some(input.operation_id)).await?;
    }
    if status == "running" || !claimable(&status, claim.graph_request.is_some()) {
        tx.commit().await.map_err(db)?;
        return Err(StatusCode::CONFLICT);
    }
    continue_claim(tx, &state, &claim, &temporal, &status).await
}

async fn continue_claim(
    mut tx: Tx<'_>,
    state: &InternalState,
    claim: &ClaimedOperation<'_>,
    temporal: &str,
    status: &str,
) -> Result<Json<ClaimResponse>, ApiError> {
    let input = claim.input;
    let (provider, request, action) =
        match authorize_claim(&mut tx, state, &claim.row, input.operation_id, status).await {
            Ok(value) => value,
            Err((error, refusal)) => {
                if matches!(refusal, Refusal::Persisted) {
                    // The refusal record commits; the claim itself does not.
                    tx.commit().await.map_err(db)?;
                }
                return Err(error);
            }
        };
    claim.authorize_selected_credential(&mut tx, state, &provider.spec, &request).await?;
    if status == "succeeded" {
        let mut result = decode(&claim.row, "result")?;
        let saved = saved_identity(&provider.spec, &request, &mut result)?;
        tx.commit().await.map_err(db)?;
        return Ok(Json(ClaimResponse::Completed { result, r#ref: saved }));
    }
    if claim.record_clearance_refusal(&mut tx, &provider, &request).await? {
        tx.commit().await.map_err(db)?;
        return Err(StatusCode::CONFLICT);
    }
    let lease_id = start_lease(&mut tx, claim, temporal, &request).await?;
    tx.commit().await.map_err(db)?;
    Ok(Json(ClaimResponse::Execute {
        operation_id: input.operation_id,
        lease_id,
        source_id: provider.source_id,
        kind: provider.kind,
        config: provider.config,
        content_digest: provider.digest,
        resource_spec: provider.spec,
        request,
        action,
    }))
}

fn recorded_operation_matches(value: Option<&str>, id: Uuid) -> bool {
    let Some(value) = value.and_then(|text| serde_json::from_str::<Value>(text).ok()) else {
        return false;
    };
    let Some(object) = value.as_object() else { return false };
    object.len() == 1
        && object
            .get("operation_id")
            .and_then(Value::as_str)
            .and_then(|text| text.parse::<Uuid>().ok())
            == Some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_input_requires_exact_runtime_uuid() {
        let id = Uuid::from_u128(5);
        assert!(recorded_operation_matches(Some(&json!({"operation_id":id}).to_string()), id));
        assert!(!recorded_operation_matches(None, id));
        assert!(!recorded_operation_matches(Some("{}"), id));
        assert!(!recorded_operation_matches(
            Some(&json!({"operation_id":id,"other":1}).to_string()),
            id
        ));
        assert!(!recorded_operation_matches(Some(r#"{"operation_id":"invalid"}"#), id));
        assert!(!recorded_operation_matches(
            Some(&json!({"operation_id":Uuid::from_u128(6)}).to_string()),
            id
        ));
    }

    #[test]
    fn successful_identity_requires_saved_scoped_evidence() {
        let source = Uuid::from_u128(1);
        let spec: ResourceProviderSpec = serde_json::from_value(json!({"version":1,"types":[{
            "name":"user","title":"Users","identity_attribute":"id",
            "attributes":[{"name":"id","title":"ID","value_type":"string","mutation_class":"protected"}],
            "operations":[{"name":"edit","action":"user.edit","permission":"users.edit",
                "target":"object","effect":"write","idempotency":"safe","guarantee":"backend_atomic","attributes":[]}]
        }]})).unwrap();
        let object_request: ResourceOperationRequest = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},
            "operation":"edit","required_guarantee":"backend_atomic"
        })).unwrap();
        let mut deleted: ResourceOperationResult =
            serde_json::from_value(json!({"status":"applied"})).unwrap();
        assert_eq!(
            saved_identity(&spec, &object_request, &mut deleted).unwrap().external_id,
            "id-1"
        );
        let mut foreign: ResourceOperationResult = serde_json::from_value(json!({"status":"applied","resource":{
            "ref":{"source_id":source,"resource_type":"user","external_id":"other"},
            "attributes":{"id":"other"},"freshness":{"origin":"live","observed_at":"2026-01-01T00:00:00Z"}
        }})).unwrap();
        assert!(saved_identity(&spec, &object_request, &mut foreign).is_err());
        let collection_request: ResourceOperationRequest = serde_json::from_value(json!({
            "target":{"kind":"collection","ref":{"source_id":source,"resource_type":"user"}},
            "operation":"edit","required_guarantee":"create"
        }))
        .unwrap();
        assert!(saved_identity(&spec, &collection_request, &mut deleted).is_err());
        assert_eq!(
            saved_identity(&spec, &collection_request, &mut foreign).unwrap().external_id,
            "other"
        );
    }
}

/// A committed completion is the only acknowledgement; the batch refill runs
/// after the commit, never before it.
async fn commit_completion(
    tx: Tx<'_>,
    state: &InternalState,
    completion: ResourceOperationCompletion,
) -> Result<Json<ResourceOperationCompletion>, ApiError> {
    tx.commit().await.map_err(db)?;
    refill_after_completion(state).await;
    Ok(Json(completion))
}

/// The barrier is taken before the operation row and only for the immutable
/// identity that settles.
async fn lock_settlement_barrier(tx: &mut Tx<'_>, id: Uuid) -> Result<bool, ApiError> {
    let preview: Option<(Uuid, String, String, String)> = sqlx::query_as(
        "select source_id, provider_kind, request::text as request, resource_spec::text as spec \
         from resource_operation where id=$1",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?;
    let Some((source_id, provider_kind, request, spec)) = preview else { return Ok(false) };
    let identity = OperationIdentity { source_id, provider_kind, request, spec };
    let retirement = retirement_target(&identity);
    if retirement {
        crate::internal::source_snapshot::lock(
            tx,
            identity.source_id,
            crate::internal::source_snapshot::Access::Write,
        )
        .await
        .map_err(db)?;
    }
    Ok(retirement)
}

/// The terminal status a completion payload proves, with the stored result and
/// error JSON. Anything unproven is an unknown effect.
fn completion_outcome(
    object: &serde_json::Map<String, Value>,
    spec: &ResourceProviderSpec,
    request: &ResourceOperationRequest,
) -> (&'static str, Option<String>, Option<String>) {
    let result_value = object.get("result").filter(|value| !value.is_null());
    let error_value = object.get("error").filter(|value| !value.is_null());
    let strict = object.keys().all(|key| matches!(key.as_str(), "lease_id" | "result" | "error"));
    let outcome = if strict && result_value.is_some() && error_value.is_none() {
        result_value
            .and_then(|value| serde_json::from_value::<ResourceOperationResult>(value.clone()).ok())
            .and_then(|mut result| {
                spec.sanitize_operation_result(request, &mut result).ok()?;
                Some(("succeeded", Some(serde_json::to_value(result).ok()?), None))
            })
    } else if strict && result_value.is_none() && error_value.is_some() {
        error_value
            .and_then(|value| serde_json::from_value::<ResourceReadError>(value.clone()).ok())
            .and_then(|error| {
                let value = serde_json::to_value(error).ok()?;
                let code = value.get("code")?.as_str()?;
                if matches!(
                    code,
                    "unsupported"
                        | "invalid_request"
                        | "invalid_cursor"
                        | "not_found"
                        | "permission_denied"
                        | "conflict"
                        | "invalid_secret"
                        | "identity_mismatch"
                ) {
                    Some(("failed", None, Some(value)))
                } else {
                    Some(("unknown", None, Some(json!({"code":"effect_unknown"}))))
                }
            })
    } else {
        None
    };
    let (status, result, error) =
        outcome.unwrap_or_else(|| ("unknown", None, Some(json!({"code":"effect_unknown"}))));
    (status, result.map(|value| value.to_string()), error.map(|value| value.to_string()))
}

/// The committed terminal row, with everything settlement, guard release and
/// audit read from it.
struct Settlement<'a> {
    id: Uuid,
    lease: Uuid,
    status: &'a str,
    retirement: bool,
    provider_kind: &'a str,
    request: &'a ResourceOperationRequest,
    spec: &'a ResourceProviderSpec,
    row: &'a sqlx::postgres::PgRow,
    completion: ResourceOperationCompletion,
}

async fn settle_completion(
    mut tx: Tx<'_>,
    state: &InternalState,
    settlement: Settlement<'_>,
) -> Result<Json<ResourceOperationCompletion>, ApiError> {
    let Settlement { id, lease, status, retirement, provider_kind, request, spec, row, completion } =
        settlement;
    if status == "succeeded"
        && destructive_directory_identity(provider_kind, spec, request).is_some()
    {
        if !retirement {
            // The settlement would run without the exclusive barrier. The
            // classification reads immutable columns, so this cannot legitimately
            // happen; refuse and let the transaction roll the completion back
            // instead of settling unbarriered.
            return Err(StatusCode::CONFLICT);
        }
        // The retirement and the terminal status commit in one transaction,
        // before the guard is released: a rejected, failed, unknown or
        // unrelated completion never retires a target, and a replayed
        // completion finds the row already settled instead of retrying the
        // effect. Settlement itself keeps the registry UUID, person link and
        // access history, and is idempotent for this operation. An error from
        // the settlement rolls the completion back, so no acknowledgement is
        // produced for a proof that did not hold.
        crate::directory_identity::settle_directory_delete(&mut tx, id, lease).await?;
    }
    if status == "unknown" {
        sqlx::query("update resource_object_effect_guard set status='unknown' where operation_id=$1 and lease_id=$2 and status='running'")
            .bind(id).bind(lease).execute(&mut *tx).await.map_err(db)?;
    } else {
        sqlx::query("delete from resource_object_effect_guard where operation_id=$1 and lease_id=$2 and status='running'")
            .bind(id).bind(lease).execute(&mut *tx).await.map_err(db)?;
    }
    let actor: Uuid = row.get("requested_by_principal_id");
    let source: Uuid = row.get("source_id");
    let target = format!("{source}:{id}:{}", request.operation);
    crate::secrets::insert_audit_event(
        &mut tx,
        actor,
        match status {
            "succeeded" => "resource.operation.succeeded",
            "failed" => "resource.operation.failed",
            _ => "resource.operation.unknown",
        },
        &target,
    )
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    commit_completion(tx, state, completion).await
}

async fn complete(
    State(state): State<InternalState>,
    Path(id): Path<Uuid>,
    Json(payload): Json<Value>,
) -> Result<Json<ResourceOperationCompletion>, ApiError> {
    let object = payload.as_object().ok_or(StatusCode::BAD_REQUEST)?;
    let lease: Uuid = object
        .get("lease_id")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
        .ok_or(StatusCode::BAD_REQUEST)?;
    let mut tx = state.pool.begin().await.map_err(db)?;
    // Settlement updates the registry row under the exclusive source snapshot
    // barrier, so it is taken before the operation row lock and only for the
    // immutable identity that settles — the same position the claim uses, which
    // keeps claim and completion of one operation from waiting on each other in
    // opposite order. A completion for anything else takes no barrier.
    let retirement = lock_settlement_barrier(&mut tx, id).await?;
    let row = sqlx::query("select status,requested_by_principal_id,source_id,provider_kind,request::text as request,resource_spec::text as spec,result::text as result,error::text as error,coalesce(lease_expires_at > clock_timestamp(),false) as live from resource_operation where id=$1 and lease_id=$2 for update")
        .bind(id).bind(lease).fetch_optional(&mut *tx).await.map_err(db)?.ok_or(StatusCode::CONFLICT)?;
    let status: String = row.get("status");
    let provider_kind: String = row.get("provider_kind");
    if matches!(status.as_str(), "succeeded" | "failed" | "unknown") {
        let completion = completion_from_row(id, lease, &row)?;
        return commit_completion(tx, &state, completion).await;
    }
    if status != "running" {
        return Err(StatusCode::CONFLICT);
    }
    if !row.get::<bool, _>("live") {
        expire(&mut tx, Some(id)).await?;
        let row = sqlx::query("select status,request::text as request,resource_spec::text as spec,result::text as result,error::text as error from resource_operation where id=$1 and lease_id=$2")
            .bind(id).bind(lease).fetch_one(&mut *tx).await.map_err(db)?;
        let completion = completion_from_row(id, lease, &row)?;
        return commit_completion(tx, &state, completion).await;
    }
    let request: ResourceOperationRequest = decode(&row, "request")?;
    let spec: ResourceProviderSpec = decode(&row, "spec")?;
    let (status, result, error) = completion_outcome(object, &spec, &request);
    let changed = sqlx::query("update resource_operation set status=$3,result=$4::jsonb,error=$5::jsonb,completed_at=clock_timestamp(),updated_at=clock_timestamp() where id=$1 and lease_id=$2 and status='running' and lease_expires_at > clock_timestamp() returning status,request::text as request,resource_spec::text as spec,result::text as result,error::text as error")
        .bind(id).bind(lease).bind(status).bind(result).bind(error).fetch_optional(&mut *tx).await.map_err(db)?;
    let Some(changed) = changed else {
        expire(&mut tx, Some(id)).await?;
        let row = sqlx::query("select status,request::text as request,resource_spec::text as spec,result::text as result,error::text as error from resource_operation where id=$1 and lease_id=$2")
            .bind(id).bind(lease).fetch_one(&mut *tx).await.map_err(db)?;
        let completion = completion_from_row(id, lease, &row)?;
        return commit_completion(tx, &state, completion).await;
    };
    let completion = completion_from_row(id, lease, &changed)?;
    settle_completion(
        tx,
        &state,
        Settlement {
            id,
            lease,
            status,
            retirement,
            provider_kind: &provider_kind,
            request: &request,
            spec: &spec,
            row: &row,
            completion,
        },
    )
    .await
}

async fn refill_after_completion(state: &InternalState) {
    if let Err(status) = crate::resource_batches::runtime::refill(&state.pool, &state.auth).await {
        tracing::warn!(%status, "resource batch refill failed after committed operation completion");
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct ResourceOperationCompletion {
    pub(crate) operation_id: Uuid,
    pub(crate) lease_id: Uuid,
    pub(crate) status: CompletionStatus,
    pub(crate) result: Option<ResourceOperationResult>,
    pub(crate) r#ref: Option<crate::resource_contract::ResourceRef>,
    pub(crate) error: Option<ResourceReadError>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CompletionStatus {
    Succeeded,
    Failed,
    Unknown,
}

pub(crate) fn completion_from_row(
    id: Uuid,
    lease: Uuid,
    row: &sqlx::postgres::PgRow,
) -> Result<ResourceOperationCompletion, ApiError> {
    let status = match row.get::<String, _>("status").as_str() {
        "succeeded" => CompletionStatus::Succeeded,
        "failed" => CompletionStatus::Failed,
        "unknown" => CompletionStatus::Unknown,
        _ => return Err(StatusCode::CONFLICT),
    };
    let result: Option<String> = row.get("result");
    let error: Option<String> = row.get("error");
    let mut result: Option<ResourceOperationResult> =
        result.as_deref().map(serde_json::from_str).transpose().map_err(db)?;
    let identity = if matches!(status, CompletionStatus::Succeeded) {
        let request = decode(row, "request")?;
        let spec = decode(row, "spec")?;
        Some(saved_identity(&spec, &request, result.as_mut().ok_or(StatusCode::CONFLICT)?)?)
    } else {
        None
    };
    Ok(ResourceOperationCompletion {
        operation_id: id,
        lease_id: lease,
        status,
        result,
        r#ref: identity,
        error: error.as_deref().map(serde_json::from_str).transpose().map_err(db)?,
    })
}

fn saved_identity(
    spec: &ResourceProviderSpec,
    request: &ResourceOperationRequest,
    result: &mut ResourceOperationResult,
) -> Result<crate::resource_contract::ResourceRef, ApiError> {
    spec.sanitize_operation_result(request, result).map_err(|_| StatusCode::CONFLICT)?;
    match &request.target {
        ResourceTarget::Object { r#ref } => Ok(r#ref.clone()),
        ResourceTarget::Collection { .. } => result
            .resource
            .as_ref()
            .map(|object| object.reference().clone())
            .ok_or(StatusCode::CONFLICT),
    }
}

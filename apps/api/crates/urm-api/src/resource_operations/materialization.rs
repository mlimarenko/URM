//! Bind one accepted action occurrence to one immutable intent and observation.

use super::launch_context::{AcceptedResourceContext, ResourceLaunchContract};
use super::*;
use crate::{
    internal::InternalState,
    resource_contract::{ResourceObject, ResourceOperationIntent, ResourcePlanReceipt},
    resources::{self, ResourceReadStatus},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MaterializeInput {
    step_id: Uuid,
    attempt: i32,
    pin: Value,
    intent: ResourceOperationIntent,
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum MaterializeProgress {
    Pending {
        operation_id: Uuid,
    },
    Ready {
        /// Boxed so a pending or failed attempt does not make every progress
        /// value as large as a whole plan receipt.
        #[serde(flatten)]
        receipt: Box<ResourcePlanReceipt>,
    },
    Failed {
        operation_id: Uuid,
        error: ResourceReadError,
    },
}

struct GraphOrigin {
    run_id: Uuid,
    actor: Uuid,
    request_id: Uuid,
    node_id: String,
    body: Value,
}

/// Lock request → run → step → attempt before accepting a graph-owned input.
async fn origin(
    tx: &mut Tx<'_>,
    temporal: &str,
    input: &MaterializeInput,
) -> Result<GraphOrigin, ResourceOperationError> {
    if input.attempt < 1 {
        return Err(ResourceErrorCode::InvalidRequest.into());
    }
    let request_id: Option<Uuid> = sqlx::query_scalar("select r.template_run_request_id from run_step s join run r on r.id=s.run_id where s.id=$1")
        .bind(input.step_id).fetch_optional(&mut **tx).await.map_err(db)?.flatten();
    let request_id = request_id.ok_or(ResourceErrorCode::Conflict)?;
    let request = sqlx::query("select requested_by_principal_id,body::text as body,execution_manifest::text as manifest,dry_run,status,temporal_run_id from template_run_request where id=$1 for update")
        .bind(request_id).fetch_optional(&mut **tx).await.map_err(db)?
        .ok_or(ResourceErrorCode::Conflict)?;
    let run_id = crate::run_journal::lock_step(tx, input.step_id)
        .await
        .map_err(|_| ResourceErrorCode::Conflict)?;
    let attempt = crate::run_journal::lock_attempt(tx, input.step_id, input.attempt)
        .await
        .map_err(|_| ResourceErrorCode::Conflict)?;
    let run = sqlx::query("select r.temporal_run_id,r.temporal_workflow_id,r.workflow_type,r.status,r.cancel_requested_at,r.is_dry_run,s.node_id,s.phase from run r join run_step s on s.run_id=r.id where r.id=$1 and s.id=$2")
        .bind(run_id).bind(input.step_id).fetch_one(&mut **tx).await.map_err(db)?;
    if attempt.get::<String, _>("status") != "running"
        || run.get::<String, _>("temporal_run_id") != temporal
        || run.get::<String, _>("temporal_workflow_id") != format!("template-run-{request_id}")
        || run.get::<String, _>("workflow_type") != crate::template_runs::WORKFLOW_TYPE
        || run.get::<String, _>("status") != "running"
        || run.get::<Option<time::OffsetDateTime>, _>("cancel_requested_at").is_some()
        || run.get::<bool, _>("is_dry_run")
        || run.get::<Option<String>, _>("phase").as_deref() != Some("execution")
        || request.get::<bool, _>("dry_run")
        || !matches!(request.get::<String, _>("status").as_str(), "pending" | "started")
        || request.get::<Option<String>, _>("temporal_run_id").as_deref() != Some(temporal)
    {
        return Err(ResourceErrorCode::Conflict.into());
    }
    let accepted: Option<String> =
        sqlx::query_scalar("select accepted_inputs::text from run_step where id=$1")
            .bind(input.step_id)
            .fetch_one(&mut **tx)
            .await
            .map_err(db)?;
    let accepted: ResourceOperationIntent =
        serde_json::from_str(accepted.as_deref().ok_or(ResourceErrorCode::Conflict)?)
            .map_err(|_| ResourceErrorCode::Conflict)?;
    let accepted_json = serde_json::to_value(&input.intent).map_err(db)?;
    if serde_json::to_value(accepted).map_err(db)? != accepted_json {
        return Err(ResourceErrorCode::Conflict.into());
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
        .ok_or(ResourceErrorCode::Conflict)?;
    let pins: Vec<_> = manifest
        .get("actions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|pin| pin.get("name").and_then(Value::as_str) == Some("resource.plan"))
        .collect();
    if node.get("type").and_then(Value::as_str) != Some("action")
        || node.get("action").and_then(Value::as_str) != Some("resource.plan")
        || !node
            .get("inputs")
            .is_some_and(|authored| matches_authored_literals(authored, &accepted_json))
        || !crate::execution_manifest::is_pinned(&manifest)
        || pins.len() != 1
        || pins[0] != &input.pin
        || action_pin(tx, "resource.plan", None).await? != input.pin
    {
        return Err(ResourceErrorCode::Conflict.into());
    }
    Ok(GraphOrigin {
        run_id,
        actor: request.get("requested_by_principal_id"),
        request_id,
        node_id: node_id.ok_or(ResourceErrorCode::Conflict)?,
        body,
    })
}

// Published schema-guided bindings own expression leaves. Literal target and
// operation choices remain fixed even when an internal caller submits a journal.
fn matches_authored_literals(authored: &Value, accepted: &Value) -> bool {
    match authored {
        Value::String(text) if text.contains("{{") => true,
        Value::Object(fields) => accepted.as_object().is_some_and(|values| {
            fields.iter().all(|(key, value)| {
                values.get(key).is_some_and(|accepted| matches_authored_literals(value, accepted))
            })
        }),
        Value::Array(items) => accepted.as_array().is_some_and(|values| {
            items.len() == values.len()
                && items
                    .iter()
                    .zip(values)
                    .all(|(item, value)| matches_authored_literals(item, value))
        }),
        _ => authored == accepted,
    }
}

async fn fail(
    tx: &mut Tx<'_>,
    id: Uuid,
    code: ResourceErrorCode,
) -> Result<MaterializeProgress, ResourceOperationError> {
    let error = ResourceReadError { code };
    sqlx::query("update resource_operation_intent set status='failed',error=$2::jsonb,completed_at=clock_timestamp() where id=$1 and status='pending'")
        .bind(id).bind(serde_json::to_string(&error).map_err(db)?)
        .execute(&mut **tx).await.map_err(db)?;
    Ok(MaterializeProgress::Failed { operation_id: id, error })
}

async fn observed(
    tx: &mut Tx<'_>,
    actor: Uuid,
    id: Uuid,
    observation_id: Uuid,
) -> Result<Result<Option<ResourceObject>, MaterializeProgress>, ResourceOperationError> {
    let ticket = resources::owned_ticket(tx, actor, observation_id).await?;
    match ticket.status {
        ResourceReadStatus::Queued | ResourceReadStatus::Running => {
            Ok(Err(MaterializeProgress::Pending { operation_id: id }))
        }
        ResourceReadStatus::Failed => {
            let code =
                ticket.error.map_or(ResourceErrorCode::InvalidProviderResponse, |error| error.code);
            Ok(Err(fail(tx, id, code).await?))
        }
        ResourceReadStatus::Succeeded => match ticket.result {
            Some(ResourceReadResult::Object(object)) => Ok(Ok(Some(object))),
            _ => Ok(Err(fail(tx, id, ResourceErrorCode::InvalidProviderResponse).await?)),
        },
    }
}

/// The frozen launch binding and the accepted action's target must be the same
/// object, so one run's plan cannot borrow another request's observation.
fn accepted_context(
    declaration: Option<ResourceLaunchContract>,
    binding: Option<AcceptedResourceContext>,
    intent: &ResourceOperationIntent,
    node_id: &str,
) -> Result<Option<AcceptedResourceContext>, ResourceOperationError> {
    match (declaration, binding) {
        (None, None) => Ok(None),
        (Some(declaration), Some(binding)) => {
            let matches_target = matches!(&intent.target,
                ResourceTarget::Object { r#ref } if launch_context::same_ref(r#ref, binding.observation.reference()));
            if declaration.plan_nodes.iter().any(|id| id == node_id) {
                if !matches_target {
                    return Err(ResourceErrorCode::Conflict.into());
                }
                Ok(Some(binding))
            } else if matches_target {
                Err(ResourceErrorCode::Conflict.into())
            } else {
                Ok(None)
            }
        }
        _ => Err(ResourceErrorCode::Conflict.into()),
    }
}

/// The source, its pinned provider and the request this intent may run now.
struct AdmittedIntent {
    source_id: Uuid,
    source_name: String,
    provider: ProviderPin,
}

/// Load the source provider and prove the caller, its run request and its scope
/// may run this intent, before any operation row exists for it.
async fn admit_intent(
    tx: &mut Tx<'_>,
    auth: &auth::AuthState,
    origin: &GraphOrigin,
    intent: &ResourceOperationIntent,
) -> Result<AdmittedIntent, ResourceOperationError> {
    let source_id = match &intent.target {
        ResourceTarget::Object { r#ref } => r#ref.source_id,
        ResourceTarget::Collection { r#ref } => r#ref.source_id,
    };
    let source_name: String = sqlx::query_scalar("select name from source where id=$1")
        .bind(source_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?
        .ok_or(ResourceErrorCode::NotFound)?;
    let provider = load_provider(tx, &source_name).await?;
    provider.spec.validate_intent(intent)?;
    let request = intent.to_request_without_observation()?;
    let permission =
        provider.spec.operation_permission(&request).ok_or(ResourceErrorCode::Unsupported)?;
    current_authority(tx, auth, origin.actor, permission, false).await?;
    current_request_authority(tx, auth, origin.request_id, origin.actor, permission).await?;
    require_scope(tx, origin.actor, &request).await?;
    Ok(AdmittedIntent { source_id, source_name, provider })
}

/// The exact operation identity a materialization records, used to prove that a
/// resumed row is the one this call would insert.
struct IntentIdentity {
    run_id: Uuid,
    actor: Uuid,
    source_id: Uuid,
    intent: Value,
    provider_pin: Value,
    pin: Value,
    observation_id: Option<Uuid>,
}

impl IntentIdentity {
    /// A stored intent continues only when every frozen column still matches.
    fn matches(&self, row: &sqlx::postgres::PgRow) -> Result<bool, ResourceOperationError> {
        Ok(row.get::<Uuid, _>("run_id") == self.run_id
            && row.get::<Uuid, _>("requested_by_principal_id") == self.actor
            && row.get::<Uuid, _>("source_id") == self.source_id
            && decode::<Value>(row, "intent")? == self.intent
            && decode::<Value>(row, "provider_pin")? == self.provider_pin
            && decode::<Value>(row, "plan_action_pin")? == self.pin
            && self
                .observation_id
                .is_none_or(|id| row.get::<Option<Uuid>, _>("observation_id") == Some(id)))
    }
}

/// The intent row this call continues or inserts.
enum LockedIntent {
    /// The stored intent already failed; its recorded error is the answer.
    Failed(MaterializeProgress),
    Ready {
        id: Uuid,
        observation_id: Option<Uuid>,
    },
}

/// Lock the intent already recorded for this step, or insert the one this call
/// owns together with the read that observes its target.
async fn lock_intent(
    tx: &mut Tx<'_>,
    input: &MaterializeInput,
    origin: &GraphOrigin,
    admission: &AdmittedIntent,
    context: Option<&AcceptedResourceContext>,
) -> Result<LockedIntent, ResourceOperationError> {
    let identity = IntentIdentity {
        run_id: origin.run_id,
        actor: origin.actor,
        source_id: admission.source_id,
        intent: serde_json::to_value(&input.intent).map_err(db)?,
        provider_pin: provider_identity(&admission.provider)?,
        pin: input.pin.clone(),
        observation_id: context.map(|binding| binding.observation_id),
    };
    if context.is_some_and(|binding| binding.provider_pin != identity.provider_pin) {
        return Err(ResourceErrorCode::Conflict.into());
    }
    let previous = sqlx::query("select id,run_id,requested_by_principal_id,source_id,intent::text as intent,provider_pin::text as provider_pin,plan_action_pin::text as plan_action_pin,observation_id,status,error::text as error from resource_operation_intent where step_id=$1 for update")
        .bind(input.step_id).fetch_optional(&mut **tx).await.map_err(db)?;
    if let Some(row) = previous {
        if !identity.matches(&row)? {
            return Err(ResourceErrorCode::Conflict.into());
        }
        let id = row.get("id");
        if row.get::<String, _>("status") == "failed" {
            let error = decode(&row, "error")?;
            return Ok(LockedIntent::Failed(MaterializeProgress::Failed {
                operation_id: id,
                error,
            }));
        }
        return Ok(LockedIntent::Ready { id, observation_id: row.get("observation_id") });
    }
    let id = Uuid::new_v4();
    let observation_id = if let Some(binding) = context {
        Some(binding.observation_id)
    } else {
        submit_observation(tx, origin.actor, admission.source_id, &input.intent).await?
    };
    sqlx::query("insert into resource_operation_intent(id,run_id,step_id,requested_by_principal_id,source_id,intent,provider_pin,plan_action_pin,observation_id) values($1,$2,$3,$4,$5,$6::jsonb,$7::jsonb,$8::jsonb,$9)")
        .bind(id).bind(origin.run_id).bind(input.step_id).bind(origin.actor).bind(admission.source_id)
        .bind(identity.intent.to_string()).bind(identity.provider_pin.to_string()).bind(identity.pin.to_string()).bind(observation_id)
        .execute(&mut **tx).await.map_err(db)?;
    Ok(LockedIntent::Ready { id, observation_id })
}

/// A graph-owned object intent owns the read that observes its target.
async fn submit_observation(
    tx: &mut Tx<'_>,
    actor: Uuid,
    source_id: Uuid,
    intent: &ResourceOperationIntent,
) -> Result<Option<Uuid>, ResourceOperationError> {
    match &intent.target {
        ResourceTarget::Object { r#ref } => Ok(Some(
            resources::submit_owned(
                tx,
                actor,
                source_id,
                &ResourceReadRequest::Get { r#ref: r#ref.clone() },
            )
            .await?
            .id,
        )),
        ResourceTarget::Collection { .. } => Ok(None),
    }
}

/// The accepted object, or the ticket whose live read must still produce it.
enum ObservedObject {
    Object(Option<ResourceObject>),
    Pending(MaterializeProgress),
}

async fn resolve_observation(
    tx: &mut Tx<'_>,
    origin: &GraphOrigin,
    operation_id: Uuid,
    observation_id: Option<Uuid>,
    context: Option<&AcceptedResourceContext>,
) -> Result<ObservedObject, ResourceOperationError> {
    if let Some(binding) = context {
        return Ok(ObservedObject::Object(Some(binding.observation.clone())));
    }
    let Some(read_id) = observation_id else { return Ok(ObservedObject::Object(None)) };
    match observed(tx, origin.actor, operation_id, read_id).await? {
        Ok(object) => Ok(ObservedObject::Object(object)),
        Err(progress) => Ok(ObservedObject::Pending(progress)),
    }
}

/// Record the pre-effect failure, commit it and report it as the progress.
async fn settle_failure(
    mut tx: Tx<'_>,
    id: Uuid,
    code: ResourceErrorCode,
) -> Result<Json<MaterializeProgress>, ResourceOperationError> {
    let progress = fail(&mut tx, id, code).await?;
    tx.commit().await.map_err(db)?;
    Ok(Json(progress))
}

pub(super) async fn materialize(
    State(state): State<InternalState>,
    Path(temporal): Path<String>,
    payload: Result<Json<MaterializeInput>, JsonRejection>,
) -> Result<Json<MaterializeProgress>, ResourceOperationError> {
    let Json(input) = payload.map_err(|_| ResourceErrorCode::InvalidRequest)?;
    let mut tx = state.pool.begin().await.map_err(db)?;
    crate::execution_manifest::lock_publication(&mut tx)
        .await
        .map_err(|_| ResourceErrorCode::Unavailable)?;
    let origin = origin(&mut tx, &temporal, &input).await?;
    let context = accepted_context(
        launch_context::declaration(&origin.body).map_err(|_| ResourceErrorCode::Conflict)?,
        launch_context::load(&mut tx, origin.request_id).await?,
        &input.intent,
        &origin.node_id,
    )?;
    let admission = admit_intent(&mut tx, &state.auth, &origin, &input.intent).await?;
    let (id, observation_id) =
        match lock_intent(&mut tx, &input, &origin, &admission, context.as_ref()).await? {
            LockedIntent::Failed(progress) => {
                tx.commit().await.map_err(db)?;
                return Ok(Json(progress));
            }
            LockedIntent::Ready { id, observation_id } => (id, observation_id),
        };
    let observation =
        match resolve_observation(&mut tx, &origin, id, observation_id, context.as_ref()).await? {
            ObservedObject::Object(object) => object,
            ObservedObject::Pending(progress) => {
                tx.commit().await.map_err(db)?;
                return Ok(Json(progress));
            }
        };
    let request = match admission.provider.spec.materialize_intent(
        &input.intent,
        admission.source_id,
        observation.as_ref(),
    ) {
        Ok(request) => request,
        Err(code) => return settle_failure(tx, id, code).await,
    };
    let caller =
        OperationCaller::from_graph(origin.actor, admission.source_name.clone(), input.step_id);
    let command = ResourcePlanningCommand {
        source_name: admission.source_name,
        request,
        observation: context
            .map_or(ResourceObservation::ExistingTicket(observation_id), |binding| {
                ResourceObservation::AcceptedContext(Box::new(binding))
            }),
        operation_id: Some(id),
        secret_origin: SecretReferenceOrigin::Caller {
            run_form_request_id: Some(origin.request_id),
        },
    };
    let progress = match plan_operation(&mut tx, &state.auth, &caller, &command).await {
        Ok(progress) => progress,
        Err(error) => return settle_failure(tx, id, error.code).await,
    };
    sqlx::query("update resource_operation_intent set status='ready',operation_id=id,completed_at=clock_timestamp() where id=$1 and status='pending'")
        .bind(id).execute(&mut *tx).await.map_err(db)?;
    tx.commit().await.map_err(db)?;
    Ok(Json(MaterializeProgress::Ready {
        receipt: Box::new(ResourcePlanReceipt { operation_id: id, plan: progress.ticket.plan }),
    }))
}

/// A graph-owned plan cannot bypass its run's approval by direct enqueue.
pub(super) async fn check_execution_origin(
    tx: &mut Tx<'_>,
    operation_id: Uuid,
    execution_run: Option<Uuid>,
) -> Result<(), ResourceOperationError> {
    let origin: Option<Uuid> =
        sqlx::query_scalar("select run_id from resource_operation_intent where id=$1")
            .bind(operation_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db)?;
    if origin.is_some() && origin != execution_run {
        return Err(ResourceErrorCode::Conflict.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_intent_literals_remain_pinned_around_typed_bindings() {
        let authored = json!({"operation":"update","required_guarantee":"observed_precondition","values":{"name":{"kind":"string","value":"{{ form.name }}"}}});
        let accepted = json!({"operation":"update","required_guarantee":"observed_precondition","values":{"name":{"kind":"string","value":"Alice"}},"secret_refs":{}});
        assert!(matches_authored_literals(&authored, &accepted));
        let mut changed = accepted;
        changed["required_guarantee"] = json!("backend_atomic");
        assert!(!matches_authored_literals(&authored, &changed));
        changed["required_guarantee"] = json!("observed_precondition");
        changed["values"]["name"]["kind"] = json!("integer");
        assert!(!matches_authored_literals(&authored, &changed));
    }
}

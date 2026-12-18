//! Planning and source-scoped authorization for managed resource operations.

pub(crate) mod access_policy;
pub(crate) mod internal;
pub(crate) mod launch_context;
mod materialization;
pub(crate) mod person_create;

pub(crate) fn internal_router() -> Router<crate::internal::InternalState> {
    internal::router()
}

use axum::{
    Json, Router,
    extract::{
        Path, State,
        rejection::{JsonRejection, PathRejection},
    },
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Postgres, Row as _, Transaction};
use std::collections::BTreeSet;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    AppState, auth,
    rbac::{Guard, SettingsManage, SourcesManage},
    resource_contract::{
        ResourceErrorCode, ResourceGuarantee, ResourceInitialAccountState,
        ResourceOperationRequest, ResourceOperationResult, ResourcePlan, ResourceProviderSpec,
        ResourceReadError, ResourceReadRequest, ResourceReadResult, ResourceTarget,
    },
};

type ApiError = StatusCode;
type Tx<'a> = Transaction<'a, Postgres>;

/// Authority is constructed from a validated server-side guard, never transport data.
pub(crate) struct OperationCaller {
    principal_id: Uuid,
    source_name: String,
    idempotency_key: Option<String>,
}

impl OperationCaller {
    pub(crate) fn from_http(
        guard: &Guard<SourcesManage>,
        source_name: String,
        idempotency_key: Option<String>,
    ) -> Self {
        Self { principal_id: guard.principal_id, source_name, idempotency_key }
    }

    // Call only after the materialization child proves actor, source and step identity.
    fn from_graph(principal_id: Uuid, source_name: String, step_id: Uuid) -> Self {
        Self {
            principal_id,
            source_name,
            idempotency_key: Some(format!("resource-plan:{step_id}")),
        }
    }

    /// Call only after the MCP endpoint authenticated the credential and
    /// proved that its live permission subset covers the tool's operation.
    pub(crate) fn from_agent(
        principal_id: Uuid,
        source_name: String,
        idempotency_key: String,
    ) -> Self {
        Self { principal_id, source_name, idempotency_key: Some(idempotency_key) }
    }
}

pub(crate) struct ResourcePlanningCommand {
    pub(crate) operation_id: Option<Uuid>,
    pub(crate) source_name: String,
    pub(crate) request: ResourceOperationRequest,
    pub(crate) observation: ResourceObservation,
    /// Who selected the request's credential references. Person-create
    /// admission exact-matched its single reference to
    /// `person_create_resource_origin.secret_name` before planning, so that
    /// branch carries its own fact instead of a second check.
    pub(crate) secret_origin: SecretReferenceOrigin,
}

/// The origin of the request's credential references, which decides whether
/// the caller authority of `secrets.manage` applies to them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SecretReferenceOrigin {
    /// The caller named the credentials it wants the provider to use.
    /// `run_form_request_id` is the frozen form request of the graph run that
    /// submitted the intent; HTTP and batch planners have no run and pass
    /// `None`.
    Caller { run_form_request_id: Option<Uuid> },
    /// Person-create admission already bound the one reference to its origin.
    PersonCreateOrigin,
}

pub(crate) enum ResourceObservation {
    ExistingTicket(Option<Uuid>),
    AcceptedContext(Box<launch_context::AcceptedResourceContext>),
}

pub(crate) struct ResourcePlanningProgress {
    pub(crate) ticket: OperationTicket,
}
pub(crate) struct ConfirmedOperation {
    pub(crate) ticket: OperationTicket,
}

#[derive(Debug)]
pub(crate) struct ResourceOperationError {
    pub(crate) code: ResourceErrorCode,
}

impl From<ResourceErrorCode> for ResourceOperationError {
    fn from(code: ResourceErrorCode) -> Self {
        Self { code }
    }
}

impl From<StatusCode> for ResourceOperationError {
    fn from(status: StatusCode) -> Self {
        let code = match status {
            StatusCode::BAD_REQUEST => ResourceErrorCode::InvalidRequest,
            StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED => ResourceErrorCode::PermissionDenied,
            StatusCode::NOT_FOUND => ResourceErrorCode::NotFound,
            StatusCode::CONFLICT => ResourceErrorCode::Conflict,
            StatusCode::UNPROCESSABLE_ENTITY => ResourceErrorCode::Unsupported,
            _ => ResourceErrorCode::Unavailable,
        };
        Self { code }
    }
}

impl IntoResponse for ResourceOperationError {
    fn into_response(self) -> Response {
        let status = match self.code {
            ResourceErrorCode::Unsupported => StatusCode::UNPROCESSABLE_ENTITY,
            ResourceErrorCode::Conflict => StatusCode::CONFLICT,
            ResourceErrorCode::PermissionDenied => StatusCode::FORBIDDEN,
            ResourceErrorCode::NotFound => StatusCode::NOT_FOUND,
            ResourceErrorCode::Unavailable | ResourceErrorCode::Timeout => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            _ => StatusCode::BAD_REQUEST,
        };
        (status, Json(ResourceReadError { code: self.code })).into_response()
    }
}
fn db(_: impl std::fmt::Display) -> ApiError {
    StatusCode::INTERNAL_SERVER_ERROR
}

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/sources/{name}/resources/operations", post(plan))
        .route("/api/sources/{name}/resources/operations/{id}", get(fetch))
        .route("/api/sources/{name}/resources/operations/{id}/execute", post(execute))
        .route(
            "/api/sources/{name}/resources/grants",
            get(grants).put(put_grant).delete(delete_grant),
        )
}

#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceOperationGrant {
    principal_id: Uuid,
    resource_type: String,
    operation: String,
    target: GrantTarget,
    #[serde(default)]
    #[schema(required = true)]
    scope: GrantScope,
    #[serde(default)]
    #[schema(required = true)]
    container_type: String,
    external_ids: Vec<String>,
    attributes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum GrantTarget {
    Object,
    Collection,
}

/// A target row grants one operation on one target; a destination row grants
/// one operation the right to place its object into one container type.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum GrantScope {
    #[default]
    Target,
    Destination,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceGrantSelector {
    principal_id: Uuid,
    resource_type: String,
    operation: String,
    target: GrantTarget,
    #[serde(default)]
    #[schema(required = true)]
    scope: GrantScope,
    #[serde(default)]
    #[schema(required = true)]
    container_type: String,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlanInput {
    request: ResourceOperationRequest,
    idempotency_key: String,
    #[serde(default)]
    observation_id: Option<Uuid>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct OperationTicket {
    pub(crate) id: Uuid,
    source_id: Uuid,
    pub(crate) status: OperationStatus,
    request: ResourceOperationRequest,
    plan: ResourcePlan,
    #[schema(required = true)]
    result: Option<ResourceOperationResult>,
    #[schema(required = true)]
    pub(crate) error: Option<ResourceReadError>,
    #[schema(required = true)]
    temporal_run_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OperationStatus {
    Planned,
    Queued,
    Running,
    Succeeded,
    Failed,
    Unknown,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct OwnedOperationView {
    pub(crate) id: Uuid,
    pub(crate) source_id: Uuid,
    pub(crate) source_name: String,
    pub(crate) target: ResourceTarget,
    pub(crate) operation: String,
    pub(crate) status: OperationStatus,
    pub(crate) guarantee: ResourceGuarantee,
    pub(crate) plan: ResourcePlan,
    pub(crate) result: Option<ResourceOperationResult>,
    pub(crate) temporal_run_id: Option<String>,
    pub(crate) error: Option<ResourceReadError>,
}

fn decode<T: serde::de::DeserializeOwned>(
    row: &sqlx::postgres::PgRow,
    name: &str,
) -> Result<T, ApiError> {
    serde_json::from_str(&row.get::<String, _>(name)).map_err(db)
}
fn ticket(row: &sqlx::postgres::PgRow) -> Result<OperationTicket, ApiError> {
    let status = match row.get::<String, _>("status").as_str() {
        "planned" => OperationStatus::Planned,
        "queued" => OperationStatus::Queued,
        "running" => OperationStatus::Running,
        "succeeded" => OperationStatus::Succeeded,
        "failed" => OperationStatus::Failed,
        "unknown" => OperationStatus::Unknown,
        _ => return Err(StatusCode::INTERNAL_SERVER_ERROR),
    };
    let result: Option<String> = row.get("result");
    let error: Option<String> = row.get("error");
    let request: ResourceOperationRequest = decode(row, "request")?;
    let spec: ResourceProviderSpec = decode(row, "resource_spec")?;
    Ok(OperationTicket {
        id: row.get("id"),
        source_id: row.get("source_id"),
        status,
        request: spec
            .project_operation_request(&request)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
        plan: decode(row, "safe_plan")?,
        result: result.as_deref().map(serde_json::from_str).transpose().map_err(db)?,
        error: error.as_deref().map(serde_json::from_str).transpose().map_err(db)?,
        temporal_run_id: row.get("temporal_run_id"),
    })
}

const TICKET_COLUMNS: &str = "id, source_id, status, request::text as request, safe_plan::text as safe_plan, resource_spec::text as resource_spec, result::text as result, error::text as error, temporal_run_id";

pub(crate) struct ProviderPin {
    pub(crate) source_id: Uuid,
    pub(crate) source_updated_at: time::OffsetDateTime,
    pub(crate) package: String,
    pub(crate) kind: String,
    pub(crate) digest: String,
    pub(crate) spec: ResourceProviderSpec,
    pub(crate) config: Value,
}

pub(crate) async fn load_provider(tx: &mut Tx<'_>, name: &str) -> Result<ProviderPin, ApiError> {
    let provider = load_provider_pin(tx, name).await?;
    if provider.config.get("allow_writes").and_then(Value::as_bool) != Some(true) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(provider)
}

pub(crate) async fn load_provider_pin(
    tx: &mut Tx<'_>,
    name: &str,
) -> Result<ProviderPin, ApiError> {
    load_provider_pin_identity(tx, None, Some(name)).await
}

async fn load_provider_pin_by_id(tx: &mut Tx<'_>, id: Uuid) -> Result<ProviderPin, ApiError> {
    load_provider_pin_identity(tx, Some(id), None).await
}

async fn load_provider_pin_identity(
    tx: &mut Tx<'_>,
    id: Option<Uuid>,
    name: Option<&str>,
) -> Result<ProviderPin, ApiError> {
    let rows = sqlx::query("select s.id, s.updated_at, s.kind, s.config::text as config, m.package, m.content_digest, m.resource_spec::text as spec \
        from source s join plugin_manifest m on m.kind='provider' and m.name=s.kind \
        where (($1::uuid is not null and s.id=$1) or ($1::uuid is null and s.name=$2)) and m.resource_spec is not null for share of s,m")
        .bind(id).bind(name).fetch_all(&mut **tx).await.map_err(db)?;
    let [row] = rows.as_slice() else {
        return Err(StatusCode::NOT_FOUND);
    };
    let config: Value = decode(row, "config")?;
    Ok(ProviderPin {
        source_id: row.get("id"),
        source_updated_at: row.get("updated_at"),
        package: row.get("package"),
        kind: row.get("kind"),
        digest: row.get("content_digest"),
        spec: decode(row, "spec")?,
        config,
    })
}

pub(crate) fn provider_identity(provider: &ProviderPin) -> Result<Value, ApiError> {
    Ok(json!({
        "source_id": provider.source_id,
        "source_updated_at": provider.source_updated_at,
        "package": provider.package,
        "kind": provider.kind,
        "digest": provider.digest,
        "spec": serde_json::to_value(&provider.spec).map_err(db)?,
    }))
}

fn initial_account_state(
    provider: &ProviderPin,
    request: &ResourceOperationRequest,
) -> Result<Option<ResourceInitialAccountState>, ResourceOperationError> {
    let ResourceTarget::Collection { r#ref } = &request.target else {
        return Ok(None);
    };
    if provider.kind != "directory.ldap"
        || r#ref.resource_type != "user"
        || request.operation != "create"
    {
        return Ok(None);
    }
    let policy = provider.config.get("user_create_enabled");
    if provider.config.get("dialect").and_then(Value::as_str) != Some("active_directory") {
        if policy.is_some_and(|value| !value.is_null()) {
            return Err(ResourceErrorCode::Unsupported.into());
        }
        return Ok(None);
    }
    let enabled = policy.and_then(Value::as_bool).ok_or(ResourceErrorCode::Unsupported)?;
    if enabled
        && !request.values.get("password").and_then(Value::as_str).is_some_and(|reference| {
            reference.strip_prefix("secret://").is_some_and(|name| !name.is_empty())
        })
    {
        return Err(ResourceErrorCode::InvalidRequest.into());
    }
    Ok(Some(ResourceInitialAccountState { enabled }))
}

pub(crate) async fn current_authority(
    tx: &mut Tx<'_>,
    auth_state: &auth::AuthState,
    principal: Uuid,
    permission: &str,
    require_run: bool,
) -> Result<(), ApiError> {
    let actor = auth::principal::resolve_principal_authorization(
        &mut **tx,
        auth_state.authorization_context(),
        principal,
    )
    .await
    .map_err(db)?
    .ok_or(StatusCode::FORBIDDEN)?;
    if !actor.holds("sources.manage")
        || !actor.holds(permission)
        || (require_run && !actor.holds("runs.start"))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(())
}

async fn current_request_authority(
    tx: &mut Tx<'_>,
    auth_state: &auth::AuthState,
    request_id: Uuid,
    principal: Uuid,
    permission: &str,
) -> Result<(), ApiError> {
    let actor = auth::principal::resolve_request_authorization(
        tx,
        auth_state.authorization_context(),
        request_id,
    )
    .await
    .map_err(db)?
    .ok_or(StatusCode::FORBIDDEN)?;
    if actor.principal_id != principal
        || !actor.holds("sources.manage")
        || !actor.holds("runs.start")
        || !actor.holds(permission)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(())
}

fn target_scope(target: &ResourceTarget) -> (&str, &str, Option<&str>, Uuid) {
    match target {
        ResourceTarget::Object { r#ref } => {
            ("object", &r#ref.resource_type, Some(&r#ref.external_id), r#ref.source_id)
        }
        ResourceTarget::Collection { r#ref } => {
            ("collection", &r#ref.resource_type, None, r#ref.source_id)
        }
    }
}

/// One grant row this admission has to read, resolved before any row lock.
struct ScopeKey<'a> {
    scope: &'a str,
    resource_type: &'a str,
    container_type: &'a str,
    target: &'a str,
    external_id: Option<&'a str>,
    attributes: Vec<&'a str>,
}

/// Every grant row of one admission in a single deterministic order.
///
/// The target row and the destination row are independent keys of the same
/// source and operation. `(scope, resource type, container type, target kind,
/// external id)` is a total order for them, and `scope` sorts the destination
/// row first because `'destination' < 'target'`. Share locks are compatible
/// with each other today; the sort keeps that safe if a future writer takes a
/// conflicting mode, and it never upgrades a row that was already read under a
/// shared lock.
fn scope_keys(request: &ResourceOperationRequest) -> Vec<ScopeKey<'_>> {
    let (target, kind, external_id, _) = target_scope(&request.target);
    let mut keys = vec![ScopeKey {
        scope: "target",
        resource_type: kind,
        container_type: "",
        target,
        external_id,
        attributes: request.values.keys().map(String::as_str).collect(),
    }];
    if let Some(destination) = &request.destination {
        keys.push(ScopeKey {
            scope: "destination",
            resource_type: kind,
            container_type: &destination.parent.resource_type,
            target: "object",
            external_id: Some(destination.parent.external_id.as_str()),
            attributes: Vec::new(),
        });
    }
    keys.sort_by(|left, right| {
        (left.scope, left.resource_type, left.container_type, left.target, left.external_id).cmp(&(
            right.scope,
            right.resource_type,
            right.container_type,
            right.target,
            right.external_id,
        ))
    });
    keys
}

/// The destination container needs its own destination scope on the parent
/// identity, next to the ordinary target scope.
pub(crate) async fn require_scope(
    tx: &mut Tx<'_>,
    actor: Uuid,
    request: &ResourceOperationRequest,
) -> Result<(), ApiError> {
    let (_, _, _, source_id) = target_scope(&request.target);
    if request
        .destination
        .as_ref()
        .is_some_and(|destination| destination.parent.source_id != source_id)
    {
        // Admission already requires one source; a stored request that disagrees
        // is corrupt, not a different scope.
        return Err(StatusCode::CONFLICT);
    }
    for key in scope_keys(request) {
        require_scope_key(tx, actor, source_id, &request.operation, key).await?;
    }
    Ok(())
}

/// One admission's grant row: the key to read plus the actor and operation that
/// must own it.
async fn require_scope_key(
    tx: &mut Tx<'_>,
    actor: Uuid,
    source_id: Uuid,
    operation: &str,
    key: ScopeKey<'_>,
) -> Result<(), ApiError> {
    let ScopeKey { scope, resource_type, container_type, target, external_id, attributes } = key;
    let row = sqlx::query("select external_ids, attributes from resource_operation_grant where principal_id=$1 and source_id=$2 and resource_type=$3 and operation=$4 and target=$5 and scope=$6 and container_type=$7 for share")
        .bind(actor).bind(source_id).bind(resource_type).bind(operation).bind(target).bind(scope).bind(container_type).fetch_optional(&mut **tx).await.map_err(db)?
        .ok_or(StatusCode::FORBIDDEN)?;
    let ids: Vec<String> = row.get("external_ids");
    let granted: Vec<String> = row.get("attributes");
    if !scope_keys_allow(external_id, &ids, &granted, attributes.iter().copied()) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(())
}

/// A credential reference is an act of the stored-credential lifecycle. Only
/// the descriptor's declared secret channels name one, and the row behind a
/// name decides the authority:
///
/// - a global credential requires `secrets.manage` at this moment;
/// - a run form secret owned by this operation's run needs no operator
///   authority;
/// - any other owner, including a person request or another run, is refused.
///
/// Every refusal is `permission_denied`, so a refusal never reveals whether the
/// name exists. Person-create admission already bound its one reference to the
/// origin and never reaches this check.
/// Credential names the accepted run input snapshot binds to its
/// schema-declared secret form fields, but only for a run with a proven
/// scheduled origin. The proof is `schedule_id` plus `fire_key` on the frozen
/// request row; both are immutable, and schedule deletion does not clear them.
async fn scheduled_snapshot_secrets(
    tx: &mut Tx<'_>,
    request_id: Uuid,
) -> Result<BTreeSet<String>, ApiError> {
    let row = sqlx::query(
        "select variables, execution_manifest, schedule_id, fire_key from template_run_request where id=$1",
    )
    .bind(request_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?;
    let Some(row) = row else {
        return Ok(BTreeSet::new());
    };
    let scheduled = row.get::<Option<Uuid>, _>("schedule_id").is_some()
        && row.get::<Option<String>, _>("fire_key").is_some_and(|key| !key.trim().is_empty());
    if !scheduled {
        return Ok(BTreeSet::new());
    }
    let variables: Value = row.get("variables");
    let manifest: Value = row.get("execution_manifest");
    Ok(crate::secrets::snapshot_secret_references(&variables, &manifest))
}

async fn authorize_secret_references(
    tx: &mut Tx<'_>,
    auth_state: &auth::AuthState,
    principal: Uuid,
    spec: &ResourceProviderSpec,
    request: &ResourceOperationRequest,
    origin: SecretReferenceOrigin,
) -> Result<(), ApiError> {
    let SecretReferenceOrigin::Caller { run_form_request_id } = origin else {
        return Ok(());
    };
    let spec = serde_json::to_value(spec).map_err(db)?;
    let names: Vec<String> =
        crate::secrets::declared_request_secrets(&spec, request).into_iter().collect();
    if names.is_empty() {
        return Ok(());
    }
    let rows = sqlx::query(
        "select name, payload_owner_request_id, person_create_owner_request_id from secret where name = any($1)",
    )
    .bind(&names)
    .fetch_all(&mut **tx)
    .await
    .map_err(db)?;
    if rows.len() != names.len() {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut needs_secrets_manage = false;
    let scheduled = match run_form_request_id {
        Some(request_id) => scheduled_snapshot_secrets(tx, request_id).await?,
        None => BTreeSet::new(),
    };
    for row in &rows {
        let name: String = row.get("name");
        if row.get::<Option<Uuid>, _>("person_create_owner_request_id").is_some() {
            return Err(StatusCode::FORBIDDEN);
        }
        match row.get::<Option<Uuid>, _>("payload_owner_request_id") {
            None => {
                // An ownerless credential is lawful only through the accepted
                // scheduled input snapshot; a bare global name needs the
                // stored-credential authority.
                if !scheduled.contains(&name) {
                    needs_secrets_manage = true;
                }
            }
            Some(owner) if Some(owner) == run_form_request_id => {}
            Some(_) => return Err(StatusCode::FORBIDDEN),
        }
    }
    if needs_secrets_manage {
        current_authority(tx, auth_state, principal, "secrets.manage", false).await?;
        if let Some(request_id) = run_form_request_id {
            current_request_authority(tx, auth_state, request_id, principal, "secrets.manage")
                .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
fn scope_allows(
    external_id: Option<&str>,
    ids: &[String],
    attributes: &[String],
    request: &ResourceOperationRequest,
    parent_ids: &[String],
) -> bool {
    scope_keys_allow(external_id, ids, attributes, request.values.keys().map(String::as_str))
        && request.destination.as_ref().is_none_or(|destination| {
            scope_keys_allow(
                Some(destination.parent.external_id.as_str()),
                parent_ids,
                &[],
                std::iter::empty::<&str>(),
            )
        })
}

fn scope_keys_allow<'a>(
    external_id: Option<&str>,
    ids: &[String],
    attributes: &[String],
    mut requested: impl Iterator<Item = &'a str>,
) -> bool {
    external_id.is_none_or(|id| ids.iter().any(|allowed| allowed == id))
        && requested.all(|name| attributes.iter().any(|allowed| allowed == name))
}

async fn action_pin(tx: &mut Tx<'_>, name: &str, package: Option<&str>) -> Result<Value, ApiError> {
    let rows = sqlx::query("select name, package, content_digest, inputs_schema::text as inputs_schema, outputs_schema::text as outputs_schema, form_check, undo from plugin_manifest where kind='action' and name=$1 for share")
        .bind(name).fetch_all(&mut **tx).await.map_err(db)?;
    let [row] = rows.as_slice() else {
        return Err(StatusCode::CONFLICT);
    };
    let found_package: String = row.get("package");
    if package.is_some_and(|expected| expected != found_package) || row.get::<bool, _>("form_check")
    {
        return Err(StatusCode::CONFLICT);
    }
    let inputs_text: Option<String> = row.get("inputs_schema");
    let outputs_text: Option<String> = row.get("outputs_schema");
    let inputs: Value =
        serde_json::from_str(inputs_text.as_deref().ok_or(StatusCode::CONFLICT)?).map_err(db)?;
    let outputs: Value =
        serde_json::from_str(outputs_text.as_deref().ok_or(StatusCode::CONFLICT)?).map_err(db)?;
    if !inputs.is_object() || !outputs.is_object() {
        return Err(StatusCode::CONFLICT);
    }
    let undo = if let Some(undo_name) = row.get::<Option<String>, _>("undo") {
        let rows = sqlx::query("select name,package,content_digest,inputs_schema::text as inputs_schema,outputs_schema::text as outputs_schema,form_check from plugin_manifest where kind='action' and name=$1 for share")
            .bind(&undo_name).fetch_all(&mut **tx).await.map_err(db)?;
        let [undo_row] = rows.as_slice() else {
            return Err(StatusCode::CONFLICT);
        };
        let undo_inputs: Option<String> = undo_row.get("inputs_schema");
        let undo_outputs: Option<String> = undo_row.get("outputs_schema");
        let undo_inputs: Value =
            serde_json::from_str(undo_inputs.as_deref().ok_or(StatusCode::CONFLICT)?)
                .map_err(db)?;
        let undo_outputs: Value =
            serde_json::from_str(undo_outputs.as_deref().ok_or(StatusCode::CONFLICT)?)
                .map_err(db)?;
        if !undo_inputs.is_object() || !undo_outputs.is_object() {
            return Err(StatusCode::CONFLICT);
        }
        json!({"name":undo_name, "package":undo_row.get::<String,_>("package"), "content_digest":undo_row.get::<String,_>("content_digest"), "inputs_schema":undo_inputs, "outputs_schema":undo_outputs, "form_check":undo_row.get::<bool,_>("form_check")})
    } else {
        Value::Null
    };
    Ok(
        json!({"name": name, "package": found_package, "content_digest": row.get::<String,_>("content_digest"), "inputs_schema": inputs, "outputs_schema": outputs, "form_check": false, "undo": undo}),
    )
}

async fn observation(
    tx: &mut Tx<'_>,
    id: Option<Uuid>,
    actor: Uuid,
    provider: &ProviderPin,
    request: &ResourceOperationRequest,
) -> Result<Option<crate::resource_contract::ResourceObject>, ApiError> {
    if matches!(&request.target, ResourceTarget::Collection { .. }) {
        if id.is_some() {
            return Err(StatusCode::BAD_REQUEST);
        }
        return Ok(None);
    }
    let id = id.ok_or(StatusCode::BAD_REQUEST)?;
    let ResourceTarget::Object { r#ref } = &request.target else {
        return Err(StatusCode::BAD_REQUEST);
    };
    observed_get(tx, id, actor, provider, r#ref).await.map(Some)
}

async fn observed_get(
    tx: &mut Tx<'_>,
    id: Uuid,
    actor: Uuid,
    provider: &ProviderPin,
    r#ref: &crate::resource_contract::ResourceRef,
) -> Result<crate::resource_contract::ResourceObject, ApiError> {
    let row = sqlx::query("select request::text as request, result::text as result from resource_read_request where id=$1 and source_id=$2 and requested_by_principal_id=$3 and status='succeeded' and source_updated_at=$4 and provider_kind=$5 and content_digest=$6 for share")
        .bind(id).bind(provider.source_id).bind(actor).bind(provider.source_updated_at).bind(&provider.kind).bind(&provider.digest)
        .fetch_optional(&mut **tx).await.map_err(db)?.ok_or(StatusCode::BAD_REQUEST)?;
    let observed_request: ResourceReadRequest = decode(&row, "request")?;
    let ResourceReadRequest::Get { r#ref: observed_ref } = observed_request else {
        return Err(StatusCode::BAD_REQUEST);
    };
    if observed_ref.source_id != r#ref.source_id
        || observed_ref.resource_type != r#ref.resource_type
        || observed_ref.external_id != r#ref.external_id
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut result = decode::<ResourceReadResult>(&row, "result")?;
    provider
        .spec
        .sanitize_read_result(&ResourceReadRequest::Get { r#ref: r#ref.clone() }, &mut result)
        .map_err(|_| StatusCode::CONFLICT)?;
    match result {
        ResourceReadResult::Object(object) => Ok(object),
        _ => Err(StatusCode::BAD_REQUEST),
    }
}

async fn authorize_operation(
    tx: &mut Tx<'_>,
    auth_state: &auth::AuthState,
    row: &sqlx::postgres::PgRow,
) -> Result<(ProviderPin, ResourceOperationRequest, Value, Value), ApiError> {
    let source: Uuid = row.get("source_id");
    let name: String = sqlx::query_scalar("select name from source where id=$1")
        .bind(source)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?
        .ok_or(StatusCode::CONFLICT)?;
    let provider = load_provider(tx, &name).await?;
    let request: ResourceOperationRequest = decode(row, "request")?;
    let principal: Uuid = row.get("requested_by_principal_id");
    let permission = provider.spec.operation_permission(&request).ok_or(StatusCode::FORBIDDEN)?;
    current_authority(tx, auth_state, principal, permission, true).await?;
    let run_request = run_form_request_id(tx, row).await?;
    if let Some(request_id) = run_request {
        current_request_authority(tx, auth_state, request_id, principal, permission).await?;
    }
    require_scope(tx, principal, &request).await?;
    // `person_create_resource_origin` is the existing owner of the person
    // binding, so one cheap existence read decides which reference class this
    // operation belongs to; the origin row itself is not needed here.
    let person_origin: bool = sqlx::query_scalar(
        "select exists(select 1 from person_create_resource_origin where operation_id=$1)",
    )
    .bind(row.get::<Uuid, _>("id"))
    .fetch_one(&mut **tx)
    .await
    .map_err(db)?;
    let caller = if person_origin {
        SecretReferenceOrigin::PersonCreateOrigin
    } else {
        SecretReferenceOrigin::Caller { run_form_request_id: run_request }
    };
    authorize_secret_references(tx, auth_state, principal, &provider.spec, &request, caller)
        .await?;
    let action: Value = decode(row, "action_pin")?;
    let wrapper: Value = decode(row, "wrapper_pin")?;
    let action_name = action.get("name").and_then(Value::as_str).ok_or(StatusCode::CONFLICT)?;
    let spec: Value = decode(row, "resource_spec")?;
    if row.get::<time::OffsetDateTime, _>("source_updated_at") != provider.source_updated_at
        || row.get::<String, _>("provider_package") != provider.package
        || row.get::<String, _>("provider_kind") != provider.kind
        || row.get::<String, _>("content_digest") != provider.digest
        || serde_json::to_value(&provider.spec).map_err(db)? != spec
        || action_pin(tx, action_name, Some(&provider.package)).await? != action
        || action_pin(tx, "resource.execute", None).await? != wrapper
    {
        return Err(StatusCode::CONFLICT);
    }
    Ok((provider, request, action, wrapper))
}

/// The frozen form request of the run that owns this operation, if any.
///
/// A bound or running operation records its Temporal identity on the row; a
/// graph-owned operation that has not reached that write yet is still
/// identified by its immutable `resource_operation_intent.run_id`. An operation
/// with no run has no form request, so this is `None`.
async fn run_form_request_id(
    tx: &mut Tx<'_>,
    row: &sqlx::postgres::PgRow,
) -> Result<Option<Uuid>, ApiError> {
    Ok(sqlx::query_scalar(
        "select r.template_run_request_id from run r \
         where (r.temporal_run_id=$1 and r.temporal_workflow_id=$2) \
            or r.id=(select i.run_id from resource_operation_intent i where i.operation_id=$3) \
         limit 1",
    )
    .bind(row.get::<Option<String>, _>("temporal_run_id"))
    .bind(row.get::<Option<String>, _>("temporal_workflow_id"))
    .bind(row.get::<Uuid, _>("id"))
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?
    .flatten())
}

// Lock order is publication -> source/provider -> batch (when applicable) -> operation.
// This acquires no batch lock; batch attachment itself serializes on the operation row.
async fn lock_source_provider(tx: &mut Tx<'_>, source_id: Uuid) -> Result<(), ApiError> {
    let kind: String = sqlx::query_scalar("select kind from source where id=$1 for share")
        .bind(source_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?
        .ok_or(StatusCode::NOT_FOUND)?;
    sqlx::query("select 1 from plugin_manifest where kind='provider' and name=$1 for share")
        .bind(kind)
        .fetch_all(&mut **tx)
        .await
        .map_err(db)?;
    Ok(())
}

async fn lock_source_provider_by_name(tx: &mut Tx<'_>, name: &str) -> Result<(), ApiError> {
    let source_id: Uuid = sqlx::query_scalar("select id from source where name=$1")
        .bind(name)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?
        .ok_or(StatusCode::NOT_FOUND)?;
    lock_source_provider(tx, source_id).await
}

// Must be a separate READ COMMITTED statement after the operation row lock.
async fn require_batch_admission(tx: &mut Tx<'_>, operation_id: Uuid) -> Result<(), ApiError> {
    let allowed: bool = sqlx::query_scalar("select resource_batch_operation_admission_allowed($1)")
        .bind(operation_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;
    if !allowed {
        return Err(StatusCode::CONFLICT);
    }
    Ok(())
}

#[utoipa::path(post, path="/api/sources/{name}/resources/operations", tag="sources", security(("session"=[])), params(("name"=String, Path)), request_body=PlanInput, responses((status=201, body=OperationTicket),(status=400, body=ResourceReadError),(status=403, body=ResourceReadError),(status=404, body=ResourceReadError),(status=409, body=ResourceReadError),(status=422, body=ResourceReadError),(status=503, body=ResourceReadError)))]
pub(crate) async fn plan(
    State(state): State<AppState>,
    guard: Guard<SourcesManage>,
    Path(name): Path<String>,
    payload: Result<Json<PlanInput>, JsonRejection>,
) -> Result<(StatusCode, Json<OperationTicket>), ResourceOperationError> {
    let Json(input) =
        payload.map_err(|_| ResourceOperationError::from(ResourceErrorCode::InvalidRequest))?;
    let caller = OperationCaller::from_http(&guard, name.clone(), Some(input.idempotency_key));
    let command = ResourcePlanningCommand {
        operation_id: None,
        source_name: name,
        request: input.request,
        observation: ResourceObservation::ExistingTicket(input.observation_id),
        secret_origin: SecretReferenceOrigin::Caller { run_form_request_id: None },
    };
    let mut tx = state.pool.begin().await.map_err(db)?;
    let progress = plan_operation(&mut tx, &state.auth, &caller, &command).await?;
    tx.commit().await.map_err(db)?;
    Ok((StatusCode::CREATED, Json(progress.ticket)))
}

/// Everything one plan call needs besides the transaction and the actor.
struct PlanCall<'a> {
    caller: &'a OperationCaller,
    input: &'a ResourcePlanningCommand,
    key: &'a str,
    observation_id: Option<Uuid>,
}

/// The ticket of an older plan with this principal's idempotency key, if any.
async fn replay_plan(
    tx: &mut Transaction<'_, Postgres>,
    auth: &auth::AuthState,
    call: &PlanCall<'_>,
    provider: &ProviderPin,
) -> Result<Option<ResourcePlanningProgress>, ResourceOperationError> {
    let query = format!(
        "select {TICKET_COLUMNS}, observation_id from resource_operation where requested_by_principal_id=$1 and idempotency_key=$2"
    );
    // Only the fixed TICKET_COLUMNS constant is interpolated; values are bound.
    let Some(row) = sqlx::query(sqlx::AssertSqlSafe(query))
        .bind(call.caller.principal_id)
        .bind(call.key)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?
    else {
        return Ok(None);
    };
    let saved: Value = decode(&row, "request")?;
    if !same_intent(
        row.get("source_id"),
        provider.source_id,
        row.get("observation_id"),
        call.observation_id,
        &saved,
        &serde_json::to_value(&call.input.request).map_err(db)?,
    ) || call.input.operation_id.is_some_and(|id| id != row.get::<Uuid, _>("id"))
    {
        return Err(ResourceErrorCode::Conflict.into());
    }
    let permission =
        provider.spec.operation_permission(&call.input.request).ok_or(StatusCode::FORBIDDEN)?;
    current_authority(tx, auth, call.caller.principal_id, permission, false).await?;
    require_scope(tx, call.caller.principal_id, &call.input.request).await?;
    authorize_secret_references(
        tx,
        auth,
        call.caller.principal_id,
        &provider.spec,
        &call.input.request,
        call.input.secret_origin,
    )
    .await?;
    let ticket = ticket(&row)?;
    Ok(Some(ResourcePlanningProgress { ticket }))
}

/// Pin the provider action and the wrapper, then reserve the operation row.
async fn insert_planned_operation(
    tx: &mut Transaction<'_, Postgres>,
    call: &PlanCall<'_>,
    provider: &ProviderPin,
    action: &str,
    plan: &ResourcePlan,
) -> Result<ResourcePlanningProgress, ResourceOperationError> {
    let provider_action_pin = action_pin(tx, action, Some(&provider.package)).await?;
    if provider_action_pin["content_digest"].as_str() != Some(provider.digest.as_str())
        || provider_action_pin["inputs_schema"]["x-urm-resource-action"] != true
    {
        return Err(ResourceErrorCode::Conflict.into());
    }
    let wrapper = action_pin(tx, "resource.execute", None).await?;
    let request_json = serde_json::to_string(&call.input.request).map_err(db)?;
    let plan_json = serde_json::to_string(plan).map_err(db)?;
    let spec_json = serde_json::to_string(&provider.spec).map_err(db)?;
    let query = format!(
        "insert into resource_operation (id,requested_by_principal_id,source_id,request,idempotency_key,observation_id,safe_plan,source_updated_at,provider_package,provider_kind,content_digest,resource_spec,action_pin,wrapper_pin) values ($14,$1,$2,$3::jsonb,$4,$5,$6::jsonb,$7,$8,$9,$10,$11::jsonb,$12::jsonb,$13::jsonb) returning {TICKET_COLUMNS}"
    );
    // Only the fixed TICKET_COLUMNS constant is interpolated; values are bound.
    let row = sqlx::query(sqlx::AssertSqlSafe(query))
        .bind(call.caller.principal_id)
        .bind(provider.source_id)
        .bind(request_json)
        .bind(call.key)
        .bind(call.observation_id)
        .bind(plan_json)
        .bind(provider.source_updated_at)
        .bind(&provider.package)
        .bind(&provider.kind)
        .bind(&provider.digest)
        .bind(spec_json)
        .bind(provider_action_pin.to_string())
        .bind(wrapper.to_string())
        .bind(call.input.operation_id.unwrap_or_else(Uuid::new_v4))
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;
    let ticket = ticket(&row)?;
    Ok(ResourcePlanningProgress { ticket })
}

pub(crate) async fn plan_operation(
    tx: &mut Transaction<'_, Postgres>,
    auth: &auth::AuthState,
    caller: &OperationCaller,
    input: &ResourcePlanningCommand,
) -> Result<ResourcePlanningProgress, ResourceOperationError> {
    let key = caller.idempotency_key.as_deref().ok_or(ResourceErrorCode::InvalidRequest)?;
    if caller.source_name != input.source_name {
        return Err(ResourceErrorCode::InvalidRequest.into());
    }
    let observation_id = match &input.observation {
        ResourceObservation::ExistingTicket(id) => *id,
        ResourceObservation::AcceptedContext(context) => Some(context.observation_id),
    };
    if !(1..=128).contains(&key.chars().count()) {
        return Err(ResourceErrorCode::InvalidRequest.into());
    }
    crate::execution_manifest::lock_publication(tx)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("resource-operation:{}:{}", caller.principal_id, key))
        .execute(&mut **tx)
        .await
        .map_err(db)?;
    let provider = load_provider(tx, &input.source_name).await?;
    if input.request.required_guarantee == ResourceGuarantee::ObservedWrite
        && provider.config.get("allow_observed_writes").and_then(Value::as_bool) != Some(true)
    {
        return Err(ResourceErrorCode::Unsupported.into());
    }
    if let ResourceObservation::AcceptedContext(context) = &input.observation
        && context.provider_pin != provider_identity(&provider)?
    {
        return Err(ResourceErrorCode::Conflict.into());
    }
    let call = PlanCall { caller, input, key, observation_id };
    if let Some(progress) = replay_plan(tx, auth, &call, &provider).await? {
        return Ok(progress);
    }
    let observed = match &input.observation {
        ResourceObservation::ExistingTicket(_) => {
            observation(tx, observation_id, caller.principal_id, &provider, &input.request).await?
        }
        ResourceObservation::AcceptedContext(context) => Some(context.observation.clone()),
    };
    let (action, permission, mut safe_plan) = provider
        .spec
        .plan_operation(&input.request, provider.source_id, observed.as_ref())
        .map_err(ResourceOperationError::from)?;
    current_authority(tx, auth, caller.principal_id, &permission, false).await?;
    require_scope(tx, caller.principal_id, &input.request).await?;
    // Before any provider pin, plan row or observation is written: a refused
    // reference leaves the intent unreserved.
    authorize_secret_references(
        tx,
        auth,
        caller.principal_id,
        &provider.spec,
        &input.request,
        input.secret_origin,
    )
    .await?;
    safe_plan.initial_account_state = initial_account_state(&provider, &input.request)?;
    insert_planned_operation(tx, &call, &provider, &action, &safe_plan).await
}

fn same_intent(
    saved_source: Uuid,
    requested_source: Uuid,
    saved_observation: Option<Uuid>,
    requested_observation: Option<Uuid>,
    saved: &Value,
    requested: &Value,
) -> bool {
    saved_source == requested_source
        && saved_observation == requested_observation
        && saved == requested
}

/// Read only an actor-owned operation; all returned values are already projected.
pub(crate) async fn owned_ticket(
    tx: &mut Transaction<'_, Postgres>,
    principal: Uuid,
    source_name: &str,
    id: Uuid,
) -> Result<OwnedOperationView, ResourceOperationError> {
    let owned: Option<Uuid> = sqlx::query_scalar("select id from resource_operation where id=$1 and requested_by_principal_id=$2 and source_id=(select id from source where name=$3)")
        .bind(id).bind(principal).bind(source_name).fetch_optional(&mut **tx).await.map_err(db)?;
    if owned.is_none() {
        return Err(ResourceErrorCode::NotFound.into());
    }
    internal::expire(tx, Some(id)).await?;
    let row = owned_ticket_row(tx, principal, source_name, id).await?;
    Ok(safe_view(ticket(&row)?, source_name))
}

fn safe_view(ticket: OperationTicket, source_name: &str) -> OwnedOperationView {
    OwnedOperationView {
        id: ticket.id,
        source_id: ticket.source_id,
        source_name: source_name.to_owned(),
        target: ticket.request.target,
        operation: ticket.request.operation,
        status: ticket.status,
        guarantee: ticket.plan.guarantee,
        plan: ticket.plan,
        result: ticket.result,
        temporal_run_id: ticket.temporal_run_id,
        error: ticket.error,
    }
}

async fn owned_ticket_row(
    tx: &mut Tx<'_>,
    principal: Uuid,
    source_name: &str,
    id: Uuid,
) -> Result<sqlx::postgres::PgRow, ApiError> {
    let query = format!(
        "select {TICKET_COLUMNS} from resource_operation where id=$1 and requested_by_principal_id=$2 and source_id=(select id from source where name=$3)"
    );
    // Only the fixed TICKET_COLUMNS constant is interpolated; values are bound.
    sqlx::query(sqlx::AssertSqlSafe(query))
        .bind(id)
        .bind(principal)
        .bind(source_name)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?
        .ok_or(StatusCode::NOT_FOUND)
}

#[utoipa::path(get, path="/api/sources/{name}/resources/operations/{id}", operation_id="get_resource_operation", tag="sources", security(("session"=[])), params(("name"=String, Path),("id"=Uuid, Path)), responses((status=200, body=OperationTicket),(status=403),(status=404)))]
pub(crate) async fn fetch(
    State(state): State<AppState>,
    guard: Guard<SourcesManage>,
    Path((name, id)): Path<(String, Uuid)>,
) -> Result<Json<OperationTicket>, ApiError> {
    let mut tx = state.pool.begin().await.map_err(db)?;
    owned_ticket(&mut tx, guard.principal_id, &name, id).await.map_err(|error| {
        match error.code {
            ResourceErrorCode::NotFound => StatusCode::NOT_FOUND,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        }
    })?;
    let row = owned_ticket_row(&mut tx, guard.principal_id, &name, id).await?;
    let ticket = ticket(&row)?;
    tx.commit().await.map_err(db)?;
    Ok(Json(ticket))
}

#[utoipa::path(post, path="/api/sources/{name}/resources/operations/{id}/execute", tag="sources", security(("session"=[])), params(("name"=String, Path),("id"=Uuid, Path)), responses((status=202, body=OperationTicket),(status=403, body=ResourceReadError),(status=404, body=ResourceReadError),(status=409, body=ResourceReadError),(status=503, body=ResourceReadError)))]
pub(crate) async fn execute(
    State(state): State<AppState>,
    guard: Guard<SourcesManage>,
    path: Result<Path<(String, Uuid)>, PathRejection>,
) -> Result<(StatusCode, Json<OperationTicket>), ResourceOperationError> {
    let Path((name, id)) =
        path.map_err(|_| ResourceOperationError::from(ResourceErrorCode::InvalidRequest))?;
    let caller = OperationCaller::from_http(&guard, name, None);
    let mut tx = state.pool.begin().await.map_err(db)?;
    let confirmed = confirm_operation(&mut tx, &state.auth, &caller, id).await?;
    crate::wakeups::notify_dispatch(&mut tx, crate::wakeups::TOPIC_RESOURCE_OPERATIONS)
        .await
        .map_err(db)?;
    tx.commit().await.map_err(db)?;
    state.wakeups.publish_dispatch(crate::wakeups::TOPIC_RESOURCE_OPERATIONS);
    Ok((StatusCode::ACCEPTED, Json(confirmed.ticket)))
}

pub(crate) async fn confirm_operation(
    tx: &mut Transaction<'_, Postgres>,
    auth: &auth::AuthState,
    caller: &OperationCaller,
    operation_id: Uuid,
) -> Result<ConfirmedOperation, ResourceOperationError> {
    enqueue_owned(tx, auth, caller.principal_id, &caller.source_name, operation_id).await?;
    let row = owned_ticket_row(tx, caller.principal_id, &caller.source_name, operation_id).await?;
    Ok(ConfirmedOperation { ticket: ticket(&row)? })
}

/// Confirm one owned operation. Caller supplies an already verified actor.
pub(crate) async fn enqueue_owned(
    tx: &mut Transaction<'_, Postgres>,
    auth: &auth::AuthState,
    principal: Uuid,
    source_name: &str,
    operation_id: Uuid,
) -> Result<OwnedOperationView, ResourceOperationError> {
    enqueue_with_person_origin(tx, auth, principal, source_name, operation_id, None).await
}

async fn enqueue_with_person_origin(
    tx: &mut Transaction<'_, Postgres>,
    auth: &auth::AuthState,
    principal: Uuid,
    source_name: &str,
    operation_id: Uuid,
    origin: Option<&person_create::VerifiedPersonCreateOrigin>,
) -> Result<OwnedOperationView, ResourceOperationError> {
    crate::execution_manifest::lock_publication(tx)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    lock_source_provider_by_name(tx, source_name).await?;
    person_create::check_person_execution_origin(tx, operation_id, origin).await?;
    if origin.is_some() {
        person_create::authorize_person_effect(tx, auth, operation_id).await?;
    }
    let query = format!(
        "select {TICKET_COLUMNS}, requested_by_principal_id, source_updated_at, provider_package, provider_kind, content_digest, temporal_workflow_id, action_pin::text as action_pin, wrapper_pin::text as wrapper_pin from resource_operation where id=$1 and source_id=(select id from source where name=$2) and requested_by_principal_id=$3 for update"
    );
    // Only the fixed TICKET_COLUMNS constant is interpolated; values are bound.
    let row = sqlx::query(sqlx::AssertSqlSafe(query))
        .bind(operation_id)
        .bind(source_name)
        .bind(principal)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?
        .ok_or(StatusCode::NOT_FOUND)?;
    require_batch_admission(tx, operation_id).await?;
    authorize_operation(tx, auth, &row).await?;
    materialization::check_execution_origin(tx, operation_id, None).await?;
    if origin.is_some() && !matches!(row.get::<String, _>("status").as_str(), "planned" | "queued")
    {
        return Err(ResourceErrorCode::Conflict.into());
    }
    if row.get::<String, _>("status") == "planned" {
        sqlx::query("update resource_operation set status='queued', updated_at=clock_timestamp() where id=$1 and status='planned'")
            .bind(operation_id).execute(&mut **tx).await.map_err(db)?;
    }
    owned_ticket(tx, principal, source_name, operation_id).await
}

/// Validate a new plan against a known non-applied retryable failure. Values,
/// target, operation and guarantee cannot change; observation/version may refresh.
pub(crate) async fn validate_retry_replacement(
    tx: &mut Transaction<'_, Postgres>,
    auth: &auth::AuthState,
    principal: Uuid,
    source_name: &str,
    previous: Uuid,
    replacement: Uuid,
) -> Result<OwnedOperationView, ResourceOperationError> {
    if previous == replacement {
        return Err(ResourceErrorCode::Conflict.into());
    }
    crate::execution_manifest::lock_publication(tx)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    lock_source_provider_by_name(tx, source_name).await?;
    person_create::check_person_execution_origin(tx, previous, None).await?;
    person_create::check_person_execution_origin(tx, replacement, None).await?;
    let query = format!(
        "select {TICKET_COLUMNS}, lease_id, execution_step_id, requested_by_principal_id, source_updated_at, provider_package, provider_kind, content_digest, temporal_workflow_id, action_pin::text as action_pin, wrapper_pin::text as wrapper_pin from resource_operation where id = any($1) and source_id=(select id from source where name=$2) and requested_by_principal_id=$3 order by id for update"
    );
    // The only interpolated fragment is the fixed TICKET_COLUMNS constant.
    let rows = sqlx::query(sqlx::AssertSqlSafe(query))
        .bind(vec![previous, replacement])
        .bind(source_name)
        .bind(principal)
        .fetch_all(&mut **tx)
        .await
        .map_err(db)?;
    let old = rows
        .iter()
        .find(|row| row.get::<Uuid, _>("id") == previous)
        .ok_or(StatusCode::NOT_FOUND)?;
    let new = rows
        .iter()
        .find(|row| row.get::<Uuid, _>("id") == replacement)
        .ok_or(StatusCode::NOT_FOUND)?;
    let error: Option<String> = old.get("error");
    let code = error
        .as_deref()
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .and_then(|value| value.get("code").and_then(Value::as_str).map(str::to_owned));
    let previous_planned = old.get::<String, _>("status") == "planned";
    let failed_retryable = old.get::<String, _>("status") == "failed"
        && matches!(code.as_deref(), Some("conflict" | "unavailable" | "timeout"))
        && !(matches!(code.as_deref(), Some("unavailable" | "timeout"))
            && old.get::<Option<Uuid>, _>("lease_id").is_some());
    if (!previous_planned && !failed_retryable)
        || new.get::<String, _>("status") != "planned"
        || new.get::<Option<Uuid>, _>("lease_id").is_some()
        || old.get::<Option<Uuid>, _>("execution_step_id").is_some()
        || new.get::<Option<Uuid>, _>("execution_step_id").is_some()
    {
        return Err(ResourceErrorCode::Conflict.into());
    }
    // Origin cannot be detached by replacing a graph-owned operation.
    materialization::check_execution_origin(tx, previous, None).await?;
    materialization::check_execution_origin(tx, replacement, None).await?;
    if previous_planned {
        let touched: bool = sqlx::query_scalar("select exists(select 1 from resource_object_effect_guard where operation_id=$1) or exists(select 1 from resource_batch_attempt a join resource_batch_round_member m on m.attempt_id=a.id and m.batch_id=a.batch_id and m.item_id=a.item_id where a.operation_id=$1 and m.admission='admitted')")
            .bind(previous).fetch_one(&mut **tx).await.map_err(db)?;
        if old.get::<Option<Uuid>, _>("lease_id").is_some() || touched {
            return Err(ResourceErrorCode::Conflict.into());
        }
    }
    let replacement_touched: bool = sqlx::query_scalar("select exists(select 1 from resource_object_effect_guard where operation_id=$1) or exists(select 1 from resource_batch_attempt a join resource_batch_round_member m on m.attempt_id=a.id and m.batch_id=a.batch_id and m.item_id=a.item_id where a.operation_id=$1 and m.admission='admitted')")
        .bind(replacement).fetch_one(&mut **tx).await.map_err(db)?;
    if replacement_touched {
        return Err(ResourceErrorCode::Conflict.into());
    }
    let old_request: ResourceOperationRequest = decode(old, "request")?;
    let new_request: ResourceOperationRequest = decode(new, "request")?;
    if !same_retry_intent(&old_request, &new_request).map_err(db)?
        || decode::<Value>(old, "resource_spec")? != decode::<Value>(new, "resource_spec")?
        || old.get::<time::OffsetDateTime, _>("source_updated_at")
            != new.get::<time::OffsetDateTime, _>("source_updated_at")
        || ["provider_package", "provider_kind", "content_digest"]
            .iter()
            .any(|field| old.get::<String, _>(*field) != new.get::<String, _>(*field))
        || decode::<Value>(old, "action_pin")? != decode::<Value>(new, "action_pin")?
        || decode::<Value>(old, "wrapper_pin")? != decode::<Value>(new, "wrapper_pin")?
    {
        return Err(ResourceErrorCode::Conflict.into());
    }
    authorize_operation(tx, auth, new).await?;
    owned_ticket(tx, principal, source_name, replacement).await
}

fn same_retry_intent(
    old: &ResourceOperationRequest,
    new: &ResourceOperationRequest,
) -> Result<bool, serde_json::Error> {
    Ok(serde_json::to_value(&old.target)? == serde_json::to_value(&new.target)?
        && old.operation == new.operation
        && old.required_guarantee == new.required_guarantee
        && old.values == new.values
        && old.destination == new.destination)
}

/// Target and destination rows are independent keys: both halves must agree.
fn valid_scope_key(scope: GrantScope, target: &GrantTarget, container_type: &str) -> bool {
    match scope {
        GrantScope::Target => container_type.is_empty(),
        GrantScope::Destination => {
            *target == GrantTarget::Object && crate::resource_contract::valid_name(container_type)
        }
    }
}

fn valid_grant(rule: &ResourceOperationGrant) -> bool {
    use std::collections::HashSet;
    let unique = |items: &[String]| items.iter().collect::<HashSet<_>>().len() == items.len();
    crate::resource_contract::valid_name(&rule.resource_type)
        && crate::resource_contract::valid_name(&rule.operation)
        && rule.external_ids.len() <= 128
        && rule.attributes.len() <= 128
        && unique(&rule.external_ids)
        && unique(&rule.attributes)
        && rule.attributes.iter().all(|name| crate::resource_contract::valid_name(name))
        && rule.external_ids.iter().all(|id| (1..=2048).contains(&id.chars().count()))
        && match rule.target {
            GrantTarget::Object => !rule.external_ids.is_empty(),
            GrantTarget::Collection => rule.external_ids.is_empty(),
        }
        && valid_scope_key(rule.scope, &rule.target, &rule.container_type)
        && (rule.scope != GrantScope::Destination || rule.attributes.is_empty())
}

#[utoipa::path(get, path="/api/sources/{name}/resources/grants", tag="sources", security(("session"=[])), params(("name"=String, Path)), responses((status=200, body=[ResourceOperationGrant]),(status=403),(status=404)))]
pub(crate) async fn grants(
    State(state): State<AppState>,
    _guard: Guard<SettingsManage>,
    Path(name): Path<String>,
) -> Result<Json<Vec<ResourceOperationGrant>>, ApiError> {
    let id: Uuid = sqlx::query_scalar("select id from source where name=$1")
        .bind(name)
        .fetch_optional(&state.pool)
        .await
        .map_err(db)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let rows = sqlx::query("select principal_id,resource_type,operation,target,scope,container_type,external_ids,attributes from resource_operation_grant where source_id=$1 order by principal_id,resource_type,operation,target,scope,container_type")
        .bind(id).fetch_all(&state.pool).await.map_err(db)?;
    let rules = rows
        .iter()
        .map(|row| -> Result<_, ApiError> {
            Ok(ResourceOperationGrant {
                principal_id: row.get("principal_id"),
                resource_type: row.get("resource_type"),
                operation: row.get("operation"),
                target: match row.get::<String, _>("target").as_str() {
                    "object" => GrantTarget::Object,
                    "collection" => GrantTarget::Collection,
                    _ => return Err(StatusCode::INTERNAL_SERVER_ERROR),
                },
                scope: match row.get::<String, _>("scope").as_str() {
                    "target" => GrantScope::Target,
                    "destination" => GrantScope::Destination,
                    _ => return Err(StatusCode::INTERNAL_SERVER_ERROR),
                },
                container_type: row.get("container_type"),
                external_ids: row.get("external_ids"),
                attributes: row.get("attributes"),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Json(rules))
}

#[utoipa::path(put, path="/api/sources/{name}/resources/grants", tag="sources", security(("session"=[])), params(("name"=String, Path)), request_body=ResourceOperationGrant, responses((status=204),(status=400),(status=403),(status=404)))]
pub(crate) async fn put_grant(
    State(state): State<AppState>,
    guard: Guard<SettingsManage>,
    Path(name): Path<String>,
    Json(rule): Json<ResourceOperationGrant>,
) -> Result<StatusCode, ApiError> {
    if !valid_grant(&rule) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut tx = state.pool.begin().await.map_err(db)?;
    crate::execution_manifest::lock_publication(&mut tx)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let provider = load_provider_pin(&mut tx, &name).await?;
    let source_id = provider.source_id;
    let principal: Option<Uuid> =
        sqlx::query_scalar("select id from principal where id=$1 for share")
            .bind(rule.principal_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?;
    if principal.is_none() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let target = match rule.target {
        GrantTarget::Object => "object",
        GrantTarget::Collection => "collection",
    };
    let scope = match rule.scope {
        GrantScope::Target => "target",
        GrantScope::Destination => "destination",
    };
    let eligible = match rule.scope {
        GrantScope::Target => provider.spec.grant_eligible(
            &rule.resource_type,
            &rule.operation,
            target,
            &rule.attributes,
        ),
        GrantScope::Destination => provider.spec.destination_grant_eligible(
            &rule.resource_type,
            &rule.operation,
            &rule.container_type,
        ),
    };
    if !eligible {
        return Err(StatusCode::BAD_REQUEST);
    }
    if rule.scope == GrantScope::Target
        && provider.spec.reference_grant_eligible(&rule.resource_type, &rule.operation)
    {
        action_pin(&mut tx, &rule.operation, None).await?;
    }
    let audit_target = format!(
        "{source_id}:{}:{}:{}:{target}:{scope}:{}",
        rule.principal_id, rule.resource_type, rule.operation, rule.container_type
    );
    sqlx::query("insert into resource_operation_grant (principal_id,source_id,resource_type,operation,target,scope,container_type,external_ids,attributes) values ($1,$2,$3,$4,$5,$6,$7,$8,$9) on conflict (principal_id,source_id,resource_type,operation,target,scope,container_type) do update set external_ids=excluded.external_ids,attributes=excluded.attributes")
        .bind(rule.principal_id).bind(source_id).bind(&rule.resource_type).bind(&rule.operation).bind(target).bind(scope).bind(&rule.container_type).bind(&rule.external_ids).bind(&rule.attributes).execute(&mut *tx).await.map_err(db)?;
    crate::secrets::insert_audit_event(
        &mut tx,
        guard.principal_id,
        "resource.grant.set",
        &audit_target,
    )
    .await
    .map_err(db)?;
    tx.commit().await.map_err(db)?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(delete, path="/api/sources/{name}/resources/grants", tag="sources", security(("session"=[])), params(("name"=String, Path)), request_body=ResourceGrantSelector, responses((status=204),(status=400),(status=403),(status=404)))]
pub(crate) async fn delete_grant(
    State(state): State<AppState>,
    guard: Guard<SettingsManage>,
    Path(name): Path<String>,
    Json(selector): Json<ResourceGrantSelector>,
) -> Result<StatusCode, ApiError> {
    if !crate::resource_contract::valid_name(&selector.resource_type)
        || !crate::resource_contract::valid_name(&selector.operation)
        || !valid_scope_key(selector.scope, &selector.target, &selector.container_type)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut tx = state.pool.begin().await.map_err(db)?;
    let source: Uuid = sqlx::query_scalar("select id from source where name=$1 for share")
        .bind(name)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let target = match selector.target {
        GrantTarget::Object => "object",
        GrantTarget::Collection => "collection",
    };
    let scope = match selector.scope {
        GrantScope::Target => "target",
        GrantScope::Destination => "destination",
    };
    let audit_target = format!(
        "{source}:{}:{}:{}:{target}:{scope}:{}",
        selector.principal_id, selector.resource_type, selector.operation, selector.container_type
    );
    let deleted = sqlx::query("delete from resource_operation_grant where source_id=$1 and principal_id=$2 and resource_type=$3 and operation=$4 and target=$5 and scope=$6 and container_type=$7")
        .bind(source).bind(selector.principal_id).bind(selector.resource_type).bind(selector.operation).bind(target).bind(scope).bind(selector.container_type).execute(&mut *tx).await.map_err(db)?;
    if deleted.rows_affected() > 0 {
        crate::secrets::insert_audit_event(
            &mut tx,
            guard.principal_id,
            "resource.grant.deleted",
            &audit_target,
        )
        .await
        .map_err(db)?;
    }
    tx.commit().await.map_err(db)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owned_view_never_exposes_request_values() {
        let source = Uuid::from_u128(1);
        let request: ResourceOperationRequest = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"immutable"}},
            "operation":"edit", "required_guarantee":"backend_atomic", "values":{"secret":"private-value"}
        })).unwrap();
        let plan: ResourcePlan = serde_json::from_value(json!({
            "guarantee":"backend_atomic", "allowed_attributes":[], "preconditions":{},
            "serialization":"urm_object", "limitations":[], "changes":[]
        }))
        .unwrap();
        let ticket = OperationTicket {
            id: Uuid::new_v4(),
            source_id: source,
            status: OperationStatus::Planned,
            request,
            plan,
            result: None,
            error: None,
            temporal_run_id: None,
        };
        let text = serde_json::to_string(&safe_view(ticket, "example")).unwrap();
        assert!(!text.contains("private-value"));
        assert!(!text.contains("values"));
    }

    #[test]
    fn replacement_allows_fresh_version_but_not_changed_intent() {
        let old: ResourceOperationRequest = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":Uuid::nil(),"resource_type":"user","external_id":"one"}},
            "operation":"edit", "required_guarantee":"backend_atomic", "values":{"name":"a"}, "preconditions":{"version":"one"}
        })).unwrap();
        let mut replacement = old.clone();
        replacement.preconditions.version = Some("two".into());
        assert!(same_retry_intent(&old, &replacement).unwrap());
        replacement.values.insert("name".into(), json!("b"));
        assert!(!same_retry_intent(&old, &replacement).unwrap());
        replacement.values = old.values.clone();
        replacement.operation = "delete".into();
        assert!(!same_retry_intent(&old, &replacement).unwrap());
    }

    #[test]
    fn planning_errors_map_to_safe_statuses() {
        for (code, expected) in [
            (ResourceErrorCode::Unsupported, StatusCode::UNPROCESSABLE_ENTITY),
            (ResourceErrorCode::Conflict, StatusCode::CONFLICT),
            (ResourceErrorCode::PermissionDenied, StatusCode::FORBIDDEN),
            (ResourceErrorCode::InvalidRequest, StatusCode::BAD_REQUEST),
            (ResourceErrorCode::NotFound, StatusCode::NOT_FOUND),
            (ResourceErrorCode::Unavailable, StatusCode::SERVICE_UNAVAILABLE),
        ] {
            assert_eq!(ResourceOperationError::from(code).into_response().status(), expected);
        }
        let error = ResourceOperationError::from(StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            serde_json::to_value(ResourceReadError { code: error.code }).unwrap(),
            json!({"code":"unavailable"})
        );
    }

    #[test]
    fn idempotency_compares_source_observation_and_intent() {
        let source = Uuid::from_u128(1);
        let observation = Some(Uuid::from_u128(2));
        let request = json!({"operation":"edit", "values":{"title":"A"}});
        assert!(same_intent(source, source, observation, observation, &request, &request));
        assert!(!same_intent(
            source,
            Uuid::from_u128(3),
            observation,
            observation,
            &request,
            &request
        ));
        assert!(!same_intent(source, source, observation, None, &request, &request));
        assert!(!same_intent(
            source,
            source,
            observation,
            observation,
            &request,
            &json!({"operation":"edit", "values":{"title":"B"}})
        ));
    }

    #[test]
    fn scope_is_exact_for_object_and_attributes() {
        let request: ResourceOperationRequest = serde_json::from_value(json!({"target":{"kind":"object","ref":{"source_id":Uuid::nil(),"resource_type":"user","external_id":"id-1"}},"operation":"edit","required_guarantee":"backend_atomic","values":{"title":"new"}})).unwrap();
        let ids = ["id-1".to_owned()];
        let titles = ["title".to_owned()];
        assert!(scope_allows(Some("id-1"), &ids, &titles, &request, &[]));
        assert!(!scope_allows(Some("id-2"), &ids, &titles, &request, &[]));
        assert!(!scope_allows(Some("id-1"), &ids, &[], &request, &[]));
    }

    #[test]
    fn destination_parent_needs_its_own_object_scope() {
        let source = Uuid::from_u128(1);
        let request: ResourceOperationRequest = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},
            "operation":"move", "required_guarantee":"backend_atomic", "values":{"title":"new"},
            "destination":{"parent":{"source_id":source,"resource_type":"group","external_id":"group-1"},"name":"new"}
        }))
        .unwrap();
        let ids = ["id-1".to_owned()];
        let titles = ["title".to_owned()];
        assert!(scope_allows(Some("id-1"), &ids, &titles, &request, &["group-1".to_owned()]));
        assert!(!scope_allows(Some("id-1"), &ids, &titles, &request, &["group-2".to_owned()]));
        assert!(!scope_allows(Some("id-1"), &ids, &titles, &request, &[]));
    }

    /// One scope key projected to the fields the order depends on.
    type OrderedKey<'a> = (&'a str, &'a str, &'a str, &'a str, Option<&'a str>);

    fn ordered_keys(request: &ResourceOperationRequest) -> Vec<OrderedKey<'_>> {
        scope_keys(request)
            .iter()
            .map(|key| {
                (key.scope, key.resource_type, key.container_type, key.target, key.external_id)
            })
            .collect()
    }

    #[test]
    fn destination_scope_keys_use_one_deterministic_order() {
        let source = Uuid::from_u128(1);
        let request: ResourceOperationRequest = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},
            "operation":"move","required_guarantee":"backend_atomic","values":{"title":"new"},
            "destination":{"parent":{"source_id":source,"resource_type":"group","external_id":"group-1"},"name":"new"}
        }))
        .unwrap();
        let keys = scope_keys(&request);
        let ordered = ordered_keys(&request);
        assert_eq!(
            ordered,
            vec![
                ("destination", "user", "group", "object", Some("group-1")),
                ("target", "user", "", "object", Some("id-1")),
            ]
        );
        assert_eq!(keys[0].attributes, Vec::<&str>::new());
        assert_eq!(keys[1].attributes, ["title"]);
        let same_type: ResourceOperationRequest = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},
            "operation":"move","required_guarantee":"backend_atomic","values":{"title":"new"},
            "destination":{"parent":{"source_id":source,"resource_type":"user","external_id":"id-2"},"name":"new"}
        }))
        .unwrap();
        let ordered = ordered_keys(&same_type);
        assert_eq!(
            ordered,
            vec![
                ("destination", "user", "user", "object", Some("id-2")),
                ("target", "user", "", "object", Some("id-1")),
            ]
        );
        let plain: ResourceOperationRequest = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},
            "operation":"edit","required_guarantee":"backend_atomic","values":{"title":"new"}
        }))
        .unwrap();
        assert_eq!(scope_keys(&plain).len(), 1);
        assert_eq!(scope_keys(&plain)[0].scope, "target");
    }

    #[test]
    fn collection_grants_cannot_carry_object_ids() {
        let mut rule = ResourceOperationGrant {
            principal_id: Uuid::nil(),
            resource_type: "user".into(),
            operation: "create".into(),
            target: GrantTarget::Collection,
            scope: GrantScope::Target,
            container_type: String::new(),
            external_ids: vec![],
            attributes: vec!["title".into()],
        };
        assert!(valid_grant(&rule));
        rule.external_ids.push("id-1".into());
        assert!(!valid_grant(&rule));
    }

    #[test]
    fn destination_grants_are_a_separate_key_from_target_grants() {
        let target = ResourceOperationGrant {
            principal_id: Uuid::nil(),
            resource_type: "user".into(),
            operation: "move".into(),
            target: GrantTarget::Object,
            scope: GrantScope::Target,
            container_type: String::new(),
            external_ids: vec!["user-1".into()],
            attributes: vec![],
        };
        assert!(valid_grant(&target));
        let destination = ResourceOperationGrant {
            scope: GrantScope::Destination,
            container_type: "ou".into(),
            external_ids: vec!["ou-1".into()],
            ..target.clone()
        };
        assert!(valid_grant(&destination));
        for invalid in [
            ResourceOperationGrant { container_type: "ou".into(), ..target.clone() },
            ResourceOperationGrant { container_type: String::new(), ..destination.clone() },
            ResourceOperationGrant { container_type: "OU".into(), ..destination.clone() },
            ResourceOperationGrant {
                target: GrantTarget::Collection,
                external_ids: vec![],
                ..destination.clone()
            },
            ResourceOperationGrant { target: GrantTarget::Collection, ..destination.clone() },
            ResourceOperationGrant { attributes: vec!["login".into()], ..destination.clone() },
            ResourceOperationGrant { external_ids: vec![], ..destination.clone() },
        ] {
            assert!(!valid_grant(&invalid), "{invalid:?}");
        }
        assert_eq!(serde_json::to_value(&destination).unwrap()["scope"], json!("destination"));
        assert_eq!(serde_json::to_value(&target).unwrap()["scope"], json!("target"));
        assert_eq!(serde_json::to_value(&destination).unwrap()["container_type"], json!("ou"));
        let legacy: ResourceOperationGrant = serde_json::from_value(json!({
            "principal_id":Uuid::nil(),"resource_type":"user","operation":"edit","target":"object",
            "external_ids":["user-1"],"attributes":[]
        }))
        .unwrap();
        assert_eq!(legacy.scope, GrantScope::Target);
        assert_eq!(legacy.container_type, "");
    }
}

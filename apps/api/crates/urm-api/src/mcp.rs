//! MCP Streamable HTTP endpoint (URM-271).
//!
//! One Bearer-authenticated JSON-RPC surface at `POST /api/v1/mcp`:
//! `initialize`, `ping`, `tools/list` and `tools/call`. The tool catalogue is the
//! provider-declared resource-operation subset, filtered by the credential's
//! live permission intersection; a call plans and confirms one
//! `resource_operation` in a single transaction, so the worker still pulls the
//! queue and this process never calls a provider directly.
//!
//! No session or cookie path exists here: the only credential is the Bearer
//! API token of [`crate::auth::token`].

mod native;

use std::collections::BTreeMap;
use std::time::Duration;

use axum::{
    Json, Router,
    extract::{State, rejection::JsonRejection},
    http::{StatusCode, header::ALLOW},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{PgPool, Row as _};
use tracing::warn;
use uuid::Uuid;

use crate::{
    AppState,
    auth::{principal::PrincipalAuthorization, token::BearerCredential},
    resource_contract::{
        ResourceCollectionRef, ResourceDestination, ResourceErrorCode, ResourceGuarantee,
        ResourceOperationRequest, ResourcePreconditions, ResourceProviderSpec, ResourceReadRequest,
        ResourceRef, ResourceTarget,
    },
    resource_operations::{
        OperationCaller, ResourceObservation, ResourceOperationError, ResourcePlanningCommand,
        SecretReferenceOrigin, confirm_operation, plan_operation,
    },
    resources::submit_owned,
};

/// JSON-RPC / MCP protocol version this endpoint speaks.
const PROTOCOL_VERSION: &str = "2025-06-18";

/// JSON-RPC `Invalid Request`.
const INVALID_REQUEST: i32 = -32600;
/// JSON-RPC `Method not found`.
const METHOD_NOT_FOUND: i32 = -32601;
/// JSON-RPC `Invalid params`.
const INVALID_PARAMS: i32 = -32602;
/// JSON-RPC `Parse error`.
const PARSE_ERROR: i32 = -32700;
/// JSON-RPC `Internal error`.
const INTERNAL_ERROR: i32 = -32603;

pub(crate) fn router() -> Router<AppState> {
    // axum answers an unmatched method on a registered path with 405 itself,
    // but not with the `Allow` header this surface promises, so `GET` is routed
    // explicitly to `method_not_allowed`.
    Router::new().route("/api/v1/mcp", post(rpc).get(method_not_allowed))
}

#[utoipa::path(
    get,
    path = "/api/v1/mcp",
    tag = "auth",
    description = "MCP Streamable HTTP is POST-only; GET (SSE) is not offered by this MVP.",
    responses(
        (status = 405, description = "Only POST is accepted; the response carries `Allow: POST`"),
    )
)]
pub(crate) async fn method_not_allowed() -> Response {
    (StatusCode::METHOD_NOT_ALLOWED, [(ALLOW, "POST")], "MCP endpoint accepts JSON-RPC POST only")
        .into_response()
}

#[utoipa::path(
    post,
    path = "/api/v1/mcp",
    tag = "auth",
    security(("bearer" = [])),
    description = "One JSON-RPC 2.0 request: initialize, ping, tools/list or tools/call. \
        A request without `id` is a notification and answers 202.",
    responses(
        (status = 200, description = "JSON-RPC response envelope; transport errors use 401"),
        (status = 202, description = "Notification accepted"),
        (status = 401, description = "Missing or unusable Bearer API token"),
    )
)]
pub(crate) async fn rpc(
    State(state): State<AppState>,
    credential: BearerCredential,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let authorization = credential.authorization();
    let Ok(Json(body)) = payload else {
        return rpc_error(&Value::Null, PARSE_ERROR, "parse error", None);
    };
    let Some(request) = body.as_object() else {
        return rpc_error(&Value::Null, INVALID_REQUEST, "request must be an object", None);
    };
    if request.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return rpc_error(&Value::Null, INVALID_REQUEST, "jsonrpc must be \"2.0\"", None);
    }
    let Some(id) = request.get("id") else {
        // A JSON-RPC notification carries no `id` and expects no body.
        return StatusCode::ACCEPTED.into_response();
    };
    let (Value::String(_) | Value::Number(_) | Value::Null) = id else {
        return rpc_error(
            &Value::Null,
            INVALID_REQUEST,
            "id must be a string, number or null",
            None,
        );
    };
    let id = id.clone();
    let Some(method) = request.get("method").and_then(Value::as_str) else {
        return rpc_error(&id, INVALID_REQUEST, "method must be a string", None);
    };
    match method {
        "initialize" => rpc_result(&id, &initialize_result()),
        "ping" => rpc_result(&id, &json!({})),
        "tools/list" => {
            let tools = match catalog(&state.pool, authorization).await {
                Ok(tools) => tools,
                Err(error) => return failure_response(&id, internal(error)),
            };
            let mut wire: Vec<Value> = tools.iter().map(tool_wire).collect();
            wire.extend(native::catalog(authorization));
            rpc_result(&id, &json!({ "tools": wire }))
        }
        "tools/call" => {
            let outcome = match request.get("params").and_then(Value::as_object) {
                Some(params) => call_tool(&state, authorization, params).await,
                None => Err(RpcFailure::invalid("params must be an object")),
            };
            match outcome {
                Ok(result) => rpc_result(&id, &result),
                Err(failure) => failure_response(&id, failure),
            }
        }
        _ => rpc_error(&id, METHOD_NOT_FOUND, "method not found", None),
    }
}

fn initialize_result() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": { "name": "urm", "version": env!("CARGO_PKG_VERSION") },
    })
}

fn tool_wire(tool: &McpTool) -> Value {
    json!({
        "name": tool.name,
        "description": tool.description,
        "inputSchema": tool.input_schema,
    })
}

fn rpc_result(id: &Value, result: &Value) -> Response {
    Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response()
}

fn rpc_error(id: &Value, code: i32, message: &str, data: Option<Value>) -> Response {
    failure_response(id, RpcFailure { code, message: message.to_owned(), data })
}

fn failure_response(id: &Value, failure: RpcFailure) -> Response {
    let mut error = json!({ "code": failure.code, "message": failure.message });
    if let Some(data) = failure.data {
        error["data"] = data;
    }
    Json(json!({ "jsonrpc": "2.0", "id": id, "error": error })).into_response()
}

/// One catalogue entry: a provider operation this credential may invoke.
struct McpTool {
    name: String,
    description: String,
    kind: String,
    resource_type: String,
    operation: String,
    collection: bool,
    guarantee: ResourceGuarantee,
    read: bool,
    input_schema: Value,
}

#[derive(sqlx::FromRow)]
struct ResourceGrant {
    kind: String,
    resource_type: String,
    operation: String,
    target: String,
    destination: Option<String>,
}

impl ResourceGrant {
    fn allows(
        &self,
        kind: &str,
        spec: &ResourceProviderSpec,
        op: &crate::resource_contract::McpOperation<'_>,
    ) -> bool {
        self.kind == kind
            && self.resource_type == op.resource_type
            && self.operation == op.name
            && self.target == if op.collection { "collection" } else { "object" }
            && (!op.destination_required
                || self.destination.as_deref().is_some_and(|parent| {
                    spec.destination_grant_eligible(op.resource_type, op.name, parent)
                }))
    }
}

async fn resource_grants(
    pool: &PgPool,
    authorization: &PrincipalAuthorization,
) -> Result<Vec<ResourceGrant>, sqlx::Error> {
    sqlx::query_as(
        "select distinct s.kind,g.resource_type,g.operation,g.target,d.container_type as destination
         from source s join resource_operation_grant g on g.source_id=s.id
         left join resource_operation_grant d on d.source_id=g.source_id and d.principal_id=g.principal_id
           and d.resource_type=g.resource_type and d.operation=g.operation and d.scope='destination'
           and d.target='object' and cardinality(d.external_ids)>0
         where s.config->'allow_writes'='true'::jsonb and g.principal_id=$1 and g.scope='target' and g.container_type=''
         and (g.target='collection' or cardinality(g.external_ids)>0)",
    ).bind(authorization.principal_id).fetch_all(pool).await
}

/// Builds the catalogue from usable sources and the caller's effective grants.
async fn catalog(
    pool: &PgPool,
    authorization: &PrincipalAuthorization,
) -> Result<Vec<McpTool>, sqlx::Error> {
    let rows = sqlx::query(
        "select m.name, m.resource_spec::text as resource_spec from plugin_manifest m \
         where m.kind='provider' and m.resource_spec is not null \
         and exists (select 1 from source s where s.kind=m.name) \
         and (select count(*) from plugin_manifest p where p.kind='provider' and p.name=m.name and p.resource_spec is not null)=1 \
         order by m.name, m.package",
    )
    .fetch_all(pool)
    .await?;
    let grants = resource_grants(pool, authorization).await?;
    let mut tools: BTreeMap<String, McpTool> = BTreeMap::new();
    for row in rows {
        let kind: String = row.get("name");
        let spec_json: String = row.get("resource_spec");
        let Ok(spec) = serde_json::from_str::<ResourceProviderSpec>(&spec_json) else {
            // A stored spec that does not parse cannot be executed either: the
            // manifest save gate rejects it before it reaches this table, so a
            // malformed row is skipped instead of failing the whole listing.
            warn!(%kind, "provider manifest resource_spec does not parse; skipped by MCP");
            continue;
        };
        for operation in spec.resource_managed_operations() {
            if !authorization.holds(operation.permission)
                || !grants.iter().any(|grant| grant.allows(&kind, &spec, &operation))
            {
                continue;
            }
            let name = format!(
                "resource_{}_{}_{}",
                kind.replace('.', "_"),
                operation.resource_type,
                operation.name
            );
            tools.entry(name.clone()).or_insert_with(|| McpTool {
                name,
                description: format!("{}: {} ({kind})", operation.title, operation.name),
                kind: kind.clone(),
                resource_type: operation.resource_type.to_owned(),
                operation: operation.name.to_owned(),
                collection: operation.collection,
                guarantee: operation.guarantee,
                read: false,
                input_schema: input_schema(operation.collection, operation.destination_required),
            });
        }
        if authorization.holds("sources.manage") {
            add_read_tools(&mut tools, &spec, &kind);
        }
    }
    Ok(tools.into_values().collect())
}

fn add_read_tools(tools: &mut BTreeMap<String, McpTool>, spec: &ResourceProviderSpec, kind: &str) {
    for (resource_type, title) in spec.readable_resource_types() {
        let name = format!("resource_{}_{}_get", kind.replace('.', "_"), resource_type);
        tools.entry(name.clone()).or_insert_with(|| McpTool {
            name,
            description: format!("{title}: get one live resource ({kind})"),
            kind: kind.to_owned(),
            resource_type: resource_type.to_owned(),
            operation: "get".to_owned(),
            collection: false,
            guarantee: ResourceGuarantee::ReadOnly,
            read: true,
            input_schema: input_schema(false, false),
        });
    }
}

fn input_schema(collection: bool, destination_required: bool) -> Value {
    let mut required = vec!["source_name"];
    if !collection {
        required.push("ref");
    }
    if destination_required {
        required.push("destination");
    }
    json!({
        "type": "object",
        "properties": {
            "source_name": {
                "type": "string",
                "description": "Name of the configured source the operation runs against.",
            },
            "observation_id": {
                "type": "string",
                "format": "uuid",
                "description": "Existing observation to plan against, when one exists.",
            },
            "ref": {
                "type": "object",
                "properties": { "external_id": { "type": "string" } },
                "required": ["external_id"],
            },
            "values": { "type": "object" },
            "preconditions": { "type": "object" },
            "version": {
                "type": "string",
                "description": "Observed version; folded into preconditions.version.",
            },
            "destination": {
                "type": "object",
                "properties": {
                    "parent_external_id": { "type": "string" },
                    "parent_resource_type": { "type": "string", "default": "ou" },
                    "name": { "type": "string" },
                },
                "required": ["parent_external_id", "name"],
            },
        },
        "required": required,
    })
}

/// One refused tool call, already classified as a JSON-RPC error.
struct RpcFailure {
    code: i32,
    message: String,
    data: Option<Value>,
}

impl RpcFailure {
    fn invalid(message: impl Into<String>) -> Self {
        Self { code: INVALID_PARAMS, message: message.into(), data: None }
    }
}

fn internal(error: impl std::fmt::Display) -> RpcFailure {
    warn!(%error, "MCP request failed");
    RpcFailure { code: INTERNAL_ERROR, message: "internal error".to_owned(), data: None }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DestinationArguments {
    parent_external_id: String,
    #[serde(default = "default_parent_resource_type")]
    parent_resource_type: String,
    name: String,
}

fn default_parent_resource_type() -> String {
    "ou".to_owned()
}

/// `tools/call` arguments after shape validation; provider semantics stay with
/// `plan_operation`.
struct CallArguments {
    source_name: String,
    observation_id: Option<Uuid>,
    external_id: Option<String>,
    values: BTreeMap<String, Value>,
    preconditions: ResourcePreconditions,
    destination: Option<DestinationArguments>,
}

fn parse_arguments(arguments: &Value) -> Result<CallArguments, RpcFailure> {
    let object =
        arguments.as_object().ok_or_else(|| RpcFailure::invalid("arguments must be an object"))?;
    let source_name = object
        .get("source_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| RpcFailure::invalid("source_name is required"))?
        .to_owned();
    let observation_id = match object.get("observation_id") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            serde_json::from_value::<Uuid>(value.clone())
                .map_err(|_| RpcFailure::invalid("observation_id must be a uuid"))?,
        ),
    };
    let external_id = match object.get("ref") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let reference =
                value.as_object().ok_or_else(|| RpcFailure::invalid("ref must be an object"))?;
            Some(
                reference
                    .get("external_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| RpcFailure::invalid("ref.external_id is required"))?
                    .to_owned(),
            )
        }
    };
    let values = match object.get("values") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|_| RpcFailure::invalid("values must be an object"))?,
    };
    let mut preconditions = match object.get("preconditions") {
        None | Some(Value::Null) => ResourcePreconditions::default(),
        Some(value) => serde_json::from_value(value.clone()).map_err(|_| {
            RpcFailure::invalid("preconditions must be an object with version and expectations")
        })?,
    };
    if let Some(version) = object.get("version") {
        let version =
            version.as_str().ok_or_else(|| RpcFailure::invalid("version must be a string"))?;
        if preconditions.version.is_none() {
            preconditions.version = Some(version.to_owned());
        }
    }
    let destination = match object.get("destination") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            serde_json::from_value::<DestinationArguments>(value.clone())
                .map_err(|_| RpcFailure::invalid("destination is malformed"))?,
        ),
    };
    Ok(CallArguments {
        source_name,
        observation_id,
        external_id,
        values,
        preconditions,
        destination,
    })
}

#[allow(clippy::too_many_lines)] // one MCP method dispatcher
async fn call_tool(
    state: &AppState,
    authorization: &PrincipalAuthorization,
    params: &Map<String, Value>,
) -> Result<Value, RpcFailure> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcFailure::invalid("params.name is required"))?;
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(value) => value.clone(),
    };
    if native::owns(name) {
        return native::call(state, authorization, name, arguments).await;
    }
    let tools = catalog(&state.pool, authorization).await.map_err(internal)?;
    // The catalogue is already permission-filtered, so a name outside it is
    // both unknown and unavailable; refusing with one message avoids
    // disclosing tools this credential may not call.
    let tool = tools
        .iter()
        .find(|tool| tool.name == name)
        .ok_or_else(|| RpcFailure::invalid("unknown tool"))?;
    let arguments = parse_arguments(&arguments)?;

    let source = sqlx::query("select id, kind from source where name=$1")
        .bind(&arguments.source_name)
        .fetch_optional(&state.pool)
        .await
        .map_err(internal)?;
    let Some(source) = source else {
        return Err(RpcFailure::invalid("unknown source"));
    };
    let source_id: Uuid = source.get("id");
    if source.get::<String, _>("kind") != tool.kind {
        return Err(RpcFailure::invalid("source kind does not match the tool's provider"));
    }

    if tool.read {
        let external_id = arguments
            .external_id
            .clone()
            .ok_or_else(|| RpcFailure::invalid("ref.external_id is required for this tool"))?;
        let request = ResourceReadRequest::Get {
            r#ref: ResourceRef {
                source_id,
                resource_type: tool.resource_type.clone(),
                external_id,
            },
        };
        let mut tx = state.pool.begin().await.map_err(internal)?;
        let ticket =
            submit_owned(&mut tx, authorization.principal_id, source_id, &request).await.map_err(
                |_| RpcFailure::invalid("resource read is not available for this source"),
            )?;
        tx.commit().await.map_err(internal)?;
        return read_tool_result(&state.pool, ticket.id, authorization.principal_id).await;
    }

    let target = if tool.collection {
        ResourceTarget::Collection {
            r#ref: ResourceCollectionRef { source_id, resource_type: tool.resource_type.clone() },
        }
    } else {
        let external_id = arguments
            .external_id
            .clone()
            .ok_or_else(|| RpcFailure::invalid("ref.external_id is required for this tool"))?;
        ResourceTarget::Object {
            r#ref: ResourceRef {
                source_id,
                resource_type: tool.resource_type.clone(),
                external_id,
            },
        }
    };
    let destination = arguments.destination.map(|destination| ResourceDestination {
        parent: ResourceRef {
            source_id,
            resource_type: destination.parent_resource_type,
            external_id: destination.parent_external_id,
        },
        name: destination.name,
    });
    let request = ResourceOperationRequest {
        target,
        operation: tool.operation.clone(),
        required_guarantee: tool.guarantee,
        values: arguments.values,
        preconditions: arguments.preconditions,
        destination,
    };
    let correlation = format!("mcp:{}", Uuid::new_v4());
    let caller = OperationCaller::from_agent(
        authorization.principal_id,
        arguments.source_name.clone(),
        correlation,
    );
    let command = ResourcePlanningCommand {
        operation_id: None,
        source_name: arguments.source_name,
        request,
        observation: ResourceObservation::ExistingTicket(arguments.observation_id),
        secret_origin: SecretReferenceOrigin::Caller { run_form_request_id: None },
    };
    let mut tx = state.pool.begin().await.map_err(internal)?;
    let planned = plan_operation(&mut tx, &state.auth, &caller, &command)
        .await
        .map_err(|error| operation_failure(&error))?;
    let confirmed = confirm_operation(&mut tx, &state.auth, &caller, planned.ticket.id)
        .await
        .map_err(|error| operation_failure(&error))?;
    tx.commit().await.map_err(internal)?;
    let ticket =
        serde_json::to_value(&confirmed.ticket).map_err(|error| internal(error.to_string()))?;
    Ok(json!({
        "content": [{ "type": "text", "text": ticket.to_string() }],
        "isError": false,
    }))
}

async fn read_tool_result(
    pool: &PgPool,
    id: Uuid,
    principal_id: Uuid,
) -> Result<Value, RpcFailure> {
    for _ in 0..100 {
        let row = sqlx::query(
            "select status, result::text as result, error::text as error \
             from resource_read_request where id=$1 and requested_by_principal_id=$2",
        )
        .bind(id)
        .bind(principal_id)
        .fetch_optional(pool)
        .await
        .map_err(internal)?;
        let Some(row) = row else {
            return Err(RpcFailure::invalid("unknown observation"));
        };
        let status: String = row.get("status");
        match status.as_str() {
            "succeeded" => {
                let result: String = row.get("result");
                let value: Value =
                    serde_json::from_str(&result).map_err(|error| internal(error.to_string()))?;
                let text = json!({"observation_id": id, "result": value}).to_string();
                return Ok(json!({
                    "content": [{ "type": "text", "text": text }],
                    "isError": false,
                }));
            }
            "failed" => {
                let error: String = row.get("error");
                let value: Value = serde_json::from_str(&error).unwrap_or(Value::Null);
                return Err(RpcFailure {
                    code: INVALID_PARAMS,
                    message: "resource read failed".to_owned(),
                    data: Some(value),
                });
            }
            _ => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
    Err(RpcFailure {
        code: INTERNAL_ERROR,
        message: "resource read did not complete".to_owned(),
        data: None,
    })
}

fn operation_failure(error: &ResourceOperationError) -> RpcFailure {
    let data = serde_json::to_value(&error.code).unwrap_or(Value::Null);
    match error.code {
        ResourceErrorCode::InvalidRequest | ResourceErrorCode::Unsupported => RpcFailure {
            code: INVALID_PARAMS,
            message: "invalid tool arguments for this provider operation".to_owned(),
            data: Some(data),
        },
        ResourceErrorCode::PermissionDenied => RpcFailure {
            code: INTERNAL_ERROR,
            message: "resource operation is not authorized for this principal".to_owned(),
            data: Some(data),
        },
        _ => RpcFailure {
            code: INTERNAL_ERROR,
            message: "resource operation failed".to_owned(),
            data: Some(data),
        },
    }
}

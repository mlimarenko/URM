//! Materialisation of a child from its parent's immutable execution snapshot.
//! This module is not registered until publication pins and install variables
//! are integrated by the owners of those boundaries.

use axum::{
    Json,
    extract::{Path, State},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Row as _;
use uuid::Uuid;

use crate::{
    form_schema::{self, InputPolicy},
    internal::{InternalError, InternalState},
};

const MAX_SUBFLOW_DEPTH: usize = 32;

pub(crate) fn validate_frozen_manifest(body: &Value, manifest: &Value) -> Result<(), String> {
    validate_frozen_tree("<root>", body, manifest, &mut Vec::new())
}

// Validate the already-frozen tree rather than re-resolving nested children
// from today's catalog. The publication lock serialises the direct lookup.
fn validate_frozen_tree(
    name: &str,
    body: &Value,
    manifest: &Value,
    ancestors: &mut Vec<String>,
) -> Result<(), String> {
    if ancestors.len() >= MAX_SUBFLOW_DEPTH || ancestors.iter().any(|item| item == name) {
        return Err(format!("subflow cycle or maximum depth at '{name}'"));
    }
    let schema = crate::execution_manifest::launch_form(manifest)?;
    if !form_schema::secret_fields(schema).is_empty() && !ancestors.is_empty() {
        return Err("secret subflow inputs are unsupported".into());
    }
    ancestors.push(name.to_owned());
    let pins = manifest
        .get("subflows")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("published subflow '{name}' has no frozen child pins"))?;
    let nodes: std::collections::BTreeMap<_, _> = body["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|node| node["type"] == "subflow")
        .filter_map(|node| node["id"].as_str().map(|id| (id, node)))
        .collect();
    if nodes.len() != pins.len() {
        return Err("frozen subflow pins do not match graph".into());
    }
    for (id, pin) in pins {
        let node = nodes.get(id.as_str()).ok_or("frozen subflow pin has no node")?;
        let child = pin
            .get("template_name")
            .and_then(Value::as_str)
            .ok_or_else(|| "invalid nested child name".to_owned())?;
        if node["template"].as_str() != Some(child) {
            return Err("frozen child name differs from graph".into());
        }
        let nested = pin
            .get("execution_manifest")
            .filter(|v| v.is_object())
            .ok_or_else(|| "invalid nested child manifest".to_owned())?;
        let nested_body =
            pin.get("body").filter(|v| v.is_object()).ok_or("invalid frozen child body")?;
        if pin["inputs_schema"] != nested["launch_form"] {
            return Err("frozen child inputs differ from manifest".into());
        }
        let expected_outputs = nested_body.get("outputs_schema").cloned().unwrap_or_else(|| serde_json::json!({
            "type":"object", "title":"Outputs", "additionalProperties":false, "properties":{}, "required":[]
        }));
        if pin["outputs_schema"] != expected_outputs {
            return Err("frozen child outputs differ from body".into());
        }
        if pin["template_revision"].as_i64().is_none_or(|revision| revision <= 0)
            || pin["template_id"].as_str().and_then(|id| Uuid::parse_str(id).ok()).is_none()
        {
            return Err("invalid frozen child identity".into());
        }
        crate::graph::validate_graph_outputs(nested_body)?;
        validate_frozen_tree(child, nested_body, nested, ancestors)?;
    }
    ancestors.pop();
    Ok(())
}

pub(crate) async fn freeze_subflows(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    parent_name: &str,
    body: &Value,
) -> Result<Value, String> {
    let mut pins = serde_json::Map::new();
    for node in
        body["nodes"].as_array().into_iter().flatten().filter(|node| node["type"] == "subflow")
    {
        let id = node["id"].as_str().ok_or_else(|| "subflow node has no identifier".to_owned())?;
        let name =
            node["template"].as_str().ok_or_else(|| "subflow node has no template".to_owned())?;
        let row = sqlx::query("select id, revision, body, execution_manifest from template where name=$1 and published")
            .bind(name).fetch_optional(&mut **tx).await.map_err(|error| error.to_string())?
            .ok_or_else(|| format!("published subflow '{name}' not found"))?;
        let manifest: Value = row.get("execution_manifest");
        let child_body: Value = row.get("body");
        validate_frozen_tree(name, &child_body, &manifest, &mut vec![parent_name.to_owned()])?;
        let inputs = crate::execution_manifest::launch_form(&manifest)?.clone();
        if !form_schema::secret_fields(&inputs).is_empty() {
            return Err(format!("subflow '{name}' has unsupported secret inputs"));
        }
        crate::graph::validate_graph_outputs(&child_body)?;
        let outputs_schema = child_body.get("outputs_schema").cloned().unwrap_or_else(|| serde_json::json!({
            "type":"object", "title":"Outputs", "additionalProperties":false, "properties":{}, "required":[]
        }));
        form_schema::validate_form_schema(&outputs_schema)
            .map_err(|_| "invalid child output schema".to_owned())?;
        if !form_schema::secret_fields(&outputs_schema).is_empty() {
            return Err("secret child outputs are unsupported".to_owned());
        }
        let id_value: Uuid = row.get("id");
        if pins.insert(id.to_owned(), serde_json::json!({
            "template_id":id_value.to_string(), "template_name":name,
            "template_revision":row.get::<i64,_>("revision"), "body":child_body,
            "execution_manifest":manifest, "inputs_schema":inputs, "outputs_schema":outputs_schema
        })).is_some() {
            return Err("duplicate subflow node identifier".to_owned());
        }
    }
    Ok(Value::Object(pins))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChildInput {
    node_id: String,
    occurrence: i64,
    variables: Value,
}

#[derive(Serialize)]
pub(crate) struct ChildSnapshot {
    id: String,
    template_name: String,
    template_revision: i64,
    body: Value,
    variables: Value,
    execution_manifest: Value,
    dry_run: bool,
    schedule_id: Option<String>,
    temporal_run_id: Option<String>,
    dry_result: Option<Value>,
    install_vars: Value,
}

fn invalid(message: &str) -> InternalError {
    InternalError::InvalidInput(message.to_owned())
}

fn database(error: &sqlx::Error) -> InternalError {
    InternalError::Database(error.to_string())
}

struct FrozenChild<'a> {
    name: &'a str,
    revision: i64,
    template_id: Uuid,
    body: &'a Value,
    manifest: &'a Value,
    schema: &'a Value,
}

fn frozen_child<'a>(
    manifest: &'a Value,
    node_id: &str,
    actor: &crate::auth::principal::PrincipalAuthorization,
) -> Result<FrozenChild<'a>, InternalError> {
    let pin = manifest
        .get("subflows")
        .and_then(|pins| pins.get(node_id))
        .filter(|pin| pin.is_object())
        .ok_or_else(|| invalid("node is not a frozen subflow"))?;
    let name = pin["template_name"].as_str().ok_or_else(|| invalid("invalid frozen child name"))?;
    let revision = pin["template_revision"]
        .as_i64()
        .filter(|n| *n > 0)
        .ok_or_else(|| invalid("invalid frozen child revision"))?;
    let template_id = pin["template_id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
        .ok_or_else(|| invalid("invalid frozen child identity"))?;
    let body = pin
        .get("body")
        .filter(|v| v.is_object())
        .ok_or_else(|| invalid("invalid frozen child body"))?;
    let child_manifest = pin
        .get("execution_manifest")
        .filter(|v| v.is_object())
        .ok_or_else(|| invalid("invalid frozen child manifest"))?;
    if !crate::access::process::actor_can_start_pinned_tree(actor, body, child_manifest) {
        return Err(InternalError::Unprocessable(
            "child execution authority is no longer available".to_owned(),
        ));
    }
    let schema = pin.get("inputs_schema").ok_or_else(|| invalid("missing frozen child inputs"))?;
    if child_manifest.get("launch_form") != Some(schema)
        || !form_schema::secret_fields(schema).is_empty()
    {
        return Err(invalid("unsupported or inconsistent frozen child inputs"));
    }
    Ok(FrozenChild { name, revision, template_id, body, manifest: child_manifest, schema })
}

async fn fence_parent_execution(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    parent_id: Uuid,
    parent: &sqlx::postgres::PgRow,
) -> Result<(), InternalError> {
    if parent.get::<bool, _>("dry_run")
        || !matches!(parent.get::<String, _>("status").as_str(), "pending" | "started")
    {
        return Err(InternalError::Conflict("parent request cannot start a child".to_owned()));
    }
    // The request is already locked; cancellation also requires the run fence.
    let run = sqlx::query("select status, cancel_requested_at is not null as canceled from run where template_run_request_id=$1 for update")
        .bind(parent_id).fetch_optional(&mut **tx).await.map_err(|error| database(&error))?;
    if !run.is_some_and(|run| {
        run.get::<String, _>("status") == "running" && !run.get::<bool, _>("canceled")
    }) {
        return Err(InternalError::Conflict(
            "parent execution is not running or cancellation was requested".to_owned(),
        ));
    }
    Ok(())
}

async fn retained_child_snapshot(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    child_id: Uuid,
) -> Result<ChildSnapshot, InternalError> {
    sqlx::query("select id from template_run_request where id=$1 for update")
        .bind(child_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(|error| database(&error))?;
    crate::run_payloads::ensure_request_retained(tx, child_id).await?;
    let row = sqlx::query("select id,template_name,template_revision,body,variables,execution_manifest,dry_run,schedule_id,temporal_run_id,dry_result,install_vars from template_run_request where id=$1")
        .bind(child_id).fetch_one(&mut **tx).await.map_err(|error| database(&error))?;
    Ok(ChildSnapshot {
        id: child_id.to_string(),
        template_name: row.get("template_name"),
        template_revision: row.get("template_revision"),
        body: row.get("body"),
        variables: row.get("variables"),
        execution_manifest: row.get("execution_manifest"),
        dry_run: row.get("dry_run"),
        schedule_id: row.get::<Option<Uuid>, _>("schedule_id").map(|id| id.to_string()),
        temporal_run_id: row.get("temporal_run_id"),
        dry_result: row.get("dry_result"),
        install_vars: row.get("install_vars"),
    })
}

pub(crate) async fn materialize_child(
    State(state): State<InternalState>,
    Path(parent_id): Path<Uuid>,
    Json(input): Json<ChildInput>,
) -> Result<Json<ChildSnapshot>, InternalError> {
    if input.node_id.is_empty() || input.occurrence <= 0 || !input.variables.is_object() {
        return Err(invalid("node_id, positive occurrence and object variables are required"));
    }
    let mut tx = state.pool.begin().await.map_err(|error| database(&error))?;
    // Serialising on the parent makes retry comparison and insertion atomic.
    let parent = sqlx::query("select execution_manifest, requested_by_principal_id, dry_run, install_vars, status, traceparent, authority_token_id, authority_permission_ceiling from template_run_request where id=$1 for update")
        .bind(parent_id).fetch_optional(&mut *tx).await.map_err(|error| database(&error))?
        .ok_or(InternalError::TemplateRunRequestNotFound)?;
    crate::run_payloads::ensure_request_retained(&mut tx, parent_id).await?;
    let previous = sqlx::query("select child_request_id, input_fingerprint = sha256(convert_to(($4::jsonb)::text,'UTF8')) as identical from template_run_child where parent_request_id=$1 and node_id=$2 and occurrence=$3")
        .bind(parent_id).bind(&input.node_id).bind(input.occurrence).bind(&input.variables)
        .fetch_optional(&mut *tx).await.map_err(|error| database(&error))?;
    let child_id = if let Some(previous) = previous {
        let identical: Option<bool> = previous.get("identical");
        if identical.is_none() {
            return Err(InternalError::PayloadRemoved);
        }
        if identical == Some(false) {
            return Err(InternalError::Conflict(
                "child occurrence already has different variables".to_owned(),
            ));
        }
        previous.get::<Uuid, _>("child_request_id")
    } else {
        let actor = crate::auth::principal::resolve_request_authorization(
            &mut tx,
            state.auth.authorization_context(),
            parent_id,
        )
        .await
        .map_err(|error| database(&error))?
        .ok_or_else(|| {
            InternalError::Unprocessable("execution authority is no longer available".to_owned())
        })?;
        fence_parent_execution(&mut tx, parent_id, &parent).await?;
        let manifest: Value = parent.get("execution_manifest");
        let FrozenChild { name, revision, template_id, body, manifest: child_manifest, schema } =
            frozen_child(&manifest, &input.node_id, &actor)?;
        let variables = form_schema::validate_inputs(schema, &input.variables, InputPolicy::Public)
            .map_err(InternalError::InvalidInput)?;
        crate::people::require_registry_input_permissions(&actor, schema, &variables)
            .map_err(InternalError::from)?;
        crate::people::admit_registry_inputs(
            &mut tx,
            state.auth.authorization_context(),
            parent.get::<Uuid, _>("requested_by_principal_id"),
            schema,
            &variables,
        )
        .await
        .map_err(InternalError::from)?;
        let variables = Value::Object(variables);
        let id: Uuid = sqlx::query_scalar("insert into template_run_request (template_id,template_name,template_revision,dry_run,requested_by_principal_id,body,variables,execution_manifest,install_vars,traceparent,authority_token_id,authority_permission_ceiling) values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) returning id")
            .bind(template_id).bind(name).bind(revision).bind(parent.get::<bool,_>("dry_run"))
            .bind(parent.get::<Uuid,_>("requested_by_principal_id")).bind(body).bind(&variables)
            .bind(child_manifest).bind(parent.get::<Value,_>("install_vars"))
            // The child continues the parent's trace: same trace id, the
            // accepting request's span as its parent.
            .bind(parent.get::<Option<String>,_>("traceparent"))
            .bind(parent.get::<Option<Uuid>,_>("authority_token_id"))
            .bind(parent.get::<Option<Vec<String>>,_>("authority_permission_ceiling"))
            .fetch_one(&mut *tx).await.map_err(|error| database(&error))?;
        crate::resource_operations::launch_context::copy_child(
            &mut tx,
            parent_id,
            id,
            body,
            schema,
            variables.as_object().ok_or_else(|| invalid("invalid child variables"))?,
        )
        .await
        .map_err(|status| {
            if status.is_server_error() {
                InternalError::Database("resource context persistence failed".to_owned())
            } else {
                invalid("resource context does not match the accepted parent")
            }
        })?;
        sqlx::query("insert into template_run_child (parent_request_id,node_id,occurrence,child_request_id,input_fingerprint) values ($1,$2,$3,$4,sha256(convert_to(($5::jsonb)::text,'UTF8')))")
            .bind(parent_id).bind(&input.node_id).bind(input.occurrence).bind(id).bind(&input.variables)
            .execute(&mut *tx).await.map_err(|error| database(&error))?;
        id
    };
    let snapshot = retained_child_snapshot(&mut tx, child_id).await?;
    tx.commit().await.map_err(|error| database(&error))?;
    Ok(Json(snapshot))
}

#[cfg(test)]
mod tests {
    use super::{ChildInput, validate_frozen_tree};
    use serde_json::json;

    #[test]
    fn child_input_does_not_accept_unknown_fields_or_non_integer_occurrence() {
        assert!(
            serde_json::from_value::<ChildInput>(json!({
                "node_id": "child", "occurrence": 1, "variables": {}, "template_name": "other"
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<ChildInput>(json!({
                "node_id": "child", "occurrence": 1.5, "variables": {}
            }))
            .is_err()
        );
    }

    #[test]
    fn frozen_tree_rejects_parent_cycle_and_missing_pins() {
        let launch = json!({"type":"object","title":"Launch","additionalProperties":false,"properties":{},"required":[]});
        let outputs = json!({"type":"object","title":"Outputs","additionalProperties":false,"properties":{},"required":[]});
        let leaf = json!({"state":"pinned","actions":[],"launch_form":launch,"launch_form_origin":{"kind":"inline"},"late_forms":{},"late_form_origins":{},"subflows":{}});
        let mut tree = leaf.clone();
        tree["subflows"] = json!({"nested":{"template_name":"parent","template_id":"00000000-0000-4000-8000-000000000000","template_revision":1,"body":{"nodes":[]},"inputs_schema":launch,"outputs_schema":outputs,"execution_manifest":leaf}});
        let body = json!({"nodes":[{"id":"nested","type":"subflow","template":"parent"}]});
        assert!(
            validate_frozen_tree("child", &body, &tree, &mut vec!["parent".to_owned()]).is_err()
        );
        assert!(validate_frozen_tree("child", &json!({}), &json!({}), &mut vec![]).is_err());
        assert!(
            validate_frozen_tree("child", &json!({}), &leaf, &mut vec!["parent".to_owned()])
                .is_ok()
        );
    }
}

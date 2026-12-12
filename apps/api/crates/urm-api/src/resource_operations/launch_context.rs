//! Publication-owned resource launch declarations and public context inputs.

use std::collections::HashSet;

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::{Postgres, Row as _, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    form_schema,
    resource_contract::{
        ResourceGuarantee, ResourceObject, ResourceProviderSpec, ResourceReadRequest, ResourceRef,
        valid_name,
    },
};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceContextAcceptance {
    pub(crate) provider_kind: String,
    pub(crate) resource_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceContextBindings {
    pub(crate) source_id: String,
    pub(crate) resource_type: String,
    pub(crate) external_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceLaunchContract {
    pub(crate) accepts: Vec<ResourceContextAcceptance>,
    pub(crate) bindings: ResourceContextBindings,
    pub(crate) plan_nodes: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceLaunchInput {
    pub(crate) r#ref: ResourceRef,
    pub(crate) observation_id: Uuid,
}

#[derive(Debug, Clone)]
pub(crate) struct AcceptedResourceContext {
    pub(crate) observation_id: Uuid,
    pub(crate) provider_pin: Value,
    pub(crate) observation: ResourceObject,
}

pub(crate) fn same_ref(left: &ResourceRef, right: &ResourceRef) -> bool {
    left.source_id == right.source_id
        && left.resource_type == right.resource_type
        && left.external_id == right.external_id
}

pub(crate) async fn lookup(
    tx: &mut Transaction<'_, Postgres>,
    auth: &crate::auth::AuthState,
    principal: Uuid,
    observation_id: Uuid,
) -> Result<AcceptedResourceContext, StatusCode> {
    super::current_authority(tx, auth, principal, "runs.start", true).await?;
    let row = sqlx::query("select s.name, r.request::text as request from resource_read_request r join source s on s.id=r.source_id where r.id=$1 and r.requested_by_principal_id=$2")
        .bind(observation_id).bind(principal).fetch_optional(&mut **tx).await.map_err(super::db)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let ResourceReadRequest::Get { r#ref } = super::decode(&row, "request")? else {
        return Err(StatusCode::BAD_REQUEST);
    };
    let provider = super::load_provider_pin(tx, &row.get::<String, _>("name")).await?;
    let observation = super::observed_get(tx, observation_id, principal, &provider, &r#ref).await?;
    Ok(AcceptedResourceContext {
        observation_id,
        provider_pin: super::provider_identity(&provider)?,
        observation,
    })
}

pub(crate) fn compatible(body: &Value, schema: &Value, context: &AcceptedResourceContext) -> bool {
    if validate(body, schema).is_err() {
        return false;
    }
    let Ok(Some(contract)) = declaration(body) else { return false };
    let reference = context.observation.reference();
    if !contract.accepts.iter().any(|entry| {
        context.provider_pin["kind"].as_str() == Some(entry.provider_kind.as_str())
            && entry.resource_type == reference.resource_type
    }) {
        return false;
    }
    let Ok(spec) =
        serde_json::from_value::<ResourceProviderSpec>(context.provider_pin["spec"].clone())
    else {
        return false;
    };
    let Some(nodes) = body["nodes"].as_array() else { return false };
    contract.plan_nodes.iter().all(|id| {
        let Some(node) = nodes.iter().find(|node| node["id"].as_str() == Some(id.as_str())) else {
            return false;
        };
        let Ok(guarantee) = serde_json::from_value::<ResourceGuarantee>(
            node["inputs"]["required_guarantee"].clone(),
        ) else {
            return false;
        };
        node["inputs"]["operation"].as_str().is_some_and(|operation| {
            spec.supports_context_operation(&context.observation, operation, guarantee)
        })
    })
}

/// The frozen launch body, its resolved form and the caller's context input.
pub(crate) struct LaunchRequest<'a> {
    pub(crate) body: &'a Value,
    pub(crate) schema: &'a Value,
    pub(crate) input: Option<&'a ResourceLaunchInput>,
}

pub(crate) async fn accept(
    tx: &mut Transaction<'_, Postgres>,
    auth: &crate::auth::AuthState,
    principal: Uuid,
    launch: LaunchRequest<'_>,
    variables: &mut Value,
) -> Result<Option<AcceptedResourceContext>, StatusCode> {
    let contract = declaration(launch.body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let (contract, input) = match (contract, launch.input) {
        (None, None) => return Ok(None),
        (Some(contract), Some(input)) => (contract, input),
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    let context = lookup(tx, auth, principal, input.observation_id).await?;
    if !same_ref(&input.r#ref, context.observation.reference())
        || !compatible(launch.body, launch.schema, &context)
    {
        return Err(StatusCode::CONFLICT);
    }
    inject(&contract, &input.r#ref, variables)?;
    Ok(Some(context))
}

fn inject(
    contract: &ResourceLaunchContract,
    reference: &ResourceRef,
    variables: &mut Value,
) -> Result<(), StatusCode> {
    let values = variables.as_object_mut().ok_or(StatusCode::BAD_REQUEST)?;
    for (field, value) in [
        (&contract.bindings.source_id, reference.source_id.to_string()),
        (&contract.bindings.resource_type, reference.resource_type.clone()),
        (&contract.bindings.external_id, reference.external_id.clone()),
    ] {
        let expected = Value::String(value);
        if values.get(field).is_some_and(|supplied| supplied != &expected) {
            return Err(StatusCode::CONFLICT);
        }
        values.insert(field.clone(), expected);
    }
    Ok(())
}

pub(crate) async fn load(
    tx: &mut Transaction<'_, Postgres>,
    request_id: Uuid,
) -> Result<Option<AcceptedResourceContext>, StatusCode> {
    let row = sqlx::query("select observation_id,provider_pin::text as provider_pin,observation::text as observation from template_run_resource_context where request_id=$1 for share")
        .bind(request_id).fetch_optional(&mut **tx).await.map_err(super::db)?;
    row.map(|row| {
        Ok(AcceptedResourceContext {
            observation_id: row.get("observation_id"),
            provider_pin: super::decode(&row, "provider_pin")?,
            observation: super::decode(&row, "observation")?,
        })
    })
    .transpose()
}

pub(crate) async fn persist(
    tx: &mut Transaction<'_, Postgres>,
    request_id: Uuid,
    context: &AcceptedResourceContext,
) -> Result<(), StatusCode> {
    sqlx::query("insert into template_run_resource_context(request_id,observation_id,provider_pin,observation) values($1,$2,$3::jsonb,$4::jsonb)")
        .bind(request_id).bind(context.observation_id).bind(context.provider_pin.to_string())
        .bind(serde_json::to_string(&context.observation).map_err(super::db)?)
        .execute(&mut **tx).await.map_err(super::db)?;
    Ok(())
}

pub(crate) async fn copy_child(
    tx: &mut Transaction<'_, Postgres>,
    parent_request: Uuid,
    child_request: Uuid,
    body: &Value,
    schema: &Value,
    variables: &Map<String, Value>,
) -> Result<(), StatusCode> {
    let Some(contract) = declaration(body).map_err(|_| StatusCode::BAD_REQUEST)? else {
        return Ok(());
    };
    let context = load(tx, parent_request).await?.ok_or(StatusCode::CONFLICT)?;
    if !compatible(body, schema, &context) {
        return Err(StatusCode::CONFLICT);
    }
    let mut checked = Value::Object(variables.clone());
    inject(&contract, context.observation.reference(), &mut checked)?;
    if checked != Value::Object(variables.clone()) {
        return Err(StatusCode::CONFLICT);
    }
    persist(tx, child_request, &context).await
}

/// Decode the frozen body metadata; absence and explicit null are distinct.
pub(crate) fn declaration(body: &Value) -> Result<Option<ResourceLaunchContract>, String> {
    body.get("resource_context")
        .map(|value| {
            serde_json::from_value(value.clone()).map_err(|_| "invalid resource context".to_owned())
        })
        .transpose()
}

/// Validate bindings against the resolved launch form and exact local plan nodes.
pub(crate) fn validate(body: &Value, schema: &Value) -> Result<(), String> {
    validate_declaration(body, Some(schema))
}

/// Catalog forms are resolved at publication; validate their structure first.
pub(crate) fn validate_structure(body: &Value) -> Result<(), String> {
    if body.get("resource_context").is_some() && body.get("launch_form").is_none() {
        return Err("resource context requires a launch form".to_owned());
    }
    let inline = body
        .get("launch_form")
        .filter(|form| form["kind"] == "inline")
        .and_then(|form| form.get("schema"));
    validate_declaration(body, inline)
}

fn validate_declaration(body: &Value, schema: Option<&Value>) -> Result<(), String> {
    let Some(contract) = declaration(body)? else {
        return Ok(());
    };
    let mut pairs = HashSet::new();
    if contract.accepts.is_empty()
        || contract.accepts.iter().any(|entry| {
            !valid_name(&entry.provider_kind)
                || !valid_name(&entry.resource_type)
                || !pairs.insert((&entry.provider_kind, &entry.resource_type))
        })
    {
        return Err("invalid resource context acceptance".to_owned());
    }
    let bindings = [
        ("source_id", &contract.bindings.source_id),
        ("resource_type", &contract.bindings.resource_type),
        ("external_id", &contract.bindings.external_id),
    ];
    let mut names = HashSet::new();
    let properties = schema.and_then(|s| s.get("properties")).and_then(Value::as_object);
    if schema.is_some() && properties.is_none() {
        return Err("resource context requires launch properties".to_owned());
    }
    let secrets = schema.map(form_schema::secret_fields).unwrap_or_default();
    for (_, name) in &bindings {
        let mut chars = name.chars();
        if name.len() > 80
            || !chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
            || !names.insert(name.as_str())
            || secrets.contains(name.as_str())
            || properties.is_some_and(|p| {
                p.get(*name).and_then(|p| p.get("type")).and_then(Value::as_str) != Some("string")
            })
        {
            return Err("invalid resource context form binding".to_owned());
        }
    }
    let nodes = body
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or_else(|| "resource context requires graph nodes".to_owned())?;
    let mut seen = HashSet::new();
    for id in &contract.plan_nodes {
        if id.trim().is_empty() || !seen.insert(id) {
            return Err("invalid resource context plan node".to_owned());
        }
        let node = nodes
            .iter()
            .find(|n| n.get("id").and_then(Value::as_str) == Some(id.as_str()))
            .ok_or_else(|| "missing resource context plan node".to_owned())?;
        let input = &node["inputs"];
        let target = &input["target"];
        let target_ref = &target["ref"];
        if node["type"] != "action"
            || node["action"] != "resource.plan"
            || !input["operation"].as_str().is_some_and(valid_name)
            || !matches!(
                input["required_guarantee"].as_str(),
                Some(
                    "backend_atomic"
                        | "observed_precondition"
                        | "create"
                        | "read_only"
                        | "access_owner"
                )
            )
            || target.as_object().is_none_or(|v| v.len() != 2)
            || target["kind"] != "object"
            || target_ref.as_object().is_none_or(|v| v.len() != 3)
        {
            return Err("invalid resource context plan target".to_owned());
        }
        for (key, name) in &bindings {
            if !direct_form_reference(&target_ref[*key], name) {
                return Err("invalid resource context plan binding".to_owned());
            }
        }
    }
    Ok(())
}

fn direct_form_reference(value: &Value, name: &str) -> bool {
    let Some(text) = value.as_str() else {
        return false;
    };
    let Some(inner) = text.trim().strip_prefix("{{").and_then(|s| s.strip_suffix("}}")) else {
        return false;
    };
    inner.trim() == format!("form.{name}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> (Value, Value) {
        (
            json!({"resource_context": {
                "accepts": [{"provider_kind":"directory.ldap", "resource_type":"user"}],
                "bindings": {"source_id":"source", "resource_type":"kind", "external_id":"id"},
                "plan_nodes": ["plan"]
            }, "nodes": [{"id":"plan", "type":"action", "action":"resource.plan", "inputs": {
                "operation":"update", "required_guarantee":"backend_atomic",
                "target":{"kind":"object", "ref": {"source_id":"{{ form.source }}", "resource_type":"{{ form.kind }}", "external_id":"{{ form.id }}"}}
            }}]}),
            json!({"properties":{"source":{"type":"string"},"kind":{"type":"string"},"id":{"type":"string"}}}),
        )
    }

    #[test]
    fn accepts_declared_identity_bindings() {
        let (body, schema) = fixture();
        assert!(validate(&body, &schema).is_ok());
    }

    #[test]
    fn rejects_secret_or_indirect_identity_binding() {
        let (mut body, mut schema) = fixture();
        schema["properties"]["id"]["writeOnly"] = json!(true);
        assert!(validate(&body, &schema).is_err());
        schema["properties"]["id"]["writeOnly"] = json!(false);
        body["nodes"][0]["inputs"]["target"]["ref"]["external_id"] = json!("{{ form.id | lower }}");
        assert!(validate(&body, &schema).is_err());
    }

    #[test]
    fn rejects_null_duplicates_and_nonlocal_nodes_but_accepts_identity_only() {
        let (mut body, schema) = fixture();
        body["resource_context"]["plan_nodes"] = json!([]);
        assert!(validate(&body, &schema).is_ok());
        body["resource_context"]["plan_nodes"] = json!(["missing"]);
        assert!(validate(&body, &schema).is_err());
        body["resource_context"]["plan_nodes"] = json!(["plan", "plan"]);
        assert!(validate(&body, &schema).is_err());
        body["resource_context"]["plan_nodes"] = json!([]);
        body["resource_context"]["bindings"]["external_id"] = json!("source");
        assert!(validate(&body, &schema).is_err());
        body["resource_context"] = Value::Null;
        assert!(validate(&body, &schema).is_err());
    }

    #[test]
    fn rejects_empty_and_duplicate_acceptance_and_nonliteral_guarantee() {
        let (mut body, schema) = fixture();
        body["resource_context"]["accepts"] = json!([]);
        assert!(validate(&body, &schema).is_err());
        let (mut body, schema) = fixture();
        let entry = body["resource_context"]["accepts"][0].clone();
        body["resource_context"]["accepts"] = json!([entry.clone(), entry]);
        assert!(validate(&body, &schema).is_err());
        let (mut body, schema) = fixture();
        body["nodes"][0]["inputs"]["required_guarantee"] = json!("{{ form.guarantee }}");
        assert!(validate(&body, &schema).is_err());
    }
}

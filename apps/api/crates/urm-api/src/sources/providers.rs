//! Provider catalogue and schema-backed source configuration validation.

use std::{
    collections::{BTreeSet, HashSet},
    error::Error,
    fmt,
};

use axum::{Json, extract::State};
use jsonschema::{Retrieve, Uri, Validator};
use serde::Serialize;
use serde_json::Value;
use sqlx::Row as _;
use utoipa::ToSchema;

use crate::{
    AppState,
    rbac::{Guard, SourcesManage},
    resource_contract::ResourceProviderSpec,
};

use super::SourcesError;

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct ProviderSummary {
    package: String,
    kind: String,
    content_digest: String,
    distribution_version: Option<String>,
    config_schema: Value,
    resources: Option<ResourceProviderSpec>,
}

#[utoipa::path(
    get,
    path = "/api/providers",
    tag = "sources",
    security(("session" = [])),
    responses(
        (status = 200, body = [ProviderSummary]),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn list_providers(
    State(state): State<AppState>,
    _guard: Guard<SourcesManage>,
) -> Result<Json<Vec<ProviderSummary>>, SourcesError> {
    let rows = sqlx::query(
        "select package, name, config_schema::text as config_schema, resource_spec::text as resource_spec, content_digest, distribution_version \
         from plugin_manifest where kind = 'provider' and config_schema is not null \
         order by name, package",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|error| SourcesError::Database(error.to_string()))?;
    rows.iter()
        .map(|row| {
            let schema: String = row.get("config_schema");
            Ok(ProviderSummary {
                package: row.get("package"),
                kind: row.get("name"),
                content_digest: row.get("content_digest"),
                distribution_version: row.get("distribution_version"),
                config_schema: serde_json::from_str(&schema)
                    .map_err(|error| SourcesError::Database(error.to_string()))?,
                resources: row
                    .get::<Option<String>, _>("resource_spec")
                    .as_deref()
                    .map(serde_json::from_str)
                    .transpose()
                    .map_err(|error| SourcesError::Database(error.to_string()))?,
            })
        })
        .collect::<Result<Vec<_>, SourcesError>>()
        .map(Json)
}

pub(super) async fn validate_config(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    kind: &str,
    config: &Value,
) -> Result<(), SourcesError> {
    let schemas: Vec<Option<Value>> = sqlx::query_scalar(
        "select config_schema from plugin_manifest where kind = 'provider' and name = $1",
    )
    .bind(kind)
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| SourcesError::Database(error.to_string()))?;
    let [schema] = schemas.as_slice() else {
        return if schemas.is_empty() {
            Err(SourcesError::UnknownProvider)
        } else {
            Err(SourcesError::AmbiguousProvider)
        };
    };
    let schema =
        schema.as_ref().ok_or_else(|| SourcesError::InvalidProviderSchema("/".to_owned()))?;
    let secret_names: HashSet<String> = sqlx::query_scalar(crate::secrets::CREDENTIAL_NAMES_QUERY)
        .fetch_all(&mut **tx)
        .await
        .map_err(|error| SourcesError::Database(error.to_string()))?
        .into_iter()
        .collect();
    let validator = build_validator(schema, secret_names)
        .map_err(|()| SourcesError::InvalidProviderSchema("/".to_owned()))?;
    validate_instance(&validator, config).map_err(SourcesError::InvalidConfig)
}

/// Builds a validator for `schema` under the crate's fixed rules: external
/// schema retrieval is refused ([`RejectExternalRetrieval`]) and
/// `format: "urm-secret-ref"` is accepted exactly when it names an existing
/// secret. Shared with the template-run interpreter (`template_runs.rs`) so
/// source config and action input are validated the same way.
///
/// # Errors
///
/// Returns `Err(())` when the schema itself cannot be compiled.
pub(crate) fn build_validator(
    schema: &Value,
    secret_names: HashSet<String>,
) -> Result<Validator, ()> {
    jsonschema::options()
        .with_retriever(RejectExternalRetrieval)
        .with_format("urm-secret-ref", move |name| secret_names.contains(name))
        .should_validate_formats(true)
        .should_ignore_unknown_formats(false)
        .build(schema)
        .map_err(|_| ())
}

/// Collects the JSON pointers where `instance` fails `validator`, in the same
/// form `validate_config` reports them. An empty result means the instance is
/// valid. Shared with `template_runs.rs`.
pub(crate) fn validate_instance(
    validator: &Validator,
    instance: &Value,
) -> Result<(), Vec<String>> {
    let paths: BTreeSet<String> = validator
        .iter_errors(instance)
        .map(|error| pointer_path(error.instance_path().as_str()))
        .collect();
    if paths.is_empty() { Ok(()) } else { Err(paths.into_iter().collect()) }
}

fn pointer_path(path: &str) -> String {
    if path.is_empty() { "/".to_owned() } else { path.to_owned() }
}

#[derive(Debug)]
struct RejectExternalRetrieval;

impl fmt::Display for RejectExternalRetrieval {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("external schema retrieval is disabled")
    }
}

impl Error for RejectExternalRetrieval {}

impl Retrieve for RejectExternalRetrieval {
    fn retrieve(&self, _uri: &Uri<String>) -> Result<Value, Box<dyn Error + Send + Sync>> {
        Err(Box::new(Self))
    }
}

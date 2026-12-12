//! Nonsecret install-time configuration: one typed variable set the settings
//! administrator maintains at `GET`/`PUT /api/settings/install-vars`, which
//! every accepted run freezes into `template_run_request.install_vars`
//! (URM-236).
//!
//! The set is the same closed form-schema subset a launch form uses
//! ([`crate::form_schema`]): a root object with typed scalar or bounded
//! string-list properties, `additionalProperties: false`, and values that
//! satisfy every declared rule. An unknown key, a wrong type or a missing
//! required value is refused at save time, and [`validate`] resolves declared
//! defaults, so a frozen snapshot is always a complete typed map.
//!
//! Secrets keep their own owner. A secret property (`writeOnly` or
//! `format: "password"`) is refused here — the snapshot is copied verbatim into
//! the worker request, and only the run acceptance boundary may mint a
//! `secret://` reference (`crate::template_runs::reference_secret_variables`) —
//! and a value carrying a reference is refused by the shared input policy. No
//! secret can enter this table or a frozen snapshot.
//!
//! [`frozen`] is the single freeze point: run start and dry run snapshot its
//! result, a schedule fire snapshots it when the fire is accepted, and preflight
//! only validates it. Nothing reads this table while the worker executes.

use axum::{Json, Router, extract::State, routing::get};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::Row as _;
use utoipa::ToSchema;

use super::{SettingsError, insert_audit_event};
use crate::{
    AppState, form_schema,
    rbac::{Guard, SettingsManage},
};

/// The largest serialized value document accepted. The same map is copied into
/// every accepted run request, so its size is bounded once, here, instead of at
/// each run boundary.
const MAX_VALUES_BYTES: usize = 64 * 1024;

pub(crate) fn router() -> Router<AppState> {
    Router::new().route("/api/settings/install-vars", get(get_install_vars).put(put_install_vars))
}

/// One install configuration: the closed schema and its typed values.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct InstallConfiguration {
    /// The closed form-schema subset (`docs/en/forms.md`); every property is
    /// nonsecret and never names a source.
    schema: Value,
    /// Values for `schema`. `PUT` stores the resolved map with declared
    /// defaults applied, which is what a run freezes.
    values: Value,
}

fn schema_message(violations: Vec<form_schema::FormViolation>) -> String {
    violations
        .into_iter()
        .map(|violation| format!("{}: {}", violation.path, violation.message))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Refuses the two annotations this variable set cannot honour: a secret marker
/// (the snapshot is nonsecret by contract) and `x-urm-source-kind` (install
/// values never pass the source-binding check a launch form input does).
fn check_annotations(schema: &Value) -> Result<(), String> {
    let properties = schema.get("properties").and_then(Value::as_object);
    for (name, property) in properties.into_iter().flatten() {
        let secret = property.get("writeOnly") == Some(&Value::Bool(true))
            || property.get("format").and_then(Value::as_str) == Some("password");
        if secret {
            return Err(format!(
                "property '{name}' is secret; install variables are nonsecret, keep secrets in the secret catalogue"
            ));
        }
        if property.get("x-urm-source-kind").is_some() {
            return Err(format!(
                "property '{name}' declares x-urm-source-kind; install variables never bind a source"
            ));
        }
    }
    Ok(())
}

/// Validates one configuration and returns the resolved values with declared
/// defaults applied — exactly the map a run freezes. Every error names the
/// rejected field or rule, never a value.
fn validate(schema: &Value, values: &Value) -> Result<Map<String, Value>, String> {
    form_schema::validate_form_schema(schema).map_err(schema_message)?;
    check_annotations(schema)?;
    if !values.is_object() {
        return Err("install values must be a JSON object".to_owned());
    }
    let resolved = form_schema::validate_inputs(schema, values, form_schema::InputPolicy::Public)?;
    let serialized = serde_json::to_string(&resolved)
        .map_err(|_| "install values must be a JSON object".to_owned())?;
    if serialized.len() > MAX_VALUES_BYTES {
        return Err(format!("install values must be at most {MAX_VALUES_BYTES} bytes"));
    }
    Ok(resolved)
}

fn parse(row: &sqlx::postgres::PgRow, column: &str) -> Result<Value, String> {
    let text: String = row.get(column);
    serde_json::from_str(&text).map_err(|error| format!("stored {column} is not JSON: {error}"))
}

/// The configuration an accepted run must snapshot: the stored values resolved
/// against the stored schema, or the reason they cannot be frozen.
///
/// A missing row or a stored set the validator no longer accepts is an
/// operator-visible integrity failure, so it fails the boundary closed instead
/// of freezing a partial or empty set.
///
/// # Errors
///
/// Returns a value-free description of the unusable stored configuration.
pub(crate) async fn frozen<'e>(
    executor: impl sqlx::Executor<'e, Database = sqlx::Postgres>,
) -> Result<Map<String, Value>, String> {
    let row = sqlx::query(
        "select schema::text as schema_json, \"values\"::text as values_json \
         from install_vars where singleton",
    )
    .fetch_optional(executor)
    .await
    .map_err(|error| error.to_string())?
    .ok_or_else(|| "the install configuration row is missing".to_owned())?;
    let schema = parse(&row, "schema_json")?;
    let values = parse(&row, "values_json")?;
    validate(&schema, &values)
        .map_err(|detail| format!("stored install configuration is unusable: {detail}"))
}

#[utoipa::path(
    get,
    path = "/api/settings/install-vars",
    tag = "settings",
    security(("session" = [])),
    responses(
        (status = 200, body = InstallConfiguration),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn get_install_vars(
    State(state): State<AppState>,
    _guard: Guard<SettingsManage>,
) -> Result<Json<InstallConfiguration>, SettingsError> {
    let row = sqlx::query(
        "select schema::text as schema_json, \"values\"::text as values_json \
         from install_vars where singleton",
    )
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| SettingsError::Database(error.to_string()))?
    .ok_or_else(|| {
        SettingsError::Database("the install configuration row is missing".to_owned())
    })?;
    Ok(Json(InstallConfiguration {
        schema: parse(&row, "schema_json").map_err(SettingsError::Database)?,
        values: parse(&row, "values_json").map_err(SettingsError::Database)?,
    }))
}

/// Replaces the whole configuration: the schema and the values, with the audit
/// row in one transaction. `PUT` returns the stored state, so the caller sees
/// the defaults the next run will freeze.
#[utoipa::path(
    put,
    path = "/api/settings/install-vars",
    tag = "settings",
    security(("session" = [])),
    request_body = InstallConfiguration,
    responses(
        (status = 200, body = InstallConfiguration),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 413, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 415, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 422, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn put_install_vars(
    State(state): State<AppState>,
    guard: Guard<SettingsManage>,
    Json(input): Json<InstallConfiguration>,
) -> Result<Json<InstallConfiguration>, SettingsError> {
    let resolved = validate(&input.schema, &input.values).map_err(SettingsError::InvalidInput)?;
    let schema_text = serde_json::to_string(&input.schema)
        .map_err(|error| SettingsError::InvalidInput(format!("schema is not JSON: {error}")))?;
    let values = Value::Object(resolved);
    let values_text = serde_json::to_string(&values)
        .map_err(|error| SettingsError::InvalidInput(format!("values are not JSON: {error}")))?;

    let mut tx =
        state.pool.begin().await.map_err(|error| SettingsError::Database(error.to_string()))?;
    sqlx::query(
        "insert into install_vars (singleton, schema, \"values\", updated_at) \
         values (true, $1::jsonb, $2::jsonb, now()) \
         on conflict (singleton) do update set schema = excluded.schema, \
           \"values\" = excluded.\"values\", updated_at = excluded.updated_at",
    )
    .bind(&schema_text)
    .bind(&values_text)
    .execute(&mut *tx)
    .await
    .map_err(|error| SettingsError::Database(error.to_string()))?;
    insert_audit_event(&mut tx, guard.principal_id, "settings.install_vars.set", "install_vars")
        .await?;
    tx.commit().await.map_err(|error| SettingsError::Database(error.to_string()))?;

    Ok(Json(InstallConfiguration { schema: input.schema, values }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{MAX_VALUES_BYTES, validate};

    fn schema() -> serde_json::Value {
        json!({
            "type": "object",
            "title": "Install configuration",
            "properties": {
                "domain": { "type": "string", "title": "Domain", "minLength": 3 },
                "base_dn": { "type": "string", "title": "Base DN", "default": "dc=example,dc=org" },
                "groups": {
                    "type": "array", "title": "Groups",
                    "items": { "type": "string" }, "uniqueItems": true
                },
                "retries": { "type": "integer", "title": "Retries", "minimum": 1, "maximum": 5 }
            },
            "required": ["domain"],
            "additionalProperties": false
        })
    }

    #[test]
    fn typed_values_and_defaults_resolve_to_the_frozen_map() {
        let resolved = validate(
            &schema(),
            &json!({ "domain": "example.org", "groups": ["admins", "users"], "retries": 3 }),
        )
        .expect("a typed value set is accepted");
        assert_eq!(resolved["domain"], "example.org");
        assert_eq!(resolved["base_dn"], "dc=example,dc=org", "declared defaults are applied");
        assert_eq!(resolved["groups"], json!(["admins", "users"]));
    }

    #[test]
    fn unknown_keys_wrong_types_and_missing_required_values_are_refused() {
        for values in [
            json!({ "domain": "example.org", "undeclared": "x" }),
            json!({ "domain": "example.org", "retries": "three" }),
            json!({ "domain": "example.org", "groups": ["admins", 7] }),
            json!({ "base_dn": "dc=example,dc=org" }),
            json!({ "domain": "example.org", "retries": 9 }),
        ] {
            let error = validate(&schema(), &values).expect_err("the value set is refused");
            assert!(!error.contains("example.org"), "the refusal must not echo a value: {error}");
        }
    }

    #[test]
    fn secret_properties_and_values_are_refused() {
        for property in [
            json!({ "type": "string", "title": "Password", "writeOnly": true }),
            json!({ "type": "string", "title": "Password", "format": "password" }),
            json!({ "type": "string", "title": "Source", "x-urm-source-kind": "directory" }),
        ] {
            let schema = json!({
                "type": "object", "title": "Install configuration",
                "properties": { "value": property },
                "required": [], "additionalProperties": false
            });
            assert!(validate(&schema, &json!({})).is_err(), "{property} must be refused");
        }
        let error = validate(
            &schema(),
            &json!({ "domain": "example.org", "base_dn": "secret://template-run-secret-x" }),
        )
        .expect_err("a stored reference is refused");
        assert!(error.contains("base_dn"));
    }

    #[test]
    fn oversized_and_non_object_values_are_refused() {
        let error = validate(&schema(), &json!({ "domain": "x".repeat(MAX_VALUES_BYTES) }))
            .expect_err("an oversized document is refused");
        assert!(error.contains("at most"));
        assert!(validate(&schema(), &json!([])).is_err());
        assert!(validate(&schema(), &json!(null)).is_err());
    }

    #[test]
    fn resolved_defaults_count_toward_the_snapshot_size_limit() {
        let mut schema = schema();
        schema["properties"]["base_dn"]["default"] = json!("d".repeat(40_000));
        let error = validate(&schema, &json!({ "domain": "s".repeat(40_000) }))
            .expect_err("supplied values and defaults must fit in one snapshot");
        assert!(error.contains("at most"));
    }
}

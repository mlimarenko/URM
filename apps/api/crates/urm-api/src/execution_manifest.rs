//! Immutable execution manifest — the ONE canonical, transaction-bound
//! publication decision (URM-121, MR69 pass).
//!
//! Published templates and accepted requests carry complete pinned manifests.
//! Draft templates store SQL NULL, never a synthetic executable state.
//!
//! Both `templates::publish_template` (manual) and `catalog` (worker/bootstrap
//! sync) call [`freeze_for_publication`], so there is one decision path. It
//! takes the same advisory lock registration takes
//! (`urm.plugin_manifest.full_snapshot`) and reads the registry rows inside the
//! caller's transaction: publication validation and the pins see one snapshot.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use sqlx::{PgPool, Row as _};

use crate::{form_schema, graph, templates};

/// The advisory-lock literal shared with `internal::register_plugin_manifest`.
const SNAPSHOT_LOCK: &str =
    "select pg_advisory_xact_lock(hashtextextended('urm.plugin_manifest.full_snapshot', 0))";

/// Acquire before any current template or form lock, including catalog sync.
pub(crate) async fn lock_publication(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<(), FreezeError> {
    sqlx::query(SNAPSHOT_LOCK)
        .execute(&mut **tx)
        .await
        .map_err(|error| FreezeError::Database(error.to_string()))?;
    Ok(())
}

/// Membership effects belong to the access domain writer, not authored graphs.
/// Keep provider manifests installed: lifecycle reconciliation still needs them.
pub(crate) fn is_authorable_action(name: &str) -> bool {
    !matches!(name, "directory.add_to_groups" | "directory.remove_from_groups")
}

fn require_authorable_action(name: &str) -> Result<(), String> {
    if is_authorable_action(name) {
        Ok(())
    } else {
        Err(format!(
            "action '{name}' is reserved for the access lifecycle; publish an access process"
        ))
    }
}

fn require_authorable_manifest(manifest: &Value) -> Result<(), String> {
    let object = manifest.as_object().ok_or("execution manifest must be an object")?;
    let keys = [
        "state",
        "actions",
        "launch_form",
        "launch_form_origin",
        "late_forms",
        "late_form_origins",
        "subflows",
    ];
    if object.len() != keys.len()
        || keys.iter().any(|key| !object.contains_key(*key))
        || !is_pinned(manifest)
    {
        return Err("execution manifest requires complete pinned metadata".to_owned());
    }
    validate_origin(&manifest["launch_form_origin"])?;
    if !manifest["subflows"].is_object() {
        return Err("subflow pins must be an object".to_owned());
    }
    let forms = manifest["late_forms"].as_object().ok_or("late forms must be an object")?;
    let origins =
        manifest["late_form_origins"].as_object().ok_or("late form origins must be an object")?;
    if forms.keys().collect::<BTreeSet<_>>() != origins.keys().collect() {
        return Err("late form origins do not match frozen schemas".to_owned());
    }
    for origin in origins.values() {
        validate_origin(origin)?;
    }
    let entries = manifest["actions"].as_array().ok_or("pinned actions must be an array")?;
    for entry in entries {
        require_canonical_executable(entry, true)?;
        if let Some(name) = entry.get("name").and_then(Value::as_str) {
            require_authorable_action(name)?;
        }
        if let Some(undo) = entry.get("undo").filter(|undo| !undo.is_null()) {
            require_canonical_executable(undo, false)?;
            let name = undo
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| "a pinned action has an invalid undo".to_owned())?;
            require_authorable_action(name)?;
        }
    }
    Ok(())
}

fn validate_origin(origin: &Value) -> Result<(), String> {
    let object = origin.as_object().ok_or("frozen form origin must be an object")?;
    match origin["kind"].as_str() {
        Some("inline") if object.len() == 1 => Ok(()),
        Some("catalog")
            if object.len() == 3
                && origin["name"]
                    .as_str()
                    .is_some_and(|name| crate::slug::slug_problem(name).is_none())
                && origin["revision"].as_i64().is_some_and(|revision| revision > 0) =>
        {
            Ok(())
        }
        _ => Err("invalid frozen form origin".to_owned()),
    }
}

fn require_canonical_executable(entry: &Value, action: bool) -> Result<(), String> {
    let object = entry.as_object().ok_or_else(|| "invalid executable pin".to_owned())?;
    let keys =
        ["name", "package", "content_digest", "inputs_schema", "outputs_schema", "form_check"];
    if object.len() != keys.len() + usize::from(action)
        || keys.iter().any(|key| !object.contains_key(*key))
        || (action && !object.contains_key("undo"))
        || !entry["form_check"].is_boolean()
    {
        return Err("invalid executable pin: explicit form_check is required".to_owned());
    }
    if entry["form_check"] == true && (action && !entry["undo"].is_null()) {
        return Err("form check pin cannot have undo".to_owned());
    }
    if entry["form_check"] == true
        && entry["name"].as_str().is_some_and(crate::access::process::is_access_action)
    {
        return Err("mutating access executable cannot be a form check".to_owned());
    }
    require_managed_resource_action(&entry["inputs_schema"])?;
    Ok(())
}

fn require_managed_resource_action(inputs_schema: &Value) -> Result<(), String> {
    if inputs_schema.get("x-urm-resource-action") == Some(&Value::Bool(true)) {
        return Err("provider resource actions require resource.execute".to_owned());
    }
    Ok(())
}

/// Only the explicitly pinned state can authorize preparation of a run.
pub(crate) fn is_pinned(manifest: &Value) -> bool {
    manifest.get("state").and_then(Value::as_str) == Some("pinned")
}

/// A manifest cannot authorize a start without an explicitly frozen, valid
/// launch form.
pub(crate) fn launch_form(manifest: &Value) -> Result<&Value, String> {
    if !is_pinned(manifest) {
        return Err("execution manifest is not pinned".to_owned());
    }
    require_authorable_manifest(manifest)?;
    let schema = manifest
        .get("launch_form")
        .ok_or_else(|| "execution manifest has no launch form".to_owned())?;
    form_schema::validate_form_schema(schema)
        .map_err(|_| "execution manifest launch form is invalid".to_owned())?;
    Ok(schema)
}

/// The pinned action names, or an empty set for any malformed/non-pinned value.
pub(crate) fn pinned_action_names(manifest: &Value) -> BTreeSet<String> {
    manifest
        .get("actions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.get("name").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

/// Builds the FROZEN classification catalog from a pinned manifest: the action
/// schemas are exactly the publication-time pins, and the secret names are the
/// DB's own (secret names are not part of code identity). This is the one owner
/// every run-form/prepare/substitution boundary uses; it never reads the live
/// `plugin_manifest`, so a newer registry schema cannot reclassify a run that
/// was published against P1.
///
/// # Errors
///
/// Returns a message when the manifest is not pinned, an entry lacks a name or
/// `inputs_schema`, or the secret-name query fails.
pub(crate) async fn catalog_for_manifest(
    pool: &PgPool,
    manifest: &Value,
) -> Result<graph::ActionCatalog, String> {
    if !is_pinned(manifest) {
        return Err("execution manifest is not pinned".to_owned());
    }
    require_authorable_manifest(manifest)?;
    let entries = manifest
        .get("actions")
        .and_then(Value::as_array)
        .ok_or_else(|| "execution manifest is not pinned".to_owned())?;
    let mut actions = BTreeMap::new();
    let mut form_checks = BTreeSet::new();
    let mut previous_name: Option<&str> = None;
    for entry in entries {
        let name = entry
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| "a pinned action has no name".to_owned())?;
        if previous_name.is_some_and(|previous| previous >= name) {
            return Err("pinned action names must be unique and sorted".to_owned());
        }
        previous_name = Some(name);
        let inputs = entry
            .get("inputs_schema")
            .cloned()
            .ok_or_else(|| format!("pinned action '{name}' has no inputs_schema"))?;
        if !inputs.is_object() {
            return Err(format!("pinned action '{name}' has a non-object inputs_schema"));
        }
        let outputs = entry
            .get("outputs_schema")
            .filter(|schema| schema.is_object())
            .cloned()
            .ok_or_else(|| format!("pinned action '{name}' has no object outputs_schema"))?;
        match entry.get("form_check") {
            Some(Value::Bool(true)) => {
                if entry.get("undo").is_some_and(|undo| !undo.is_null()) {
                    return Err(format!("pinned form check '{name}' has undo"));
                }
                form_checks.insert(name.to_owned());
            }
            Some(Value::Bool(false)) => {}
            _ => return Err(format!("pinned action '{name}' has invalid form_check")),
        }
        actions.insert(name.to_owned(), graph::ActionSchemas { inputs, outputs });
    }
    let secret_names: BTreeSet<String> = sqlx::query_scalar(crate::secrets::CREDENTIAL_NAMES_QUERY)
        .fetch_all(pool)
        .await
        .map_err(|error| error.to_string())?
        .into_iter()
        .collect();
    Ok(graph::ActionCatalog::new(actions, secret_names).with_form_checks(form_checks))
}

/// Why a publication could not be pinned. Every variant refuses the
/// publication; none produces a partial or fallback manifest.
#[derive(Debug)]
pub(crate) enum FreezeError {
    /// The graph is invalid or violates the catalog (`unknown_action`,
    /// `secret_literal`, unclassifiable form).
    Validation(Vec<graph::Violation>),
    /// A requested action, its schema, or its original undo binding is absent
    /// from the frozen snapshot.
    Rejected(String),
    /// The registry read itself failed.
    Database(String),
}

impl std::fmt::Display for FreezeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Validation(violations) => write!(f, "{}", graph::violations_message(violations)),
            Self::Rejected(message) | Self::Database(message) => write!(f, "{message}"),
        }
    }
}

/// Freezes the publication decision for `body` inside `tx`: locks the manifest
/// snapshot, loads the registry catalog from the same transaction, validates
/// the graph, and embeds one [`ActionExecutable`] per graph action (sorted by
/// name, once each) together with its ORIGINAL undo binding.
///
/// An action-less graph still freezes its explicit launch form. A graph action
/// whose registry row, `inputs_schema`/`outputs_schema`, or undo target is
/// missing refuses the publication.
pub(crate) async fn freeze_for_publication(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    name: &str,
    body: &Value,
) -> Result<Value, FreezeError> {
    lock_publication(tx).await?;

    let catalog = templates::load_action_catalog(tx)
        .await
        .map_err(|error| FreezeError::Database(format!("{error:?}")))?;
    graph::validate_with_catalog(body, &catalog).map_err(FreezeError::Validation)?;
    crate::access::process::validate_policy(body).map_err(FreezeError::Rejected)?;
    templates::notification_source_gate(tx, body).await.map_err(|error| match error {
        templates::TemplatesError::Database(message) => FreezeError::Database(message),
        other => FreezeError::Rejected(format!("publication source policy is invalid: {other:?}")),
    })?;
    let definition = body.get("launch_form").ok_or_else(|| {
        FreezeError::Rejected("publication requires explicit launch_form".to_owned())
    })?;
    let (schema, launch_form_origin) = resolve_form(tx, definition).await?;
    crate::resource_operations::launch_context::validate(body, &schema)
        .map_err(FreezeError::Rejected)?;
    graph::validate_launch_form_flows(body, &schema, &catalog).map_err(FreezeError::Rejected)?;
    let (late_forms, late_form_origins) = resolve_late_forms(tx, body, &catalog).await?;
    let subflows = crate::run_subflows::freeze_subflows(tx, name, body)
        .await
        .map_err(FreezeError::Rejected)?;
    graph::validate_subflow_bindings(body, &late_forms, &catalog, &subflows, &schema)
        .map_err(FreezeError::Rejected)?;

    let names = graph::referenced_action_names(body);
    if names.is_empty() {
        return Ok(
            json!({ "state": "pinned", "actions": [], "launch_form": schema, "launch_form_origin": launch_form_origin, "late_forms": late_forms, "late_form_origins": late_form_origins, "subflows":subflows }),
        );
    }

    let rows = load_executables(tx, &names).await?;
    let mut undos = BTreeSet::new();
    for row in rows.values() {
        if let Some(undo) = row.get::<Option<String>, _>("undo") {
            undos.insert(undo);
        }
    }
    let undo_rows =
        if undos.is_empty() { BTreeMap::new() } else { load_executables(tx, &undos).await? };

    let mut actions = Vec::with_capacity(names.len());
    for name in &names {
        let row = rows.get(name).ok_or_else(|| {
            FreezeError::Rejected(format!("Действие «{name}» не зарегистрировано."))
        })?;
        let mut action = executable(row)?;
        let undo = match row.get::<Option<String>, _>("undo") {
            None => Value::Null,
            Some(undo) => {
                let undo_row = undo_rows.get(&undo).ok_or_else(|| {
                    FreezeError::Rejected(format!(
                        "Для действия «{name}» не зарегистрирована компенсация «{undo}»."
                    ))
                })?;
                executable(undo_row)?
            }
        };
        action.as_object_mut().expect("an executable is an object").insert("undo".to_owned(), undo);
        actions.push(action);
    }

    Ok(
        json!({ "state": "pinned", "actions": actions, "launch_form": schema, "launch_form_origin": launch_form_origin, "late_forms": late_forms, "late_form_origins": late_form_origins, "subflows":subflows }),
    )
}

pub(crate) async fn freeze_late_forms(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    body: &Value,
    catalog: &graph::ActionCatalog,
) -> Result<BTreeMap<String, Value>, FreezeError> {
    let (schemas, _) = resolve_late_forms(tx, body, catalog).await?;
    graph::validate_draft_output_bindings(body, &schemas, catalog)
        .map_err(FreezeError::Validation)?;
    Ok(schemas)
}

async fn resolve_late_forms(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    body: &Value,
    _catalog: &graph::ActionCatalog,
) -> Result<(BTreeMap<String, Value>, BTreeMap<String, Value>), FreezeError> {
    let mut forms = BTreeMap::new();
    let mut origins = BTreeMap::new();
    for node in body["nodes"].as_array().into_iter().flatten() {
        if node["type"] == "form" {
            let id = node["id"]
                .as_str()
                .ok_or_else(|| FreezeError::Rejected("form node has no id".to_owned()))?;
            let (schema, origin) = resolve_form(tx, &node["form"]).await?;
            forms.insert(id.to_owned(), schema);
            origins.insert(id.to_owned(), origin);
        }
    }
    Ok((forms, origins))
}

/// New intake reads exactly the publication-owned late schemas, never live forms.
pub(crate) fn validate_frozen_bindings(
    body: &Value,
    manifest: &Value,
    catalog: &graph::ActionCatalog,
) -> Result<(), String> {
    require_authorable_manifest(manifest)?;
    validate_form_origin(
        &body["launch_form"],
        &manifest["launch_form"],
        &manifest["launch_form_origin"],
    )?;
    let forms: BTreeMap<String, Value> = serde_json::from_value(
        manifest.get("late_forms").cloned().ok_or("late forms are not pinned")?,
    )
    .map_err(|_| "invalid frozen late forms")?;
    let nodes: BTreeMap<_, _> = body["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|node| node["type"] == "form")
        .filter_map(|node| node["id"].as_str().map(|id| (id, node)))
        .collect();
    if forms.keys().map(String::as_str).collect::<BTreeSet<_>>() != nodes.keys().copied().collect()
    {
        return Err("frozen late forms do not match graph form nodes".to_owned());
    }
    for (id, schema) in &forms {
        form_schema::validate_form_schema(schema).map_err(|_| "invalid frozen late form schema")?;
        let definition = &nodes[id.as_str()]["form"];
        validate_form_origin(definition, schema, &manifest["late_form_origins"][id])?;
    }
    crate::run_subflows::validate_frozen_manifest(body, manifest)?;
    graph::validate_subflow_bindings(
        body,
        &forms,
        catalog,
        &manifest["subflows"],
        &manifest["launch_form"],
    )?;
    Ok(())
}

fn validate_form_origin(definition: &Value, schema: &Value, origin: &Value) -> Result<(), String> {
    match form_schema::form_definition(definition)? {
        form_schema::FormDefinition::Inline { schema: authored } => {
            if origin["kind"] != "inline" || authored != *schema {
                return Err("frozen form differs from inline definition".to_owned());
            }
        }
        form_schema::FormDefinition::Catalog { name } => {
            if origin["kind"] != "catalog" || origin["name"] != name {
                return Err("frozen catalog form origin differs from authored reference".to_owned());
            }
        }
    }
    Ok(())
}

async fn resolve_form(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    definition: &Value,
) -> Result<(Value, Value), FreezeError> {
    let (schema, origin) =
        match form_schema::form_definition(definition).map_err(FreezeError::Rejected)? {
            form_schema::FormDefinition::Inline { schema } => (schema, json!({"kind":"inline"})),
            form_schema::FormDefinition::Catalog { name } => {
                let row = sqlx::query(
                    "select schema, revision from form where name = $1 and published for share",
                )
                .bind(&name)
                .fetch_optional(&mut **tx)
                .await
                .map_err(|error| FreezeError::Database(error.to_string()))?
                .ok_or_else(|| FreezeError::Rejected(format!("form '{name}' is not published")))?;
                (
                    row.get::<Value, _>("schema"),
                    json!({"kind":"catalog","name":name,"revision":row.get::<i64,_>("revision")}),
                )
            }
        };
    form_schema::validate_form_schema(&schema)
        .map_err(|_| FreezeError::Rejected("resolved form schema is invalid".to_owned()))?;
    Ok((schema, origin))
}

/// Reads the named `kind = 'action'` rows into a map keyed by name. Names are
/// globally unique across packages (the manifest registration rejects a
/// duplicate), so this is the exact owning row.
async fn load_executables(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    names: &BTreeSet<String>,
) -> Result<BTreeMap<String, sqlx::postgres::PgRow>, FreezeError> {
    let names: Vec<String> = names.iter().cloned().collect();
    let rows = sqlx::query(
        "select name, package, content_digest, inputs_schema::text as inputs_schema, \
                outputs_schema::text as outputs_schema, undo, form_check \
         from plugin_manifest where kind = 'action' and name = any($1)",
    )
    .bind(&names)
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| FreezeError::Database(error.to_string()))?;
    Ok(rows.into_iter().map(|row| (row.get::<String, _>("name"), row)).collect())
}

/// One `ActionExecutable`: `name`, `package`, `content_digest` and the two
/// schemas. A missing `inputs_schema` or `outputs_schema` refuses the freeze
/// rather than pinning a schema-less executable.
fn executable(row: &sqlx::postgres::PgRow) -> Result<Value, FreezeError> {
    let name: String = row.get("name");
    require_authorable_action(&name).map_err(FreezeError::Rejected)?;
    let inputs = decode_schema(row, "inputs_schema", &name)?;
    require_managed_resource_action(&inputs).map_err(FreezeError::Rejected)?;
    let outputs = decode_schema(row, "outputs_schema", &name)?;
    Ok(json!({
        "name": name,
        "package": row.get::<String, _>("package"),
        "content_digest": row.get::<String, _>("content_digest"),
        "inputs_schema": inputs,
        "outputs_schema": outputs,
        "form_check": row.get::<bool, _>("form_check"),
    }))
}

fn decode_schema(
    row: &sqlx::postgres::PgRow,
    column: &str,
    name: &str,
) -> Result<Value, FreezeError> {
    let text: Option<String> = row.get(column);
    let text = text.ok_or_else(|| {
        FreezeError::Rejected(format!("У действия «{name}» отсутствует схема {column}."))
    })?;
    let schema: Value = serde_json::from_str(&text).map_err(|error| {
        FreezeError::Database(format!("stored {column} is not valid JSON: {error}"))
    })?;
    if !schema.is_object() {
        return Err(FreezeError::Rejected(format!(
            "У действия «{name}» схема {column} должна быть объектом."
        )));
    }
    Ok(schema)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    fn manifest() -> Value {
        json!({
            "state":"pinned", "actions":[],
            "launch_form":{"type":"object","title":"Launch","properties":{},"required":[],"additionalProperties":false},
            "launch_form_origin":{"kind":"inline"}, "late_forms":{}, "late_form_origins":{}, "subflows":{}
        })
    }

    #[test]
    fn published_manifest_rejects_direct_resource_actions_and_undo() {
        let pin = json!({"name":"provider.edit", "package":"provider", "content_digest":"sha256:abc",
            "inputs_schema":{"type":"object","x-urm-resource-action":true},
            "outputs_schema":{"type":"object"}, "form_check":false, "undo":null});
        let mut value = manifest();
        value["actions"] = json!([pin.clone()]);
        assert!(super::launch_form(&value).is_err());
        let mut ordinary = pin.clone();
        ordinary["inputs_schema"] = json!({"type":"object"});
        value["actions"] = json!([ordinary.clone()]);
        assert!(super::launch_form(&value).is_ok());
        let mut undo = pin;
        undo.as_object_mut().unwrap().remove("undo");
        ordinary["undo"] = undo;
        value["actions"] = json!([ordinary]);
        assert!(super::launch_form(&value).is_err());
    }

    #[test]
    fn complete_empty_publication_is_valid_but_missing_metadata_is_not() {
        let complete = manifest();
        assert!(super::launch_form(&complete).is_ok());
        for key in [
            "actions",
            "launch_form",
            "launch_form_origin",
            "late_forms",
            "late_form_origins",
            "subflows",
        ] {
            let mut incomplete = complete.clone();
            incomplete.as_object_mut().unwrap().remove(key);
            assert!(super::launch_form(&incomplete).is_err(), "missing {key}");
        }
        assert!(
            super::launch_form(&json!({"state":"unavailable","reason":"not-recorded"})).is_err()
        );
    }

    #[test]
    fn frozen_catalog_origin_requires_name_and_positive_revision_not_history_identity() {
        let mut pin = manifest();
        pin["launch_form_origin"] = json!({"kind":"catalog","name":"launch","revision":2});
        assert!(super::launch_form(&pin).is_ok());
        for invalid in [
            json!({"kind":"catalog","name":"launch","version":2}),
            json!({"kind":"catalog","name":"launch","revision":0}),
            json!({"kind":"inline","name":"fabricated"}),
        ] {
            pin["launch_form_origin"] = invalid;
            assert!(super::launch_form(&pin).is_err());
        }
    }
}

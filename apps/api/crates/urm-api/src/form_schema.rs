//! Structural validation of a current form schema.
//!
//! A form schema is a deliberately small, flat subset of JSON Schema: a root
//! `object` with scalar properties or bounded string lists and no nesting. Nothing here is a general
//! JSON-Schema validator — it is the canonical subset the catalog and the
//! form renderer agree on, so an author’s schema is either accepted whole or
//! refused with every violation addressed by JSON Pointer. Unknown keywords,
//! `$ref` and nested objects are rejected rather
//! than silently ignored: a keyword this API does not enforce must never look
//! enforced.
//!
//! The accepted subset:
//!
//! - root keys `type` (`"object"`), `title` (non-blank, ≤160), optional
//!   `description` (≤1000), `properties` (≤100), `required` (unique known
//!   property names, possibly empty) and `additionalProperties: false`
//!   (mandatory);
//! - each property is an identifier (`[A-Za-z_][A-Za-z0-9_]*`, ≤80) whose
//!   value declares `type` (`string`/`boolean`/`integer`/`number`), `title`
//!   (non-blank, ≤160), optional `description` (≤1000), optional `format`
//!   (`email`/`date`/`password` and registry identity formats, strings only), optional string `enum`
//!   (1..=100 unique values, strings only), optional `default`,
//!   `minLength`/`maxLength` (strings), `minimum`/`maximum` (numbers) and
//!   `writeOnly`;
//! - string lists require `items: {type: "string"}` and `uniqueItems: true`,
//!   optional integer `minItems`/`maxItems` in 0..=100, and a hard cap of 100;
//!   registry identity lists declare their format on items, not the array;
//! - string enums support `x-urm-enum-labels`; root `x-urm-order` covers every
//!   property exactly once. These annotations survive publication unchanged;
//! - `x-urm-visible-if` and `x-urm-required-if` carry one typed comparison over
//!   a declared non-secret sibling. A `x-urm-required-if` predicate is allowed
//!   only on a property listed in `required` and enforces presence only while
//!   the comparison matches the resolved values;
//! - `x-urm-single` marks a string property whose picker accepts one value;
//! - a secret property (`format: "password"` or `writeOnly: true`) is a
//!   string and carries no `default` and no `enum`;
//! - a `default` must satisfy the property’s type, `format`, `enum` and
//!   bounds, checked by compiling the property’s effective sub-schema with
//!   `jsonschema` — the same engine the source and action boundaries use.
//!
//! The serialized document is capped at [`MAX_SCHEMA_BYTES`].

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use utoipa::ToSchema;

/// The largest serialized form schema accepted, in bytes.
const MAX_SCHEMA_BYTES: usize = 64 * 1024;
/// The largest `title`, in Unicode scalar values.
const MAX_TITLE: usize = 160;
/// The largest `description`, in Unicode scalar values.
const MAX_DESCRIPTION: usize = 1000;
/// The largest number of declared properties.
const MAX_PROPERTIES: usize = 100;
/// The largest property name, in bytes (identifier ASCII).
const MAX_PROPERTY_NAME: usize = 80;
/// The largest number of `enum` values.
const MAX_ENUM_VALUES: usize = 100;
/// The largest number of entries in a string list, even without `maxItems`.
const MAX_LIST_ITEMS: usize = 100;

/// Browser transport vocabulary; the pinned form supplies field-specific constraints.
/// Keep loose serde intake so invalid values receive the validator's value-free 400.
pub(crate) fn form_values_schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
    use utoipa::openapi::schema::{AnyOfBuilder, ArrayBuilder, ObjectBuilder, Schema, Type};

    let values: utoipa::openapi::RefOr<Schema> = AnyOfBuilder::new()
        .item(ObjectBuilder::new().schema_type(Type::String))
        .item(ObjectBuilder::new().schema_type(Type::Boolean))
        .item(ObjectBuilder::new().schema_type(Type::Number))
        .item(
            ArrayBuilder::new()
                .items(ObjectBuilder::new().schema_type(Type::String))
                .unique_items(true)
                .max_items(Some(MAX_LIST_ITEMS)),
        )
        .into();
    ObjectBuilder::new().schema_type(Type::Object).additional_properties(Some(values)).into()
}

/// A waiting late form has no answer yet; submitted answers use the same map.
pub(crate) fn optional_form_values_schema()
-> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
    use utoipa::openapi::schema::{AnyOfBuilder, ObjectBuilder, Type};

    AnyOfBuilder::new()
        .item(form_values_schema())
        .item(ObjectBuilder::new().schema_type(Type::Null))
        .into()
}

/// Root keywords this subset enforces. Anything else is refused.
const ROOT_KEYS: [&str; 7] = [
    "type",
    "title",
    "description",
    "properties",
    "required",
    "additionalProperties",
    "x-urm-order",
];

/// Property keywords this subset enforces. Anything else is refused.
const PROPERTY_KEYS: [&str; 21] = [
    "type",
    "title",
    "description",
    "format",
    "enum",
    "default",
    "minLength",
    "maxLength",
    "minimum",
    "maximum",
    "writeOnly",
    "readOnly",
    "x-urm-enum-labels",
    "x-urm-visible-if",
    "x-urm-required-if",
    "x-urm-source-kind",
    "x-urm-managed-group-source",
    "x-urm-compute",
    "x-urm-role-groups",
    "x-urm-multiline",
    "x-urm-single",
];

/// The property `type` values (`integer` is a distinct type, not `number`).
const PROPERTY_TYPES: [&str; 4] = ["string", "boolean", "integer", "number"];

/// The string `format` values. `password` is a secret marker, not a format
/// `jsonschema` knows.
const STRING_FORMATS: [&str; 6] =
    ["email", "date", "password", "urm-person-id", "urm-account-id", "urm-group-id"];
const REGISTRY_FORMATS: [&str; 3] = ["urm-person-id", "urm-account-id", "urm-group-id"];

/// One rejected rule: a stable machine code, the JSON-Pointer address and the
/// human message. The cross-language contract the SPA and the form renderer
/// read.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct FormViolation {
    pub(crate) path: String,
    pub(crate) code: String,
    pub(crate) message: String,
}

/// Authoring reference. Publication resolves and freezes the current published form.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum FormDefinition {
    Inline { schema: Value },
    Catalog { name: String },
}

pub(crate) fn form_definition(value: &Value) -> Result<FormDefinition, String> {
    let definition: FormDefinition = serde_json::from_value(value.clone())
        .map_err(|_| "form definition must be inline schema or catalog name".to_owned())?;
    match &definition {
        FormDefinition::Inline { schema } => {
            validate_form_schema(schema).map_err(|violations| {
                violations
                    .into_iter()
                    .map(|item| format!("{}: {}", item.path, item.message))
                    .collect::<Vec<_>>()
                    .join("; ")
            })?;
        }
        FormDefinition::Catalog { name } => {
            if crate::slug::slug_problem(name).is_some() {
                return Err("catalog form requires a form slug".to_owned());
            }
        }
    }
    Ok(definition)
}

/// The property being validated, once its own type rules are known — the
/// bundle the `default`/`enum`/bounds checks share instead of re-deriving.
struct PropertyContext<'a> {
    path: &'a str,
    kind: Option<&'static str>,
    format: Option<&'static str>,
    secret: bool,
}

/// Validates `schema`, returning every violation found, or `Ok(())`.
///
/// # Errors
///
/// Returns the full list of violations; a blank list is never returned (the
/// caller treats an empty list as valid).
pub(crate) fn validate_form_schema(schema: &Value) -> Result<(), Vec<FormViolation>> {
    if let Ok(serialized) = serde_json::to_string(schema)
        && serialized.len() > MAX_SCHEMA_BYTES
    {
        return Err(vec![violation(
            "/",
            "schema_too_large",
            format!("the serialized schema must be at most {MAX_SCHEMA_BYTES} bytes"),
        )]);
    }
    let Some(object) = schema.as_object() else {
        return Err(vec![violation(
            "/",
            "schema_not_object",
            "a form schema must be a JSON object",
        )]);
    };

    let mut violations = Vec::new();
    check_root_scalars(object, &mut violations);
    check_properties(object, &mut violations);
    if violations.is_empty() { Ok(()) } else { Err(violations) }
}

fn violation(path: impl Into<String>, code: &str, message: impl Into<String>) -> FormViolation {
    FormViolation { path: path.into(), code: code.to_owned(), message: message.into() }
}

/// Public callers provide values; only persisted, API-minted secret references
/// may cross the internal schedule/worker boundary.
#[derive(Clone, Copy)]
pub(crate) enum InputPolicy {
    Public,
    Stored,
}

pub(crate) fn secret_fields(schema: &Value) -> BTreeSet<String> {
    schema
        .get("properties")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(_, property)| {
            property.get("writeOnly") == Some(&Value::Bool(true))
                || property.get("format").and_then(Value::as_str) == Some("password")
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// Validate flat typed inputs and apply defaults without ever formatting an
/// input value into an error (a rejected value can itself be a secret).
pub(crate) fn validate_inputs(
    schema: &Value,
    input: &Value,
    policy: InputPolicy,
) -> Result<Map<String, Value>, String> {
    validate_form_schema(schema).map_err(|_| "launch form schema is unavailable".to_owned())?;
    let properties = schema["properties"].as_object().expect("validated properties");
    let supplied =
        input.as_object().cloned().ok_or_else(|| "variables must be a JSON object".to_owned())?;
    let secrets = secret_fields(schema);
    for (name, value) in &supplied {
        check_input_transport(name, value, properties, &secrets, policy)?;
    }
    let mut values = Map::new();
    let controllers: BTreeSet<&str> = properties.values().flat_map(predicate_controllers).collect();
    let required: BTreeSet<&str> = schema["required"]
        .as_array()
        .expect("validated required")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for name in dependency_order(properties).expect("validated dependencies") {
        let property = &properties[&name];
        if !property
            .get(VISIBILITY_ANNOTATION)
            .is_none_or(|predicate| predicate_matches(predicate, &values))
        {
            if supplied.contains_key(&name) {
                return Err(format!("hidden launch form field '{name}' must not be supplied"));
            }
            continue;
        }
        let Some(value) = supplied.get(&name).or_else(|| property.get("default")) else {
            if required_now(&name, property, &required, &values) {
                return Err(format!("required launch form field '{name}' is missing"));
            }
            continue;
        };
        check_input_transport(&name, value, properties, &secrets, policy)?;
        values.insert(name.clone(), value.clone());
        check_input_constraints(
            &name,
            value,
            property,
            controllers.contains(name.as_str()),
            matches!(policy, InputPolicy::Stored) && secrets.contains(&name),
        )?;
    }
    Ok(values)
}

/// Registry identities from resolved form values; names and display labels carry no type.
#[derive(Default)]
pub(crate) struct RegistryInputIds {
    pub(crate) people: Vec<sqlx::types::Uuid>,
    pub(crate) accounts: Vec<sqlx::types::Uuid>,
    pub(crate) groups: Vec<sqlx::types::Uuid>,
}

pub(crate) fn registry_input_ids(
    schema: &Value,
    values: &Map<String, Value>,
) -> Result<RegistryInputIds, String> {
    let mut people = BTreeSet::new();
    let mut accounts = BTreeSet::new();
    let mut groups = BTreeSet::new();
    for (name, property) in
        schema.get("properties").and_then(Value::as_object).into_iter().flatten()
    {
        let list = property.get("type").and_then(Value::as_str) == Some("array")
            && property.pointer("/items/type").and_then(Value::as_str) == Some("string");
        let format = if list {
            property.pointer("/items/format")
        } else if property.get("type").and_then(Value::as_str) == Some("string") {
            property.get("format")
        } else {
            None
        };
        let ids = match format.and_then(Value::as_str) {
            Some("urm-person-id") => &mut people,
            Some("urm-account-id") => &mut accounts,
            Some("urm-group-id") => &mut groups,
            _ => continue,
        };
        let Some(value) = values.get(name) else { continue };
        let error = || format!("field '{name}' must contain registry UUIDs");
        let entries = if list {
            value.as_array().ok_or_else(error)?.as_slice()
        } else {
            std::slice::from_ref(value)
        };
        for entry in entries {
            let id = entry
                .as_str()
                .and_then(|value| sqlx::types::Uuid::parse_str(value).ok())
                .ok_or_else(error)?;
            ids.insert(id);
        }
    }
    Ok(RegistryInputIds {
        people: people.into_iter().collect(),
        accounts: accounts.into_iter().collect(),
        groups: groups.into_iter().collect(),
    })
}

fn check_input_constraints(
    name: &str,
    value: &Value,
    property: &Value,
    controller: bool,
    stored_secret: bool,
) -> Result<(), String> {
    if controller && value.is_number() {
        let controller_kind = property["type"].as_str().unwrap_or("");
        if !predicate_number(value, controller_kind) {
            return Err(format!("field '{name}' exceeds visibility numeric range"));
        }
    }
    if stored_secret {
        // Stored references stand in for constraints checked before encryption
        // at the public acceptance boundary.
        return Ok(());
    }
    let property = property.as_object().expect("validated property");
    if is_source_field(name, property)
        && value.as_str().is_none_or(|value| sqlx::types::Uuid::parse_str(value).is_err())
    {
        return Err(format!("field '{name}' must be a source UUID"));
    }
    let kind = property["type"].as_str().expect("validated type");
    let format = property
        .get("format")
        .and_then(Value::as_str)
        .and_then(|format| STRING_FORMATS.iter().copied().find(|known| *known == format));
    if !default_matches(&default_subschema(kind, format, property), value) {
        return Err(format!("field '{name}' does not satisfy the launch form schema"));
    }
    Ok(())
}

/// Check field membership and transport before any schema constraint, so no
/// value (including a secret) appears in a validation error.
fn check_input_transport(
    name: &str,
    value: &Value,
    properties: &Map<String, Value>,
    secrets: &BTreeSet<String>,
    policy: InputPolicy,
) -> Result<(), String> {
    if !properties.contains_key(name) {
        return Err(format!("unknown launch form field '{name}'"));
    }
    let string_list = properties[name].get("type").and_then(Value::as_str) == Some("array")
        && value.as_array().is_some_and(|items| items.iter().all(Value::is_string));
    if !(value.is_string() || value.is_boolean() || value.is_number() || string_list) {
        return Err(format!("field '{name}' must be a typed scalar or string list"));
    }
    match input_reference_problem(value, policy, secrets.contains(name)) {
        Some(InputReferenceProblem::Public) => {
            Err(format!("field '{name}' must not contain a secret reference"))
        }
        Some(InputReferenceProblem::MissingStored) => {
            Err(format!("secret field '{name}' requires a stored reference"))
        }
        Some(InputReferenceProblem::NonSecret) => {
            Err(format!("non-secret field '{name}' must not contain a secret reference"))
        }
        None => Ok(()),
    }
}

/// Transport policy is independent of property constraints: stored secret
/// references stand in for values already validated before encryption.
#[derive(Debug, PartialEq, Eq)]
enum InputReferenceProblem {
    Public,
    MissingStored,
    NonSecret,
}

fn input_reference_problem(
    value: &Value,
    policy: InputPolicy,
    secret: bool,
) -> Option<InputReferenceProblem> {
    let contains_reference = contains_secret_reference(value);
    match policy {
        InputPolicy::Public if contains_reference => Some(InputReferenceProblem::Public),
        InputPolicy::Stored if secret => {
            let valid = value
                .as_str()
                .and_then(|text| text.strip_prefix("secret://"))
                .is_some_and(valid_stored_reference_name);
            if valid { None } else { Some(InputReferenceProblem::MissingStored) }
        }
        InputPolicy::Stored if contains_reference => Some(InputReferenceProblem::NonSecret),
        _ => None,
    }
}

fn valid_stored_reference_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
}

/// References are forbidden even inside rejected nested transport values.
pub(crate) fn contains_secret_reference(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains("secret://"),
        Value::Array(items) => items.iter().any(contains_secret_reference),
        Value::Object(items) => items.values().any(contains_secret_reference),
        _ => false,
    }
}

fn check_root_scalars(object: &Map<String, Value>, violations: &mut Vec<FormViolation>) {
    for key in object.keys() {
        if !ROOT_KEYS.contains(&key.as_str()) {
            violations.push(violation(
                format!("/{key}"),
                "unknown_keyword",
                format!("unsupported form schema keyword `{key}`"),
            ));
        }
    }
    match object.get("type") {
        Some(Value::String(kind)) if kind == "object" => {}
        Some(_) => violations.push(violation(
            "/type",
            "root_type",
            "the form schema root `type` must be \"object\"",
        )),
        None => violations.push(violation(
            "/type",
            "root_type",
            "the form schema root must declare `type: \"object\"`",
        )),
    }
    check_title(object.get("title"), "/title", violations);
    check_description(object.get("description"), "/description", violations);
    match object.get("additionalProperties") {
        Some(Value::Bool(false)) => {}
        Some(_) => violations.push(violation(
            "/additionalProperties",
            "additional_properties",
            "`additionalProperties` must be `false`",
        )),
        None => violations.push(violation(
            "/additionalProperties",
            "additional_properties",
            "`additionalProperties: false` is required",
        )),
    }
}

fn check_title(value: Option<&Value>, path: &str, violations: &mut Vec<FormViolation>) {
    match value {
        Some(Value::String(title))
            if !title.trim().is_empty() && title.chars().count() <= MAX_TITLE => {}
        Some(Value::String(title)) if title.trim().is_empty() => {
            violations.push(violation(path, "title_invalid", "`title` must not be blank"));
        }
        Some(Value::String(_)) => violations.push(violation(
            path,
            "title_invalid",
            format!("`title` must be at most {MAX_TITLE} characters"),
        )),
        Some(_) => {
            violations.push(violation(path, "title_invalid", "`title` must be a string"));
        }
        None => violations.push(violation(path, "title_invalid", "`title` is required")),
    }
}

fn check_description(value: Option<&Value>, path: &str, violations: &mut Vec<FormViolation>) {
    match value {
        None => {}
        Some(Value::String(description)) if description.chars().count() <= MAX_DESCRIPTION => {}
        Some(Value::String(_)) => violations.push(violation(
            path,
            "description_invalid",
            format!("`description` must be at most {MAX_DESCRIPTION} characters"),
        )),
        Some(_) => violations.push(violation(
            path,
            "description_invalid",
            "`description` must be a string",
        )),
    }
}

fn check_properties(object: &Map<String, Value>, violations: &mut Vec<FormViolation>) {
    let Some(properties) = object.get("properties").and_then(Value::as_object) else {
        match object.get("properties") {
            Some(_) => violations.push(violation(
                "/properties",
                "properties_invalid",
                "`properties` must be an object",
            )),
            None => violations.push(violation(
                "/properties",
                "properties_invalid",
                "`properties` is required",
            )),
        }
        return;
    };
    if properties.len() > MAX_PROPERTIES {
        violations.push(violation(
            "/properties",
            "properties_invalid",
            format!("at most {MAX_PROPERTIES} properties are supported"),
        ));
    }
    for (name, property) in properties {
        validate_property(&format!("/properties/{name}"), name, property, properties, violations);
    }
    check_visibility(properties, violations);
    check_required_if(object.get("required"), properties, violations);
    check_managed_group_sources(object.get("required"), properties, violations);
    check_required(object.get("required"), properties, violations);
    if let Some(order) = object.get("x-urm-order") {
        let valid = order.as_array().is_some_and(|entries| {
            let names: Option<BTreeSet<&str>> = entries.iter().map(Value::as_str).collect();
            names.is_some_and(|names| {
                entries.len() == properties.len()
                    && names.len() == entries.len()
                    && names.iter().all(|name| properties.contains_key(*name))
            })
        });
        if !valid {
            violations.push(violation(
                "/x-urm-order",
                "order_invalid",
                "`x-urm-order` must name every property exactly once",
            ));
        }
    }
}

fn validate_property(
    path: &str,
    name: &str,
    value: &Value,
    properties: &Map<String, Value>,
    violations: &mut Vec<FormViolation>,
) {
    if property_name_problem(name) {
        violations.push(violation(
            path,
            "property_key",
            format!("property names must be identifiers of latin letters, digits and underscores, at most {MAX_PROPERTY_NAME} characters"),
        ));
    }
    let Some(property) = value.as_object() else {
        violations.push(violation(path, "property_not_object", "each property must be an object"));
        return;
    };
    if property.get("type").and_then(Value::as_str) == Some("array") {
        check_list(property, path, violations);
        return;
    }
    for key in property.keys() {
        if !PROPERTY_KEYS.contains(&key.as_str()) {
            violations.push(violation(
                format!("{path}/{key}"),
                "unknown_keyword",
                format!("unsupported property keyword `{key}`"),
            ));
        }
    }
    let kind = property_kind(property, path, violations);
    check_title(property.get("title"), &format!("{path}/title"), violations);
    check_description(property.get("description"), &format!("{path}/description"), violations);
    let format = property_format(property, kind, path, violations);
    let secret = property_secret(property, format, path, violations);
    let context = PropertyContext { path, kind, format, secret };
    if format.is_some_and(|format| REGISTRY_FORMATS.contains(&format)) && secret {
        violations.push(violation(
            format!("{path}/writeOnly"),
            "secret_registry_identity",
            "a registry identity cannot be a secret field",
        ));
    }
    check_read_only(property, path, violations);
    check_enum(property.get("enum"), &context, violations);
    check_enum_labels(property, path, violations);
    check_source_kind(property, kind, path, violations);
    if is_source_field(name, property)
        && property.get("default").is_some_and(|value| {
            value.as_str().is_none_or(|value| sqlx::types::Uuid::parse_str(value).is_err())
        })
    {
        violations.push(violation(
            format!("{path}/default"),
            "default_invalid",
            "a source default must be a UUID",
        ));
    }
    check_compute(property, name, properties, kind, path, violations);
    check_role_groups(property, properties, kind, path, violations);
    check_multiline(property, kind, path, violations);
    check_single(property, kind, path, violations);
    check_bounds(property, &context, violations);
    check_default(property, &context, violations);
}

const MAX_PREDICATE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// The two annotations carrying one comparison predicate. They share the
/// grammar, the reference rules and the comparison semantics; the annotation
/// name and the violation-code prefix differ.
const VISIBILITY_ANNOTATION: &str = "x-urm-visible-if";
const REQUIRED_IF_ANNOTATION: &str = "x-urm-required-if";
const PREDICATE_ANNOTATIONS: [&str; 2] = [VISIBILITY_ANNOTATION, REQUIRED_IF_ANNOTATION];

/// One predicate annotation and the stable prefix of its violation codes.
#[derive(Clone, Copy)]
struct PredicateRule {
    annotation: &'static str,
    prefix: &'static str,
}

const VISIBILITY_RULE: PredicateRule =
    PredicateRule { annotation: VISIBILITY_ANNOTATION, prefix: "visibility" };
const REQUIRED_IF_RULE: PredicateRule =
    PredicateRule { annotation: REQUIRED_IF_ANNOTATION, prefix: "required_if" };

fn predicate_code(rule: PredicateRule, suffix: &str) -> String {
    format!("{}_{suffix}", rule.prefix)
}

/// Predicate numbers are compared, not parsed: a `number` controller keeps its
/// full finite binary64 range, while an `integer` controller and its literals
/// must stay exact safe mathematical integers.
fn predicate_number(value: &Value, kind: &str) -> bool {
    if kind == "number" {
        return value.as_f64().is_some_and(f64::is_finite);
    }
    // Check integer storage before conversion: rounding must not admit an unsafe integer.
    if let Some(value) = value.as_i64() {
        return value.unsigned_abs() <= 9_007_199_254_740_991;
    }
    if let Some(value) = value.as_u64() {
        return value <= 9_007_199_254_740_991;
    }
    value.as_f64().is_some_and(|v| v.is_finite() && v.abs() <= MAX_PREDICATE_INTEGER)
}

/// The controller of every predicate annotation a property declares.
fn predicate_controllers(property: &Value) -> impl Iterator<Item = &str> {
    PREDICATE_ANNOTATIONS
        .iter()
        .filter_map(move |annotation| property.get(*annotation)?.get("field")?.as_str())
}

fn check_visibility(properties: &Map<String, Value>, violations: &mut Vec<FormViolation>) {
    let secrets = secret_fields(&serde_json::json!({"properties": properties}));
    for (name, property) in properties {
        let Some(raw) = property.get(VISIBILITY_ANNOTATION) else { continue };
        check_predicate_reference(VISIBILITY_RULE, name, raw, properties, &secrets, violations);
    }
    if let Err((name, annotation)) = dependency_order(properties) {
        violations.push(violation(
            format!("/properties/{name}/{annotation}/field"),
            "visibility_cycle",
            "predicate controllers must be acyclic",
        ));
    }
}

/// `x-urm-required-if` narrows one `required` entry: the property must itself be
/// listed in `required`, and the predicate follows the visibility grammar,
/// reference rules and comparison semantics.
fn check_required_if(
    required: Option<&Value>,
    properties: &Map<String, Value>,
    violations: &mut Vec<FormViolation>,
) {
    let required: BTreeSet<&str> = required
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let secrets = secret_fields(&serde_json::json!({"properties": properties}));
    for (name, property) in properties {
        let Some(raw) = property.get(REQUIRED_IF_ANNOTATION) else { continue };
        if !required.contains(name.as_str()) {
            violations.push(violation(
                format!("/properties/{name}/{REQUIRED_IF_ANNOTATION}"),
                "required_if_unlisted",
                "`x-urm-required-if` is allowed only on a property listed in `required`",
            ));
        }
        check_predicate_reference(REQUIRED_IF_RULE, name, raw, properties, &secrets, violations);
    }
}

/// `x-urm-managed-group-source` binds a scalar `urm-group-id` field to the
/// launch form's mandatory Keycloak source picker. It names that sibling field,
/// so the renderer and admission read the same binding without a second source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ManagedGroupBinding {
    pub(crate) group: String,
    pub(crate) source: String,
}

/// Validated managed-group bindings in schema property order.
pub(crate) fn managed_group_bindings(schema: &Value) -> Vec<ManagedGroupBinding> {
    schema
        .get("properties")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(name, property)| {
            let source =
                property.as_object()?.get("x-urm-managed-group-source")?.as_str()?.to_owned();
            Some(ManagedGroupBinding { group: name.clone(), source })
        })
        .collect()
}

fn check_managed_group_sources(
    required: Option<&Value>,
    properties: &Map<String, Value>,
    violations: &mut Vec<FormViolation>,
) {
    const MAX_MANAGED_GROUP_SOURCE: usize = 80;
    let required: BTreeSet<&str> = required
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    for (name, property) in properties {
        let Some(raw) = property.get("x-urm-managed-group-source") else { continue };
        let path = format!("/properties/{name}/x-urm-managed-group-source");
        let reject = |violations: &mut Vec<FormViolation>, message: &str| {
            violations.push(violation(path.clone(), "managed_group_source_invalid", message));
        };
        let Some(source_name) = raw.as_str() else {
            reject(violations, "`x-urm-managed-group-source` must be a source field name");
            continue;
        };
        if source_name.is_empty()
            || source_name.chars().count() > MAX_MANAGED_GROUP_SOURCE
            || source_name.chars().any(char::is_control)
        {
            reject(
                violations,
                "`x-urm-managed-group-source` must be a nonblank source field name, at most 80 characters",
            );
            continue;
        }
        if property.get("type").and_then(Value::as_str) != Some("string")
            || property.get("format").and_then(Value::as_str) != Some("urm-group-id")
        {
            reject(
                violations,
                "`x-urm-managed-group-source` is allowed only on a scalar string field with format `urm-group-id`",
            );
            continue;
        }
        if source_name == name {
            reject(violations, "`x-urm-managed-group-source` must not reference its own field");
            continue;
        }
        let Some(source) = properties.get(source_name) else {
            reject(
                violations,
                "`x-urm-managed-group-source` must reference a declared sibling source field",
            );
            continue;
        };
        if !required.contains(source_name) {
            reject(
                violations,
                "`x-urm-managed-group-source` must reference a source field listed in `required`",
            );
            continue;
        }
        if source.get("type").and_then(Value::as_str) != Some("string")
            || source.get("x-urm-source-kind").and_then(Value::as_str) != Some("idp.keycloak")
            || is_secret_property(source)
            || source.get("x-urm-visible-if").is_some()
            || source.get("x-urm-required-if").is_some()
        {
            reject(
                violations,
                "`x-urm-managed-group-source` must reference a required, unconditional, non-secret string sibling with `x-urm-source-kind` `idp.keycloak`",
            );
        }
    }
}

/// A predicate names one declared, non-secret sibling. Reserved dunder names are
/// not form fields the reference grammar offers (the SPA excludes them);
/// accepting one here would let a hand-written schema control a field through an
/// attribute-access-shaped name.
fn check_predicate_reference(
    rule: PredicateRule,
    name: &str,
    raw: &Value,
    properties: &Map<String, Value>,
    secrets: &BTreeSet<String>,
    violations: &mut Vec<FormViolation>,
) {
    let path = format!("/properties/{name}/{}", rule.annotation);
    let Some(predicate) = predicate_object(raw, rule, &path, violations) else { return };
    let Some(field) = predicate["field"].as_str().filter(|field| properties.contains_key(*field))
    else {
        violations.push(violation(
            format!("{path}/field"),
            &predicate_code(rule, "reference"),
            format!("`{}` requires a declared controller", rule.annotation),
        ));
        return;
    };
    if field.starts_with("__") {
        violations.push(violation(
            format!("{path}/field"),
            &predicate_code(rule, "reference"),
            "the controller must not be a reserved name",
        ));
        return;
    }
    if secrets.contains(field) {
        violations.push(violation(
            format!("{path}/field"),
            &predicate_code(rule, "secret_reference"),
            "secret fields cannot control another field",
        ));
        return;
    }
    check_predicate_comparison(rule, predicate, field, &path, properties, violations);
}

fn check_predicate_comparison(
    rule: PredicateRule,
    predicate: &Map<String, Value>,
    field: &str,
    path: &str,
    properties: &Map<String, Value>,
    violations: &mut Vec<FormViolation>,
) {
    let controller = &properties[field];
    let kind = controller["type"].as_str().unwrap_or("");
    let operators: &[&str] = match kind {
        "array" => &["in", "not in"],
        "number" | "integer" => &["==", "!=", ">", ">=", "<", "<="],
        "string" | "boolean" => &["==", "!="],
        _ => &[],
    };
    if !predicate["operator"].as_str().is_some_and(|op| operators.contains(&op)) {
        violations.push(violation(
            format!("{path}/operator"),
            &predicate_code(rule, "operator"),
            "operator is incompatible with controller type",
        ));
    }
    let literal = &predicate["literal"];
    if !predicate_literal_matches(kind, controller, literal) {
        violations.push(violation(
            format!("{path}/literal"),
            &predicate_code(rule, "literal"),
            "literal must match controller type and enum without secret references",
        ));
    }
    if literal.is_number() && !predicate_number(literal, kind) {
        violations.push(violation(
            format!("{path}/literal"),
            &predicate_code(rule, "numeric_range"),
            "numeric literal exceeds safe predicate range",
        ));
    }
    if matches!(kind, "integer" | "number")
        && controller.get("default").is_some_and(|value| !predicate_number(value, kind))
    {
        violations.push(violation(
            format!("/properties/{field}/default"),
            &predicate_code(rule, "numeric_range"),
            "controller default exceeds safe predicate range",
        ));
    }
}

/// A `required` entry is unconditional unless its `x-urm-required-if` predicate
/// fails to match the values resolved so far (defaults applied).
fn required_now(
    name: &str,
    property: &Value,
    required: &BTreeSet<&str>,
    values: &Map<String, Value>,
) -> bool {
    required.contains(name)
        && property
            .get(REQUIRED_IF_ANNOTATION)
            .is_none_or(|predicate| predicate_matches(predicate, values))
}

/// `x-urm-single` is a renderer hint on a string property: its picker accepts
/// one value.
fn check_single(
    property: &Map<String, Value>,
    kind: Option<&str>,
    path: &str,
    violations: &mut Vec<FormViolation>,
) {
    let Some(value) = property.get("x-urm-single") else { return };
    if kind != Some("string") || !value.is_boolean() {
        violations.push(violation(
            format!("{path}/x-urm-single"),
            "single_invalid",
            "x-urm-single must be a boolean on a string field",
        ));
    }
}

fn predicate_object<'a>(
    raw: &'a Value,
    rule: PredicateRule,
    path: &str,
    violations: &mut Vec<FormViolation>,
) -> Option<&'a Map<String, Value>> {
    let Some(predicate) = raw.as_object() else {
        violations.push(violation(
            path,
            &predicate_code(rule, "invalid"),
            format!("`{}` must be an object", rule.annotation),
        ));
        return None;
    };
    for key in predicate.keys() {
        if !["field", "operator", "literal"].contains(&key.as_str()) {
            violations.push(violation(
                format!("{path}/{key}"),
                "unknown_keyword",
                "unsupported predicate keyword",
            ));
        }
    }
    if !["field", "operator", "literal"].iter().all(|key| predicate.contains_key(*key)) {
        violations.push(violation(
            path,
            &predicate_code(rule, "invalid"),
            format!("`{}` requires field, operator and literal", rule.annotation),
        ));
        return None;
    }
    Some(predicate)
}

fn predicate_literal_matches(kind: &str, controller: &Value, literal: &Value) -> bool {
    let valid_type = match kind {
        "array" | "string" => literal.is_string(),
        "boolean" => literal.is_boolean(),
        "number" => literal.is_number(),
        "integer" => literal.as_f64().is_some_and(|v| v.fract() == 0.0),
        _ => false,
    };
    let enum_values = if kind == "array" {
        controller.get("items").and_then(|items| items.get("enum"))
    } else {
        controller.get("enum")
    };
    valid_type
        && !contains_secret_reference(literal)
        && enum_values.and_then(Value::as_array).is_none_or(|items| items.contains(literal))
}

/// Controller-first order over every predicate annotation; neither the
/// properties order nor `x-urm-order` affects acceptance. `Err` names the field
/// where a cycle closes and the annotation that led back into it.
fn dependency_order(
    properties: &Map<String, Value>,
) -> Result<Vec<String>, (String, &'static str)> {
    fn visit(
        name: &str,
        properties: &Map<String, Value>,
        active: &mut BTreeSet<String>,
        ordered: &mut Vec<String>,
    ) -> Result<(), (String, &'static str)> {
        if ordered.iter().any(|item| item == name) {
            return Ok(());
        }
        active.insert(name.to_owned());
        for annotation in PREDICATE_ANNOTATIONS {
            let Some(field) = properties[name]
                .get(annotation)
                .and_then(|predicate| predicate.get("field"))
                .and_then(Value::as_str)
                .filter(|field| properties.contains_key(*field))
            else {
                continue;
            };
            if active.contains(field) {
                return Err((field.to_owned(), annotation));
            }
            visit(field, properties, active, ordered)?;
        }
        active.remove(name);
        ordered.push(name.to_owned());
        Ok(())
    }
    let mut ordered = Vec::new();
    let mut active = BTreeSet::new();
    for name in properties.keys() {
        visit(name, properties, &mut active, &mut ordered)?;
    }
    Ok(ordered)
}

fn predicate_matches(predicate: &Value, values: &Map<String, Value>) -> bool {
    let Some(controller) = values.get(predicate["field"].as_str().expect("validated controller"))
    else {
        return false;
    };
    let literal = &predicate["literal"];
    let operator = predicate["operator"].as_str().expect("validated operator");
    if let (Some(left), Some(right)) = (controller.as_f64(), literal.as_f64()) {
        return match operator {
            "==" => left.partial_cmp(&right) == Some(std::cmp::Ordering::Equal),
            "!=" => left.partial_cmp(&right) != Some(std::cmp::Ordering::Equal),
            ">" => left > right,
            ">=" => left >= right,
            "<" => left < right,
            "<=" => left <= right,
            _ => false,
        };
    }
    match operator {
        "==" => controller == literal,
        "!=" => controller != literal,
        "in" => controller.as_array().is_some_and(|items| items.contains(literal)),
        "not in" => controller.as_array().is_some_and(|items| !items.contains(literal)),
        _ => false,
    }
}

fn property_name_problem(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_PROPERTY_NAME {
        return true;
    }
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return true;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return true;
    }
    !bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn property_kind(
    property: &Map<String, Value>,
    path: &str,
    violations: &mut Vec<FormViolation>,
) -> Option<&'static str> {
    match property.get("type") {
        Some(Value::String(kind)) => {
            if let Some(supported) = PROPERTY_TYPES.iter().copied().find(|item| item == kind) {
                Some(supported)
            } else {
                violations.push(violation(
                    format!("{path}/type"),
                    "property_type",
                    "`type` must be one of string, boolean, integer, number",
                ));
                None
            }
        }
        Some(_) => {
            violations.push(violation(
                format!("{path}/type"),
                "property_type",
                "`type` must be a string",
            ));
            None
        }
        None => {
            violations.push(violation(
                format!("{path}/type"),
                "property_type",
                "`type` is required",
            ));
            None
        }
    }
}

fn property_format(
    property: &Map<String, Value>,
    kind: Option<&'static str>,
    path: &str,
    violations: &mut Vec<FormViolation>,
) -> Option<&'static str> {
    match property.get("format") {
        None => None,
        Some(Value::String(format)) => {
            let supported = STRING_FORMATS.iter().copied().find(|item| item == format);
            match supported {
                None => {
                    violations.push(violation(
                        format!("{path}/format"),
                        "format_unsupported",
                        "unsupported string format",
                    ));
                    None
                }
                Some(format) => {
                    if kind != Some("string") {
                        violations.push(violation(
                            format!("{path}/format"),
                            "format_on_non_string",
                            "`format` is only supported on string properties",
                        ));
                    }
                    Some(format)
                }
            }
        }
        Some(_) => {
            violations.push(violation(
                format!("{path}/format"),
                "format_invalid",
                "`format` must be a string",
            ));
            None
        }
    }
}

fn property_secret(
    property: &Map<String, Value>,
    format: Option<&'static str>,
    path: &str,
    violations: &mut Vec<FormViolation>,
) -> bool {
    let write_only = match property.get("writeOnly") {
        None => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => {
            violations.push(violation(
                format!("{path}/writeOnly"),
                "write_only_invalid",
                "`writeOnly` must be a boolean",
            ));
            false
        }
    };
    let secret = write_only || format == Some("password");
    if secret && property.get("readOnly") == Some(&Value::Bool(true)) {
        violations.push(violation(
            format!("{path}/readOnly"),
            "read_only_secret",
            "secret properties cannot be readOnly",
        ));
    }
    if secret && property.get("type").and_then(Value::as_str) != Some("string") {
        violations.push(violation(
            format!("{path}/type"),
            "secret_not_string",
            "a secret property must have type \"string\"",
        ));
    }
    secret
}

fn check_read_only(property: &Map<String, Value>, path: &str, violations: &mut Vec<FormViolation>) {
    if property.get("readOnly").is_some_and(|value| !value.is_boolean()) {
        violations.push(violation(
            format!("{path}/readOnly"),
            "read_only_invalid",
            "`readOnly` must be a boolean",
        ));
    }
}

fn check_enum(
    value: Option<&Value>,
    context: &PropertyContext<'_>,
    violations: &mut Vec<FormViolation>,
) {
    let Some(value) = value else {
        return;
    };
    if context.secret {
        violations.push(violation(
            format!("{}/enum", context.path),
            "enum_on_secret",
            "a secret property must not declare `enum`",
        ));
        return;
    }
    if context.kind != Some("string") {
        violations.push(violation(
            format!("{}/enum", context.path),
            "enum_on_non_string",
            "`enum` is only supported on string properties",
        ));
        return;
    }
    let Some(values) = value.as_array() else {
        violations.push(violation(
            format!("{}/enum", context.path),
            "enum_invalid",
            "`enum` must be an array of strings",
        ));
        return;
    };
    if values.is_empty() || values.len() > MAX_ENUM_VALUES {
        violations.push(violation(
            format!("{}/enum", context.path),
            "enum_invalid",
            format!("`enum` must hold between 1 and {MAX_ENUM_VALUES} values"),
        ));
    }
    let mut seen = BTreeSet::new();
    for (index, entry) in values.iter().enumerate() {
        match entry {
            Value::String(text) => {
                if contains_secret_reference(entry) {
                    violations.push(violation(
                        format!("{}/enum/{index}", context.path),
                        "enum_invalid",
                        "`enum` must not contain a secret reference",
                    ));
                }
                if !seen.insert(text.as_str()) {
                    violations.push(violation(
                        format!("{}/enum/{index}", context.path),
                        "enum_duplicate",
                        "`enum` values must be unique",
                    ));
                }
            }
            _ => violations.push(violation(
                format!("{}/enum/{index}", context.path),
                "enum_not_string",
                "`enum` values must be strings",
            )),
        }
    }
}

fn check_bounds(
    property: &Map<String, Value>,
    context: &PropertyContext<'_>,
    violations: &mut Vec<FormViolation>,
) {
    check_length_bound(property, "minLength", context, violations);
    check_length_bound(property, "maxLength", context, violations);
    check_number_bound(property, "minimum", context, violations);
    check_number_bound(property, "maximum", context, violations);

    let min_length = property.get("minLength").and_then(Value::as_u64);
    let max_length = property.get("maxLength").and_then(Value::as_u64);
    if min_length.zip(max_length).is_some_and(|(min, max)| min > max) {
        violations.push(violation(
            format!("{}/minLength", context.path),
            "bound_order",
            "`minLength` must not exceed `maxLength`",
        ));
    }
    let minimum = property.get("minimum").and_then(Value::as_f64);
    let maximum = property.get("maximum").and_then(Value::as_f64);
    if minimum.zip(maximum).is_some_and(|(min, max)| min > max) {
        violations.push(violation(
            format!("{}/minimum", context.path),
            "bound_order",
            "`minimum` must not exceed `maximum`",
        ));
    }
}

fn check_length_bound(
    property: &Map<String, Value>,
    key: &str,
    context: &PropertyContext<'_>,
    violations: &mut Vec<FormViolation>,
) {
    let Some(value) = property.get(key) else {
        return;
    };
    if context.kind != Some("string") {
        violations.push(violation(
            format!("{}/{key}", context.path),
            "bound_on_non_string",
            format!("`{key}` is only supported on string properties"),
        ));
    }
    if !value.is_u64() {
        violations.push(violation(
            format!("{}/{key}", context.path),
            "bound_invalid",
            format!("`{key}` must be a non-negative integer"),
        ));
    }
}

fn check_number_bound(
    property: &Map<String, Value>,
    key: &str,
    context: &PropertyContext<'_>,
    violations: &mut Vec<FormViolation>,
) {
    let Some(value) = property.get(key) else {
        return;
    };
    if !matches!(context.kind, Some("integer" | "number")) {
        violations.push(violation(
            format!("{}/{key}", context.path),
            "bound_on_non_number",
            format!("`{key}` is only supported on integer and number properties"),
        ));
    }
    if value.as_f64().is_none() {
        violations.push(violation(
            format!("{}/{key}", context.path),
            "bound_invalid",
            format!("`{key}` must be a number"),
        ));
    }
}

fn check_default(
    property: &Map<String, Value>,
    context: &PropertyContext<'_>,
    violations: &mut Vec<FormViolation>,
) {
    let Some(default) = property.get("default") else {
        return;
    };
    if context.secret {
        violations.push(violation(
            format!("{}/default", context.path),
            "default_on_secret",
            "a secret property must not declare `default`",
        ));
        return;
    }
    if contains_secret_reference(default) {
        violations.push(violation(
            format!("{}/default", context.path),
            "default_invalid",
            "a form default must not contain a secret reference",
        ));
        return;
    }
    let Some(kind) = context.kind else {
        return;
    };
    let subschema = default_subschema(kind, context.format, property);
    if !default_matches(&subschema, default) {
        violations.push(violation(
            format!("{}/default", context.path),
            "default_invalid",
            "`default` must match the property's type, format, enum and bounds",
        ));
    }
}

/// The effective JSON Schema of one property, minus what is not an instance
/// constraint: `password` is a secret marker `jsonschema` does not know, so it
/// is not a format here (a password default is refused above anyway).
fn default_subschema(
    kind: &str,
    format: Option<&'static str>,
    property: &Map<String, Value>,
) -> Value {
    let mut subschema = Map::new();
    subschema.insert("type".to_owned(), Value::String(kind.to_owned()));
    if let Some(format) = format.filter(|format| *format != "password") {
        subschema.insert("format".to_owned(), Value::String(format.to_owned()));
    }
    for key in ["enum", "minLength", "maxLength", "minimum", "maximum"] {
        if let Some(value) = property.get(key) {
            subschema.insert(key.to_owned(), value.clone());
        }
    }
    if kind == "array" {
        for key in ["items", "uniqueItems", "minItems"] {
            if let Some(value) = property.get(key) {
                subschema.insert(key.to_owned(), value.clone());
            }
        }
        subschema.insert(
            "maxItems".to_owned(),
            property.get("maxItems").cloned().unwrap_or(Value::from(MAX_LIST_ITEMS)),
        );
    }
    Value::Object(subschema)
}

fn check_enum_labels(
    property: &Map<String, Value>,
    path: &str,
    violations: &mut Vec<FormViolation>,
) {
    let Some(labels) = property.get("x-urm-enum-labels") else { return };
    let valid = property.get("enum").and_then(Value::as_array).zip(labels.as_array()).is_some_and(
        |(values, labels)| {
            values.len() == labels.len()
                && labels.iter().all(|label| {
                    label.as_str().is_some_and(|text| {
                        !text.trim().is_empty()
                            && text.chars().count() <= MAX_TITLE
                            && !text.chars().any(char::is_control)
                    })
                })
        },
    );
    if !valid {
        violations.push(violation(format!("{path}/x-urm-enum-labels"), "enum_labels_invalid", "enum labels must match enum length and be nonblank strings without controls, at most 160 characters"));
    }
}

/// The largest accepted `x-urm-source-kind` value, matching the longest source
/// kind this instance can register.
const MAX_SOURCE_KIND: usize = 100;

/// A source-kind selector value: a concrete plugin kind (`access.miro`) or a
/// namespace prefix (`mail.*`, `directory.*`). The comparison is exact for a
/// concrete kind and prefix-based for a trailing `.*`.
pub(crate) fn source_kind_matches(expected: &str, actual: &str) -> bool {
    match expected.strip_suffix(".*") {
        Some(prefix) => {
            actual.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('.') && rest.len() > 1)
        }
        None => expected == actual,
    }
}

/// Match the source picker contract, including unannotated conventional fields.
fn is_source_field(name: &str, property: &Map<String, Value>) -> bool {
    property.get("type").and_then(Value::as_str) == Some("string")
        && (property.get("x-urm-source-kind").and_then(Value::as_str).is_some()
            || ((name == "source" || name.ends_with("_source")) && property.get("enum").is_none()))
}

/// Top-level source bindings and their optional kind filters.
pub(crate) fn source_kind_constraints(schema: &Value) -> Vec<(String, Option<String>)> {
    schema
        .get("properties")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|properties| properties.iter())
        .filter_map(|(name, property)| {
            let property = property.as_object()?;
            is_source_field(name, property).then(|| {
                (
                    name.clone(),
                    property.get("x-urm-source-kind").and_then(Value::as_str).map(str::to_owned),
                )
            })
        })
        .collect()
}

fn check_source_kind(
    property: &Map<String, Value>,
    kind: Option<&str>,
    path: &str,
    violations: &mut Vec<FormViolation>,
) {
    let Some(value) = property.get("x-urm-source-kind") else { return };
    let shape_invalid = kind != Some("string");
    let text = value.as_str();
    let valid_text = text.is_some_and(|text| {
        !text.is_empty()
            && text.chars().count() <= MAX_SOURCE_KIND
            && !text.chars().any(char::is_control)
            && source_kind_shape(text)
    });
    if shape_invalid || !valid_text {
        violations.push(violation(
            format!("{path}/x-urm-source-kind"),
            "source_kind_invalid",
            "x-urm-source-kind must be a source kind on a string field: lowercase segments separated by dots, optionally ending in `.*`",
        ));
    }
}

/// `access.miro`, `google_workspace.grant` and `mail.*` are accepted; an empty
/// segment, an uppercase letter or a bare `*` is not.
fn source_kind_shape(value: &str) -> bool {
    let Some(prefix) = value.strip_suffix(".*") else { return dotted_kind(value) };
    dotted_kind(prefix)
}

fn dotted_kind(value: &str) -> bool {
    value.split('.').all(|segment| {
        !segment.is_empty()
            && segment.chars().next().is_some_and(|first| first.is_ascii_lowercase())
            && segment.chars().all(|character| {
                character.is_ascii_lowercase()
                    || character.is_ascii_digit()
                    || character == '_'
                    || character == '-'
            })
    })
}

/// Filters the launch-form renderer implements for `x-urm-compute`. The worker
/// has the same names in `expressions.py`; a new filter is a contract change.
const COMPUTE_FILTERS: [&str; 5] = ["translit", "lower", "upper", "slug", "first"];
const MAX_COMPUTE: usize = 2000;

fn check_compute(
    property: &Map<String, Value>,
    name: &str,
    properties: &Map<String, Value>,
    kind: Option<&str>,
    path: &str,
    violations: &mut Vec<FormViolation>,
) {
    let Some(value) = property.get("x-urm-compute") else { return };
    let text = value.as_str().unwrap_or_default();
    let valid = kind == Some("string")
        && !text.trim().is_empty()
        && text.chars().count() <= MAX_COMPUTE
        && !text.chars().any(|char| char.is_control() && !matches!(char, '\n' | '\r' | '\t'))
        && compute_tokens(text).is_some_and(|tokens| {
            !tokens.is_empty()
                && tokens.iter().all(|(field, filters)| {
                    field != name
                        && properties.get(field).is_some_and(|target| !is_secret_property(target))
                        && filters.iter().all(|filter| COMPUTE_FILTERS.contains(&filter.as_str()))
                })
        });
    if !valid {
        violations.push(violation(
            format!("{path}/x-urm-compute"),
            "compute_invalid",
            "x-urm-compute must be a string template with sibling string fields and filters translit, lower, upper, slug or first",
        ));
    }
}

fn check_role_groups(
    property: &Map<String, Value>,
    properties: &Map<String, Value>,
    kind: Option<&str>,
    path: &str,
    violations: &mut Vec<FormViolation>,
) {
    let Some(value) = property.get("x-urm-role-groups") else { return };
    let role_values: Option<&Vec<Value>> = properties
        .get("role")
        .filter(|candidate| candidate.get("type").and_then(Value::as_str) == Some("string"))
        .and_then(|candidate| candidate.get("enum").and_then(Value::as_array));
    let valid = kind == Some("string")
        && value.as_object().is_some_and(|map| {
            !map.is_empty()
                && map.len() <= 32
                && map.iter().all(|(role, groups)| {
                    role_values.is_some_and(|values| {
                        values.iter().any(|candidate| candidate.as_str() == Some(role.as_str()))
                    }) && group_tokens(groups)
                })
        });
    if !valid {
        violations.push(violation(
            format!("{path}/x-urm-role-groups"),
            "role_groups_invalid",
            "x-urm-role-groups must map declared role values to a group name or a non-empty list of group names on a string field",
        ));
    }
}

fn group_tokens(value: &Value) -> bool {
    let admissible = |token: &Value| {
        token.as_str().is_some_and(|text| {
            let text = text.trim();
            !text.is_empty() && text.chars().count() <= 300 && !text.chars().any(char::is_control)
        })
    };
    match value {
        Value::String(_) => admissible(value),
        Value::Array(tokens) => {
            !tokens.is_empty() && tokens.len() <= 16 && tokens.iter().all(admissible)
        }
        _ => false,
    }
}

fn check_multiline(
    property: &Map<String, Value>,
    kind: Option<&str>,
    path: &str,
    violations: &mut Vec<FormViolation>,
) {
    let Some(value) = property.get("x-urm-multiline") else { return };
    if kind != Some("string") || !value.is_boolean() {
        violations.push(violation(
            format!("{path}/x-urm-multiline"),
            "multiline_invalid",
            "x-urm-multiline must be a boolean on a string field",
        ));
    }
}

fn is_secret_property(property: &Value) -> bool {
    property.get("writeOnly").and_then(Value::as_bool) == Some(true)
        || property.get("format").and_then(Value::as_str) == Some("password")
}

/// `(field, filters)` for every `{{ … }}` token; `None` when a token is malformed.
fn compute_tokens(text: &str) -> Option<Vec<(String, Vec<String>)>> {
    let mut tokens = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find("{{") {
        let after = &rest[open + 2..];
        let close = after.find("}}")?;
        let expression = after[..close].trim();
        let mut parts = expression.split('|').map(str::trim);
        let field = parts.next().filter(|field| !field.is_empty())?;
        let filters = parts.map(str::to_owned).collect::<Vec<_>>();
        tokens.push((field.to_owned(), filters));
        rest = &after[close + 2..];
    }
    let leftovers = rest;
    if leftovers.contains("}}") {
        return None;
    }
    Some(tokens)
}

fn check_list(property: &Map<String, Value>, path: &str, violations: &mut Vec<FormViolation>) {
    const KEYS: [&str; 10] = [
        "type",
        "title",
        "description",
        "readOnly",
        "items",
        "uniqueItems",
        "minItems",
        "maxItems",
        "default",
        "x-urm-visible-if",
    ];
    for key in property.keys() {
        if !KEYS.contains(&key.as_str()) {
            violations.push(violation(
                format!("{path}/{key}"),
                "unknown_keyword",
                "unsupported list property keyword",
            ));
        }
    }
    check_title(property.get("title"), &format!("{path}/title"), violations);
    check_description(property.get("description"), &format!("{path}/description"), violations);
    check_read_only(property, path, violations);
    if property.get("uniqueItems") != Some(&Value::Bool(true)) {
        violations.push(violation(
            format!("{path}/uniqueItems"),
            "unique_items_invalid",
            "lists require `uniqueItems: true`",
        ));
    }
    for key in ["minItems", "maxItems"] {
        if let Some(value) = property.get(key)
            && value
                .as_u64()
                .and_then(|bound| usize::try_from(bound).ok())
                .is_none_or(|bound| bound > MAX_LIST_ITEMS)
        {
            violations.push(violation(
                format!("{path}/{key}"),
                "bound_invalid",
                "list bounds must be integers between 0 and 100",
            ));
        }
    }
    if property
        .get("minItems")
        .and_then(Value::as_u64)
        .zip(property.get("maxItems").and_then(Value::as_u64))
        .is_some_and(|(min, max)| min > max)
    {
        violations.push(violation(
            format!("{path}/minItems"),
            "bound_order",
            "`minItems` must not exceed `maxItems`",
        ));
    }
    check_list_items(property.get("items"), &format!("{path}/items"), violations);
    let context = PropertyContext { path, kind: Some("array"), format: None, secret: false };
    check_default(property, &context, violations);
}

fn check_list_items(value: Option<&Value>, path: &str, violations: &mut Vec<FormViolation>) {
    let Some(items) = value.and_then(Value::as_object) else {
        violations.push(violation(path, "items_invalid", "lists require a string items schema"));
        return;
    };
    for key in items.keys() {
        if !["type", "format", "enum", "x-urm-enum-labels"].contains(&key.as_str()) {
            violations.push(violation(
                format!("{path}/{key}"),
                "unknown_keyword",
                "unsupported list item keyword",
            ));
        }
    }
    if items.get("type").and_then(Value::as_str) != Some("string") {
        violations.push(violation(
            format!("{path}/type"),
            "property_type",
            "list items must have type string",
        ));
    }
    if items.get("format").is_some_and(|format| {
        !format.as_str().is_some_and(|format| REGISTRY_FORMATS.contains(&format))
    }) {
        violations.push(violation(
            format!("{path}/format"),
            "format_unsupported",
            "list items support only registry identity formats",
        ));
    }
    let context = PropertyContext { path, kind: Some("string"), format: None, secret: false };
    check_enum(items.get("enum"), &context, violations);
    check_enum_labels(items, path, violations);
}

fn default_matches(subschema: &Value, default: &Value) -> bool {
    let Ok(validator) = jsonschema::options()
        .with_format("urm-person-id", |value| sqlx::types::Uuid::parse_str(value).is_ok())
        .with_format("urm-account-id", |value| sqlx::types::Uuid::parse_str(value).is_ok())
        .with_format("urm-group-id", |value| sqlx::types::Uuid::parse_str(value).is_ok())
        .should_validate_formats(true)
        .should_ignore_unknown_formats(false)
        .build(subschema)
    else {
        return false;
    };
    validator.is_valid(default)
}

fn check_required(
    value: Option<&Value>,
    properties: &Map<String, Value>,
    violations: &mut Vec<FormViolation>,
) {
    let Some(value) = value else {
        violations.push(violation(
            "/required",
            "required_invalid",
            "`required` is required: an array of property names, possibly empty",
        ));
        return;
    };
    let Some(entries) = value.as_array() else {
        violations.push(violation(
            "/required",
            "required_invalid",
            "`required` must be an array of property names",
        ));
        return;
    };
    let mut seen = BTreeSet::new();
    for (index, entry) in entries.iter().enumerate() {
        let Value::String(name) = entry else {
            violations.push(violation(
                format!("/required/{index}"),
                "required_invalid",
                "`required` entries must be strings",
            ));
            continue;
        };
        if !properties.contains_key(name) {
            violations.push(violation(
                format!("/required/{index}"),
                "required_unknown_field",
                format!("`required` names unknown property `{name}`"),
            ));
        }
        if !seen.insert(name.as_str()) {
            violations.push(violation(
                format!("/required/{index}"),
                "required_duplicate",
                format!("`required` repeats `{name}`"),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn account_and_group_formats_validate_scalar_list_defaults_and_secrets() {
        let first = "00000000-0000-4000-8000-000000000249";
        let second = "00000000-0000-4000-8000-000000000250";
        for format in ["urm-account-id", "urm-group-id"] {
            let mut schema = json!({"type":"object","title":"Registry","required":[],"additionalProperties":false,
                "properties":{"one":{"type":"string","title":"One","format":format,"default":first},
                "many":{"type":"array","title":"Many","uniqueItems":true,"minItems":1,"maxItems":2,"items":{"type":"string","format":format},"default":[first]},
                "external_id":{"type":"string","title":"External"}}});
            let values = validate_inputs(
                &schema,
                &json!({"one":second,"external_id":"cn=staff"}),
                InputPolicy::Public,
            )
            .unwrap();
            let ids = super::registry_input_ids(&schema, &values).unwrap();
            let found = if format == "urm-account-id" { ids.accounts } else { ids.groups };
            assert_eq!(found.len(), 2);
            for bad in [
                json!({"one":"bad"}),
                json!({"one":3}),
                json!({"many":["bad"]}),
                json!({"many":[first,first]}),
                json!({"many":[]}),
            ] {
                assert!(validate_inputs(&schema, &bad, InputPolicy::Public).is_err());
            }
            for field in ["one", "many"] {
                let mut invalid = schema.clone();
                invalid["properties"][field]["default"] =
                    if field == "one" { json!("bad") } else { json!(["bad"]) };
                assert!(
                    validate_form_schema(&invalid)
                        .unwrap_err()
                        .iter()
                        .any(|v| v.code == "default_invalid")
                );
            }
            schema["properties"]["one"]["writeOnly"] = json!(true);
            assert!(
                validate_form_schema(&schema)
                    .unwrap_err()
                    .iter()
                    .any(|v| v.code == "secret_registry_identity")
            );
        }
    }

    #[test]
    fn person_scalar_and_list_validate_defaults_and_supplied_uuids() {
        let first = "00000000-0000-4000-8000-000000000249";
        let second = "00000000-0000-4000-8000-000000000250";
        let schema = json!({
            "type":"object", "title":"People", "required":[], "additionalProperties":false,
            "properties":{
                "subject":{"type":"string", "title":"Subject", "format":"urm-person-id", "default":first},
                "reviewers":{"type":"array", "title":"Reviewers", "items":{"type":"string", "format":"urm-person-id"}, "uniqueItems":true, "maxItems":2, "default":[first]},
                "person_id":{"type":"string", "title":"An ordinary string"}
            }
        });
        validate_form_schema(&schema).unwrap();
        for policy in [InputPolicy::Public, InputPolicy::Stored] {
            let defaults = validate_inputs(&schema, &json!({}), policy).unwrap();
            assert_eq!(defaults["subject"], first);
            assert_eq!(defaults["reviewers"], json!([first]));
            let values = validate_inputs(
                &schema,
                &json!({"subject":second, "reviewers":[second, first], "person_id":"plain text"}),
                policy,
            )
            .unwrap();
            assert_eq!(values["subject"], second);
            assert_eq!(values["reviewers"], json!([second, first]));
            for invalid in [
                json!({"subject":"Alice"}),
                json!({"subject":42}),
                json!({"subject":[first]}),
                json!({"reviewers":"Alice"}),
                json!({"reviewers":["Alice"]}),
                json!({"reviewers":[first, first]}),
                json!({"reviewers":[first, second, "00000000-0000-4000-8000-000000000251"]}),
            ] {
                assert!(validate_inputs(&schema, &invalid, policy).is_err());
            }
        }
        for (field, value) in [("subject", json!("Alice")), ("reviewers", json!(["Alice"]))] {
            let mut invalid = schema.clone();
            invalid["properties"][field]["default"] = value;
            assert!(
                validate_form_schema(&invalid)
                    .unwrap_err()
                    .iter()
                    .any(|v| v.code == "default_invalid")
            );
        }
    }

    #[test]
    fn person_list_format_is_only_an_items_annotation() {
        let mut schema = json!({
            "type":"object", "title":"People", "required":["targets"], "additionalProperties":false,
            "properties":{"targets":{"type":"array", "title":"Targets", "items":{"type":"string", "format":"urm-person-id"}, "uniqueItems":true}}
        });
        validate_form_schema(&schema).unwrap();
        assert!(validate_inputs(&schema, &json!({}), InputPolicy::Public).is_err());
        schema["properties"]["targets"]["format"] = json!("urm-person-id");
        assert!(validate_form_schema(&schema).is_err());
        schema["properties"]["targets"].as_object_mut().unwrap().remove("format");
        for format in [json!("uuid"), json!("email"), json!("password"), json!(null)] {
            schema["properties"]["targets"]["items"]["format"] = format;
            assert!(validate_form_schema(&schema).is_err());
        }
    }

    #[test]
    fn person_identity_extraction_uses_metadata_and_cannot_be_secret() {
        let first = "00000000-0000-4000-8000-000000000249";
        let second = "00000000-0000-4000-8000-000000000250";
        let mut schema = json!({
            "type":"object", "title":"People", "required":[], "additionalProperties":false,
            "properties":{
                "subject":{"type":"string", "title":"Subject", "format":"urm-person-id"},
                "reviewers":{"type":"array", "title":"Reviewers", "items":{"type":"string", "format":"urm-person-id"}, "uniqueItems":true},
                "person_id":{"type":"string", "title":"Ordinary value"}
            }
        });
        let values = validate_inputs(
            &schema,
            &json!({"subject":first,"reviewers":[second,first],"person_id":"not an identity"}),
            InputPolicy::Public,
        )
        .unwrap();
        assert_eq!(super::registry_input_ids(&schema, &values).unwrap().people.len(), 2);
        assert_eq!(
            super::registry_input_ids(&schema, &serde_json::Map::new()).unwrap().people,
            Vec::<sqlx::types::Uuid>::new()
        );
        schema["properties"]["subject"]["writeOnly"] = json!(true);
        assert!(
            validate_form_schema(&schema)
                .unwrap_err()
                .iter()
                .any(|v| v.code == "secret_registry_identity")
        );
    }

    #[test]
    fn shared_form_visibility_contract() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../worker/tests/fixtures/form_visibility.json"
        ))
        .unwrap();
        for case in fixture["cases"].as_array().unwrap() {
            check_visibility_fixture(case);
        }
    }

    fn check_visibility_fixture(case: &serde_json::Value) {
        let schema = &case["schema"];
        let validation = super::validate_form_schema(schema);
        if case["valid"] == false {
            let violations = validation.expect_err("invalid fixture accepted");
            for expected in case["violations"].as_array().unwrap() {
                assert!(
                    violations.iter().any(|v| v.code == expected["code"].as_str().unwrap()
                        && v.path == expected["path"].as_str().unwrap()),
                    "{}: {violations:?}",
                    case["name"]
                );
            }
            return;
        }
        validation.unwrap_or_else(|errors| panic!("{}: {errors:?}", case["name"]));
        for answer in case["answers"].as_array().unwrap() {
            for policy in [super::InputPolicy::Public, super::InputPolicy::Stored] {
                check_visibility_answer(case, answer, policy);
            }
        }
    }

    fn check_visibility_answer(
        case: &serde_json::Value,
        answer: &serde_json::Value,
        policy: super::InputPolicy,
    ) {
        let schema = &case["schema"];
        let result = super::validate_inputs(schema, &answer["input"], policy);
        if answer["error"] == true {
            assert!(result.is_err(), "{}: hidden/unsafe answer accepted", case["name"]);
            return;
        }
        let values = result.unwrap();
        let visible: std::collections::BTreeSet<&str> = schema["properties"]
            .as_object()
            .unwrap()
            .iter()
            .filter(|(_, property)| {
                property
                    .get("x-urm-visible-if")
                    .is_none_or(|predicate| super::predicate_matches(predicate, &values))
            })
            .map(|(name, _)| name.as_str())
            .collect();
        let expected: std::collections::BTreeSet<&str> = answer["visible"]
            .as_array()
            .unwrap()
            .iter()
            .map(|name| name.as_str().unwrap())
            .collect();
        assert_eq!(visible, expected, "{}", case["name"]);
        assert_eq!(serde_json::Value::Object(values), answer["accepted"], "{}", case["name"]);
    }

    use super::{
        InputPolicy, form_definition, secret_fields, validate_form_schema, validate_inputs,
    };

    #[test]
    fn source_kind_annotation_accepts_kinds_and_namespaces() {
        let valid = json!({"type":"object","title":"Sources","additionalProperties":false,
        "required":[],
        "properties":{
            "miro_source":{"type":"string","title":"Miro","x-urm-source-kind":"access.miro"},
            "mail_source":{"type":"string","title":"Mail","x-urm-source-kind":"mail.*"},
            "group_source":{"type":"string","title":"Group","x-urm-source-kind":"access.google_workspace"}
        }});
        if let Err(violations) = validate_form_schema(&valid) {
            panic!("valid source-kind schema rejected: {violations:?}");
        }
        let mut constraints = super::source_kind_constraints(&valid);
        constraints.sort();
        assert_eq!(
            constraints,
            vec![
                ("group_source".to_owned(), Some("access.google_workspace".to_owned())),
                ("mail_source".to_owned(), Some("mail.*".to_owned())),
                ("miro_source".to_owned(), Some("access.miro".to_owned())),
            ]
        );
        for bad in [
            json!({"type":"string","x-urm-source-kind":""}),
            json!({"type":"string","x-urm-source-kind":"access..miro"}),
            json!({"type":"string","x-urm-source-kind":"Access.Miro"}),
            json!({"type":"string","x-urm-source-kind":"*"}),
            json!({"type":"string","x-urm-source-kind":"mail.*.extra"}),
            json!({"type":"number","x-urm-source-kind":"mail.*"}),
        ] {
            let schema = json!({"type":"object","title":"Bad","additionalProperties":false,
                "properties":{"source":bad}});
            let violations =
                validate_form_schema(&schema).expect_err("invalid annotation accepted");
            assert!(
                violations.iter().any(|violation| violation.code == "source_kind_invalid"),
                "{violations:?}"
            );
        }
    }

    #[test]
    fn managed_group_source_annotation_requires_scalar_group_and_mandatory_keycloak_source() {
        let valid = json!({
            "type": "object",
            "title": "Keycloak onboarding",
            "additionalProperties": false,
            "required": ["source", "group_id"],
            "properties": {
                "source": {
                    "type": "string",
                    "title": "Source",
                    "x-urm-source-kind": "idp.keycloak"
                },
                "group_id": {
                    "type": "string",
                    "title": "Group",
                    "format": "urm-group-id",
                    "x-urm-managed-group-source": "source"
                }
            }
        });
        validate_form_schema(&valid).unwrap();
        assert_eq!(
            super::managed_group_bindings(&valid),
            vec![super::ManagedGroupBinding {
                group: "group_id".to_owned(),
                source: "source".to_owned(),
            }]
        );
        let mut missing_required = valid.clone();
        missing_required["required"] = json!(["group_id"]);
        let mut wrong_kind = valid.clone();
        wrong_kind["properties"]["source"]["x-urm-source-kind"] = json!("directory.*");
        let mut secret_source = valid.clone();
        secret_source["properties"]["source"]["writeOnly"] = json!(true);
        let mut conditional_source = valid.clone();
        conditional_source["properties"]["source"]["x-urm-visible-if"] = json!(null);
        let mut self_reference = valid.clone();
        self_reference["properties"]["group_id"]["x-urm-managed-group-source"] = json!("group_id");
        let mut undeclared = valid.clone();
        undeclared["properties"]["group_id"]["x-urm-managed-group-source"] = json!("other");
        let mut wrong_format = valid.clone();
        wrong_format["properties"]["group_id"]["format"] = json!("email");
        let mut list_group = valid.clone();
        list_group["properties"]["group_id"] = json!({
            "type": "array",
            "title": "Groups",
            "uniqueItems": true,
            "items": {"type": "string", "format": "urm-group-id"},
            "x-urm-managed-group-source": "source"
        });
        let mut bad_value = valid.clone();
        bad_value["properties"]["group_id"]["x-urm-managed-group-source"] = json!(7);
        for (label, schema) in [
            ("missing required", missing_required),
            ("wrong kind", wrong_kind),
            ("secret source", secret_source),
            ("conditional source", conditional_source),
            ("self reference", self_reference),
            ("undeclared source", undeclared),
            ("wrong format", wrong_format),
            ("list group", list_group),
            ("non-string binding", bad_value),
        ] {
            let violations = validate_form_schema(&schema).expect_err(label);
            assert!(
                violations.iter().any(|item| item.code == "managed_group_source_invalid"),
                "{label}: {violations:?}"
            );
        }
    }

    #[test]
    fn source_values_and_defaults_require_uuids() {
        let mut schema = json!({"type":"object","title":"Source","additionalProperties":false,
            "required":[],"properties":{"source":{"type":"string","title":"Source"}}});
        assert!(
            validate_inputs(&schema, &json!({"source":"corp-directory"}), InputPolicy::Public)
                .is_err()
        );
        let id = "11111111-1111-4111-8111-111111111111";
        assert!(validate_inputs(&schema, &json!({"source":id}), InputPolicy::Public).is_ok());
        schema["properties"]["source"]["default"] = json!("corp-directory");
        assert!(validate_form_schema(&schema).is_err());
        schema["properties"]["source"]["default"] = json!(id);
        assert_eq!(
            validate_inputs(&schema, &json!({}), InputPolicy::Public).unwrap()["source"],
            id
        );
    }

    #[test]
    fn compute_template_requires_declared_sibling_fields_and_known_filters() {
        let valid = json!({"type":"object","title":"Computed","additionalProperties":false,
        "required":[],"properties":{
            "given_name":{"type":"string","title":"Name"},
            "surname":{"type":"string","title":"Surname"},
            "login":{"type":"string","title":"Login",
                "x-urm-compute":"{{ given_name | translit | first | lower }}.{{ surname | translit | lower }}"}
        }});
        assert!(validate_form_schema(&valid).is_ok());
        for bad in [
            json!({"type":"string","x-urm-compute":"{{ missing | lower }}"}),
            json!({"type":"string","x-urm-compute":"{{ login | lower }}"}),
            json!({"type":"string","x-urm-compute":"{{ given_name | unknown }}"}),
            json!({"type":"string","x-urm-compute":"{{ given_name"}),
            json!({"type":"string","x-urm-compute":""}),
            json!({"type":"number","x-urm-compute":"{{ given_name }}"}),
        ] {
            let schema = json!({"type":"object","title":"Bad","additionalProperties":false,
            "required":[],"properties":{
                "given_name":{"type":"string","title":"Name"},
                "login":bad
            }});
            let violations = validate_form_schema(&schema).expect_err("invalid compute accepted");
            assert!(
                violations.iter().any(|violation| violation.code == "compute_invalid"),
                "{violations:?}"
            );
        }
    }

    #[test]
    fn multiline_template_and_role_groups_accept_declared_values() {
        let valid = json!({"type":"object","title":"Onboarding","additionalProperties":false,
        "required":["role","group_id","notify_body"],"properties":{
            "given_name":{"type":"string","title":"Name"},
            "role":{"type":"string","title":"Role","enum":["employee","it"]},
            "group_id":{"type":"string","title":"Group",
                "x-urm-role-groups":{"employee":"CN=personal","it":["CN=it","CN=it_1C"]}},
            "notify_body":{"type":"string","title":"Body","x-urm-multiline":true,
                "x-urm-compute":"Здравствуйте, {{ given_name }}!\n\nДоступ открыт."}
        }});
        assert!(validate_form_schema(&valid).is_ok());

        for bad in [
            json!({"type":"number","x-urm-multiline":true}),
            json!({"type":"string","x-urm-multiline":"yes"}),
        ] {
            let schema = json!({"type":"object","title":"Bad","additionalProperties":false,
            "required":[],"properties":{"body":bad}});
            let violations = validate_form_schema(&schema).expect_err("invalid multiline accepted");
            assert!(
                violations.iter().any(|violation| violation.code == "multiline_invalid"),
                "{violations:?}"
            );
        }

        for bad in [
            json!({"employee":"CN=personal","boss":"CN=it"}),
            json!({"employee":[]}),
            json!({"employee":[""]}),
            json!({"employee":42}),
        ] {
            let schema = json!({"type":"object","title":"Bad","additionalProperties":false,
            "required":[],"properties":{
                "role":{"type":"string","title":"Role","enum":["employee"]},
                "group_id":{"type":"string","title":"Group","x-urm-role-groups":bad}
            }});
            let violations = validate_form_schema(&schema).expect_err("invalid role map accepted");
            assert!(
                violations.iter().any(|violation| violation.code == "role_groups_invalid"),
                "{violations:?}"
            );
        }
    }

    #[test]
    fn role_groups_use_only_the_declared_role_enum() {
        for unrelated_name in ["directory_source", "z_source"] {
            for (role, mapping, accepted) in [
                (json!({"type":"string","title":"Role","enum":["employee"]}), "employee", true),
                (json!({"type":"string","title":"Role","enum":["employee"]}), "ad", false),
                (json!(null), "ad", false),
                (json!({"type":"string","title":"Role"}), "ad", false),
                (json!({"type":"number","title":"Role","enum":[1]}), "ad", false),
            ] {
                let mut schema = json!({"type":"object","title":"Role selection",
                "additionalProperties":false,"required":[],"properties":{
                    "role":role,
                    "group_id":{"type":"string","title":"Group",
                        "x-urm-role-groups":{mapping:"CN=staff"}}
                }});
                let properties = schema["properties"].as_object_mut().unwrap();
                properties.insert(
                    unrelated_name.into(),
                    json!({
                        "type":"string","title":"Source","enum":["ad"]
                    }),
                );
                if role.is_null() {
                    properties.remove("role");
                }
                let result = validate_form_schema(&schema);
                assert_eq!(result.is_ok(), accepted, "{unrelated_name}: {schema}: {result:?}");
                if !accepted {
                    assert!(result.unwrap_err().iter().any(|v| v.code == "role_groups_invalid"));
                }
            }
        }
    }

    #[test]
    fn single_annotation_is_a_boolean_on_a_string_property() {
        let valid = json!({"type":"object","title":"Group","additionalProperties":false,
        "required":["group_id"],"properties":{
            "group_id":{"type":"string","title":"Group","x-urm-single":true}
        }});
        assert!(validate_form_schema(&valid).is_ok());
        for (label, property) in [
            ("number", json!({"type":"number","title":"N","x-urm-single":true})),
            ("string value", json!({"type":"string","title":"S","x-urm-single":"yes"})),
            ("null", json!({"type":"string","title":"S","x-urm-single":null})),
        ] {
            let schema = json!({"type":"object","title":"Bad","additionalProperties":false,
            "required":[],"properties":{"field":property}});
            let violations = validate_form_schema(&schema).expect_err(label);
            assert!(
                violations.iter().any(|violation| violation.code == "single_invalid"),
                "{label}: {violations:?}"
            );
        }
        let list = json!({"type":"object","title":"Bad","additionalProperties":false,
        "required":[],"properties":{
            "groups":{"type":"array","title":"Groups","uniqueItems":true,
                "items":{"type":"string"},"x-urm-single":true}
        }});
        assert!(codes(&list).contains(&"unknown_keyword".to_owned()));
    }

    fn conditional_requirement_schema(controller: &str, dependent: &str) -> serde_json::Value {
        json!({"type":"object","title":"Notify","additionalProperties":false,
        "required":[dependent],"properties":{
            (controller):{"type":"string","title":"Email","default":""},
            (dependent):{"type":"string","title":"Source",
                "x-urm-required-if":{"field":controller,"operator":"!=","literal":""}}
        }})
    }

    #[test]
    fn conditional_requirement_is_optional_until_its_predicate_matches() {
        let schema = conditional_requirement_schema("notify_email", "notify_source");
        assert!(validate_form_schema(&schema).is_ok());
        assert_eq!(
            validate_inputs(&schema, &json!({}), InputPolicy::Public).unwrap(),
            json!({"notify_email":""}).as_object().unwrap().clone()
        );
        assert_eq!(
            validate_inputs(
                &schema,
                &json!({"notify_email":"ops@example.org"}),
                InputPolicy::Public
            )
            .unwrap_err(),
            "required launch form field 'notify_source' is missing"
        );
        let supplied = json!({"notify_email":"ops@example.org","notify_source":"11111111-1111-4111-8111-111111111111"});
        assert_eq!(
            serde_json::Value::Object(
                validate_inputs(&schema, &supplied, InputPolicy::Public).unwrap()
            ),
            supplied
        );
    }

    #[test]
    fn conditional_requirement_resolves_a_controller_default_declared_before_it() {
        // `alpha_source` sorts before `zeta_email`: the controller default must
        // still be resolved first, so the predicate sees it.
        let schema = conditional_requirement_schema("zeta_email", "alpha_source");
        assert!(validate_form_schema(&schema).is_ok());
        assert_eq!(
            validate_inputs(&schema, &json!({}), InputPolicy::Public).unwrap(),
            json!({"zeta_email":""}).as_object().unwrap().clone()
        );
        assert!(
            validate_inputs(&schema, &json!({"zeta_email":"ops@example.org"}), InputPolicy::Public)
                .is_err()
        );
    }

    #[test]
    fn conditional_requirement_needs_a_listed_required_field_and_a_usable_controller() {
        let valid = json!({"type":"object","title":"Notify","additionalProperties":false,
        "required":["notify_source"],"properties":{
            "notify_email":{"type":"string","title":"Email","default":""},
            "notify_source":{"type":"string","title":"Source",
                "x-urm-required-if":{"field":"notify_email","operator":"!=","literal":""}}
        }});
        assert!(validate_form_schema(&valid).is_ok());

        let mut unlisted = valid.clone();
        unlisted["required"] = json!([]);
        assert!(codes(&unlisted).contains(&"required_if_unlisted".to_owned()));

        let secret = json!({"type":"object","title":"Notify","additionalProperties":false,
        "required":["notify_source"],"properties":{
            "notify_token":{"type":"string","title":"Token","writeOnly":true},
            "notify_source":{"type":"string","title":"Source",
                "x-urm-required-if":{"field":"notify_token","operator":"==","literal":"token"}}
        }});
        assert!(codes(&secret).contains(&"required_if_secret_reference".to_owned()));

        for (label, predicate, code) in [
            (
                "unknown controller",
                json!({"field":"missing","operator":"==","literal":""}),
                "required_if_reference",
            ),
            (
                "reserved controller",
                json!({"field":"__meta","operator":"==","literal":""}),
                "required_if_reference",
            ),
            (
                "incompatible operator",
                json!({"field":"gate","operator":">","literal":true}),
                "required_if_operator",
            ),
            (
                "literal type",
                json!({"field":"notify_email","operator":"!=","literal":1}),
                "required_if_literal",
            ),
            (
                "missing literal",
                json!({"field":"notify_email","operator":"!="}),
                "required_if_invalid",
            ),
            (
                "extra key",
                json!({"field":"notify_email","operator":"!=","literal":"","extra":1}),
                "unknown_keyword",
            ),
        ] {
            let schema = json!({"type":"object","title":"Bad","additionalProperties":false,
            "required":["notify_source"],"properties":{
                "notify_email":{"type":"string","title":"Email","default":""},
                "gate":{"type":"boolean","title":"Gate","default":false},
                "__meta":{"type":"string","title":"Meta"},
                "notify_source":{"type":"string","title":"Source",
                    "x-urm-required-if":predicate}
            }});
            let violations = validate_form_schema(&schema).expect_err(label);
            assert!(
                violations.iter().any(|violation| violation.code == code),
                "{label}: {violations:?}"
            );
        }
    }

    #[test]
    fn source_kind_matches_exact_and_namespace() {
        assert!(super::source_kind_matches("access.miro", "access.miro"));
        assert!(!super::source_kind_matches("access.miro", "access.github"));
        assert!(super::source_kind_matches("mail.*", "mail.stalwart"));
        assert!(!super::source_kind_matches("mail.*", "mail"));
        assert!(!super::source_kind_matches("mail.*", "mailbox.stalwart"));
        assert!(!super::source_kind_matches("access.miro", "access.miro.extra"));
    }

    fn input_schema() -> serde_json::Value {
        json!({"type":"object", "title":"Launch", "additionalProperties":false,
        "required":["email", "enabled", "count", "token"], "properties":{
            "email":{"type":"string","title":"Email","format":"email"},
            "enabled":{"type":"boolean","title":"Enabled","default":true},
            "count":{"type":"integer","title":"Count","minimum":0,"maximum":2},
            "role":{"type":"string","title":"Role","enum":["reader","writer"],"default":"reader"},
            "date":{"type":"string","title":"Date","format":"date"},
            "token":{"type":"string","title":"Token","writeOnly":true,"minLength":4}
        }})
    }

    #[test]
    fn visibility_preserves_public_and_stored_secret_policy() {
        let schema = json!({"type":"object","title":"Secrets","additionalProperties":false,
        "required":["token"],"properties":{
            "gate":{"type":"boolean","title":"Gate","default":false},
            "token":{"type":"string","title":"Token","format":"password","minLength":4,
                "x-urm-visible-if":{"field":"gate","operator":"==","literal":true}}
        }});
        assert_eq!(
            validate_inputs(&schema, &json!({}), InputPolicy::Public).unwrap(),
            json!({"gate":false}).as_object().unwrap().clone()
        );
        let plaintext = json!({"gate":true,"token":"test-only"});
        assert!(validate_inputs(&schema, &plaintext, InputPolicy::Public).is_ok());
        assert!(validate_inputs(&schema, &plaintext, InputPolicy::Stored).is_err());
        let reference = json!({"gate":true,"token":"secret://test-only"});
        assert!(validate_inputs(&schema, &reference, InputPolicy::Public).is_err());
        assert!(validate_inputs(&schema, &reference, InputPolicy::Stored).is_ok());
        assert!(
            validate_inputs(&schema, &json!({"token":"secret://test-only"}), InputPolicy::Stored)
                .is_err()
        );
    }

    #[test]
    fn stored_reference_names_are_exact_and_nonempty() {
        use super::{InputReferenceProblem, input_reference_problem};

        for suffix in ["", "a/b", "a b", "é", "a:1", "a\n"] {
            let value = json!(format!("secret://{suffix}"));
            assert_eq!(
                input_reference_problem(&value, InputPolicy::Stored, true),
                Some(InputReferenceProblem::MissingStored)
            );
        }
        let value = json!("secret://AZaz09._-");
        assert_eq!(input_reference_problem(&value, InputPolicy::Stored, true), None);
        assert_eq!(
            input_reference_problem(&value, InputPolicy::Stored, false),
            Some(InputReferenceProblem::NonSecret)
        );
        for secret in [false, true] {
            assert_eq!(
                input_reference_problem(&value, InputPolicy::Public, secret),
                Some(InputReferenceProblem::Public)
            );
        }
        assert_eq!(
            input_reference_problem(&json!(false), InputPolicy::Stored, true),
            Some(InputReferenceProblem::MissingStored)
        );
    }

    #[test]
    fn stored_secret_references_bypass_only_original_value_constraints() {
        let mut schema = input_schema();
        schema["properties"]["token"]["maxLength"] = json!(4);
        let input = json!({"email":"a@example.org","count":0,"token":"secret://long-reference"});
        assert!(validate_inputs(&schema, &input, InputPolicy::Stored).is_ok());
        let mut invalid = input.clone();
        invalid["count"] = json!(3);
        assert_eq!(
            validate_inputs(&schema, &invalid, InputPolicy::Stored).unwrap_err(),
            "field 'count' does not satisfy the launch form schema"
        );
        assert_eq!(
            validate_inputs(&schema, &input, InputPolicy::Public).unwrap_err(),
            "field 'token' must not contain a secret reference"
        );
    }

    #[test]
    fn input_transport_errors_precede_constraints_and_required_errors() {
        let schema = input_schema();
        for (input, expected) in [
            (json!({"unknown":null}), "unknown launch form field 'unknown'"),
            (json!({"email":{}}), "field 'email' must be a typed scalar or string list"),
            (
                json!({"count":-1,"token":"secret://ref"}),
                "field 'token' must not contain a secret reference",
            ),
            (json!({"count":-1}), "field 'count' does not satisfy the launch form schema"),
        ] {
            assert_eq!(
                validate_inputs(&schema, &input, InputPolicy::Public).unwrap_err(),
                expected
            );
        }
        assert_eq!(
            validate_inputs(&json!({}), &json!([]), InputPolicy::Public).unwrap_err(),
            "launch form schema is unavailable"
        );
    }

    #[test]
    fn launch_input_preserves_false_zero_and_applies_defaults() {
        let result = validate_inputs(
            &input_schema(),
            &json!({"email":"a@example.org","enabled":false,"count":0,"token":"abcd"}),
            InputPolicy::Public,
        )
        .unwrap();
        assert_eq!(result["enabled"], false);
        assert_eq!(result["count"], 0);
        assert_eq!(result["role"], "reader");
        assert_eq!(secret_fields(&input_schema()).into_iter().collect::<Vec<_>>(), ["token"]);
    }

    #[test]
    fn launch_input_rejects_missing_unknown_invalid_and_untyped_values() {
        let input = json!({"email":"a@example.org","enabled":false,"count":0,"token":"abcd"});
        for (name, value) in [
            ("email", json!("not-email")),
            ("count", json!(-1)),
            ("count", json!(0.5)),
            ("enabled", json!("false")),
            ("count", json!(null)),
            ("role", json!("admin")),
            ("date", json!("2026-02-30")),
            ("token", json!("x")),
            ("unknown", json!(1)),
            ("email", json!({})),
            ("count", json!([])),
        ] {
            let mut bad = input.clone();
            bad[name] = value;
            assert!(
                validate_inputs(&input_schema(), &bad, InputPolicy::Public).is_err(),
                "field {name}"
            );
        }
        let mut missing = input;
        missing.as_object_mut().unwrap().remove("email");
        assert!(validate_inputs(&input_schema(), &missing, InputPolicy::Public).is_err());
    }

    #[test]
    fn public_and_stored_secret_policies_are_distinct_and_value_free() {
        let mut input = json!({"email":"a@example.org","enabled":false,"count":0,"token":"abcd"});
        assert!(validate_inputs(&input_schema(), &input, InputPolicy::Stored).is_err());
        input["token"] = json!("secret://template-run-secret-fixture");
        assert!(validate_inputs(&input_schema(), &input, InputPolicy::Stored).is_ok());
        assert!(validate_inputs(&input_schema(), &input, InputPolicy::Public).is_err());
        input["role"] = input["token"].clone();
        assert!(validate_inputs(&input_schema(), &input, InputPolicy::Stored).is_err());
        let error = validate_inputs(
            &input_schema(),
            &json!({"token":"sensitive-invalid-value"}),
            InputPolicy::Public,
        )
        .unwrap_err();
        assert!(!error.contains("sensitive-invalid-value"));
    }

    #[test]
    fn launch_inputs_reject_embedded_and_default_secret_references() {
        let mut input = json!({"email":"a@example.org","enabled":false,"count":0,"token":"abcd"});
        input["role"] = json!("prefix secret://fixture");
        let mut schema = input_schema();
        schema["properties"]["role"].as_object_mut().unwrap().remove("enum");
        assert!(validate_inputs(&schema, &input, InputPolicy::Public).is_err());
        input.as_object_mut().unwrap().remove("role");
        schema["properties"]["role"]["default"] = json!("prefix secret://fixture");
        assert!(validate_inputs(&schema, &input, InputPolicy::Public).is_err());
    }

    #[test]
    fn launch_definition_requires_discriminator_name_and_no_extra_fields() {
        assert!(form_definition(&json!({"kind":"inline","schema":input_schema()})).is_ok());
        assert!(form_definition(&json!({"kind":"catalog","name":"onboarding"})).is_ok());
        for value in [
            json!(null),
            json!({"kind":"catalog","name":"onboarding","version":0}),
            json!({"kind":"catalog","name":"onboarding","version":"latest"}),
            json!({"kind":"catalog"}),
            json!({"kind":"catalog","name":"../bad"}),
            json!({"kind":"inline","schema":input_schema(),"name":"extra"}),
        ] {
            assert!(form_definition(&value).is_err());
        }
    }

    fn codes(schema: &serde_json::Value) -> Vec<String> {
        validate_form_schema(schema)
            .expect_err("the schema must be refused")
            .into_iter()
            .map(|violation| violation.code)
            .collect()
    }

    #[test]
    fn read_only_metadata_requires_boolean_and_nonsecret_values() {
        let mut schema = serde_json::json!({"type":"object","title":"Confirmation",
            "additionalProperties":false,"required":[],"properties":{
                "target":{"type":"string","title":"Target","readOnly":true}}});
        assert!(validate_form_schema(&schema).is_ok());
        schema["properties"]["target"]["readOnly"] = serde_json::json!("true");
        assert!(codes(&schema).contains(&"read_only_invalid".to_owned()));
        schema["properties"]["target"]["readOnly"] = serde_json::json!(true);
        schema["properties"]["target"]["writeOnly"] = serde_json::json!(true);
        assert!(codes(&schema).contains(&"read_only_secret".to_owned()));
    }

    fn list_schema() -> serde_json::Value {
        json!({"type":"object","title":"Groups","additionalProperties":false,
        "required":["groups"],"x-urm-order":["groups"],"properties":{
            "groups":{"type":"array","title":"Groups","uniqueItems":true,
                "items":{"type":"string","enum":["a","b"],"x-urm-enum-labels":["Alpha","Beta"]}}
        }})
    }

    #[test]
    fn string_lists_preserve_values_defaults_and_required_presence() {
        let mut schema = list_schema();
        assert!(validate_form_schema(&schema).is_ok());
        for policy in [InputPolicy::Public, InputPolicy::Stored] {
            for input in [json!({"groups":[]}), json!({"groups":["b","a"]})] {
                let values = validate_inputs(&schema, &input, policy).unwrap();
                assert_eq!(serde_json::Value::Object(values), input);
            }
            assert!(validate_inputs(&schema, &json!({}), policy).is_err());
        }
        schema["properties"]["groups"]["default"] = json!(["b"]);
        assert_eq!(
            validate_inputs(&schema, &json!({}), InputPolicy::Public).unwrap()["groups"],
            json!(["b"])
        );
        schema["properties"]["groups"]["minItems"] = json!(1);
        assert!(validate_inputs(&schema, &json!({"groups":[]}), InputPolicy::Public).is_err());
        schema["properties"]["groups"].as_object_mut().unwrap().remove("default");
        schema["properties"]["groups"]["minItems"] = json!(0);
        schema["properties"]["groups"]["maxItems"] = json!(0);
        assert!(validate_inputs(&schema, &json!({"groups":[]}), InputPolicy::Public).is_ok());
        assert!(validate_inputs(&schema, &json!({"groups":["a"]}), InputPolicy::Public).is_err());
    }

    #[test]
    fn string_lists_enforce_items_uniqueness_bounds_and_reference_policy() {
        let mut schema = list_schema();
        schema["properties"]["groups"]["maxItems"] = json!(1);
        for policy in [InputPolicy::Public, InputPolicy::Stored] {
            for value in [
                json!(["a", "a"]),
                json!(["a", "b"]),
                json!(["c"]),
                json!([false]),
                json!([0]),
                json!([null]),
                json!([[]]),
                json!([{}]),
                json!(null),
                json!("a"),
                json!([format!("prefix {}canary", "secret://")]),
            ] {
                assert!(validate_inputs(&schema, &json!({"groups":value}), policy).is_err());
            }
        }
        schema["properties"]["groups"].as_object_mut().unwrap().remove("maxItems");
        schema["properties"]["groups"]["items"] = json!({"type":"string"});
        let hundred: Vec<String> = (0..100).map(|index| index.to_string()).collect();
        assert!(validate_inputs(&schema, &json!({"groups":hundred}), InputPolicy::Public).is_ok());
        let hundred_one: Vec<String> = (0..101).map(|index| index.to_string()).collect();
        assert!(
            validate_inputs(&schema, &json!({"groups":hundred_one}), InputPolicy::Public).is_err()
        );
        schema["properties"]["groups"]["default"] = json!(hundred_one);
        assert!(validate_form_schema(&schema).is_err());
    }

    #[test]
    fn string_list_schema_rejects_nested_secret_and_unsupported_item_keywords() {
        for (key, value) in [
            ("items", json!({"type":"array","items":{"type":"string"}})),
            ("items", json!({"type":"object"})),
            ("items", json!({"type":"null"})),
            ("items", json!({"type":"string","writeOnly":false})),
            ("items", json!({"type":"string","format":"password"})),
            ("items", json!({"type":"string","default":"a"})),
            ("writeOnly", json!(false)),
            ("format", json!("password")),
            ("enum", json!(["a"])),
            ("uniqueItems", json!(false)),
            ("default", json!(["a", "a"])),
            ("default", json!(["c"])),
            ("default", json!([format!("{}canary", "secret://")])),
            ("default", json!("a")),
        ] {
            let mut schema = list_schema();
            schema["properties"]["groups"][key] = value;
            assert!(validate_form_schema(&schema).is_err(), "keyword {key}");
        }
        for key in ["items", "uniqueItems"] {
            let mut schema = list_schema();
            schema["properties"]["groups"].as_object_mut().unwrap().remove(key);
            assert!(validate_form_schema(&schema).is_err());
        }
        for key in ["minItems", "maxItems"] {
            for value in [json!(-1), json!(101), json!(1.0), json!("1"), json!(null)] {
                let mut schema = list_schema();
                schema["properties"]["groups"][key] = value;
                assert!(validate_form_schema(&schema).is_err());
            }
        }
        let mut schema = list_schema();
        schema["properties"]["groups"]["minItems"] = json!(2);
        schema["properties"]["groups"]["maxItems"] = json!(1);
        assert!(validate_form_schema(&schema).is_err());
    }

    #[test]
    fn enum_labels_and_order_are_exact_authoring_annotations() {
        let mut schema = list_schema();
        schema["properties"]["role"] =
            json!({"type":"string","title":"Role","enum":["r"],"x-urm-enum-labels":["Reader"]});
        schema["x-urm-order"] = json!(["role", "groups"]);
        assert!(validate_form_schema(&schema).is_ok());
        for order in [
            json!([]),
            json!(["role"]),
            json!(["role", "role"]),
            json!(["role", "unknown"]),
            json!(["groups", "role", "role"]),
            json!(null),
        ] {
            let mut invalid = schema.clone();
            invalid["x-urm-order"] = order;
            assert!(codes(&invalid).contains(&"order_invalid".to_owned()));
        }
        for labels in [
            json!([]),
            json!(["Reader", "Other"]),
            json!([""]),
            json!([" "]),
            json!(["bad\nlabel"]),
            json!(["bad\u{007f}label"]),
            json!(["é".repeat(161)]),
            json!([1]),
            json!("Reader"),
        ] {
            let mut invalid = schema.clone();
            invalid["properties"]["role"]["x-urm-enum-labels"] = labels;
            assert!(codes(&invalid).contains(&"enum_labels_invalid".to_owned()));
        }
        for labels in [json!(["Alpha"]), json!(["Alpha", "\t"]), json!(["Alpha", 1])] {
            let mut invalid = list_schema();
            invalid["properties"]["groups"]["items"]["x-urm-enum-labels"] = labels;
            assert!(codes(&invalid).contains(&"enum_labels_invalid".to_owned()));
        }
        schema["properties"]["role"]["x-urm-enum-labels"] = json!(["é".repeat(160)]);
        assert!(validate_form_schema(&schema).is_ok());
        schema["properties"]["role"].as_object_mut().unwrap().remove("enum");
        assert!(codes(&schema).contains(&"enum_labels_invalid".to_owned()));
        let mut invalid = list_schema();
        invalid["properties"]["groups"]["items"]["enum"] =
            json!([format!("{}canary", "secret://"), "b"]);
        assert!(codes(&invalid).contains(&"enum_invalid".to_owned()));
    }

    #[test]
    fn reference_detection_traverses_lists_and_objects() {
        let reference = format!("embedded {}canary", "secret://");
        assert!(super::contains_secret_reference(&json!({"nested":[[reference]]})));
        assert!(!super::contains_secret_reference(&json!({"nested":[false,0,"ordinary"]})));
    }

    #[test]
    fn accepts_the_canonical_subset() {
        let schema = json!({
            "type": "object",
            "title": "Onboarding",
            "description": "New hire form",
            "additionalProperties": false,
            "required": ["login", "email"],
            "properties": {
                "login": { "type": "string", "title": "Login", "minLength": 1, "maxLength": 32 },
                "email": { "type": "string", "title": "Email", "format": "email" },
                "active": { "type": "boolean", "title": "Active", "default": true },
                "level": { "type": "integer", "title": "Level", "minimum": 1, "maximum": 9 },
                "role": { "type": "string", "title": "Role", "enum": ["admin", "user"] },
                "password": { "type": "string", "title": "Password", "format": "password" },
            },
        });
        assert!(validate_form_schema(&schema).is_ok());
    }

    #[test]
    fn rejects_a_non_object_root_and_unknown_keywords() {
        assert_eq!(codes(&json!([])), ["schema_not_object"]);
        assert_eq!(
            codes(
                &json!({ "type": "object", "title": "T", "properties": {}, "required": [], "additionalProperties": false, "definitions": {} })
            ),
            ["unknown_keyword"]
        );
    }

    #[test]
    fn requires_the_required_array() {
        let schema = json!({
            "type": "object",
            "title": "T",
            "properties": {},
            "additionalProperties": false,
        });
        assert_eq!(codes(&schema), ["required_invalid"]);
    }

    #[test]
    fn rejects_defaults_that_mismatch_their_property() {
        for (property, code) in [
            (json!({ "type": "integer", "title": "N", "default": "3" }), "default_invalid"),
            (
                json!({ "type": "string", "title": "E", "format": "email", "default": "nope" }),
                "default_invalid",
            ),
            (
                json!({ "type": "string", "title": "R", "enum": ["a", "b"], "default": "c" }),
                "default_invalid",
            ),
            (
                json!({ "type": "string", "title": "L", "minLength": 3, "default": "ab" }),
                "default_invalid",
            ),
            (
                json!({ "type": "integer", "title": "B", "minimum": 5, "default": 2 }),
                "default_invalid",
            ),
        ] {
            let schema = json!({
                "type": "object",
                "title": "T",
                "properties": { "field": property },
                "required": [],
                "additionalProperties": false,
            });
            assert_eq!(codes(&schema), [code], "{schema}");
        }
    }

    #[test]
    fn rejects_secrets_carrying_a_default_or_enum() {
        for property in [
            json!({ "type": "string", "title": "P", "format": "password", "default": "x" }),
            json!({ "type": "string", "title": "P", "writeOnly": true, "enum": ["x"] }),
            json!({ "type": "boolean", "title": "P", "writeOnly": true }),
        ] {
            let schema = json!({
                "type": "object",
                "title": "T",
                "properties": { "field": property },
                "required": [],
                "additionalProperties": false,
            });
            assert!(validate_form_schema(&schema).is_err(), "{schema}");
        }
    }

    #[test]
    fn rejects_unsupported_formats_and_non_string_enums() {
        let schema = json!({
            "type": "object",
            "title": "T",
            "properties": {
                "a": { "type": "string", "title": "A", "format": "hostname" },
                "b": { "type": "integer", "title": "B", "enum": [1, 2] },
            },
            "required": [],
            "additionalProperties": false,
        });
        let codes = codes(&schema);
        assert!(codes.contains(&"format_unsupported".to_owned()), "{codes:?}");
        assert!(codes.contains(&"enum_on_non_string".to_owned()), "{codes:?}");
    }

    #[test]
    fn rejects_required_naming_an_unknown_or_repeated_field() {
        let schema = json!({
            "type": "object",
            "title": "T",
            "required": ["login", "login", "missing"],
            "properties": { "login": { "type": "string", "title": "Login" } },
            "additionalProperties": false,
        });
        let codes = codes(&schema);
        assert!(codes.contains(&"required_unknown_field".to_owned()), "{codes:?}");
        assert!(codes.contains(&"required_duplicate".to_owned()), "{codes:?}");
    }
}

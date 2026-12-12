//! A dry result is frozen on its request before any physical journal delivery.
//! This module owns staging, not execution or journal writes.

use super::{
    InternalError, InternalState, RunReportInput, TemplateRunFinishedInput,
    bind_template_run_identity, validate_run_report_input,
};
use axum::{
    Json,
    extract::{Path, State, rejection::JsonRejection},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Row as _, types::Uuid};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DryResult {
    run: RunReportInput,
    steps: Steps,
}

impl DryResult {
    fn validate_identity(&self, request: Uuid) -> Result<(), InternalError> {
        validate_run_report_input(&self.run)?;
        if !self.run.is_dry_run
            || self.run.template_run_request_id != Some(request)
            || !matches!(self.run.status.as_str(), "succeeded" | "failed")
            || self.run.finished_at.is_none_or(|at| at < self.run.started_at)
            || self.steps.temporal_run_id != self.run.temporal_run_id
            || self.run.error.as_deref()
                != (self.run.status == "failed").then_some("Dry run failed")
        {
            return Err(InternalError::InvalidInput(
                "invalid dry completion identity or outcome".to_owned(),
            ));
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Steps {
    temporal_run_id: String,
    steps: Vec<Step>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Step {
    node_id: String,
    name: String,
    status: String,
    #[serde(with = "time::serde::rfc3339")]
    started_at: time::OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    finished_at: time::OffsetDateTime,
    detail: Option<String>,
    inputs: Option<Value>,
    outputs: Option<Value>,
    attempt: i32,
    max_attempts: i32,
}

pub(super) fn normalize_report(run: &mut RunReportInput) {
    if !run.is_dry_run {
        return;
    }
    run.started_at = crate::run_journal::micros(run.started_at);
    run.finished_at = run.finished_at.map(crate::run_journal::micros);
}

pub(super) async fn require_report(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run: &RunReportInput,
) -> Result<(), InternalError> {
    if !run.is_dry_run || run.status == "running" {
        return Ok(());
    }
    let frozen: Option<Value> =
        sqlx::query_scalar("select dry_result from template_run_request where id=$1")
            .bind(run.template_run_request_id)
            .fetch_one(&mut **tx)
            .await
            .map_err(InternalError::from)?;
    let report =
        serde_json::to_value(run).map_err(|error| InternalError::Database(error.to_string()))?;
    if frozen.as_ref().and_then(|result| result.get("run")) != Some(&report) {
        return Err(InternalError::Conflict("dry report must match its frozen result".to_owned()));
    }
    Ok(())
}

pub(super) async fn freeze(
    State(state): State<InternalState>,
    Path(id): Path<String>,
    payload: Result<Json<DryResult>, JsonRejection>,
) -> Result<Json<Value>, InternalError> {
    // Serde rejection text can reflect supplied values; expose only the boundary
    // vocabulary, never malformed secret-bearing payloads.
    let Json(mut input) = payload
        .map_err(|_| InternalError::InvalidInput("invalid dry completion payload".to_owned()))?;
    let id: Uuid = id.parse().map_err(|_| InternalError::TemplateRunRequestNotFound)?;
    normalize_report(&mut input.run);
    input.validate_identity(id)?;
    let mut tx = state.pool.begin().await.map_err(InternalError::from)?;
    let request = sqlx::query("select status,body,execution_manifest,dry_result from template_run_request where id=$1 for update")
        .bind(id).fetch_optional(&mut *tx).await.map_err(InternalError::from)?
        .ok_or(InternalError::TemplateRunRequestNotFound)?;
    crate::run_payloads::ensure_request_retained(&mut tx, id).await?;
    bind_template_run_identity(&mut tx, &input.run, parse_uuid(input.run.schedule_id.as_deref())?)
        .await?;
    prepare_steps(
        &mut input,
        &request.get::<Value, _>("body"),
        &request.get::<Value, _>("execution_manifest"),
    )?;
    let value =
        serde_json::to_value(input).map_err(|error| InternalError::Database(error.to_string()))?;
    if let Some(frozen) = request.get::<Option<Value>, _>("dry_result") {
        if frozen != value {
            return Err(InternalError::Conflict(
                "dry result was already frozen differently".to_owned(),
            ));
        }
        return Ok(Json(frozen));
    }
    let running: Option<String> =
        sqlx::query_scalar("select status from run where temporal_run_id=$1 for update")
            .bind(value["run"]["temporal_run_id"].as_str())
            .fetch_optional(&mut *tx)
            .await
            .map_err(InternalError::from)?;
    if request.get::<String, _>("status") != "pending" || running.as_deref() != Some("running") {
        return Err(InternalError::Conflict(
            "only an unfinished pending dry run can freeze".to_owned(),
        ));
    }
    sqlx::query("update template_run_request set dry_result=$2 where id=$1")
        .bind(id)
        .bind(&value)
        .execute(&mut *tx)
        .await
        .map_err(InternalError::from)?;
    tx.commit().await.map_err(InternalError::from)?;
    // Identifiers only; never log the staged input/output/error payload.
    tracing::info!(request_id=%id,"internal: froze dry-run delivery");
    Ok(Json(value))
}

pub(super) async fn require_finish(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
    input: &TemplateRunFinishedInput,
) -> Result<(), InternalError> {
    let request =
        sqlx::query("select dry_run,dry_result from template_run_request where id=$1 for update")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(InternalError::from)?
            .ok_or(InternalError::TemplateRunRequestNotFound)?;
    if !request.get::<bool, _>("dry_run") {
        return Ok(());
    }
    let frozen: DryResult = request
        .get::<Option<Value>, _>("dry_result")
        .ok_or_else(|| InternalError::Conflict("dry request has no frozen result".to_owned()))
        .and_then(|value| {
            serde_json::from_value(value)
                .map_err(|_| InternalError::Database("invalid stored dry result".to_owned()))
        })?;
    if frozen.run.status != input.status || frozen.run.error != input.error {
        return Err(InternalError::Conflict("finish differs from frozen dry outcome".to_owned()));
    }
    let run = sqlx::query("select id, status=$2 and error is not distinct from $3 and finished_at=$4 as delivered from run where temporal_run_id=$1 for update")
        .bind(&frozen.run.temporal_run_id)
        .bind(&frozen.run.status)
        .bind(&frozen.run.error)
        .bind(frozen.run.finished_at)
        .fetch_one(&mut **tx)
        .await
        .map_err(InternalError::from)?;
    if run.get::<Option<bool>, _>("delivered") != Some(true) {
        return Err(InternalError::Conflict(
            "frozen dry terminal report is not delivered".to_owned(),
        ));
    }
    let run: Uuid = run.get("id");
    let count: i64 = sqlx::query_scalar("select count(*) from run_step where run_id=$1")
        .bind(run)
        .fetch_one(&mut **tx)
        .await
        .map_err(InternalError::from)?;
    if usize::try_from(count).ok() != Some(frozen.steps.steps.len()) {
        return Err(InternalError::Conflict(
            "frozen dry journal is not fully delivered".to_owned(),
        ));
    }
    for step in &frozen.steps.steps {
        let same: Option<bool> = sqlx::query_scalar("select s.name=$3 and a.status=$4 and a.started_at=$5 and a.finished_at=$6 and a.detail is not distinct from $7 and a.inputs is not distinct from $8::jsonb and a.outputs is not distinct from $9::jsonb from run_step s join run_step_attempt a on a.step_id=s.id and a.attempt=1 where s.run_id=$1 and s.node_id=$2 and s.phase='execution' and s.occurrence=1")
            .bind(run).bind(&step.node_id).bind(&step.name).bind(&step.status).bind(step.started_at).bind(step.finished_at)
            .bind(&step.detail).bind(step.inputs.as_ref().map(Value::to_string)).bind(step.outputs.as_ref().map(Value::to_string))
            .fetch_optional(&mut **tx).await.map_err(InternalError::from)?;
        if same != Some(true) {
            return Err(InternalError::Conflict(
                "frozen dry journal is not fully delivered".to_owned(),
            ));
        }
    }
    Ok(())
}

fn parse_uuid(value: Option<&str>) -> Result<Option<Uuid>, InternalError> {
    value
        .map(str::parse)
        .transpose()
        .map_err(|_| InternalError::InvalidInput("dry identity must use UUIDs".to_owned()))
}

fn prepare_steps(
    input: &mut DryResult,
    body: &Value,
    manifest: &Value,
) -> Result<(), InternalError> {
    let nodes = body.get("nodes").and_then(Value::as_array);
    if input.steps.steps.len() > nodes.map_or(0, Vec::len)
        || (!crate::execution_manifest::is_pinned(manifest)
            && (input.run.status != "failed" || !input.steps.steps.is_empty()))
    {
        return Err(InternalError::InvalidInput("dry trace exceeds its pinned graph".to_owned()));
    }
    let mut seen = std::collections::HashSet::new();
    for step in &mut input.steps.steps {
        let node = nodes
            .into_iter()
            .flatten()
            .find(|node| node["id"].as_str() == Some(step.node_id.as_str()))
            .ok_or_else(|| {
                InternalError::InvalidInput("dry trace node is not in its graph".to_owned())
            })?;
        if !seen.insert(step.node_id.clone()) {
            return Err(InternalError::InvalidInput(
                "invalid frozen dry journal metadata".to_owned(),
            ));
        }
        prepare_step_metadata(step, node)?;
        let pin = manifest
            .get("actions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|pin| pin["name"] == node["action"] && node.get("action").is_some());
        if node["type"].as_str() == Some("action")
            && !pin.is_some_and(|pin| {
                pin.get("inputs_schema").is_some_and(Value::is_object)
                    && pin.get("outputs_schema").is_some_and(Value::is_object)
            })
        {
            return Err(InternalError::InvalidInput(
                "dry action trace requires its frozen input and output schemas".to_owned(),
            ));
        }
        sanitize_step_payloads(step, pin)?;
    }
    Ok(())
}

fn prepare_step_metadata(step: &mut Step, node: &Value) -> Result<(), InternalError> {
    let name = node
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .unwrap_or(&step.node_id);
    // Form answers do not exist during preview; a successful dry run stops at
    // the planned form rather than reporting that the form was completed.
    let detail = match (step.status.as_str(), node["type"].as_str()) {
        ("failed", _) => "Dry run step failed",
        ("succeeded", Some("form")) => "Dry run step planned",
        _ => "Dry run step completed",
    };
    if step.name != name
        || step.attempt != 1
        || step.max_attempts != 1
        || !matches!(step.status.as_str(), "succeeded" | "failed")
        || step.detail.as_deref() != Some(detail)
    {
        return Err(InternalError::InvalidInput("invalid frozen dry journal metadata".to_owned()));
    }
    step.started_at = crate::run_journal::micros(step.started_at);
    step.finished_at = crate::run_journal::micros(step.finished_at);
    if step.finished_at < step.started_at {
        return Err(InternalError::InvalidInput("dry step finish precedes start".to_owned()));
    }
    Ok(())
}

fn sanitize_step_payloads(step: &mut Step, pin: Option<&Value>) -> Result<(), InternalError> {
    for (payload, schema_name) in
        [(&mut step.inputs, "inputs_schema"), (&mut step.outputs, "outputs_schema")]
    {
        if let Some(payload) = payload {
            if !payload.is_object() {
                return Err(InternalError::InvalidInput(
                    "dry payload must be an object".to_owned(),
                ));
            }
            sanitize(
                payload,
                pin.and_then(|pin| pin.get(schema_name)),
                pin.and_then(|pin| pin.get(schema_name)),
                0,
            );
        }
    }
    Ok(())
}

/// Classify only against frozen schemas. Unclassifiable properties are masked
/// rather than reclassified through a mutable catalog; arbitrary error text is
/// excluded by the metadata vocabulary above.
fn sanitize(value: &mut Value, schema: Option<&Value>, root: Option<&Value>, depth: usize) {
    let classified = schema.zip(root).is_some_and(|(schema, root)| {
        crate::graph::schema_secrecy(root, schema, 0) == Some(false)
            && crate::graph::schema_value_matches(root, schema, value)
    });
    if depth >= 32 || !classified {
        // Root reports remain objects so the authoritative masked result itself
        // can be retried through the same boundary. Nested secret values are
        // replaced entirely, not partially exposed through their container.
        mask_unclassified_value(value, depth);
        return;
    }
    let schema = schema
        .and_then(|schema| crate::graph::schema_for_value(root.unwrap_or(schema), schema, value));
    match value {
        Value::Object(fields) => {
            for (name, value) in fields {
                let property = schema
                    .zip(root)
                    .and_then(|(schema, root)| crate::graph::schema_property(root, schema, name));
                if crate::graph::secret_field_name(name) {
                    *value = Value::String("[redacted]".to_owned());
                } else {
                    sanitize(value, property, root, depth + 1);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                sanitize(item, schema.and_then(|schema| schema.get("items")), root, depth + 1);
            }
        }
        Value::String(text) if text.contains("secret://") => "[redacted]".clone_into(text),
        _ => {}
    }
}

fn mask_unclassified_value(value: &mut Value, depth: usize) {
    if depth == 0
        && let Value::Object(fields) = value
    {
        for child in fields.values_mut() {
            *child = Value::String("[redacted]".to_owned());
        }
    } else {
        *value = Value::String("[redacted]".to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nullable_closed_object_redacts_nested_values() {
        let schema = serde_json::json!({"type":"object","properties":{"destination":{"anyOf":[
        {"$ref":"#/$defs/Destination"},{"type":"null"}]}},"$defs":{"Destination":{
        "type":"object","additionalProperties":false,"properties":{
            "name":{"type":"string"},"credential":{"type":"string","writeOnly":true}
        }}}});
        let mut value =
            serde_json::json!({"destination":{"name":"visible","credential":"sensitive"}});
        sanitize(&mut value, Some(&schema), Some(&schema), 0);
        assert_eq!(
            value,
            serde_json::json!({"destination":{"name":"visible","credential":"[redacted]"}})
        );
        let mut null = serde_json::json!({"destination":null});
        sanitize(&mut null, Some(&schema), Some(&schema), 0);
        assert_eq!(null, serde_json::json!({"destination":null}));
        let mut malformed = serde_json::json!({"destination":"sensitive"});
        sanitize(&mut malformed, Some(&schema), Some(&schema), 0);
        assert_eq!(malformed["destination"], "[redacted]");
    }

    #[test]
    fn ref_pattern_intersection_masks_the_entire_unclassified_value() {
        let schema = serde_json::json!({"type":"object","properties":{"payload":{
            "$ref":"#/$defs/Public","patternProperties":{"^value$":{"type":"string","writeOnly":true}}
        }},"$defs":{"Public":{"type":"object","properties":{"value":{"type":"string"}}}}});
        let mut value = serde_json::json!({"payload":{"value":"sensitive"}});
        sanitize(&mut value, Some(&schema), Some(&schema), 0);
        assert_eq!(value["payload"], "[redacted]");
    }

    #[test]
    fn schema_redaction_matches_shared_contract() {
        let cases: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/schema_redaction.json"))
                .expect("shared redaction cases");
        for case in cases.as_array().expect("case list") {
            let mut value = case["input"].clone();
            sanitize(&mut value, Some(&case["schema"]), Some(&case["schema"]), 0);
            assert!(value == case["expected"], "redaction parity case: {}", case["name"]);
            let mut retry = value.clone();
            sanitize(&mut retry, Some(&case["schema"]), Some(&case["schema"]), 0);
            assert!(retry == value, "redaction must be idempotent: {}", case["name"]);
        }
    }
}

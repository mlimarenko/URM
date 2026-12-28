//! Current named graph definitions. Edits invalidate publication; accepted requests own snapshots.

use std::collections::{BTreeMap, BTreeSet};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Row as _;
use tracing::warn;
use utoipa::ToSchema;

use crate::{
    AppState, graph,
    rbac::{AnyOf, Guard, RunsStart, TemplatesPublish},
    secrets::insert_audit_event,
};

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/actions", get(list_actions))
        .route("/api/templates", get(list_templates).post(create_template))
        .route("/api/templates/graph/rename-node", post(rename_graph_node))
        .route(
            "/api/templates/{name}",
            get(get_template).put(update_template).delete(delete_template),
        )
        .route("/api/templates/{name}/publish", post(publish_template))
        .route("/api/templates/{name}/publish/preview", post(preview_publication))
}

/// The caller-owned draft body is never logged or persisted by this operation.
#[derive(Deserialize, ToSchema)]
pub(crate) struct RenameGraphNodeInput {
    body: Value,
    node_id: String,
    next_id: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct RenameGraphNodeOutput {
    body: Value,
}

#[utoipa::path(
    post, path = "/api/templates/graph/rename-node", tag = "templates",
    security(("session" = [])), request_body = RenameGraphNodeInput,
    responses((status = 200, body = RenameGraphNodeOutput),
        (status = 400, description = "Invalid rename operation (JSON) or malformed JSON extraction (text)", content((GraphViolations = "application/json"), (String = "text/plain; charset=utf-8"))),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 413, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 415, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 422, description = "Unsafe expression (JSON) or invalid request field extraction (text)", content((GraphViolations = "application/json"), (String = "text/plain; charset=utf-8"))))
)]
pub(crate) async fn rename_graph_node(
    _guard: Guard<TemplatesPublish>,
    Json(input): Json<RenameGraphNodeInput>,
) -> Result<Json<RenameGraphNodeOutput>, TemplatesError> {
    match graph::rename_node(&input.body, &input.node_id, &input.next_id) {
        Ok(body) => Ok(Json(RenameGraphNodeOutput { body })),
        Err(graph::RenameError::Input(message)) => Err(invalid_input(message)),
        Err(graph::RenameError::Expressions(violations)) => {
            Err(validation(&input.body, violations))
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct ActionSummary {
    name: String,
    description: Option<String>,
    package: String,
    content_digest: String,
    distribution_version: Option<String>,
    provider_kinds: Vec<String>,
    inputs_schema: Option<Value>,
    outputs_schema: Option<Value>,
    undo: Option<String>,
    form_check: bool,
}

/// The worker-owned manifest is the only catalogue for the graph palette.
#[utoipa::path(
    get, path = "/api/actions", tag = "templates", security(("session" = [])),
    responses((status = 200, body = [ActionSummary]),
              (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
              (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
              (status = 500, body = String, content_type = "text/plain; charset=utf-8"))
)]
pub(crate) async fn list_actions(
    State(state): State<AppState>,
    _guard: Guard<TemplatesPublish>,
) -> Result<Json<Vec<ActionSummary>>, TemplatesError> {
    let rows = sqlx::query(
        "select a.name, a.description, a.package, a.content_digest, a.distribution_version, \
                a.inputs_schema::text as inputs_schema, \
                 a.outputs_schema::text as outputs_schema, a.undo, a.form_check, \
                coalesce((select array_agg(p.name order by p.name) \
                          from plugin_manifest p where p.package = a.package and p.kind = 'provider'), \
                         array[]::text[]) as provider_kinds \
         from plugin_manifest a where a.kind = 'action' \
           and not exists (select 1 from plugin_manifest duplicate \
                           where duplicate.kind = 'action' and duplicate.name = a.name and duplicate.id <> a.id) \
         order by a.name, a.package"
    ).fetch_all(&state.pool).await.map_err(|error| TemplatesError::Database(error.to_string()))?;
    rows.into_iter()
        .filter(|row| {
            crate::execution_manifest::is_authorable_action(&row.get::<String, _>("name"))
        })
        .map(|row| {
            let decode = |field: &str| -> Result<Option<Value>, TemplatesError> {
                row.get::<Option<String>, _>(field)
                    .map(|text| {
                        serde_json::from_str(&text).map_err(|error| {
                            TemplatesError::Database(format!(
                                "stored action schema is invalid: {error}"
                            ))
                        })
                    })
                    .transpose()
            };
            Ok(ActionSummary {
                name: row.get("name"),
                description: row.get("description"),
                package: row.get("package"),
                content_digest: row.get("content_digest"),
                distribution_version: row.get("distribution_version"),
                provider_kinds: row.get("provider_kinds"),
                inputs_schema: decode("inputs_schema")?,
                outputs_schema: decode("outputs_schema")?,
                undo: row.get("undo"),
                form_check: row.get("form_check"),
            })
        })
        .collect::<Result<Vec<_>, TemplatesError>>()
        .map(Json)
}

/// Hard upper bound on `limit`, applied regardless of what the caller
/// requests — the enforcement side of "no full dumps into the SPA".
const MAX_PAGE_SIZE: i64 = 100;
const DEFAULT_PAGE_SIZE: i64 = 20;
/// Upper bound on `offset`, rejected with 400 rather than clamped — a caller
/// asking for a window past 10 000 rows has likely computed its page wrong,
/// and a 400 says so instead of quietly returning the tail of the list.
const MAX_OFFSET: i64 = 10_000;

const COUNT_QUERY: &str = "select count(*) from template where not $1 or published";
const LIST_QUERY: &str = "select name, updated_at, revision, published, body::text as body from template \
    where not $3 or published order by name limit $1 offset $2";
const GET_QUERY: &str = "select name, created_at, updated_at, revision, published, body::text as body, execution_manifest \
    from template where name = $1";

#[derive(Debug, Deserialize)]
pub(crate) struct ListTemplatesQuery {
    #[serde(default)]
    published_only: bool,
    #[serde(default)]
    resource_observation_id: Option<sqlx::types::Uuid>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    offset: Option<i64>,
}

/// Current definition metadata.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct TemplateSummary {
    name: String,
    /// Human-readable inline launch form title, or the template name.
    display_title: String,
    /// The shipped catalog owns this name, including adopted templates.
    is_system: bool,
    /// Process category: access, lifecycle, accounts, integrations, custom.
    category: String,
    revision: i64,
    published: bool,
    resource_context: Option<crate::resource_operations::launch_context::ResourceLaunchContract>,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: time::OffsetDateTime,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct TemplateList {
    items: Vec<TemplateSummary>,
    /// Counts every template, ignoring `limit`/`offset` — the pagination
    /// denominator the SPA renders.
    total: i64,
    limit: i64,
    offset: i64,
}

/// Current definition and nullable publication pins.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct TemplateDetail {
    name: String,
    category: String,
    revision: i64,
    published: bool,
    body: Value,
    execution_manifest: Option<Value>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: time::OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: time::OffsetDateTime,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateTemplateInput {
    name: String,
    body: Value,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateTemplateInput {
    body: Value,
    expected_revision: i64,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PublishTemplateInput {
    expected_revision: i64,
    #[serde(default)]
    refresh_pins: bool,
    expected_manifest_fingerprint: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreviewPublicationInput {
    expected_revision: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct PreviewPublicationOutput {
    revision: i64,
    changed: bool,
    candidate_fingerprint: String,
}

#[utoipa::path(put, path = "/api/templates/{name}", tag = "templates", security(("session" = [])),
    params(("name" = String, Path)), request_body = UpdateTemplateInput,
    responses((status = 200, body = TemplateDetail), (status = 409, body = String),
        (status = 422, body = GraphViolations)))]
pub(crate) async fn update_template(
    State(state): State<AppState>,
    guard: Guard<TemplatesPublish>,
    Path(name): Path<String>,
    Json(input): Json<UpdateTemplateInput>,
) -> Result<Json<TemplateDetail>, TemplatesError> {
    require_revision(input.expected_revision)?;
    let mut tx = state.pool.begin().await.map_err(|error| database(&error))?;
    crate::execution_manifest::lock_publication(&mut tx).await.map_err(freeze_error)?;
    let current = lock_template(&mut tx, &name).await?;
    check_revision(&current, input.expected_revision)?;
    if body_from_row(&current, "body")? == input.body {
        return row_to_detail(&current).map(Json);
    }
    validate_body(&mut tx, &input.body).await?;
    let row = sqlx::query(
        "update template set body=$2, revision=revision+1, published=false, \
        execution_manifest=null, updated_at=clock_timestamp() where name=$1 \
        returning name, revision, published, body::text as body, execution_manifest, created_at, updated_at",
    )
    .bind(&name)
    .bind(&input.body)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| database(&error))?;
    insert_audit_event(&mut tx, guard.principal_id, "template.update", &name)
        .await
        .map_err(|error| TemplatesError::Database(error.to_string()))?;
    tx.commit().await.map_err(|error| database(&error))?;
    row_to_detail(&row).map(Json)
}

fn database(error: &sqlx::Error) -> TemplatesError {
    TemplatesError::Database(error.to_string())
}

fn require_revision(revision: i64) -> Result<(), TemplatesError> {
    if revision > 0 { Ok(()) } else { Err(invalid_input("expected_revision must be positive")) }
}

fn check_revision(row: &sqlx::postgres::PgRow, expected: i64) -> Result<(), TemplatesError> {
    if row.get::<i64, _>("revision") == expected {
        Ok(())
    } else {
        Err(TemplatesError::RevisionConflict)
    }
}

async fn lock_template(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    name: &str,
) -> Result<sqlx::postgres::PgRow, TemplatesError> {
    sqlx::query(
        "select name, revision, published, body::text as body, execution_manifest, created_at, updated_at \
        from template where name=$1 for update",
    )
    .bind(name)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| database(&error))?
    .ok_or(TemplatesError::NotFound)
}

async fn validate_body(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    body: &Value,
) -> Result<(), TemplatesError> {
    let catalog = load_action_catalog(tx).await?;
    graph::validate_with_catalog(body, &catalog)
        .map_err(|violations| validation(body, violations))?;
    notification_source_gate(tx, body).await?;
    validate_late_forms(tx, body, &catalog).await
}

fn freeze_error(error: crate::execution_manifest::FreezeError) -> TemplatesError {
    match error {
        crate::execution_manifest::FreezeError::Database(message) => {
            TemplatesError::Database(message)
        }
        crate::execution_manifest::FreezeError::Rejected(message) => {
            TemplatesError::ManifestRejected(message)
        }
        crate::execution_manifest::FreezeError::Validation(violations) => {
            validation(&Value::Null, violations)
        }
    }
}

/// One graph validation violation as the save routes report it: the node the
/// finding is attached to (`null` for a graph-level one), the stable machine
/// code, the JSON-Pointer address and the human message.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct GraphViolation {
    node_id: Option<String>,
    code: String,
    message: String,
    path: String,
}

/// The `422` body of a rejected template body: every violation, plus the first
/// violation's message as the top-level `message` for callers that show one.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct GraphViolations {
    violations: Vec<GraphViolation>,
    message: String,
}

/// A `400` with no graph violations — the non-graph input failures (blank or
/// non-slug name, oversized offset) still travel as this shape so the route has
/// one `400` body.
fn invalid_input(message: impl Into<String>) -> TemplatesError {
    TemplatesError::InvalidInput(GraphViolations {
        violations: Vec::new(),
        message: message.into(),
    })
}

async fn validate_late_forms(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    body: &Value,
    catalog: &graph::ActionCatalog,
) -> Result<(), TemplatesError> {
    crate::execution_manifest::freeze_late_forms(tx, body, catalog).await.map(|_| ()).map_err(
        |error| match error {
            crate::execution_manifest::FreezeError::Database(message) => {
                TemplatesError::Database(message)
            }
            crate::execution_manifest::FreezeError::Validation(violations) => {
                validation(body, violations)
            }
            crate::execution_manifest::FreezeError::Rejected(message) => invalid_input(message),
        },
    )
}

/// The reason a template name is not a valid slug, or `None` when it is — the
/// shared [`crate::slug`] rule, since a template name is a URL path segment.
fn template_name_problem(name: &str) -> Option<String> {
    crate::slug::slug_problem(name)
}

/// Refuses a body whose `smtp` rules pin a source that is missing or not
/// `notify.smtp`. The pure graph validator owns shape and address syntax; this
/// owns the database fact at the save and publish gates, so a definition cannot be
/// written referencing a transport that does not exist.
pub(crate) async fn notification_source_gate(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    body: &Value,
) -> Result<(), TemplatesError> {
    crate::access::process::validate_policy(body).map_err(invalid_input)?;
    for node in body.get("nodes").and_then(Value::as_array).into_iter().flatten() {
        if !node
            .get("action")
            .and_then(Value::as_str)
            .is_some_and(crate::access::process::requires_notice_policy)
            || (node["action"] == "access.renew" && node["inputs"]["notice_policy"] == "retain")
        {
            continue;
        }
        let policy: crate::access::notices::GrantNoticePolicy = serde_json::from_value(
            node.get("inputs")
                .and_then(|inputs| inputs.get("notice_policy"))
                .cloned()
                .unwrap_or(Value::Null),
        )
        .map_err(|_| invalid_input("process access notice policy is not a complete literal"))?;
        policy.validate_sources(tx).await.map_err(|error| match error {
            crate::access::AccessError::Database(detail) => TemplatesError::Database(detail),
            _ => {
                invalid_input("process access notice policy references an unavailable SMTP source")
            }
        })?;
    }
    let violations = crate::notifications::smtp_source_violations(tx, body)
        .await
        .map_err(|error| TemplatesError::Database(error.to_string()))?;
    if violations.is_empty() { Ok(()) } else { Err(validation(body, violations)) }
}

/// The `422` for a rejected graph: every violation, each addressed to its node
/// when the JSON-Pointer names one, with the first message repeated at the top
/// level.
fn validation(body: &Value, violations: Vec<graph::Violation>) -> TemplatesError {
    let message = graph::violations_message(&violations);
    let violations = violations
        .into_iter()
        .map(|violation| {
            let node_id = graph::addressed_node_id(body, &violation.path).map(str::to_owned);
            GraphViolation {
                node_id,
                code: violation.code.to_owned(),
                message: violation.message,
                path: violation.path,
            }
        })
        .collect();
    TemplatesError::GraphRejected(GraphViolations { violations, message })
}

/// The queries the transaction-bound [`load_action_catalog`] runs.
/// Only unowned configuration credentials may be literal secret inputs.
const ACTIONS_QUERY: &str = "select name, inputs_schema::text as inputs_schema, outputs_schema::text as outputs_schema, form_check from plugin_manifest where kind = 'action'";

/// Loads the save-time catalog inside `tx` — the create/edit/publish
/// routes' own gate, which must see a secret or action manifest row the same
/// transaction is about to write alongside. A null `inputs_schema` is not a
/// checked-empty schema: a published run cannot classify its secret inputs.
pub(crate) async fn load_action_catalog(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<graph::ActionCatalog, TemplatesError> {
    let action_rows = sqlx::query(ACTIONS_QUERY)
        .fetch_all(&mut **tx)
        .await
        .map_err(|error| TemplatesError::Database(error.to_string()))?;
    let secret_rows: Vec<String> = sqlx::query_scalar(crate::secrets::CREDENTIAL_NAMES_QUERY)
        .fetch_all(&mut **tx)
        .await
        .map_err(|error| TemplatesError::Database(error.to_string()))?;
    catalog_from_rows(action_rows, secret_rows)
}

/// Parses the rows [`load_action_catalog`] fetches with the
/// shared queries above into an [`graph::ActionCatalog`] — the one place that
/// builds one from database rows, whichever executor fetched them.
fn catalog_from_rows(
    action_rows: Vec<sqlx::postgres::PgRow>,
    secret_rows: Vec<String>,
) -> Result<graph::ActionCatalog, TemplatesError> {
    let mut actions = BTreeMap::new();
    let mut form_checks = BTreeSet::new();
    for row in action_rows {
        let name: String = row.get("name");
        if !crate::execution_manifest::is_authorable_action(&name) {
            continue;
        }
        let schema: Option<String> = row.get("inputs_schema");
        let schema = match schema {
            Some(text) => serde_json::from_str(&text).map_err(|error| {
                TemplatesError::Database(format!("stored inputs_schema is not valid JSON: {error}"))
            })?,
            None => Value::Null,
        };
        let outputs: Option<String> = row.get("outputs_schema");
        let outputs = match outputs {
            Some(text) => serde_json::from_str(&text).map_err(|error| {
                TemplatesError::Database(format!(
                    "stored outputs_schema is not valid JSON: {error}"
                ))
            })?,
            None => Value::Null,
        };
        if row.get::<bool, _>("form_check") {
            form_checks.insert(name.clone());
        }
        actions.insert(name, graph::ActionSchemas { inputs: schema, outputs });
    }

    let secret_names: BTreeSet<String> = secret_rows.into_iter().collect();

    Ok(graph::ActionCatalog::new(actions, secret_names).with_form_checks(form_checks))
}

/// Reads the stored `body::text` column back as JSON. `sqlx`'s typed JSON
/// decoding is not enabled on this crate (`sources.rs` reads `config` the same
/// way), so the cast to text and the parse live here.
fn body_from_row(row: &sqlx::postgres::PgRow, name: &str) -> Result<Value, TemplatesError> {
    let body: String = row.get(name);
    serde_json::from_str(&body).map_err(|error| {
        TemplatesError::Database(format!("stored body is not valid JSON: {error}"))
    })
}

fn system_template_names(dir: &std::path::Path) -> Result<BTreeSet<String>, TemplatesError> {
    crate::catalog::catalog_paths(dir)
        .map(|paths| {
            // Sync rejects filenames without a UTF-8 stem; they cannot own a template name.
            paths.iter().filter_map(|path| path.file_stem()?.to_str().map(str::to_owned)).collect()
        })
        .map_err(|error| TemplatesError::Database(error.to_string()))
}

pub(crate) fn template_display_title(name: &str, body: &Value) -> String {
    let form = &body["launch_form"];
    if form["kind"] == "inline"
        && let Some(title) =
            form["schema"]["title"].as_str().map(str::trim).filter(|s| !s.is_empty())
    {
        return title.to_owned();
    }
    name.to_owned()
}

pub(crate) fn template_category(name: &str) -> &'static str {
    if name.starts_with("keycloak-")
        || name.starts_with("access-miro")
        || name.starts_with("access-github")
        || name.starts_with("access-google")
    {
        "integrations"
    } else if name.starts_with("access-") {
        "access"
    } else if name == "onboarding" || name == "offboarding" || name.contains("boarding") {
        "lifecycle"
    } else if name == "password-reset" || name.contains("password") || name.contains("account") {
        "accounts"
    } else {
        "custom"
    }
}

#[utoipa::path(
    get,
    path = "/api/templates",
    tag = "templates",
    security(("session" = [])),
    params(
        ("published_only" = Option<bool>, Query, description = "Lists only published definitions; mandatory for callers without templates.publish"),
        ("limit" = Option<i64>, Query, minimum = 1, maximum = 100, description = "Defaults to 20; the server clamps all values to 1..=100"),
        ("offset" = Option<i64>, Query, minimum = 0, maximum = 10000, description = "Defaults to 0; negative values become 0; values above 10000 are rejected with 400"),
    ),
    responses(
        (status = 200, body = TemplateList),
        (status = 400, body = GraphViolations, content_type = "application/json"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn list_templates(
    State(state): State<AppState>,
    guard: AnyOf<TemplatesPublish, RunsStart>,
    Query(query): Query<ListTemplatesQuery>,
) -> Result<Json<TemplateList>, TemplatesError> {
    let published_only = query.published_only || !guard.holds::<TemplatesPublish>();

    if let Some(observation_id) = query.resource_observation_id {
        let limit = query.limit.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE);
        let offset = query.offset.unwrap_or(0).max(0);
        if offset > MAX_OFFSET {
            return Err(invalid_input(format!("offset must be at most {MAX_OFFSET}")));
        }
        return list_resource_templates(&state, guard.principal_id, observation_id, limit, offset)
            .await;
    }

    templates_page(&state, published_only, query.limit, query.offset).await.map(Json)
}

/// The shared `GET /api/templates` read behind the session route and the MCP
/// surface: one clamp/validation and one REPEATABLE READ COUNT/LIST snapshot.
pub(crate) async fn templates_page(
    state: &AppState,
    published_only: bool,
    limit: Option<i64>,
    offset: Option<i64>,
) -> Result<TemplateList, TemplatesError> {
    let limit = limit.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE);
    let offset = offset.unwrap_or(0).max(0);
    if offset > MAX_OFFSET {
        return Err(invalid_input(format!("offset must be at most {MAX_OFFSET}")));
    }

    let mut tx =
        state.pool.begin().await.map_err(|error| TemplatesError::Database(error.to_string()))?;
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *tx)
        .await
        .map_err(|error| TemplatesError::Database(error.to_string()))?;

    let total: i64 = sqlx::query_scalar(COUNT_QUERY)
        .bind(published_only)
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| TemplatesError::Database(error.to_string()))?;

    let rows = sqlx::query(LIST_QUERY)
        .bind(limit)
        .bind(offset)
        .bind(published_only)
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| TemplatesError::Database(error.to_string()))?;

    tx.commit().await.map_err(|error| TemplatesError::Database(error.to_string()))?;

    let system_names = system_template_names(&crate::catalog_dir())?;
    let items = rows
        .iter()
        .map(|row| {
            let name: String = row.get("name");
            let body = body_from_row(row, "body")?;
            Ok(TemplateSummary {
                display_title: template_display_title(&name, &body),
                is_system: system_names.contains(&name),
                category: template_category(&name).to_owned(),
                name,
                revision: row.get("revision"),
                published: row.get("published"),
                resource_context: if row.get::<bool, _>("published") {
                    crate::resource_operations::launch_context::declaration(&body)
                        .map_err(invalid_input)?
                } else {
                    None
                },
                updated_at: row.get("updated_at"),
            })
        })
        .collect::<Result<Vec<_>, TemplatesError>>()?;

    Ok(TemplateList { items, total, limit, offset })
}

async fn list_resource_templates(
    state: &AppState,
    principal: sqlx::types::Uuid,
    observation_id: sqlx::types::Uuid,
    limit: i64,
    offset: i64,
) -> Result<Json<TemplateList>, TemplatesError> {
    use crate::resource_operations::launch_context;
    let mut tx = state.pool.begin().await.map_err(|error| database(&error))?;
    // The catalog and current observation pins share a stable snapshot. Row
    // locks in lookup require a writable transaction, but this path writes nothing.
    sqlx::query("set transaction isolation level repeatable read")
        .execute(&mut *tx)
        .await
        .map_err(|error| database(&error))?;
    let context = launch_context::lookup(&mut tx, &state.auth, principal, observation_id)
        .await
        .map_err(TemplatesError::ResourceContext)?;
    let systems = system_template_names(&crate::catalog_dir())?;
    let page_limit = usize::try_from(limit)
        .map_err(|_| invalid_input("template page size exceeds supported range"))?;
    let mut scanned = 0_i64;
    let mut total = 0_i64;
    let mut items = Vec::new();
    loop {
        // Filter before pagination and retain at most one bounded source page.
        let rows = sqlx::query("select name,updated_at,revision,published,body::text as body,execution_manifest from template where published and body ? 'resource_context' order by name limit $1 offset $2")
            .bind(MAX_PAGE_SIZE).bind(scanned).fetch_all(&mut *tx).await
            .map_err(|error| database(&error))?;
        let count = i64::try_from(rows.len())
            .map_err(|_| invalid_input("template page size exceeds supported range"))?;
        for row in &rows {
            let body = body_from_row(row, "body")?;
            let manifest: Option<Value> = row.get("execution_manifest");
            let Some(manifest) = manifest else { continue };
            let Ok(schema) = crate::execution_manifest::launch_form(&manifest) else { continue };
            if !crate::execution_manifest::is_pinned(&manifest)
                || !launch_context::compatible(&body, schema, &context)
            {
                continue;
            }
            if total >= offset && items.len() < page_limit {
                let name: String = row.get("name");
                items.push(TemplateSummary {
                    display_title: template_display_title(&name, &body),
                    is_system: systems.contains(&name),
                    category: template_category(&name).to_owned(),
                    name,
                    revision: row.get("revision"),
                    published: true,
                    resource_context: launch_context::declaration(&body).map_err(invalid_input)?,
                    updated_at: row.get("updated_at"),
                });
            }
            total += 1;
        }
        scanned += count;
        if count < MAX_PAGE_SIZE {
            break;
        }
    }
    tx.commit().await.map_err(|error| database(&error))?;
    Ok(Json(TemplateList { items, total, limit, offset }))
}

#[utoipa::path(
    post,
    path = "/api/templates",
    tag = "templates",
    security(("session" = [])),
    request_body = CreateTemplateInput,
    responses(
        (status = 201, body = TemplateSummary),
        (status = 400, body = GraphViolations, content_type = "application/json"),
        (status = 413, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 415, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 422, body = GraphViolations, content_type = "application/json"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 409, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn create_template(
    State(state): State<AppState>,
    guard: Guard<TemplatesPublish>,
    Json(input): Json<CreateTemplateInput>,
) -> Result<(StatusCode, Json<TemplateSummary>), TemplatesError> {
    if let Some(problem) = template_name_problem(&input.name) {
        return Err(invalid_input(problem));
    }
    let is_system = system_template_names(&crate::catalog_dir())?.contains(&input.name);

    let mut tx = state.pool.begin().await.map_err(|error| database(&error))?;
    crate::execution_manifest::lock_publication(&mut tx).await.map_err(freeze_error)?;
    validate_body(&mut tx, &input.body).await?;
    let row =
        sqlx::query("insert into template (name, body) values ($1, $2) returning name, updated_at")
            .bind(&input.name)
            .bind(&input.body)
            .fetch_one(&mut *tx)
            .await
            .map_err(|error| {
                if is_unique_violation(&error) {
                    TemplatesError::AlreadyExists
                } else {
                    database(&error)
                }
            })?;

    insert_audit_event(&mut tx, guard.principal_id, "template.create", &input.name)
        .await
        .map_err(|error| TemplatesError::Database(error.to_string()))?;
    tx.commit().await.map_err(|error| TemplatesError::Database(error.to_string()))?;

    Ok((
        StatusCode::CREATED,
        Json(TemplateSummary {
            display_title: template_display_title(&input.name, &input.body),
            is_system,
            category: template_category(&input.name).to_owned(),
            name: row.get("name"),
            revision: 1,
            published: false,
            resource_context: None,
            updated_at: row.get("updated_at"),
        }),
    ))
}

#[utoipa::path(
    get,
    path = "/api/templates/{name}",
    tag = "templates",
    security(("session" = [])),
    params(("name" = String, Path)),
    responses(
        (status = 200, body = TemplateDetail),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn get_template(
    State(state): State<AppState>,
    _guard: Guard<TemplatesPublish>,
    Path(name): Path<String>,
) -> Result<Json<TemplateDetail>, TemplatesError> {
    template_detail(&state.pool, &name).await.map(Json)
}

/// The shared single-template read: `GET /api/templates/{name}` and the MCP
/// surface answer from the same statement and the same 404.
pub(crate) async fn template_detail(
    pool: &sqlx::PgPool,
    name: &str,
) -> Result<TemplateDetail, TemplatesError> {
    let row = sqlx::query(GET_QUERY)
        .bind(name)
        .fetch_optional(pool)
        .await
        .map_err(|error| TemplatesError::Database(error.to_string()))?
        .ok_or(TemplatesError::NotFound)?;

    row_to_detail(&row)
}

async fn publication_candidate(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    current: &sqlx::postgres::PgRow,
) -> Result<(Value, String), TemplatesError> {
    let name: String = current.get("name");
    let body = body_from_row(current, "body")?;
    let manifest = crate::execution_manifest::freeze_for_publication(tx, &name, &body)
        .await
        .map_err(|error| match error {
            crate::execution_manifest::FreezeError::Validation(violations) => {
                validation(&body, violations)
            }
            other => freeze_error(other),
        })?;
    // PostgreSQL jsonb text provides one deterministic serialization of the full value.
    let fingerprint: String =
        sqlx::query_scalar("select encode(sha256(convert_to(($1::jsonb)::text, 'UTF8')), 'hex')")
            .bind(&manifest)
            .fetch_one(&mut **tx)
            .await
            .map_err(|error| database(&error))?;
    Ok((manifest, fingerprint))
}

#[utoipa::path(post, path = "/api/templates/{name}/publish/preview", tag = "templates",
    security(("session" = [])), params(("name" = String, Path)), request_body = PreviewPublicationInput,
    responses((status = 200, body = PreviewPublicationOutput), (status = 409, body = String),
        (status = 422, body = GraphViolations)))]
pub(crate) async fn preview_publication(
    State(state): State<AppState>,
    _guard: Guard<TemplatesPublish>,
    Path(name): Path<String>,
    Json(input): Json<PreviewPublicationInput>,
) -> Result<Json<PreviewPublicationOutput>, TemplatesError> {
    require_revision(input.expected_revision)?;
    let mut tx = state.pool.begin().await.map_err(|error| database(&error))?;
    crate::execution_manifest::lock_publication(&mut tx).await.map_err(freeze_error)?;
    let current = lock_template(&mut tx, &name).await?;
    check_revision(&current, input.expected_revision)?;
    let (candidate, candidate_fingerprint) = publication_candidate(&mut tx, &current).await?;
    let manifest: Option<Value> = current.get("execution_manifest");
    Ok(Json(PreviewPublicationOutput {
        revision: current.get("revision"),
        changed: manifest.as_ref() != Some(&candidate),
        candidate_fingerprint,
    }))
}

#[utoipa::path(post, path = "/api/templates/{name}/publish", tag = "templates",
    security(("session" = [])), params(("name" = String, Path)), request_body = PublishTemplateInput,
    responses((status = 200, body = TemplateDetail), (status = 409, body = String),
        (status = 422, body = GraphViolations)))]
pub(crate) async fn publish_template(
    State(state): State<AppState>,
    guard: Guard<TemplatesPublish>,
    Path(name): Path<String>,
    Json(input): Json<PublishTemplateInput>,
) -> Result<Json<TemplateDetail>, TemplatesError> {
    require_revision(input.expected_revision)?;
    if input.refresh_pins != input.expected_manifest_fingerprint.is_some() {
        return Err(invalid_input(
            "refresh_pins requires a preview fingerprint, and the fingerprint requires refresh_pins",
        ));
    }
    let mut tx = state.pool.begin().await.map_err(|error| database(&error))?;
    // Registry first, then resource: catalog sync and human publication cannot invert locks.
    crate::execution_manifest::lock_publication(&mut tx).await.map_err(freeze_error)?;
    let current = lock_template(&mut tx, &name).await?;
    check_revision(&current, input.expected_revision)?;
    if current.get::<bool, _>("published") && !input.refresh_pins {
        return row_to_detail(&current).map(Json);
    }
    let (manifest, fingerprint) = publication_candidate(&mut tx, &current).await?;
    if input.refresh_pins {
        if input.expected_manifest_fingerprint.as_deref() != Some(fingerprint.as_str()) {
            return Err(TemplatesError::ManifestRejected(
                "publication candidate changed; repeat preview".to_owned(),
            ));
        }
        let existing: Option<Value> = current.get("execution_manifest");
        if current.get::<bool, _>("published") && existing.as_ref() == Some(&manifest) {
            return row_to_detail(&current).map(Json);
        }
    }
    let row = sqlx::query(
        "update template set published=true, execution_manifest=$2, revision=revision+1, \
        updated_at=clock_timestamp() where name=$1 \
        returning name, revision, published, body::text as body, execution_manifest, created_at, updated_at",
    )
    .bind(&name)
    .bind(&manifest)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| database(&error))?;
    insert_audit_event(&mut tx, guard.principal_id, "template.publish", &name)
        .await
        .map_err(|error| TemplatesError::Database(error.to_string()))?;
    tx.commit().await.map_err(|error| database(&error))?;
    row_to_detail(&row).map(Json)
}

#[utoipa::path(delete, path = "/api/templates/{name}", tag = "templates", security(("session" = [])),
    params(("name" = String, Path)), responses((status = 204), (status = 404, body = String), (status = 409, body = String)))]
pub(crate) async fn delete_template(
    State(state): State<AppState>,
    guard: Guard<TemplatesPublish>,
    Path(name): Path<String>,
) -> Result<StatusCode, TemplatesError> {
    let mut tx = state.pool.begin().await.map_err(|error| database(&error))?;
    crate::execution_manifest::lock_publication(&mut tx).await.map_err(freeze_error)?;
    let id: sqlx::types::Uuid =
        sqlx::query_scalar("select id from template where name=$1 for update")
            .bind(&name)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| database(&error))?
            .ok_or(TemplatesError::NotFound)?;
    // The publication lock serializes this scan with publish and draft edits.
    // Acceptance holds its published parent FOR SHARE until its request is
    // committed, so an edit cannot remove the last visible pin between them.
    let referenced: bool = sqlx::query_scalar(
        "with recursive frozen(manifest) as ( \
           select manifest from ( \
             select execution_manifest as manifest from template where published \
             union all select execution_manifest from template_run_request \
           ) roots \
           union all \
           select pin.value->'execution_manifest' from frozen \
             cross join lateral jsonb_each(frozen.manifest->'subflows') pin \
         ) \
         select exists (select 1 from frozen \
           cross join lateral jsonb_each(frozen.manifest->'subflows') pin \
           where pin.value->>'template_id' = $1)",
    )
    .bind(id.to_string())
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| database(&error))?;
    if referenced {
        return Err(TemplatesError::ManifestRejected(
            "template is referenced by frozen subflows".to_owned(),
        ));
    }
    let result = sqlx::query("delete from template where name=$1")
        .bind(&name)
        .execute(&mut *tx)
        .await
        .map_err(|error| {
            if crate::is_reference_violation(&error) {
                TemplatesError::ManifestRejected(
                    "template is referenced by accepted requests".to_owned(),
                )
            } else {
                database(&error)
            }
        })?;
    if result.rows_affected() == 0 {
        return Err(TemplatesError::NotFound);
    }
    insert_audit_event(&mut tx, guard.principal_id, "template.delete", &name)
        .await
        .map_err(|error| TemplatesError::Database(error.to_string()))?;
    tx.commit().await.map_err(|error| database(&error))?;
    Ok(StatusCode::NO_CONTENT)
}

fn row_to_detail(row: &sqlx::postgres::PgRow) -> Result<TemplateDetail, TemplatesError> {
    let name: String = row.get("name");
    Ok(TemplateDetail {
        category: template_category(&name).to_owned(),
        name,
        revision: row.get("revision"),
        published: row.get("published"),
        body: body_from_row(row, "body")?,
        execution_manifest: row.get("execution_manifest"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    })
}

fn is_unique_violation(error: &sqlx::Error) -> bool {
    error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref() == Some("23505")
}

#[derive(Debug)]
pub(crate) enum TemplatesError {
    ResourceContext(StatusCode),
    InvalidInput(GraphViolations),
    GraphRejected(GraphViolations),
    AlreadyExists,
    NotFound,
    RevisionConflict,
    /// A publication that cannot be pinned: a requested action, its schema or
    /// its original undo binding is absent from the registry snapshot.
    ManifestRejected(String),
    Database(String),
}

impl IntoResponse for TemplatesError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = match self {
            Self::ResourceContext(status) => {
                (status, "resource context is unavailable or changed".to_owned())
            }
            // A rejected body is a JSON document, not a one-line string: the
            // caller needs every violation and the node each one points at.
            Self::GraphRejected(body) => {
                return (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response();
            }
            Self::InvalidInput(body) => {
                return (StatusCode::BAD_REQUEST, Json(body)).into_response();
            }
            Self::AlreadyExists => {
                (StatusCode::CONFLICT, "a template with this name already exists".to_owned())
            }
            Self::NotFound => (StatusCode::NOT_FOUND, "no template with this name".to_owned()),
            Self::RevisionConflict => {
                (StatusCode::CONFLICT, "the template changed since it was read".to_owned())
            }
            Self::ManifestRejected(detail) => (StatusCode::CONFLICT, detail),
            Self::Database(detail) => {
                warn!(%detail, "templates database operation failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_owned())
            }
        };
        (status, message).into_response()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use time::macros::datetime;

    use super::{
        TemplateDetail, TemplateSummary, system_template_names, template_category,
        template_display_title,
    };

    #[test]
    fn template_category_groups_processes_semantically() {
        assert_eq!(template_category("access-grant"), "access");
        assert_eq!(template_category("access-revoke"), "access");
        assert_eq!(template_category("onboarding"), "lifecycle");
        assert_eq!(template_category("offboarding"), "lifecycle");
        assert_eq!(template_category("password-reset"), "accounts");
        assert_eq!(template_category("access-github"), "integrations");
        assert_eq!(template_category("access-miro"), "integrations");
        assert_eq!(template_category("keycloak-password-reset"), "integrations");
        assert_eq!(template_category("keycloak-user-update"), "integrations");
        assert_eq!(template_category("custom-workflow"), "custom");
    }

    #[test]
    fn catalog_ownership_comes_from_filenames_not_body_or_name_patterns() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("organization-flow.json"), "{}").unwrap();
        std::fs::write(dir.path().join("not-a-template.txt"), "{}").unwrap();
        let names = system_template_names(dir.path()).unwrap();
        assert!(names.contains("organization-flow"));
        assert!(!names.contains("onboarding"));
        assert!(!names.contains("not-a-template"));
        assert!(system_template_names(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn display_title_uses_only_a_nonempty_inline_title() {
        assert_eq!(
            template_display_title(
                "my-flow",
                &json!({"launch_form":{"kind":"inline","schema":{"title":"  Human title  "}}})
            ),
            "Human title"
        );
        for body in [
            json!({}),
            json!({"launch_form":{"kind":"inline","schema":{"title":"  "}}}),
            json!({"launch_form":{"kind":"reference","schema":{"title":"Not inline"}}}),
        ] {
            assert_eq!(template_display_title("my-flow", &body), "my-flow");
        }
    }

    #[test]
    fn summary_timestamp_serializes_as_rfc_3339() {
        let summary = TemplateSummary {
            name: "onboarding".to_owned(),
            display_title: "Onboarding".to_owned(),
            is_system: true,
            category: "lifecycle".to_owned(),
            revision: 1,
            published: false,
            resource_context: None,
            updated_at: datetime!(2026-01-01 12:30:00 UTC),
        };

        let value = serde_json::to_value(&summary).expect("TemplateSummary serializes");

        assert_eq!(value["updated_at"], "2026-01-01T12:30:00Z");
        assert_eq!(value["revision"], 1);
        assert_eq!(value["published"], false);
        assert_eq!(value["category"], "lifecycle");
    }

    #[test]
    fn detail_body_is_the_stored_json_verbatim() {
        let detail = TemplateDetail {
            name: "onboarding".to_owned(),
            category: "lifecycle".to_owned(),
            revision: 2,
            published: true,
            body: json!({ "steps": ["create", "notify"], "note": null }),
            execution_manifest: None,
            created_at: datetime!(2026-02-03 04:05:06 UTC),
            updated_at: datetime!(2026-02-03 04:05:06 UTC),
        };

        let value = serde_json::to_value(&detail).expect("TemplateDetail serializes");

        assert_eq!(
            value["body"],
            json!({ "steps": ["create", "notify"], "note": null }),
            "body must pass through unchanged: {value}"
        );
        assert_eq!(value["updated_at"], "2026-02-03T04:05:06Z");
        assert_eq!(value["category"], "lifecycle");
    }
}

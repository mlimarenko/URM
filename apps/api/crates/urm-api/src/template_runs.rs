//! Published process launch boundaries. Manual run, dry run and schedule
//! creation share `prepare_run`: validate typed values against the frozen
//! `execution_manifest.launch_form`, then replace schema-declared secrets
//! with API-minted references before persistence or Temporal enqueue.
//! The same planner freezes the nonsecret install configuration
//! (`settings::install_vars`) into the request snapshot, so a worker executes
//! the accepted values instead of reading live settings (URM-236).
//! Schedule firing uses the same planner with the stored-reference policy.
//! An accepted request owns an immutable execution snapshot. Current authoring
//! changes invalidate new launches, never already accepted requests.
//! The API never executes provider actions; the existing worker runtime owns
//! real execution and dry-run traces.
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::post,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::Row as _;
use tracing::warn;
use utoipa::ToSchema;
use uuid::Uuid;

use std::fmt;

use crate::{
    AppState, crypto, execution_manifest, form_schema, graph,
    rbac::{AnyOf, Guard, RunsStart, SchedulesManage},
    runs::RunDetail,
    secrets, settings, telemetry,
    templates::TemplatesError,
};

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/templates/{name}/run", post(run_template))
        .route("/api/templates/{name}/preflight", post(preflight_template))
        .route("/api/templates/{name}/dry-run", post(dry_run_template))
        .route("/api/templates/{name}/run-form", axum::routing::get(get_run_form))
}

/// The workflow type every template run is reported under, matching the
/// worker's `TEMPLATE_RUN_WORKFLOW` constant (`docs/en/workflows.md`).
pub(crate) const WORKFLOW_TYPE: &str = "urm.run-template";

fn default_variables() -> Value {
    Value::Object(Map::new())
}

/// `POST /api/templates/{name}/run` and `POST /api/templates/{name}/dry-run`
/// request body. `variables` is optional and defaults to `{}`.
#[derive(Debug, Deserialize, ToSchema)]
pub(crate) struct TemplateRunInput {
    #[serde(default = "default_variables")]
    #[schema(schema_with = form_schema::form_values_schema)]
    variables: Value,
    /// Form-consuming clients send the revision returned by run-form. A stale
    /// form must never launch a newer graph, even if its schema is unchanged.
    expected_revision: i64,
    #[serde(default)]
    resource_context: Option<crate::resource_operations::launch_context::ResourceLaunchInput>,
}

/// `POST /api/runs` request body: the template name and the run variables.
/// `variables` is optional and defaults to `{}`.
#[derive(Debug, Deserialize, ToSchema)]
pub(crate) struct StartRunInput {
    template: String,
    #[serde(default = "default_variables")]
    #[schema(schema_with = form_schema::form_values_schema)]
    variables: Value,
    expected_revision: i64,
    #[serde(default)]
    resource_context: Option<crate::resource_operations::launch_context::ResourceLaunchInput>,
}

/// Public, value-free metadata of the current published template's run form.
/// The schema is the publication-time snapshot, never inferred from the graph.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct RunForm {
    state: &'static str,
    revision: i64,
    schema: Value,
    resource_context: Option<crate::resource_operations::launch_context::ResourceLaunchContract>,
}

pub(crate) enum RunFormError {
    Unavailable,
    Run(TemplateRunsError),
}

impl IntoResponse for RunFormError {
    fn into_response(self) -> axum::response::Response {
        match self {
            Self::Unavailable => {
                (StatusCode::CONFLICT, "run form metadata is unavailable").into_response()
            }
            Self::Run(error) => error.into_response(),
        }
    }
}

#[utoipa::path(
    get,
    path = "/api/templates/{name}/run-form",
    tag = "templates",
    security(("session" = [])),
    params(("name" = String, Path)),
    responses(
        (status = 200, body = RunForm),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 409, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn get_run_form(
    State(state): State<AppState>,
    _guard: AnyOf<RunsStart, SchedulesManage>,
    Path(name): Path<String>,
) -> Result<Json<RunForm>, RunFormError> {
    let mut tx = state
        .pool
        .begin()
        .await
        .map_err(|error| RunFormError::Run(TemplateRunsError::Database(error.to_string())))?;
    let (_, revision, body, manifest) =
        published_template(&mut tx, &name, None).await.map_err(RunFormError::Run)?;
    if !execution_manifest::is_pinned(&manifest) {
        return Err(RunFormError::Unavailable);
    }
    graph::validate(&body).map_err(|violations| {
        RunFormError::Run(TemplateRunsError::InvalidInput(graph::violations_message(&violations)))
    })?;
    let catalog = execution_manifest::catalog_for_manifest(&state.pool, &manifest)
        .await
        .map_err(|error| RunFormError::Run(TemplateRunsError::Database(error)))?;
    let missing = graph::missing_actions(&body, &catalog);
    if !missing.is_empty() {
        // A missing schema may mark an arbitrary input secret; returning an
        // empty or partially plain form would silently expose that input.
        return Err(RunFormError::Unavailable);
    }
    let schema =
        execution_manifest::launch_form(&manifest).map_err(|_| RunFormError::Unavailable)?;
    graph::validate_launch_form_flows(&body, schema, &catalog)
        .map_err(|_| RunFormError::Unavailable)?;
    crate::resource_operations::launch_context::validate(&body, schema)
        .map_err(|_| RunFormError::Unavailable)?;
    let resource_context = crate::resource_operations::launch_context::declaration(&body)
        .map_err(|_| RunFormError::Unavailable)?;
    tx.commit()
        .await
        .map_err(|error| RunFormError::Run(TemplateRunsError::Database(error.to_string())))?;
    Ok(Json(RunForm { state: "ready", revision, schema: schema.clone(), resource_context }))
}

/// A queued (or dry-run audit) request to run a template — the `202` response
/// of `POST /api/templates/{name}/run` and `POST /api/runs`. `id` names the
/// `template_run_request` row, not the `run` row: the run id exists only after
/// the worker reports the execution.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct TemplateRunRequest {
    id: String,
    template_name: String,
    template_revision: i64,
    dry_run: bool,
    status: String,
    /// The frozen manifest copied into the request — the pins the worker will
    /// execute, never a freshly computed set.
    execution_manifest: Value,
    #[serde(with = "time::serde::rfc3339")]
    created_at: time::OffsetDateTime,
}

/// A published template revision validated as a graph — the one planning
/// result [`run_template`], [`start_run`], [`dry_run_template`] and the
/// schedule routes share. `variables` is the caller's own map, required by
/// the frozen form to be typed scalars or string lists, with defaults applied:
/// [`prepare_run`] itself never substitutes a secret reference.
/// [`reference_secret_variables`] is the separate call every acceptance
/// boundary that must substitute (manual run start, dry run, schedule
/// creation) makes on this map before persisting or enqueuing it; a schedule
/// fire (`internal.rs`) enqueues it unchanged, since its stored variables are
/// already references (URM-103 — see the module doc for why).
pub(crate) struct PreparedRun {
    pub(crate) template_id: sqlx::types::Uuid,
    pub(crate) revision: i64,
    pub(crate) body: Value,
    pub(crate) variables: Map<String, Value>,
    /// The published revision's frozen execution manifest, copied verbatim into
    /// the request. Never recomputed from the live registry.
    pub(crate) manifest: Value,
    /// The nonsecret install configuration frozen for this request: the stored
    /// values resolved against the stored schema at planning time. Copied
    /// verbatim into the request so a later settings change never reaches an
    /// accepted run; `{}` is the empty configuration every old request carries.
    pub(crate) install_vars: Map<String, Value>,
    pub(crate) resource_context:
        Option<crate::resource_operations::launch_context::AcceptedResourceContext>,
}

#[utoipa::path(
    post,
    path = "/api/templates/{name}/run",
    tag = "templates",
    security(("session" = [])),
    params(("name" = String, Path)),
    request_body = TemplateRunInput,
    responses(
        (status = 202, body = TemplateRunRequest),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 409, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 413, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 415, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 422, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn run_template(
    State(state): State<AppState>,
    guard: Guard<RunsStart>,
    Path(name): Path<String>,
    Json(input): Json<TemplateRunInput>,
) -> Result<(StatusCode, Json<TemplateRunRequest>), TemplateRunsError> {
    start_prepared_run(
        &state,
        guard.authorization(),
        &name,
        &input.variables,
        input.expected_revision,
        input.resource_context.as_ref(),
    )
    .await
}

/// `POST /api/runs` — the same start as `POST /api/templates/{name}/run`, with
/// the template name in the body. The route exists so a caller that already has
/// a template name does not build a path; the `202` body and every failure are
/// identical.
#[utoipa::path(
    post,
    path = "/api/runs",
    tag = "runs",
    security(("session" = [])),
    request_body = StartRunInput,
    responses(
        (status = 202, body = TemplateRunRequest),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 409, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 413, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 415, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 422, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn start_run(
    State(state): State<AppState>,
    guard: Guard<RunsStart>,
    Json(input): Json<StartRunInput>,
) -> Result<(StatusCode, Json<TemplateRunRequest>), TemplateRunsError> {
    start_prepared_run(
        &state,
        guard.authorization(),
        &input.template,
        &input.variables,
        input.expected_revision,
        input.resource_context.as_ref(),
    )
    .await
}

/// Plans and enqueues one real run of `name` — the shared body of both start
/// routes. Substitutes secret-feeding variables through
/// [`reference_secret_variables`] before enqueuing: a
/// manual run start is one of the three acceptance boundaries that must never
/// let a caller-supplied `secret://…` value or a plaintext secret reach
/// `template_run_request.variables` (URM-103). The REST start routes and the
/// MCP surface share this acceptance sequence, so a manual and an MCP start
/// cannot diverge.
pub(crate) async fn start_prepared_run(
    state: &AppState,
    actor: &crate::auth::principal::PrincipalAuthorization,
    name: &str,
    variables: &Value,
    expected_revision: i64,
    resource_context: Option<&crate::resource_operations::launch_context::ResourceLaunchInput>,
) -> Result<(StatusCode, Json<TemplateRunRequest>), TemplateRunsError> {
    let principal_id = actor.principal_id;
    let request_id = Uuid::new_v4();
    let mut tx =
        state.pool.begin().await.map_err(|error| TemplateRunsError::Database(error.to_string()))?;
    let mut actor = crate::auth::principal::resolve_execution_authorization(
        &mut *tx,
        state.auth.authorization_context(),
        principal_id,
        &actor.execution_authority,
    )
    .await
    .map_err(|error| TemplateRunsError::Database(error.to_string()))?
    .ok_or(TemplateRunsError::Forbidden)?;
    if let crate::auth::principal::ExecutionAuthority::ApiToken { permission_ceiling, .. } =
        &mut actor.execution_authority
    {
        permission_ceiling.clone_from(&actor.permissions);
    }
    let prepared = prepare_context_run(
        state,
        &mut tx,
        &actor,
        TemplateSelection { name, id: None, expected_revision },
        variables,
        resource_context,
    )
    .await?;
    if !crate::access::process::actor_can_start_pinned_tree(
        &actor,
        &prepared.body,
        &prepared.manifest,
    ) {
        return Err(TemplateRunsError::Forbidden);
    }
    crate::access::process::require_process_authority(
        &mut tx,
        state.auth.authorization_context(),
        principal_id,
        &prepared.body,
    )
    .await
    .map_err(TemplateRunsError::from_access_authority)?;
    let variables = reference_secret_variables(
        &state.pool,
        &mut tx,
        &state.keyring,
        RunIdentity { body: &prepared.body, manifest: &prepared.manifest },
        prepared.variables,
        Some(request_id),
    )
    .await?;
    let enqueued = enqueue_run(
        &mut tx,
        request_id,
        EnqueueRun {
            template_id: prepared.template_id,
            template_name: name,
            template_revision: prepared.revision,
            body: &prepared.body,
            variables: &variables,
            manifest: &prepared.manifest,
            install_vars: &prepared.install_vars,
            requested_by_principal_id: principal_id,
            authority: &actor.execution_authority,
            schedule_id: None,
            fire_key: None,
        },
    )
    .await?;
    if let Some(context) = &prepared.resource_context {
        crate::resource_operations::launch_context::persist(&mut tx, request_id, context)
            .await
            .map_err(TemplateRunsError::ResourceContext)?;
    }
    tx.commit().await.map_err(|error| TemplateRunsError::Database(error.to_string()))?;
    state.wakeups.publish_dispatch(crate::wakeups::TOPIC_TEMPLATE_RUNS);

    Ok((
        StatusCode::ACCEPTED,
        Json(TemplateRunRequest {
            id: enqueued.id.to_string(),
            template_name: enqueued.template_name,
            template_revision: enqueued.template_revision,
            dry_run: false,
            status: enqueued.status,
            execution_manifest: prepared.manifest,
            created_at: enqueued.created_at,
        }),
    ))
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct PreflightIssue {
    field: String,
    code: String,
    message: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct PreflightResult {
    valid: bool,
    issues: Vec<PreflightIssue>,
}

/// `POST /api/templates/{name}/preflight` — check declared launch fields
/// against the URM registry before a run exists. The checks are deliberately a
/// closed registry vocabulary (`account_login`, `account_mail`), not arbitrary
/// plugin calls: the API never talks to a directory or mailbox, and the worker
/// keeps its existing late-form plugin checks.
#[utoipa::path(
    post,
    path = "/api/templates/{name}/preflight",
    tag = "templates",
    security(("session" = [])),
    params(("name" = String, Path)),
    request_body = TemplateRunInput,
    responses(
        (status = 200, body = PreflightResult),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn preflight_template(
    State(state): State<AppState>,
    guard: Guard<RunsStart>,
    Path(name): Path<String>,
    Json(input): Json<TemplateRunInput>,
) -> Result<Json<PreflightResult>, TemplateRunsError> {
    let mut tx =
        state.pool.begin().await.map_err(|error| TemplateRunsError::Database(error.to_string()))?;
    let prepared = match prepare_context_run(
        &state,
        &mut tx,
        guard.authorization(),
        TemplateSelection { name: &name, id: None, expected_revision: input.expected_revision },
        &input.variables,
        input.resource_context.as_ref(),
    )
    .await
    {
        Ok(prepared) => prepared,
        Err(TemplateRunsError::ManagedGroupUnavailable { field, detail }) => {
            return Ok(Json(PreflightResult {
                valid: false,
                issues: vec![PreflightIssue {
                    field,
                    code: "managed_group_unavailable".to_owned(),
                    message: detail,
                }],
            }));
        }
        Err(error) => return Err(error),
    };
    let checks = prepared.body.get("launch_checks").and_then(Value::as_array);
    let mut issues = Vec::new();
    for check in checks.into_iter().flatten() {
        let Some(field) = check.get("field").and_then(Value::as_str) else { continue };
        let Some(kind) = check.get("kind").and_then(Value::as_str) else { continue };
        let Some(value) = prepared.variables.get(field).and_then(Value::as_str).map(str::trim)
        else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        let taken = match kind {
            "account_login" => sqlx::query_scalar(
                "select exists(select 1 from account where absent_since is null \
                 and lower(attributes->>'login') = lower($1))",
            )
            .bind(value)
            .fetch_one(&mut *tx)
            .await
            .map_err(|error| TemplateRunsError::Database(error.to_string()))?,
            "account_mail" => sqlx::query_scalar(
                "select exists(\
                    select 1 from account where absent_since is null and lower(attributes->>'mail') = lower($1) \
                    union all \
                    select 1 from mailbox where absent_since is null and lower(address) = lower($1)\
                 )",
            )
            .bind(value)
            .fetch_one(&mut *tx)
            .await
            .map_err(|error| TemplateRunsError::Database(error.to_string()))?,
            _ => continue,
        };
        if taken {
            issues.push(PreflightIssue {
                field: field.to_owned(),
                code: kind.to_owned(),
                message: match kind {
                    "account_login" => "login is already taken",
                    _ => "mail address is already taken",
                }
                .to_owned(),
            });
        }
    }
    tx.commit().await.map_err(|error| TemplateRunsError::Database(error.to_string()))?;
    Ok(Json(PreflightResult { valid: issues.is_empty(), issues }))
}

#[utoipa::path(
    post,
    path = "/api/templates/{name}/dry-run",
    tag = "templates",
    security(("session" = [])),
    params(("name" = String, Path)),
    request_body = TemplateRunInput,
    responses(
        (status = 202, body = RunDetail),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 409, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 413, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 415, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 422, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn dry_run_template(
    State(state): State<AppState>,
    guard: Guard<RunsStart>,
    Path(name): Path<String>,
    Json(input): Json<TemplateRunInput>,
) -> Result<(StatusCode, Json<RunDetail>), TemplateRunsError> {
    let request_id = Uuid::new_v4();
    let mut tx =
        state.pool.begin().await.map_err(|error| TemplateRunsError::Database(error.to_string()))?;
    let prepared = prepare_context_run(
        &state,
        &mut tx,
        guard.authorization(),
        TemplateSelection { name: &name, id: None, expected_revision: input.expected_revision },
        &input.variables,
        input.resource_context.as_ref(),
    )
    .await?;
    let variables = reference_secret_variables(
        &state.pool,
        &mut tx,
        &state.keyring,
        RunIdentity { body: &prepared.body, manifest: &prepared.manifest },
        prepared.variables,
        Some(request_id),
    )
    .await?;

    let body_text = to_json_text(&prepared.body)?;
    let variables_text = to_json_text(&Value::Object(variables))?;
    let manifest_text = to_json_text(&prepared.manifest)?;
    let install_vars_text = to_json_text(&Value::Object(prepared.install_vars.clone()))?;

    // The API owns the concrete dry-run identity. Create the request first so
    // provenance is present from the run's first insert, never patched later.
    let temporal_run_id = sqlx::types::Uuid::new_v4().to_string();
    let traceparent = telemetry::current_traceparent();
    let request_id: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into template_run_request \
          (template_name, template_revision, dry_run, requested_by_principal_id, body, variables, \
           status, temporal_run_id, template_id, execution_manifest, install_vars, id, traceparent) \
            values ($1, $2, true, $3, $4::jsonb, $5::jsonb, 'pending', null, $6, $7::jsonb, $8::jsonb, $9, $10) returning id",
    )
    .bind(&name)
    .bind(prepared.revision)
    .bind(guard.principal_id)
    .bind(&body_text)
    .bind(&variables_text)
    .bind(prepared.template_id)
    .bind(&manifest_text)
    .bind(&install_vars_text)
    .bind(request_id)
    .bind(traceparent.as_deref())
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| TemplateRunsError::Database(error.to_string()))?;
    if let Some(context) = &prepared.resource_context {
        crate::resource_operations::launch_context::persist(&mut tx, request_id, context)
            .await
            .map_err(TemplateRunsError::ResourceContext)?;
    }
    sqlx::query("update template_run_request set temporal_run_id=$2 where id=$1")
        .bind(request_id)
        .bind(&temporal_run_id)
        .execute(&mut *tx)
        .await
        .map_err(|error| TemplateRunsError::Database(error.to_string()))?;
    let run_id: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into run \
         (temporal_workflow_id, temporal_run_id, workflow_type, status, started_at, \
          is_dry_run, template_name, template_revision, template_run_request_id) \
         values ($1,$2,$3,'running',now(),true,$4,$5,$6) returning id",
    )
    .bind(format!("dry-run/{temporal_run_id}"))
    .bind(&temporal_run_id)
    .bind(WORKFLOW_TYPE)
    .bind(&name)
    .bind(prepared.revision)
    .bind(request_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| TemplateRunsError::Database(error.to_string()))?;

    crate::wakeups::notify_dispatch(&mut tx, crate::wakeups::TOPIC_TEMPLATE_RUNS)
        .await
        .map_err(|error| TemplateRunsError::Database(error.to_string()))?;
    tx.commit().await.map_err(|error| TemplateRunsError::Database(error.to_string()))?;
    state.wakeups.publish_dispatch(crate::wakeups::TOPIC_TEMPLATE_RUNS);

    crate::runs::run_detail_by_id(&state.pool, run_id)
        .await
        .map(|detail| (StatusCode::ACCEPTED, Json(detail)))
        .map_err(TemplateRunsError::from)
}

/// Loads the current published template `name`, requires the run variables to
/// satisfy the frozen form, validates the body structurally, and refuses a body
/// whose secret classification `graph::secret_form_variables` cannot decide
/// (URM-128). It never substitutes a secret reference itself:
/// [`reference_secret_variables`] is the separate call an acceptance boundary
/// makes on the returned [`PreparedRun::variables`], and it is also where an
/// action the catalog no longer carries fails the start closed (URM-103)
/// instead of letting the classifier silently skip a secret-marked input on it.
///
/// # Errors
///
/// Returns [`TemplateRunsError::NotFound`], [`TemplateRunsError::NotPublished`],
/// [`TemplateRunsError::InvalidInput`] or [`TemplateRunsError::Database`].
pub(crate) async fn prepare_run(
    pool: &sqlx::PgPool,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    authority: RunAuthority<'_>,
    selection: TemplateSelection<'_>,
    variables: &Value,
) -> Result<PreparedRun, TemplateRunsError> {
    prepare_run_with_policy(
        pool,
        tx,
        authority,
        selection,
        RunInput { variables, policy: form_schema::InputPolicy::Public },
        None,
    )
    .await
}

/// Stored schedule variables must be references exactly where the frozen form
/// declares secrets; this is not a public-input validation bypass.
pub(crate) async fn prepare_stored_run(
    pool: &sqlx::PgPool,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    authority: RunAuthority<'_>,
    selection: TemplateSelection<'_>,
    variables: &Value,
) -> Result<PreparedRun, TemplateRunsError> {
    prepare_run_with_policy(
        pool,
        tx,
        authority,
        selection,
        RunInput { variables, policy: form_schema::InputPolicy::Stored },
        None,
    )
    .await
}

/// Resolve source IDs against the current registry and enforce any kind filter.
async fn validate_source_bindings(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    schema: &Value,
    variables: &Map<String, Value>,
) -> Result<(), TemplateRunsError> {
    for (field, expected) in form_schema::source_kind_constraints(schema) {
        let Some(value) = variables.get(&field) else { continue };
        let id = value
            .as_str()
            .and_then(|value| sqlx::types::Uuid::parse_str(value).ok())
            .ok_or_else(|| {
                TemplateRunsError::InvalidInput(format!("field '{field}' must be a source UUID"))
            })?;
        let kind: Option<String> = sqlx::query_scalar("select kind from source where id = $1")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(|error| TemplateRunsError::Database(error.to_string()))?;
        match kind {
            None => {
                return Err(TemplateRunsError::InvalidInput(format!(
                    "field '{field}' references a source which is not configured"
                )));
            }
            Some(actual)
                if expected.as_deref().is_some_and(|expected| {
                    !form_schema::source_kind_matches(expected, &actual)
                }) =>
            {
                return Err(TemplateRunsError::InvalidInput(format!(
                    "field '{field}' references a source of kind '{actual}', expected '{}'",
                    expected.as_deref().unwrap_or_default()
                )));
            }
            Some(_) => {}
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) struct TemplateSelection<'a> {
    pub(crate) name: &'a str,
    pub(crate) id: Option<sqlx::types::Uuid>,
    pub(crate) expected_revision: i64,
}

struct LaunchAcceptance<'a> {
    auth: &'a crate::auth::AuthState,
    actor: &'a crate::auth::principal::PrincipalAuthorization,
    input: Option<&'a crate::resource_operations::launch_context::ResourceLaunchInput>,
}

struct RunInput<'a> {
    variables: &'a Value,
    policy: form_schema::InputPolicy,
}

pub(crate) struct RunAuthority<'a> {
    pub(crate) context: crate::auth::principal::AuthorizationContext<'a>,
    pub(crate) actor_id: Uuid,
}

async fn prepare_context_run(
    state: &AppState,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    actor: &crate::auth::principal::PrincipalAuthorization,
    selection: TemplateSelection<'_>,
    variables: &Value,
    input: Option<&crate::resource_operations::launch_context::ResourceLaunchInput>,
) -> Result<PreparedRun, TemplateRunsError> {
    prepare_run_with_policy(
        &state.pool,
        tx,
        RunAuthority { context: state.auth.authorization_context(), actor_id: actor.principal_id },
        selection,
        RunInput { variables, policy: form_schema::InputPolicy::Public },
        Some(LaunchAcceptance { auth: &state.auth, actor, input }),
    )
    .await
}

async fn prepare_run_with_policy(
    pool: &sqlx::PgPool,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    authority: RunAuthority<'_>,
    selection: TemplateSelection<'_>,
    input: RunInput<'_>,
    acceptance: Option<LaunchAcceptance<'_>>,
) -> Result<PreparedRun, TemplateRunsError> {
    if selection.expected_revision <= 0 {
        return Err(TemplateRunsError::InvalidInput(
            "expected_revision must be positive".to_owned(),
        ));
    }
    let (template_id, revision, body, manifest) =
        published_template(tx, selection.name, selection.id).await?;
    if selection.expected_revision != revision {
        return Err(TemplateRunsError::RevisionMismatch);
    }
    if !execution_manifest::is_pinned(&manifest) {
        return Err(TemplateRunsError::UnknownPublication);
    }
    crate::access::process::validate_policy(&body).map_err(TemplateRunsError::InvalidInput)?;
    let schema = execution_manifest::launch_form(&manifest)
        .map_err(|_| TemplateRunsError::UnknownPublication)?;
    crate::resource_operations::launch_context::validate(&body, schema)
        .map_err(TemplateRunsError::InvalidInput)?;
    let mut supplied = input.variables.clone();
    let credential = acceptance.as_ref().map(|acceptance| acceptance.actor);
    let resource_context = if let Some(acceptance) = acceptance {
        crate::resource_operations::launch_context::accept(
            tx,
            acceptance.auth,
            acceptance.actor.principal_id,
            crate::resource_operations::launch_context::LaunchRequest {
                body: &body,
                schema,
                input: acceptance.input,
            },
            &mut supplied,
        )
        .await
        .map_err(TemplateRunsError::ResourceContext)?
    } else {
        if crate::resource_operations::launch_context::declaration(&body)
            .map_err(TemplateRunsError::InvalidInput)?
            .is_some()
        {
            return Err(TemplateRunsError::InvalidInput(
                "resource context cannot be scheduled".to_owned(),
            ));
        }
        None
    };
    let variables = form_schema::validate_inputs(schema, &supplied, input.policy)
        .map_err(TemplateRunsError::InvalidInput)?;
    if let Some(actor) = credential {
        crate::people::require_registry_input_permissions(actor, schema, &variables)
            .map_err(TemplateRunsError::from)?;
    }
    validate_source_bindings(tx, schema, &variables).await?;
    crate::people::admit_registry_inputs(
        tx,
        authority.context,
        authority.actor_id,
        schema,
        &variables,
    )
    .await
    .map_err(TemplateRunsError::from)?;
    // Validate the copied graph and its frozen pins. Never infer a missing action
    // schema from the current catalog: that could reclassify secret inputs.
    graph::validate(&body).map_err(|violations| {
        TemplateRunsError::InvalidInput(graph::violations_message(&violations))
    })?;
    // The classifier needs the catalog to know which inputs are secret. It is
    // built from the FROZEN pins, not the live registry: a newer action schema
    // must not reclassify a run published against an older identity. Loading it
    // here (rather than only in `reference_secret_variables`) is what makes this
    // boundary refuse an unclassifiable body with its own `400`.
    let catalog = execution_manifest::catalog_for_manifest(pool, &manifest)
        .await
        .map_err(TemplateRunsError::Database)?;
    // Exact graph/action coverage: the frozen manifest must name exactly the
    // graph's actions, sorted and once each.
    let graph_actions = graph::referenced_action_names(&body);
    if graph_actions != execution_manifest::pinned_action_names(&manifest) {
        return Err(TemplateRunsError::UnknownPublication);
    }
    graph::validate_launch_form_flows(&body, schema, &catalog)
        .map_err(TemplateRunsError::InvalidInput)?;
    execution_manifest::validate_frozen_bindings(&body, &manifest, &catalog)
        .map_err(TemplateRunsError::InvalidInput)?;
    // Freeze the nonsecret install configuration into this request's snapshot.
    // Deliberately last: the caller's own input errors surface first, while an
    // unusable stored configuration is an operator-visible integrity failure
    // that fails the boundary closed instead of freezing a partial set.
    let install_vars = settings::install_vars::frozen(&mut **tx).await.map_err(|detail| {
        TemplateRunsError::Database(format!("install configuration: {detail}"))
    })?;
    Ok(PreparedRun {
        template_id,
        revision,
        body,
        variables,
        manifest,
        install_vars,
        resource_context,
    })
}

/// The scheme prefix of a transport reference: the API stores and enqueues
/// `secret://<generated name>` in place of a raw secret value, never the
/// value itself (URM-103). Only [`reference_secret_variables`] may mint one —
/// a run variable the caller already supplies with this prefix is refused,
/// not kept: accepting a caller-supplied reference verbatim would let a
/// run-starter name an arbitrary stored secret and have the worker resolve
/// and forward it (the CRITICAL finding this module closes).
const SECRET_REF_SCHEME: &str = "secret://";

/// Prefix of a name this module generates for a secret-feeding run variable
/// on a real run start or schedule creation:
/// `template-run-secret-<uuid-v4>-<sanitized variable name>`.
const GENERATED_SECRET_NAME_PREFIX: &str = "template-run-secret-";

/// The frozen publication a substitution/classification boundary reads: the
/// stored graph and the pinned manifest it was published with. Passed together
/// so a caller cannot supply a body and a manifest that disagree.
pub(crate) struct RunIdentity<'a> {
    pub(crate) body: &'a Value,
    pub(crate) manifest: &'a Value,
}

impl RunIdentity<'_> {
    fn body(&self) -> &Value {
        self.body
    }
}

fn reject_public_secret_references(
    variables: &Map<String, Value>,
) -> Result<(), TemplateRunsError> {
    for (variable_name, value) in variables {
        if form_schema::contains_secret_reference(value) {
            return Err(TemplateRunsError::InvalidInput(format!(
                "переменная '{variable_name}' несёт ссылку на секрет; переменная запуска несёт значение, ссылку заводит только API"
            )));
        }
    }
    Ok(())
}

/// Seal every schema-declared secret, including unused fields, before public
/// run, dry-run or schedule inputs are persisted. Ordinary typed values remain
/// intact; stored schedule references must never pass through this boundary.
/// Every acceptance mints fresh names. Errors contain field names, never values.
pub(crate) async fn reference_secret_variables(
    pool: &sqlx::PgPool,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    keyring: &crypto::MasterKeyring,
    identity: RunIdentity<'_>,
    mut variables: Map<String, Value>,
    owner: Option<Uuid>,
) -> Result<Map<String, Value>, TemplateRunsError> {
    let body = identity.body();
    // Reject caller references before catalog I/O or any secret writes. Values
    // may be lists; checking only their scalar root would miss an injection.
    reject_public_secret_references(&variables)?;
    // The FROZEN pins, not the live registry: substitution classifies against
    // the identity the revision was published with.
    let catalog = execution_manifest::catalog_for_manifest(pool, identity.manifest)
        .await
        .map_err(TemplateRunsError::Database)?;
    // Fail closed before substitution: `graph::secret_form_variables` skips an
    // action it cannot find in the catalog, so a body naming one would persist
    // the plaintext of a secret-marked input on that action untouched.
    let missing = graph::missing_actions(body, &catalog);
    if !missing.is_empty() {
        return Err(TemplateRunsError::InvalidInput(format!(
            "шаблон называет действия без доступной схемы входов в каталоге плагинов: {}; запуск отвергнут, чтобы секретный вход не остался неподставленным",
            missing.into_iter().collect::<Vec<_>>().join(", ")
        )));
    }
    let schema = execution_manifest::launch_form(identity.manifest)
        .map_err(|_| TemplateRunsError::UnknownPublication)?;
    graph::validate_launch_form_flows(body, schema, &catalog)
        .map_err(TemplateRunsError::InvalidInput)?;
    execution_manifest::validate_frozen_bindings(body, identity.manifest, &catalog)
        .map_err(TemplateRunsError::InvalidInput)?;
    let secret_names = form_schema::secret_fields(schema);
    for variable_name in secret_names {
        // The frozen form requires each secret to be a string; a field the caller
        // never supplied has nothing to substitute.
        let Some(Value::String(raw)) = variables.get(&variable_name) else { continue };
        let secret_name = generated_secret_name(&variable_name);
        secrets::store_secret(tx, keyring, &secret_name, raw, owner)
            .await
            .map_err(|error| TemplateRunsError::Database(error.to_string()))?;
        variables.insert(variable_name, Value::String(format!("{SECRET_REF_SCHEME}{secret_name}")));
    }
    Ok(variables)
}

/// Builds one generated secret name for a real run or schedule:
/// `template-run-secret-<uuid-v4>-<sanitized variable name>` — the frozen
/// wire format (URM-103). URL-path-safe by construction: a fresh
/// lowercase-hyphenated UUID v4 plus [`sanitize_secret_name_part`]'s output
/// are both drawn from `[A-Za-z0-9._-]`, since the worker fetches this name
/// back as a path segment (`GET /internal/secrets/{name}`).
fn generated_secret_name(variable_name: &str) -> String {
    format!(
        "{GENERATED_SECRET_NAME_PREFIX}{}-{}",
        Uuid::new_v4(),
        sanitize_secret_name_part(variable_name)
    )
}

/// Replaces every character outside `[A-Za-z0-9._-]` with `-`, one Unicode
/// scalar value at a time.
fn sanitize_secret_name_part(text: &str) -> String {
    text.chars()
        .map(
            |ch| if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') { ch } else { '-' },
        )
        .collect()
}

/// A row of `template_run_request` the caller answers with. `dry_run` is always
/// false here: a dry run materialises directly and never queues.
pub(crate) struct EnqueuedTemplateRun {
    pub(crate) id: sqlx::types::Uuid,
    pub(crate) template_name: String,
    pub(crate) template_revision: i64,
    pub(crate) status: String,
    pub(crate) created_at: time::OffsetDateTime,
}

/// The insert's own columns for one real template-run request. Grouped into a
/// struct rather than positional arguments so requester, schedule and immutable
/// template identities cannot be silently transposed at a call site.
pub(crate) struct EnqueueRun<'a> {
    pub(crate) template_id: sqlx::types::Uuid,
    pub(crate) template_name: &'a str,
    pub(crate) template_revision: i64,
    pub(crate) body: &'a Value,
    pub(crate) variables: &'a Map<String, Value>,
    /// The frozen publication manifest, copied verbatim into the request.
    pub(crate) manifest: &'a Value,
    /// The nonsecret install configuration the planner froze for this request
    /// ([`PreparedRun::install_vars`]), copied verbatim. Never re-read here: one
    /// validated snapshot per accepted request.
    pub(crate) install_vars: &'a Map<String, Value>,
    pub(crate) requested_by_principal_id: sqlx::types::Uuid,
    pub(crate) authority: &'a crate::auth::principal::ExecutionAuthority,
    pub(crate) schedule_id: Option<sqlx::types::Uuid>,
    pub(crate) fire_key: Option<&'a str>,
}

/// Enqueues an immutable snapshot of the locked current template.
/// Idempotent on `fire_key`: a retried call with the same key
/// inserts nothing (`on conflict (fire_key) do nothing`) and reads the existing
/// row back, so a worker activity retry cannot enqueue the same fire twice. A
/// `null` fire key never conflicts (NULLs are distinct).
///
/// The install configuration arrives already frozen in
/// [`EnqueueRun::install_vars`]; this function never reads the settings row, so
/// a request carries exactly the values its planner validated.
///
/// # Errors
///
/// Returns a conflict if the fire key belongs to another schedule, or a database
/// error when a statement fails.
pub(crate) async fn enqueue_run(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    request_id: Uuid,
    request: EnqueueRun<'_>,
) -> Result<EnqueuedTemplateRun, TemplateRunsError> {
    let body_text = to_json_text(request.body)?;
    let variables_text = to_json_text(&Value::Object(request.variables.clone()))?;
    let manifest_text = to_json_text(request.manifest)?;
    let install_vars_text = to_json_text(&Value::Object(request.install_vars.clone()))?;
    let traceparent = telemetry::current_traceparent();
    let (authority_token_id, authority_ceiling) = request.authority.columns();
    let inserted = sqlx::query(
        "insert into template_run_request \
         (template_name, template_revision, dry_run, requested_by_principal_id, body, variables, \
            status, schedule_id, fire_key, template_id, execution_manifest, install_vars, id, traceparent, authority_token_id, authority_permission_ceiling) \
            values ($1, $2, false, $3, $4::jsonb, $5::jsonb, 'pending', $6, $7, $8, $9::jsonb, $10::jsonb, $11, $12, $13, $14) \
         on conflict (fire_key) do nothing \
         returning id, template_name, template_revision, status, created_at, schedule_id",
    )
    .bind(request.template_name)
    .bind(request.template_revision)
    .bind(request.requested_by_principal_id)
    .bind(&body_text)
    .bind(&variables_text)
    .bind(request.schedule_id)
    .bind(request.fire_key)
    .bind(request.template_id)
    .bind(&manifest_text)
    .bind(&install_vars_text)
    .bind(request_id)
    .bind(traceparent.as_deref())
    .bind(authority_token_id)
    .bind(authority_ceiling)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| TemplateRunsError::Database(error.to_string()))?;

    let row = match inserted {
        Some(row) => row,
        None => sqlx::query(
            "select id, template_name, template_revision, status, created_at, schedule_id \
             from template_run_request where fire_key = $1",
        )
        .bind(request.fire_key)
        .fetch_one(&mut **tx)
        .await
        .map_err(|error| TemplateRunsError::Database(error.to_string()))?,
    };

    if row.get::<Option<Uuid>, _>("schedule_id") != request.schedule_id {
        return Err(TemplateRunsError::FireKeyConflict);
    }
    crate::wakeups::notify_dispatch(tx, crate::wakeups::TOPIC_TEMPLATE_RUNS)
        .await
        .map_err(|error| TemplateRunsError::Database(error.to_string()))?;

    Ok(EnqueuedTemplateRun {
        id: row.get("id"),
        template_name: row.get("template_name"),
        template_revision: row.get("template_revision"),
        status: row.get("status"),
        created_at: row.get("created_at"),
    })
}

/// Loads the current published template as `(id, revision, body, manifest)`.
/// A missing template is `404`; a draft is `409`.
///
/// # Errors
///
/// Returns [`TemplateRunsError::NotFound`], [`TemplateRunsError::NotPublished`]
/// or [`TemplateRunsError::Database`].
async fn published_template(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    name: &str,
    template_id: Option<sqlx::types::Uuid>,
) -> Result<(sqlx::types::Uuid, i64, Value, Value), TemplateRunsError> {
    let exists: bool = sqlx::query_scalar("select exists(select 1 from template where name = $1)")
        .bind(name)
        .fetch_one(&mut **tx)
        .await
        .map_err(|error| TemplateRunsError::Database(error.to_string()))?;
    if !exists {
        return Err(TemplateRunsError::NotFound);
    }

    let row = sqlx::query(
        "select t.id, t.revision, t.body::text as body, t.execution_manifest::text as execution_manifest \
         from template t where t.name = $1 and t.published \
         and ($2::uuid is null or t.id = $2) for share",
    )
    .bind(name)
    .bind(template_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| TemplateRunsError::Database(error.to_string()))?
    .ok_or(TemplateRunsError::NotPublished)?;

    let body_text: String = row.get("body");
    let body = serde_json::from_str(&body_text).map_err(|error| {
        TemplateRunsError::Database(format!("stored body is not JSON: {error}"))
    })?;
    let manifest_text: String = row.get("execution_manifest");
    let manifest = serde_json::from_str(&manifest_text).map_err(|error| {
        TemplateRunsError::Database(format!("stored execution_manifest is not JSON: {error}"))
    })?;
    Ok((row.get("id"), row.get("revision"), body, manifest))
}

fn to_json_text(value: &Value) -> Result<String, TemplateRunsError> {
    serde_json::to_string(value).map_err(|error| TemplateRunsError::Database(error.to_string()))
}

#[derive(Debug)]
pub(crate) enum TemplateRunsError {
    Forbidden,
    ResourceContext(StatusCode),
    ManagedGroupUnavailable {
        field: String,
        detail: String,
    },
    InvalidInput(String),
    NotFound,
    NotPublished,
    RevisionMismatch,
    FireKeyConflict,
    /// The stored pins do not cover the graph or fail manifest validation.
    UnknownPublication,
    Database(String),
}

impl TemplateRunsError {
    pub(crate) fn from_access_authority(error: crate::internal::InternalError) -> Self {
        match error {
            crate::internal::InternalError::Database(detail) => Self::Database(detail),
            _ => Self::Forbidden,
        }
    }
}

impl fmt::Display for TemplateRunsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Forbidden => {
                write!(f, "required permissions are unavailable")
            }
            Self::ResourceContext(_) => write!(f, "resource context is unavailable or changed"),
            Self::ManagedGroupUnavailable { field, detail } => {
                write!(f, "field '{field}' {detail}")
            }
            Self::InvalidInput(detail) => write!(f, "invalid input: {detail}"),
            Self::NotFound => write!(f, "no template with this name"),
            Self::NotPublished => write!(f, "template is not published"),
            Self::RevisionMismatch => {
                write!(f, "published process revision changed; reload the launch form")
            }
            Self::FireKeyConflict => write!(f, "fire_key already belongs to another schedule"),
            Self::UnknownPublication => write!(
                f,
                "the published template has an invalid execution identity; publish the template again"
            ),
            Self::Database(detail) => write!(f, "database operation failed: {detail}"),
        }
    }
}

impl From<crate::runs::RunsError> for TemplateRunsError {
    fn from(error: crate::runs::RunsError) -> Self {
        match error {
            crate::runs::RunsError::Database(detail) => Self::Database(detail),
            other => Self::Database(format!("{other:?}")),
        }
    }
}

/// `templates::load_action_catalog`'s only error path (`prepare_run`'s and
/// `reference_secret_variables`'s own catalog loads, URM-103) is a database or
/// stored-JSON failure — every [`TemplatesError`] variant not already
/// `Database` names a save-route conflict neither of them ever triggers, so
/// it folds to the same shape as the `RunsError` conversion above.
impl From<TemplatesError> for TemplateRunsError {
    fn from(error: TemplatesError) -> Self {
        match error {
            TemplatesError::Database(detail) => Self::Database(detail),
            other => Self::Database(format!("{other:?}")),
        }
    }
}

impl IntoResponse for TemplateRunsError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = match self {
            Self::ResourceContext(status) => {
                (status, "resource context is unavailable or changed".to_owned())
            }
            Self::Forbidden => {
                (StatusCode::FORBIDDEN, "required permissions are unavailable".to_owned())
            }
            Self::ManagedGroupUnavailable { field, detail } => {
                (StatusCode::BAD_REQUEST, format!("field '{field}' {detail}"))
            }
            Self::InvalidInput(detail) => (StatusCode::BAD_REQUEST, detail),
            Self::NotFound => (StatusCode::NOT_FOUND, "no template with this name".to_owned()),
            Self::NotPublished => (StatusCode::CONFLICT, "template is not published".to_owned()),
            Self::RevisionMismatch => {
                (StatusCode::CONFLICT, "process changed; reload the launch form".to_owned())
            }
            Self::FireKeyConflict => {
                (StatusCode::CONFLICT, "fire_key already belongs to another schedule".to_owned())
            }
            Self::UnknownPublication => (
                StatusCode::CONFLICT,
                "некорректные данные публикации; опубликуйте процесс снова".to_owned(),
            ),
            Self::Database(detail) => {
                warn!(%detail, "template run database operation failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_owned())
            }
        };
        (status, message).into_response()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Map;

    use super::{
        GENERATED_SECRET_NAME_PREFIX, SECRET_REF_SCHEME, TemplateRunsError, generated_secret_name,
        reject_public_secret_references, sanitize_secret_name_part,
    };

    #[test]
    fn sanitize_replaces_every_character_outside_the_allowed_set() {
        assert_eq!(sanitize_secret_name_part("new_password"), "new_password");
        assert_eq!(sanitize_secret_name_part("a.b-c_d"), "a.b-c_d");
        assert_eq!(sanitize_secret_name_part("new password!"), "new-password-");
        assert_eq!(sanitize_secret_name_part("form/../etc"), "form-..-etc");
        assert_eq!(sanitize_secret_name_part("пароль"), "------");
    }

    #[test]
    fn generated_secret_name_is_the_frozen_shape_and_url_path_safe() {
        let name = generated_secret_name("new_password");
        assert!(
            name.starts_with(GENERATED_SECRET_NAME_PREFIX),
            "{name} must start with the frozen prefix"
        );
        assert!(
            name.ends_with("-new_password"),
            "{name} must end with the sanitized variable name"
        );
        assert!(
            name.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-')),
            "{name} must be URL-path-safe: every character is in [A-Za-z0-9._-]"
        );
        // `template-run-secret-` + a hyphenated UUID v4 (36 chars) + `-` + the
        // sanitized name.
        let uuid_part = &name[GENERATED_SECRET_NAME_PREFIX.len()..][..36];
        assert!(
            uuid::Uuid::parse_str(uuid_part).is_ok_and(|id| id.get_version_num() == 4),
            "{uuid_part} must be a valid UUID v4"
        );
    }

    #[test]
    fn generated_secret_name_is_unique_per_call() {
        let first = generated_secret_name("x");
        let second = generated_secret_name("x");
        assert_ne!(first, second, "two generated names for the same variable must not collide");
    }

    #[test]
    fn secret_ref_scheme_is_the_frozen_prefix() {
        assert_eq!(SECRET_REF_SCHEME, "secret://");
    }

    #[test]
    fn substitution_rejects_nested_public_references() {
        let marker = format!("{SECRET_REF_SCHEME}synthetic-list-canary");
        for value in
            [serde_json::json!([marker.clone()]), serde_json::json!({"nested":[marker.clone()]})]
        {
            let variables = Map::from_iter([("groups".to_owned(), value)]);
            let Err(TemplateRunsError::InvalidInput(message)) =
                reject_public_secret_references(&variables)
            else {
                panic!("caller references must fail in the pure pre-catalog validation phase");
            };
            assert!(message.contains("groups"));
            assert!(!message.contains("synthetic-list-canary"));
        }
    }
}

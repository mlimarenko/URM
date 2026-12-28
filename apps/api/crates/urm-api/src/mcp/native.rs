use crate::rbac::{self, AnyOf, Guard, Permission};
use axum::{
    Json,
    extract::{Path, Query, State},
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{INTERNAL_ERROR, INVALID_PARAMS, RpcFailure};
use crate::{AppState, auth::principal::PrincipalAuthorization};

/// One advertised argument's JSON type clause.
#[derive(Clone, Copy)]
enum Arg {
    /// A free-text filter.
    Text,
    /// A bounded page size or an attempt/revision counter.
    Integer,
    /// A published-only switch.
    Boolean,
    /// A structured request body such as form values.
    Object,
    /// A template or source name that may not be blank.
    Name,
    /// A canonical identifier of one record.
    Uuid,
}

impl Arg {
    fn schema(self) -> Value {
        match self {
            Self::Text => json!({"type": "string"}),
            Self::Integer => json!({"type": "integer"}),
            Self::Boolean => json!({"type": "boolean"}),
            Self::Object => json!({"type": "object"}),
            Self::Name => json!({"type": "string", "minLength": 1}),
            Self::Uuid => json!({"type": "string", "format": "uuid"}),
        }
    }
}

/// What a tool name executes. One entry of [`TOOLS`] declares exactly one
/// operation, so a published name, its permissions and its execution cannot
/// diverge into separate lookup tables.
#[derive(Clone, Copy)]
enum Operation {
    Runs(RunOperation),
    Directory(DirectoryOperation),
    Workflow(WorkflowOperation),
    Inbox(InboxOperation),
    Administration(AdministrationOperation),

    TemplatesList,
    TemplateDetail,
    SourcesList,
    SourceDetail,
    AuditList,
}

struct Tool {
    name: &'static str,
    permissions: &'static [&'static str],
    description: &'static str,
    operation: Operation,
    /// Advertised arguments in `required` order. The envelope `call` enforces is
    /// built from this list, so the published schema and the accepted arguments
    /// have one owner.
    arguments: &'static [(&'static str, Arg, bool)],
}

const TOOLS: &[Tool] = &[
    Tool {
        name: "people_list",
        permissions: &[rbac::PeopleRead::NAME],
        description: "Search employees by name, status or source.",
        operation: Operation::Directory(DirectoryOperation::PeopleList),
        arguments: &[
            ("q", Arg::Text, false),
            ("status", Arg::Text, false),
            ("source_id", Arg::Uuid, false),
            ("limit", Arg::Integer, false),
            ("offset", Arg::Integer, false),
        ],
    },
    Tool {
        name: "people_get",
        permissions: &[rbac::PeopleRead::NAME],
        description: "Read one employee and their directory accounts.",
        operation: Operation::Directory(DirectoryOperation::PersonGet),
        arguments: &[("person_id", Arg::Uuid, true)],
    },
    Tool {
        name: "people_requests_list",
        permissions: &[rbac::PeopleCreate::NAME, rbac::PeopleApprove::NAME],
        description: "List creation requests visible to this principal.",
        operation: Operation::Directory(DirectoryOperation::RequestsList),
        arguments: &[
            ("state", Arg::Text, false),
            ("limit", Arg::Integer, false),
            ("offset", Arg::Integer, false),
        ],
    },
    Tool {
        name: "access_list",
        permissions: &[rbac::AccessRead::NAME],
        description: "Search group memberships and access grants by person or source.",
        operation: Operation::Directory(DirectoryOperation::AccessList),
        arguments: &[
            ("person_id", Arg::Uuid, false),
            ("source_id", Arg::Uuid, false),
            ("q", Arg::Text, false),
            ("view", Arg::Text, false),
            ("limit", Arg::Integer, false),
            ("offset", Arg::Integer, false),
        ],
    },
    Tool {
        name: "access_grants_list",
        permissions: &[rbac::AccessRead::NAME],
        description: "List grant history for one employee.",
        operation: Operation::Directory(DirectoryOperation::GrantsList),
        arguments: &[
            ("person_id", Arg::Uuid, true),
            ("limit", Arg::Integer, false),
            ("offset", Arg::Integer, false),
        ],
    },
    Tool {
        name: "group_sources_list",
        permissions: &[rbac::AccessManage::NAME],
        description: "List directories with groups.",
        operation: Operation::Directory(DirectoryOperation::GroupSources),
        arguments: &[],
    },
    Tool {
        name: "groups_list",
        permissions: &[rbac::AccessManage::NAME],
        description: "Search groups in a named source.",
        operation: Operation::Directory(DirectoryOperation::GroupsList),
        arguments: &[
            ("name", Arg::Name, true),
            ("q", Arg::Text, false),
            ("managed_only", Arg::Boolean, false),
            ("limit", Arg::Integer, false),
            ("offset", Arg::Integer, false),
        ],
    },
    Tool {
        name: "sources_sync",
        permissions: &[rbac::SourcesManage::NAME],
        description: "Request synchronization of a named source.",
        operation: Operation::Workflow(WorkflowOperation::SourceSync),
        arguments: &[("name", Arg::Name, true)],
    },
    Tool {
        name: "runs_cancel",
        permissions: &[rbac::RunsCancel::NAME],
        description: "Request cancellation of a running workflow.",
        operation: Operation::Workflow(WorkflowOperation::RunCancel),
        arguments: &[("run_id", Arg::Uuid, true)],
    },
    Tool {
        name: "templates_run_form",
        permissions: &[rbac::RunsStart::NAME, rbac::SchedulesManage::NAME],
        description: "Read the published launch form and revision before starting a process.",
        operation: Operation::Workflow(WorkflowOperation::RunSchema),
        arguments: &[("name", Arg::Name, true)],
    },
    Tool {
        name: "runs_preflight",
        permissions: &[rbac::RunsStart::NAME],
        description: "Validate launch variables and permissions without starting a process.",
        operation: Operation::Workflow(WorkflowOperation::RunCheck),
        arguments: &[
            ("template", Arg::Name, true),
            ("expected_revision", Arg::Integer, true),
            ("variables", Arg::Object, true),
            ("resource_context", Arg::Object, false),
        ],
    },
    Tool {
        name: "schedules_list",
        permissions: &[rbac::SchedulesManage::NAME],
        description: "List schedules for a named process.",
        operation: Operation::Workflow(WorkflowOperation::SchedulesList),
        arguments: &[("name", Arg::Name, true)],
    },
    Tool {
        name: "actions_list",
        permissions: &[rbac::TemplatesPublish::NAME],
        description: "List process actions and their input schemas.",
        operation: Operation::Workflow(WorkflowOperation::ActionsList),
        arguments: &[],
    },
    Tool {
        name: "reports_inactive_accounts",
        permissions: &[rbac::AuditRead::NAME],
        description: "List accounts inactive for at least the requested number of days.",
        operation: Operation::Inbox(InboxOperation::InactiveAccounts),
        arguments: &[
            ("days", Arg::Integer, false),
            ("never_logged_in", Arg::Boolean, false),
            ("source_id", Arg::Uuid, false),
            ("limit", Arg::Integer, false),
            ("offset", Arg::Integer, false),
        ],
    },
    Tool {
        name: "reports_access_grants",
        permissions: &[rbac::AuditRead::NAME],
        description: "Report approaching, overdue or expired_revoked access grants.",
        operation: Operation::Inbox(InboxOperation::GrantReport),
        arguments: &[
            ("state", Arg::Text, false),
            ("source_id", Arg::Uuid, false),
            ("limit", Arg::Integer, false),
            ("offset", Arg::Integer, false),
        ],
    },
    Tool {
        name: "notifications_list",
        permissions: &[rbac::NotificationsRead::NAME],
        description: "List notifications for this principal only.",
        operation: Operation::Inbox(InboxOperation::Notifications),
        arguments: &[
            ("unread_only", Arg::Boolean, false),
            ("limit", Arg::Integer, false),
            ("offset", Arg::Integer, false),
        ],
    },
    Tool {
        name: "notifications_mark_read",
        permissions: &[rbac::NotificationsRead::NAME],
        description: "Mark one of your notifications as read.",
        operation: Operation::Inbox(InboxOperation::NotificationRead),
        arguments: &[("notification_id", Arg::Uuid, true)],
    },
    Tool {
        name: "roles_list",
        permissions: &[rbac::SettingsManage::NAME],
        description: "List roles and their permissions.",
        operation: Operation::Administration(AdministrationOperation::Roles),
        arguments: &[],
    },
    Tool {
        name: "principals_list",
        permissions: &[rbac::SettingsManage::NAME],
        description: "Find principals by name or comma-separated IDs.",
        operation: Operation::Administration(AdministrationOperation::Principals),
        arguments: &[
            ("search", Arg::Text, false),
            ("ids", Arg::Text, false),
            ("limit", Arg::Integer, false),
        ],
    },
    Tool {
        name: "group_role_mappings_list",
        permissions: &[rbac::SettingsManage::NAME],
        description: "List group to role mappings.",
        operation: Operation::Administration(AdministrationOperation::Mappings),
        arguments: &[],
    },
    Tool {
        name: "secrets_list",
        permissions: &[rbac::SecretsManage::NAME],
        description: "List secret metadata only, never values.",
        operation: Operation::Administration(AdministrationOperation::Secrets),
        arguments: &[],
    },
    Tool {
        name: "runs_list",
        permissions: &["runs.read"],
        description: "List runs with pagination and workflow, status or source filters.",
        operation: Operation::Runs(RunOperation::RunsList),
        arguments: &[
            ("limit", Arg::Integer, false),
            ("offset", Arg::Integer, false),
            ("workflow_type", Arg::Text, false),
            ("status", Arg::Text, false),
            ("source_id", Arg::Text, false),
            ("temporal_run_id", Arg::Text, false),
        ],
    },
    Tool {
        name: "runs_get",
        permissions: &["runs.read"],
        description: "Read a run and its ordered steps.",
        operation: Operation::Runs(RunOperation::RunsGet),
        arguments: &[("run_id", Arg::Uuid, true)],
    },
    Tool {
        name: "runs_step_logs",
        permissions: &["runs.read"],
        description: "Read one page of step logs using the exclusive after cursor.",
        operation: Operation::Runs(RunOperation::RunsStepLogs),
        arguments: &[
            ("run_id", Arg::Uuid, true),
            ("step_id", Arg::Uuid, true),
            ("after", Arg::Integer, false),
            ("attempt", Arg::Integer, false),
            ("limit", Arg::Integer, false),
        ],
    },
    Tool {
        name: "runs_forms_list",
        permissions: &["runs.start"],
        description: "List pending forms owned by the caller and authorized by their originating requests.",
        operation: Operation::Runs(RunOperation::PendingForms),
        arguments: &[("limit", Arg::Integer, false), ("offset", Arg::Integer, false)],
    },
    Tool {
        name: "runs_form_get",
        permissions: &["runs.start"],
        description: "Read a form wait owned by this principal, with redacted secret values and process-authority checks.",
        operation: Operation::Runs(RunOperation::FormWait),
        arguments: &[("run_id", Arg::Uuid, true), ("wait_id", Arg::Uuid, true)],
    },
    Tool {
        name: "runs_form_submit",
        permissions: &["runs.start"],
        description: "Submit one response using its revision and idempotency key.",
        operation: Operation::Runs(RunOperation::FormSubmit),
        arguments: &[
            ("run_id", Arg::Uuid, true),
            ("wait_id", Arg::Uuid, true),
            ("revision", Arg::Integer, true),
            ("submission_id", Arg::Uuid, true),
            ("values", Arg::Object, true),
        ],
    },
    Tool {
        name: "runs_start",
        permissions: &["runs.start"],
        description: "Enqueue a published process revision using the REST start command. Token permissions must also authorize the process actions.",
        operation: Operation::Runs(RunOperation::StartRun),
        arguments: &[
            ("template", Arg::Name, true),
            ("variables", Arg::Object, true),
            ("expected_revision", Arg::Integer, true),
            ("resource_context", Arg::Object, false),
        ],
    },
    Tool {
        name: "templates_list",
        permissions: &["templates.publish", "runs.start"],
        description: "List process templates. Callers without templates.publish see published templates only.",
        operation: Operation::TemplatesList,
        arguments: &[
            ("limit", Arg::Integer, false),
            ("offset", Arg::Integer, false),
            ("published_only", Arg::Boolean, false),
        ],
    },
    Tool {
        name: "templates_get",
        permissions: &["templates.publish"],
        description: "Read one process template.",
        operation: Operation::TemplateDetail,
        arguments: &[("name", Arg::Name, true)],
    },
    Tool {
        name: "sources_list",
        permissions: &["sources.manage"],
        description: "List source metadata without connection configuration or secrets.",
        operation: Operation::SourcesList,
        arguments: &[],
    },
    Tool {
        name: "sources_get",
        permissions: &["sources.manage"],
        description: "Read source metadata without connection configuration or secrets.",
        operation: Operation::SourceDetail,
        arguments: &[("name", Arg::Name, true)],
    },
    Tool {
        name: "audit_list",
        permissions: &["audit.read"],
        description: "List audit events with action and actor filters.",
        operation: Operation::AuditList,
        arguments: &[
            ("limit", Arg::Integer, false),
            ("offset", Arg::Integer, false),
            ("action", Arg::Text, false),
            ("actor", Arg::Text, false),
        ],
    },
];

fn allowed(tool: &Tool, authorization: &PrincipalAuthorization) -> bool {
    tool.permissions.iter().any(|permission| authorization.holds(permission))
}

pub(super) fn owns(name: &str) -> bool {
    TOOLS.iter().any(|tool| tool.name == name)
}

fn input_schema(tool: &Tool) -> Value {
    let mut properties = json!({});
    let mut required: Vec<&'static str> = Vec::new();
    for &(argument, kind, needed) in tool.arguments {
        properties[argument] = kind.schema();
        if needed {
            required.push(argument);
        }
    }
    json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
}

pub(super) fn catalog(authorization: &PrincipalAuthorization) -> Vec<Value> {
    TOOLS.iter().filter(|tool| allowed(tool, authorization)).map(|tool| {
        json!({"name": tool.name, "description": tool.description, "inputSchema": input_schema(tool)})
    }).collect()
}

fn parse<T: for<'de> Deserialize<'de>>(value: Value) -> Result<T, RpcFailure> {
    serde_json::from_value(value).map_err(|_| RpcFailure::invalid("invalid arguments"))
}

#[derive(Deserialize)]
struct Named {
    name: String,
}
#[derive(Deserialize)]
struct Run {
    run_id: Uuid,
}
#[derive(Deserialize)]
struct Logs {
    run_id: Uuid,
    step_id: Uuid,
}
#[derive(Deserialize)]
struct Form {
    run_id: Uuid,
    wait_id: Uuid,
}
#[derive(Deserialize)]
struct FormSubmission {
    run_id: Uuid,
    wait_id: Uuid,
    revision: i64,
    submission_id: Uuid,
    values: Value,
}
#[derive(Deserialize)]
struct Start {
    template: String,
    variables: Value,
    expected_revision: i64,
    resource_context: Option<crate::resource_operations::launch_context::ResourceLaunchInput>,
}
#[derive(Deserialize)]
struct Templates {
    published_only: Option<bool>,
    limit: Option<i64>,
    offset: Option<i64>,
}
#[derive(Deserialize)]
struct Page {
    limit: Option<i64>,
    offset: Option<i64>,
}

/// Turns one REST result into an MCP payload: a client error keeps its class as
/// `INVALID_PARAMS`, anything else is reported as an internal failure without
/// exposing the domain message.
fn result<T: Serialize, E: IntoResponse>(value: Result<T, E>) -> Result<Value, RpcFailure> {
    match value {
        Ok(payload) => serde_json::to_value(payload).map_err(super::internal),
        Err(error) => {
            let response = error.into_response();
            let status = response.status();
            Err(RpcFailure {
                code: if status.is_client_error() { INVALID_PARAMS } else { INTERNAL_ERROR },
                message: if status.is_client_error() {
                    "request rejected"
                } else {
                    "internal error"
                }
                .to_owned(),
                data: Some(json!({"status": status.as_u16()})),
            })
        }
    }
}

fn source_metadata(mut value: Value) -> Value {
    if let Some(items) = value.as_array_mut() {
        for item in items {
            if let Some(object) = item.as_object_mut() {
                object.remove("config");
            }
        }
    } else if let Some(object) = value.as_object_mut() {
        object.remove("config");
    }
    value
}

fn redact_references(value: &mut Value) {
    match value {
        Value::String(text) if text.contains("secret://") => *value = json!("[redacted]"),
        Value::Array(items) => items.iter_mut().for_each(redact_references),
        Value::Object(items) => items.values_mut().for_each(redact_references),
        _ => {}
    }
}

/// One page of runs with the workflow, status and source filters the REST page
/// accepts.
async fn list_runs(state: &AppState, arguments: Value) -> Result<Value, RpcFailure> {
    result(crate::runs::runs_page(&state.pool, parse(arguments)?).await)
}

/// One run with its ordered steps.
async fn read_run(state: &AppState, arguments: Value) -> Result<Value, RpcFailure> {
    let args: Run = parse(arguments)?;
    result(crate::runs::run_detail_by_id(&state.pool, args.run_id).await)
}

/// One page of a step's logs after the exclusive cursor.
async fn read_step_logs(state: &AppState, arguments: Value) -> Result<Value, RpcFailure> {
    let args: Logs = parse(arguments.clone())?;
    result(crate::runs::step_logs(&state.pool, args.run_id, args.step_id, parse(arguments)?).await)
}

/// The forms this principal may answer, each checked against the authority of
/// the request that created it.
async fn list_pending_forms(
    state: &AppState,
    authorization: &PrincipalAuthorization,
    arguments: Value,
) -> Result<Value, RpcFailure> {
    let args: Page = parse(arguments)?;
    result(
        crate::run_forms::pending_forms_for_principal(
            state,
            authorization,
            args.limit,
            args.offset,
        )
        .await,
    )
}

/// One form wait owned by this principal, secret values redacted.
async fn read_form(
    state: &AppState,
    authorization: &PrincipalAuthorization,
    arguments: Value,
) -> Result<Value, RpcFailure> {
    let args: Form = parse(arguments)?;
    result(
        crate::run_forms::form_wait_for_principal(state, authorization, args.run_id, args.wait_id)
            .await,
    )
}

/// One form response submitted under its revision and idempotency key.
async fn submit_form(
    state: &AppState,
    authorization: &PrincipalAuthorization,
    arguments: Value,
) -> Result<Value, RpcFailure> {
    let args: FormSubmission = parse(arguments)?;
    let submitted = crate::run_forms::submit_for_principal(
        state,
        authorization,
        args.run_id,
        args.wait_id,
        crate::run_forms::SubmitInput {
            revision: args.revision,
            submission_id: args.submission_id,
            values: args.values,
        },
    )
    .await
    .map(|axum::Json(payload)| payload);
    result(submitted)
}

/// A published process revision enqueued for this principal. The process
/// actions its body performs need the same token snapshot to authorize them.
async fn start_run(
    state: &AppState,
    authorization: &PrincipalAuthorization,
    arguments: Value,
) -> Result<Value, RpcFailure> {
    let args: Start = parse(arguments)?;
    let started = crate::template_runs::start_prepared_run(
        state,
        authorization,
        &args.template,
        &args.variables,
        args.expected_revision,
        args.resource_context.as_ref(),
    )
    .await
    .map(|(_, axum::Json(payload))| payload);
    result(started)
}

/// The templates this caller may list: without `templates.publish`, published
/// ones only.
async fn list_templates(
    state: &AppState,
    authorization: &PrincipalAuthorization,
    arguments: Value,
) -> Result<Value, RpcFailure> {
    let args: Templates = parse(arguments)?;
    let published =
        !authorization.holds("templates.publish") || args.published_only.unwrap_or(false);
    result(crate::templates::templates_page(state, published, args.limit, args.offset).await)
}

/// One template by name.
async fn read_template(state: &AppState, arguments: Value) -> Result<Value, RpcFailure> {
    let args: Named = parse(arguments)?;
    result(crate::templates::template_detail(&state.pool, &args.name).await)
}

/// Source metadata, never connection configuration or secrets.
async fn list_sources(state: &AppState) -> Result<Value, RpcFailure> {
    let page = result(crate::sources::sources_page(&state.pool).await)?;
    Ok(source_metadata(page))
}

/// One source's metadata, never connection configuration or secrets.
async fn read_source(state: &AppState, arguments: Value) -> Result<Value, RpcFailure> {
    let args: Named = parse(arguments)?;
    let source = result(crate::sources::source_by_name(&state.pool, &args.name).await)?;
    Ok(source_metadata(source))
}

/// One page of audit events with the action and actor filters.
async fn list_audit(state: &AppState, arguments: Value) -> Result<Value, RpcFailure> {
    result(crate::audit::audit_page(&state.pool, parse(arguments)?).await)
}

fn json_result<T: Serialize, E: IntoResponse>(
    value: Result<Json<T>, E>,
) -> Result<Value, RpcFailure> {
    result(value.map(|Json(payload)| payload))
}

fn guard<P: Permission>(authorization: &PrincipalAuthorization) -> Result<Guard<P>, RpcFailure> {
    Guard::authorize(authorization.clone()).map_err(|_| RpcFailure::invalid("unknown tool"))
}

macro_rules! invoke {
    ($state:expr, $auth:expr, $handler:path $(, $arg:expr)*) => {
        json_result($handler($state, guard($auth)? $(, $arg)*).await)
    };
}
#[derive(Clone, Copy)]
enum DirectoryOperation {
    PeopleList,
    PersonGet,
    RequestsList,
    AccessList,
    GrantsList,
    GroupSources,
    GroupsList,
}
impl DirectoryOperation {
    async fn execute(
        self,
        state: &AppState,
        authorization: &PrincipalAuthorization,
        arguments: Value,
    ) -> Result<Value, RpcFailure> {
        let state_arg = State(state.clone());
        let path = |key: &str| parse(arguments[key].clone()).map(Path);
        match self {
            Self::PeopleList => invoke!(
                state_arg,
                authorization,
                crate::people::list_people,
                Query(parse(arguments)?)
            ),
            Self::PersonGet => {
                invoke!(state_arg, authorization, crate::people::get_person, path("person_id")?)
            }
            Self::RequestsList => json_result(
                crate::people::list_person_requests(
                    state_arg,
                    AnyOf::authorize(authorization.clone())
                        .map_err(|_| RpcFailure::invalid("unknown tool"))?,
                    Query(parse(arguments)?),
                )
                .await,
            ),
            Self::AccessList => {
                invoke!(
                    state_arg,
                    authorization,
                    crate::access::inventory::list_access_inventory,
                    Query(parse(arguments)?)
                )
            }
            Self::GrantsList => invoke!(
                state_arg,
                authorization,
                crate::access::list_access_grants,
                path("person_id")?,
                Query(parse(arguments)?)
            ),
            Self::GroupSources => {
                invoke!(state_arg, authorization, crate::sources::list_group_sources)
            }
            Self::GroupsList => {
                invoke!(
                    state_arg,
                    authorization,
                    crate::sources::list_source_groups,
                    path("name")?,
                    Query(parse(arguments)?)
                )
            }
        }
    }
}
#[derive(Clone, Copy)]
enum WorkflowOperation {
    SourceSync,
    RunCancel,
    RunSchema,
    RunCheck,
    SchedulesList,
    ActionsList,
}
impl WorkflowOperation {
    async fn execute(
        self,
        state: &AppState,
        authorization: &PrincipalAuthorization,
        mut arguments: Value,
    ) -> Result<Value, RpcFailure> {
        let state_arg = State(state.clone());
        let path = |key: &str| parse(arguments[key].clone()).map(Path);
        match self {
            Self::SourceSync => json_result(
                crate::sources::request_source_sync(
                    state_arg,
                    guard(authorization)?,
                    path("name")?,
                )
                .await
                .map(|(_, response)| response),
            ),
            Self::RunCancel => {
                invoke!(state_arg, authorization, crate::runs::cancel_run, path("run_id")?)
            }
            Self::RunSchema => json_result(
                crate::template_runs::get_run_form(
                    state_arg,
                    AnyOf::authorize(authorization.clone())
                        .map_err(|_| RpcFailure::invalid("unknown tool"))?,
                    path("name")?,
                )
                .await,
            ),
            Self::RunCheck => {
                let template = path("template")?;
                if let Some(object) = arguments.as_object_mut() {
                    object.remove("template");
                }
                invoke!(
                    state_arg,
                    authorization,
                    crate::template_runs::preflight_template,
                    template,
                    Json(parse(arguments)?)
                )
            }
            Self::SchedulesList => {
                invoke!(
                    state_arg,
                    authorization,
                    crate::template_schedules::list_template_schedules,
                    path("name")?
                )
            }
            Self::ActionsList => invoke!(state_arg, authorization, crate::templates::list_actions),
        }
    }
}
#[derive(Clone, Copy)]
enum InboxOperation {
    InactiveAccounts,
    GrantReport,
    Notifications,
    NotificationRead,
}
impl InboxOperation {
    async fn execute(
        self,
        state: &AppState,
        authorization: &PrincipalAuthorization,
        arguments: Value,
    ) -> Result<Value, RpcFailure> {
        let state_arg = State(state.clone());
        let path = |key: &str| parse(arguments[key].clone()).map(Path);
        match self {
            Self::InactiveAccounts => {
                invoke!(
                    state_arg,
                    authorization,
                    crate::reports::list_dead_accounts,
                    Query(parse(arguments)?)
                )
            }
            Self::GrantReport => {
                invoke!(
                    state_arg,
                    authorization,
                    crate::reports::list_access_grant_report,
                    Query(parse(arguments)?)
                )
            }
            Self::Notifications => {
                invoke!(
                    state_arg,
                    authorization,
                    crate::notifications::list_notifications,
                    Query(parse(arguments)?)
                )
            }
            Self::NotificationRead => {
                invoke!(
                    state_arg,
                    authorization,
                    crate::notifications::mark_notification_read,
                    path("notification_id")?
                )
            }
        }
    }
}
#[derive(Clone, Copy)]
enum AdministrationOperation {
    Roles,
    Principals,
    Mappings,
    Secrets,
}
impl AdministrationOperation {
    async fn execute(
        self,
        state: &AppState,
        authorization: &PrincipalAuthorization,
        arguments: Value,
    ) -> Result<Value, RpcFailure> {
        let state_arg = State(state.clone());
        match self {
            Self::Roles => invoke!(state_arg, authorization, crate::settings::list_roles),
            Self::Principals => {
                invoke!(
                    state_arg,
                    authorization,
                    crate::settings::list_principals,
                    Query(parse(arguments)?)
                )
            }
            Self::Mappings => {
                invoke!(state_arg, authorization, crate::settings::get_group_role_mappings)
            }
            Self::Secrets => invoke!(state_arg, authorization, crate::secrets::list_secrets),
        }
    }
}
#[derive(Clone, Copy)]
enum RunOperation {
    RunsList,
    RunsGet,
    RunsStepLogs,
    PendingForms,
    FormWait,
    FormSubmit,
    StartRun,
}
impl RunOperation {
    async fn execute(
        self,
        state: &AppState,
        authorization: &PrincipalAuthorization,
        arguments: Value,
    ) -> Result<Value, RpcFailure> {
        match self {
            Self::RunsList => list_runs(state, arguments).await,
            Self::RunsGet => read_run(state, arguments).await,
            Self::RunsStepLogs => read_step_logs(state, arguments).await,
            Self::PendingForms => list_pending_forms(state, authorization, arguments).await,
            Self::FormWait => read_form(state, authorization, arguments).await,
            Self::FormSubmit => submit_form(state, authorization, arguments).await,
            Self::StartRun => start_run(state, authorization, arguments).await,
        }
    }
}

impl Operation {
    async fn execute(
        self,
        state: &AppState,
        authorization: &PrincipalAuthorization,
        arguments: Value,
    ) -> Result<Value, RpcFailure> {
        match self {
            Self::Directory(op) => op.execute(state, authorization, arguments).await,
            Self::Workflow(op) => op.execute(state, authorization, arguments).await,
            Self::Inbox(op) => op.execute(state, authorization, arguments).await,
            Self::Administration(op) => op.execute(state, authorization, arguments).await,
            Self::Runs(op) => op.execute(state, authorization, arguments).await,
            Self::TemplatesList => list_templates(state, authorization, arguments).await,
            Self::TemplateDetail => read_template(state, arguments).await,
            Self::SourcesList => list_sources(state).await,
            Self::SourceDetail => read_source(state, arguments).await,
            Self::AuditList => list_audit(state, arguments).await,
        }
    }
}

/// Selects the tool a call names, and only while the caller's permission
/// snapshot holds one of its permissions: a name the credential may not use is
/// refused exactly like an unknown one.
fn select(name: &str, authorization: &PrincipalAuthorization) -> Result<&'static Tool, RpcFailure> {
    TOOLS
        .iter()
        .find(|tool| tool.name == name && allowed(tool, authorization))
        .ok_or_else(|| RpcFailure::invalid("unknown tool"))
}

/// Refuses an argument the advertised schema does not declare. This runs before
/// anything decodes the arguments: the REST query DTOs a tool reuses
/// intentionally ignore unknown fields, so the MCP envelope is enforced here.
fn admit(tool: &Tool, arguments: &Value) -> Result<(), RpcFailure> {
    let object =
        arguments.as_object().ok_or_else(|| RpcFailure::invalid("arguments must be an object"))?;
    if object.keys().any(|key| !tool.arguments.iter().any(|(name, _, _)| name == key)) {
        return Err(RpcFailure::invalid("unknown argument"));
    }
    for &(key, kind, required) in tool.arguments {
        let valid = match object.get(key) {
            None => !required,
            Some(value) => match kind {
                Arg::Text => value.is_string(),
                Arg::Name => value.as_str().is_some_and(|s| !s.trim().is_empty()),
                Arg::Integer => value.is_i64(),
                Arg::Boolean => value.is_boolean(),
                Arg::Object => value.is_object(),
                Arg::Uuid => value.as_str().is_some_and(|s| Uuid::parse_str(s).is_ok()),
            },
        };
        if !valid {
            return Err(RpcFailure::invalid("invalid arguments"));
        }
    }
    Ok(())
}

pub(super) async fn call(
    state: &AppState,
    authorization: &PrincipalAuthorization,
    name: &str,
    arguments: Value,
) -> Result<Value, RpcFailure> {
    let tool = select(name, authorization)?;
    admit(tool, &arguments)?;
    let mut payload = tool.operation.execute(state, authorization, arguments).await?;
    redact_references(&mut payload);
    Ok(
        json!({"content": [{"type": "text", "text": payload.to_string()}], "structuredContent": payload, "isError": false}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn authorization(permissions: &[&str]) -> PrincipalAuthorization {
        PrincipalAuthorization {
            principal_id: Uuid::nil(),
            role: None,
            permissions: permissions.iter().map(|value| (*value).to_owned()).collect(),
            evidence_revision: 0,
            subject: "mcp-test".to_owned(),
            display_name: "MCP test".to_owned(),
            execution_authority: crate::auth::principal::ExecutionAuthority::Principal,
        }
    }

    #[test]
    fn native_catalog_uses_effective_permissions_not_role_labels() {
        assert_eq!(catalog(&authorization(&[])), Vec::<serde_json::Value>::new());
        let tools = catalog(&authorization(&["runs.read"]));
        assert_eq!(tools.len(), 3);
        assert!(tools.iter().all(|tool| tool["name"].as_str().unwrap().starts_with("runs_")));
        let tools = catalog(&authorization(&["runs.start"]));
        assert_eq!(tools.len(), 7);
        assert!(tools.iter().any(|tool| tool["name"] == "templates_list"));
        assert!(tools.iter().all(|tool| tool["name"] != "templates_get"));
    }

    #[test]
    fn source_metadata_never_returns_connection_configuration() {
        let item = json!({"name": "directory", "config": {"password": "private"}});
        assert_eq!(source_metadata(item.clone()), json!({"name": "directory"}));
        assert_eq!(source_metadata(json!([item])), json!([{"name": "directory"}]));
    }

    #[test]
    fn native_payload_hides_nested_secret_references() {
        let mut payload =
            json!({"body":{"nodes":[{"inputs":{"credential":"secret://private-name"}}]}});
        redact_references(&mut payload);
        assert_eq!(payload["body"]["nodes"][0]["inputs"]["credential"], "[redacted]");
    }

    #[test]
    fn process_start_requires_permissions_from_the_token_snapshot() {
        let body = json!({"nodes": [{"action": "access.grant"}]});
        assert!(!crate::access::process::actor_can_continue(
            &authorization(&["runs.start"]),
            &body,
        ));
        assert!(crate::access::process::actor_can_continue(
            &authorization(&["runs.start", "access.manage"]),
            &body,
        ));
    }

    #[test]
    fn parent_without_access_nodes_does_not_hide_privileged_descendants() {
        let body = json!({"nodes": [{"type": "subflow", "id": "child"}]});
        let manifest = json!({"subflows": {"child": {
            "body": {"nodes": [{"action": "access.grant"}]},
            "execution_manifest": {"subflows": {}}
        }}});
        assert!(!crate::access::process::actor_can_start_pinned_tree(
            &authorization(&["runs.start"]),
            &body,
            &manifest,
        ));
        assert!(crate::access::process::actor_can_start_pinned_tree(
            &authorization(&["runs.start", "access.manage"]),
            &body,
            &manifest,
        ));
        let selector_manifest = json!({"subflows": {"child": {
            "body": {"nodes": [{"action": "access.resolve_account", "inputs": {
                "selector": {"kind": "external"}
            }}]},
            "execution_manifest": {"subflows": {}}
        }}});
        assert!(!crate::access::process::actor_can_start_pinned_tree(
            &authorization(&["runs.start", "access.manage"]),
            &body,
            &selector_manifest,
        ));
        assert!(crate::access::process::actor_can_start_pinned_tree(
            &authorization(&["runs.start", "access.manage", "sources.manage"]),
            &body,
            &selector_manifest,
        ));
    }

    #[test]
    fn registry_input_admission_checks_credential_permissions() {
        for (format, permission) in [
            ("urm-person-id", "people.read"),
            ("urm-account-id", "people.read"),
            ("urm-group-id", "access.manage"),
        ] {
            let schema = json!({"type": "object", "properties": {
                "subject": {"type": "string", "format": format}
            }});
            let values = serde_json::Map::from_iter([(
                "subject".to_owned(),
                json!(Uuid::new_v4().to_string()),
            )]);
            assert!(
                crate::people::require_registry_input_permissions(
                    &authorization(&["runs.start"]),
                    &schema,
                    &values,
                )
                .is_err()
            );
            assert!(
                crate::people::require_registry_input_permissions(
                    &authorization(&["runs.start", permission]),
                    &schema,
                    &values,
                )
                .is_ok()
            );
        }
    }
}

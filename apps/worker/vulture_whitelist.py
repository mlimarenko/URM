# Vulture не видит использование через Pydantic и http.server: они находят
# эти имена по интерфейсу базового класса, а не по прямой ссылке в коде.
# Файл не исполняется — только даёт vulture ложные «использования».

from urm_worker.config import WorkerConfig

# Pydantic invokes this one model_validator through its schema, not a direct
# call. test_parsed_rule_rejects_missing_or_unused_smtp proves it runs.
from urm_worker.graph import Graph, NotificationRule

_ = NotificationRule._check_delivery_targets
# API reads preflight checks from the frozen body; the worker decodes them only
# because it shares the same graph document.
_graph: Graph
_graph.launch_checks

WorkerConfig.model_config

from http.server import BaseHTTPRequestHandler, HTTPServer

_handler: BaseHTTPRequestHandler
_handler.server_version
_handler.protocol_version
_handler.do_GET
_handler.log_message

_server: HTTPServer
_server.daemon_threads

# Тело внутреннего запроса логов шага собирается Pydantic-моделями: поля
# читает сериализатор, а не код.
from urm_worker.run_contract import CapturedToolArtifact, StepLogBatch, StepLogLine, ToolResultInput

StepLogLine.seq
StepLogBatch.lines
# Валидатор инвариантов записи результата вызывает pydantic по декоратору
# ``@model_validator``, а не прямой код.
ToolResultInput._check_invariants
# Pydantic вызывает callback по @model_validator; отказ невалидного suppression
# через model_validate проверяет test_log_suppression_validator_is_called_by_pydantic.
_ = StepLogLine._check_suppression
# Base64 читает Pydantic model_dump при доставке, затем Rust ArtifactInput;
# byte-exact путь покрыт test_tool_artifacts.py и API roundtrip-тестом.
CapturedToolArtifact.content_base64

# Точку входа воркфлоу вызывает Temporal по декоратору @workflow.run.
from urm_worker.workflows import AccessExpiryTimer, GrantLifecycle, SyncRequests

_workflow_run = AccessExpiryTimer.run
_grant_lifecycle_run = GrantLifecycle.run
_sync_requests_run = SyncRequests.run

# SDK плагина: весь этот публичный интерфейс существует, чтобы его
# использовали авторы плагинов (подклассы Provider, обработчики @action) и
# тесты — vulture видит только src, не tests и не будущие плагин-пакеты.
from urm_worker.plugins.actions import ActionSpec
from urm_worker.plugins.capabilities import Provider
from urm_worker.plugins.context import (
    SECRET_REF_SCHEME,
    ActionContext,
    SecretRef,
    secret_ref,
    secret_ref_name,
)
from urm_worker.plugins.manifest import PluginManifest
from urm_worker.plugins.identity import _SourceOnlyLoader

# SourceLoader.exec_module вызывает override через интерфейс importlib.
_SourceOnlyLoader.get_code

_action_spec: ActionSpec
_action_spec.invoke

_provider: Provider
_provider.kind
_provider.config_schema
_provider.capabilities

_action_context: ActionContext
_action_context.idempotency_key
_action_context.secret
# Installed urm-access consumes the activity callback; vulture scans src, not plugins.
_action_context.access_action
# Installed urm-access consumes resolution; vulture intentionally excludes plugins.
_action_context.account_resolution
# Installed urm-resource-operations consumes managed execution; src assigns the
# bound callback in template_activities, plugins are outside vulture's scan.
_action_context.resource_operation

from urm_worker.resource_operation_contract import ResourceOperationStart

# Pydantic validates the bound operation identity before the activity returns it.
_ = ResourceOperationStart.wrapper_identity

# Pydantic serializes frozen receipt fields to process outputs; exact wire is tested.
from urm_worker.access_contract import AccessActionResult, AccessGrantReceipt

_access_grant: AccessGrantReceipt
_access_grant.apply_state
_access_grant.ownership
_access_grant.expires_at
_access_grant.applied_at
_access_grant.revoked_at
_access_grant.membership_removed_at
_access_grant.reason_code

# Canonical UUID outputs serialize through Pydantic; resolution tests prove both fields.
from urm_worker.access_contract import AccountResolutionResult, ResolvedAccount

_resolved_account: ResolvedAccount
_resolved_account.person_id
_resolved_account.account_id
# Pydantic invokes these callbacks; test_receipt_rejects_inconsistent_effect_evidence
# and test_resolution_receipt_requires_same_source prove both run through model validation.
_ = (AccessActionResult.consistent_receipt, AccountResolutionResult.consistent_source)

_ = SECRET_REF_SCHEME
_secret_ref: SecretRef
_secret_ref = secret_ref("external-plugin-secret")
_ = secret_ref_name(str(_secret_ref))

_plugin_manifest: PluginManifest
_plugin_manifest.package

# Поля контракта синхронизации заполняются pydantic'ом из ответа API и
# читаются на стороне API, а не в коде воркера.
from urm_worker.sync_contract import (  # noqa: E402
    MailboxRecord,
    PendingSyncSource,
    SyncBatch,
    SyncRequestResult,
    SyncResult,
)

_sync_batch: SyncBatch
_sync_batch.accounts

# Ящик собирается из ответа плагина и едет в API через `model_dump`, поэтому
# в коде воркера его поля по имени не читаются.
_mailbox_record: MailboxRecord
_mailbox_record.external_id
_mailbox_record.address
_mailbox_record.enabled
_mailbox_record.quota_bytes
_mailbox_record.used_bytes

_sync_result: SyncResult
_sync_result.accounts

# Поля заявки «синхронизировать сейчас» заполняются pydantic'ом из ответа API
# и читаются через атрибуты в разборе, а не по прямой ссылке.
_pending_sync_source: PendingSyncSource
_pending_sync_source.sync_requested_at

_sync_request_result: SyncRequestResult
_sync_request_result.triggered
_sync_request_result.skipped
_sync_request_result.failed

# API populates the directory source kind; the activity uses its pinned config.
from urm_worker.grant_contract import PendingGrantWrite  # noqa: E402

# These counters are serialized in the workflow result and read by API/UI.
from urm_worker.grant_contract import GrantLifecycleResult  # noqa: E402

_grant_lifecycle_result: GrantLifecycleResult
_grant_lifecycle_result.preparation_failed
_grant_lifecycle_result.apply_failed
_grant_lifecycle_result.remove_failed

# Один доступ к записи в каталог: адрес и имя группы читает activity, а не
# модуль контракта.
_pending_grant_write: PendingGrantWrite
_pending_grant_write.source_kind
_pending_grant_write.member_dn
_pending_grant_write.group_dn

# Поля отчёта о запуске заполняются pydantic'ом при конструировании и едут
# наверх через `model_dump`, а не читаются по имени в коде воркера.
from urm_worker.run_contract import RunReport  # noqa: E402

_run_report: RunReport
_run_report.temporal_workflow_id
_run_report.temporal_run_id
_run_report.workflow_type
_run_report.source_id
_run_report.status
_run_report.started_at
_run_report.finished_at
_run_report.error
# Поля прогона из шаблона заполняются pydantic'ом и читаются API/тестами, а не
# кодом воркера по имени.
_run_report.is_dry_run
_run_report.template_name
_run_report.template_revision
_run_report.schedule_id
# Pydantic serializes request provenance for the API identity check; the exact
# wire payload is covered by test_run_reporting.py, not read by worker code.
_ = _run_report.template_run_request_id
# Pydantic calls the provenance validator during report decoding.
_run_report._request_provenance

# Воркфлоу запуска шаблона вызывает Temporal по декоратору @workflow.run, а не
# код воркера по имени.
from urm_worker.run_template import RunTemplate  # noqa: E402
from urm_worker.workflows import DrainTemplateRuns  # noqa: E402

_run_template = RunTemplate.run
_drain_template_runs = DrainTemplateRuns.run

# Сигналы управления запуском Temporal вызывает по декоратору @workflow.signal,
# а не код воркера по имени.
_run_template_cancel = RunTemplate.cancel
# Temporal dispatches the revision-only signal by its registered method name.
_run_template_form_changed = RunTemplate.form_changed

# Контракт запуска шаблона: поля моделей заполняются pydantic'ом при
# конструировании и едут наверх через конвертер, а не читаются по имени в src.
from urm_worker.template_contract import (  # noqa: E402
    CatalogFormOrigin,
    ExecuteActionInput,
    ExecuteActionResult,
    ExpressionEngineVersion,
    LaunchFormProperty,
    LaunchFormSchema,
    PinnedExecutionManifest,
    RunDecisionState,
    RunTemplateInput,
    RunTemplateResult,
    RunTemplateSnapshot,
    StepTrace,
    SubflowPin,
    TemplateRunStartResult,
)

_execute_action_input: ExecuteActionInput
_execute_action_input.action
_execute_action_input.inputs

# Снимок версии: поля заполняет pydantic при сборке и читает воркфлоу/API.
_pinned_manifest: PinnedExecutionManifest
# Pydantic invokes the model field validator during wire decoding.
_pinned_manifest._unique_sorted_actions
# Pydantic validates and serializes frozen origins; activities use the frozen
# schemas, not these catalog provenance fields, to execute a form.
_pinned_manifest._matching_form_origins
_pinned_manifest.launch_form_origin
_catalog_form_origin: CatalogFormOrigin
_catalog_form_origin.revision

# Pydantic reads these schema fields through model_dump and invokes these
# decorated validators during intake; vulture does not follow either mechanism.
_launch_form_property: LaunchFormProperty
_launch_form_property.title
_launch_form_property._no_null_constraints
_launch_form_property._canonical
_launch_form_schema: LaunchFormSchema
_launch_form_schema.title
_launch_form_schema.additional_properties
_launch_form_schema._string_description
_launch_form_schema._closed_object
_launch_form_schema._canonical

_expression_engine_version: ExpressionEngineVersion
_expression_engine_version.version
_expression_engine_version.filters

# Decision wait timestamps are recorded and rendered by the API; the workflow
# reads status/action/revision and never treats wall-clock fields as a decision.
_run_decision_state: RunDecisionState
_run_decision_state.opened_at
_run_decision_state.deadline_at

# The frozen child pin records the published template identity; the worker
# executes the pinned body/manifest and validates the id at intake only.
_subflow_pin: SubflowPin
_subflow_pin.template_id
# Pydantic invokes the frozen-child contract validator during manifest decoding.
_subflow_pin._frozen_child_contract

_run_template_snapshot: RunTemplateSnapshot
_run_template_snapshot.template_run_request_id
_run_template_snapshot.graph
_run_template_snapshot.execution_manifest
# Pydantic calls these validators when decoding request-owned snapshots and
# workflow input; the manifest and replay boundary tests exercise rejection.
_run_template_snapshot._validate_execution
_ = RunTemplateInput._matching_request_snapshot
_run_template_snapshot.expression_engine
_run_template_snapshot.install_vars

_run_template_input.snapshot

_execute_action_result: ExecuteActionResult
_execute_action_result.detail
_execute_action_result.outputs

_run_template_input: RunTemplateInput
_run_template_input.template_name
_run_template_input.template_revision
_run_template_input.variables
_run_template_input.schedule_id

_step_trace: StepTrace
_step_trace.node_id
_step_trace.node_type
_step_trace.status
_step_trace.detail

_run_template_result: RunTemplateResult
_run_template_result.status
_run_template_result.trace

_template_run_start_result: TemplateRunStartResult
_template_run_start_result.already_started

# Жизненный цикл создания учёток: модели и activity-методы заполняются
# pydantic'ом и вызываются Temporal по декоратору, прямых ссылок в модулях нет.
from urm_worker.people_contract import (  # noqa: E402
    PendingPersonCreate,
    PersonCreateReport,
)
from urm_worker.people_lifecycle import PeopleCreateActivities  # noqa: E402
from urm_worker.workflows import PeopleCreate  # noqa: E402

_people_create_activities: PeopleCreateActivities
_people_create_activities.apply_pending_people_creates

_pending_person_create: PendingPersonCreate
_pending_person_create.request_id
_person_create_report: PersonCreateReport
_person_create_report.request_id
_person_create_report.state

_people_create_run = PeopleCreate.run

# Расписания шаблона: activities вызывает Temporal по декоратору @activity.defn,
# а воркфлоу — по @workflow.run; модели заполняет pydantic и читают API/тесты.
from urm_worker.template_schedule_contract import (  # noqa: E402
    ScheduledTemplateRunRequest,
    TemplateScheduleReconcileResult,
    TemplateScheduleRecord,
)
from urm_worker.template_schedules import TemplateScheduleActivities  # noqa: E402
from urm_worker.workflows import (  # noqa: E402
    ReconcileTemplateSchedules,
    ScheduledTemplateRun,
)

_template_schedule_record: TemplateScheduleRecord
_template_schedule_record.id
_template_schedule_record.template_name
_template_schedule_record.every_seconds
_template_schedule_record.enabled

_scheduled_template_run_request: ScheduledTemplateRunRequest
_scheduled_template_run_request.schedule_id
_scheduled_template_run_request.fire_key

_template_schedule_reconcile_result: TemplateScheduleReconcileResult
_template_schedule_reconcile_result.created
_template_schedule_reconcile_result.updated
_template_schedule_reconcile_result.paused
_template_schedule_reconcile_result.unpaused
_template_schedule_reconcile_result.deleted
_template_schedule_reconcile_result.failed

_template_schedule_activities: TemplateScheduleActivities
_template_schedule_activities.request_scheduled_template_run
_template_schedule_activities.apply_template_schedule_reconcile

_scheduled_template_run = ScheduledTemplateRun.run
_reconcile_template_schedules = ReconcileTemplateSchedules.run

# Отключение человека: поля заявки заполняет pydantic из ответа API, а часть из
# них читает портал, а не код воркера; activity-методы вызывает Temporal по
# декоратору, воркфлоу — по @workflow.run.
from urm_worker.person_offboarding import PersonOffboardingActivities  # noqa: E402
from urm_worker.person_offboarding_contract import PendingOffboarding  # noqa: E402
from urm_worker.workflows import DrainPersonOffboarding, PersonOffboarding  # noqa: E402

_pending_offboarding: PendingOffboarding
_pending_offboarding.person_id
_pending_offboarding.display_name
_pending_offboarding.reason

_offboarding_activities: PersonOffboardingActivities
_offboarding_activities.check_access
_offboarding_activities.disable_mailboxes

_person_offboarding = PersonOffboarding.run
_drain_person_offboarding = DrainPersonOffboarding.run

# Движок выражений и модель графа обслуживают интерпретатор следующего шага
# формата: в src прямых ссылок ещё нет, а поля узлов и рёбер заполняет pydantic
# из JSON и читает интерпретатор, а не сам модуль модели.
from urm_worker.expressions import ExpressionEngine
from urm_worker.graph import (  # noqa: E402
    ActionNode,
    ApprovalNode,
    Edge,
    FormNode,
    Graph,
    NotificationRecipients,
    NotificationRule,
    NodeUi,
    RetrySpec,
    SubflowNode,
    WaitNode,
)

_expression_engine: ExpressionEngine
_expression_engine.condition

_edge: Edge
_edge.when

_graph: Graph
_graph.schema_version
_graph._validate_structure

# Pydantic invokes these validators; graph parity and timeout boundary tests
# cover them without calling the decorated methods directly.
_ = FormNode._inline_schema
_ = FormNode._positive_literal_timeout

# Pydantic invokes the boundary validator; plaintext rejection is covered by HTTP tests.
from urm_worker.template_activities import _RunFormState  # noqa: E402

_ = _RunFormState._safe_values

# Pydantic calls both decorated validators when Graph.model_validate parses
# notification metadata; shared graph_diagnostics parity fixtures exercise UUID
# deduplication and the no-audience rejection, not direct method calls. The
# ``_ =`` binding keeps each reference a statement with an effect, so Sonar
# (python:S905) does not read the vulture entry as a no-op expression.
_ = NotificationRecipients._unique
_ = NotificationRecipients._needs_an_audience

# These fields travel in the immutable snapshot through Pydantic model_dump_json;
# terminal delivery belongs to the API, not a worker command. The maximal Unicode
# snapshot test proves transport preservation; graph parity tests reject invalid
# events, subjects and channels before execution. They are not unused actions.
_notification_rule: NotificationRule
_notification_rule.event
_notification_rule.subject
_notification_rule.channels

_retry_spec: RetrySpec
_retry_spec.attempts
_retry_spec.backoff

# Визуальная позиция узла — только для редактора: воркер несёт её через
# pydantic и при исполнении не читает.
_node_ui: NodeUi
_node_ui.x
_node_ui.y

_action_node: ActionNode
_action_node.on_fail
_action_node.retry

_wait_node: WaitNode
_wait_node.until
_wait_node.ui

_subflow_node: SubflowNode
_subflow_node.template

_approval_node: ApprovalNode
_approval_node.assignees
_approval_node.timeout

# Temporal worker собирает цепочку интерсепторов сам: метод ниже вызывается
# SDK при старте воркера, а не прямой ссылкой в коде.
from urm_worker.metrics import MetricsInterceptor

_interceptor: MetricsInterceptor
_interceptor.intercept_activity

# Pydantic invokes these validators during decoding; access plugin consumes the
# single-grant result outside the src tree.
from urm_worker.access_contract import ExternalSelector, SingleGrantActionResult
from urm_worker.grant_contract import PendingGrantWrite
from urm_worker.graph import ResourceContextAcceptance, ResourceContextBindings, ResourceLaunchContract
from urm_worker.internal_api import ResourceOperationCompletion
from urm_worker.plugins.capabilities import MembershipWriteRequest

_ = ExternalSelector.canonical_identity
_ = ResolvedAccount.canonical_identity
_ = SingleGrantActionResult.complete_effect
_ = PendingGrantWrite.validate_source_uuid_encoding
_ = PendingGrantWrite.validate_membership
_ = ResourceContextAcceptance._resource_name
_ = ResourceContextBindings._distinct
_ = ResourceLaunchContract._unique_declarations
_ = Graph._resource_context_not_null
_ = ResourceOperationCompletion.coherent_outcome
_ = PendingPersonCreate.canonical_id
_ = MembershipWriteRequest.validate_targets

# Pydantic validates these resource contracts and serializes their fields for
# the API and plugin manifests. The planner is also consumed by plugin tests.
from urm_worker.plugins.resources import (
    ResourceDestination,
    ResourceError,
    ResourceExecutionReceipt,
    ResourceFreshness,
    ResourceOperationIntent,
    ResourceOperationSpec,
    ResourcePlan,
    ResourcePlanChange,
    ResourceProviderSpec,
    ResourceReadCapabilities,
    materialize_resource_intent,
)

_ = ResourceReadCapabilities.search_requires_list
_ = ResourceOperationSpec.access_owner
_ = ResourceOperationSpec.write_channels
_ = ResourceProviderSpec.exact_version
_ = ResourceProviderSpec.unique_types
_ = ResourceDestination.named
_ = ResourceFreshness.utc_timestamp
_ = ResourceFreshness.ordered_times
_ = ResourceOperationIntent.separate_secrets
_ = ResourceExecutionReceipt.consistent_resource
_ = materialize_resource_intent
_resource_operation_spec: ResourceOperationSpec
_resource_operation_spec.permission
_resource_operation_spec.idempotency
_resource_plan: ResourcePlan
_resource_plan.allowed_attributes
_resource_plan.serialization
_resource_plan.initial_account_state
_resource_plan_change: ResourcePlanChange
_resource_plan_change.before
_resource_plan_change.after
# The documented plugin SDK exposes retryable to external consumers.
_resource_error: ResourceError
_resource_error.retryable
# The resource-operations plugin consumes the activity-installed callback.
_action_context.resource_plan

# Pydantic serializes sync records to the API and validates snapshot uniqueness.
from urm_worker.sync_contract import AccountRecord, MembershipRecord

_account_record: AccountRecord
_account_record.manager_external_id
_membership_record: MembershipRecord
_membership_record.account_external_id
_membership_record.group_external_id
_ = SyncBatch.unique_objects

# event-driven workers, Temporal signals/interceptors & unit-tested schedules.
from urm_worker.health import HEALTH_PATHS
from urm_worker.people_lifecycle import reconcile_people_create_schedule
from urm_worker.person_offboarding import reconcile_offboarding_schedule
from urm_worker.resource_operation_runs import reconcile_resource_operation_schedule
from urm_worker.resource_reads import reconcile_resource_read_schedule
from urm_worker.run_template import RunTemplate
from urm_worker.sync import reconcile_sync_request_schedule
from urm_worker.template_activities import reconcile_template_run_drain_schedule
from urm_worker.template_schedules import reconcile_template_schedule_reconcile_schedule
from urm_worker.temporal import workflow_worker
from urm_worker.worker_capacity import ActivityCapacity, _CapacityInbound

_ = HEALTH_PATHS
_ = RunTemplate.decision_changed
_ = workflow_worker
_ = ActivityCapacity.intercept_workflow
_ = _CapacityInbound.workflow_interceptor_class
_ = reconcile_people_create_schedule
_ = reconcile_offboarding_schedule
_ = reconcile_resource_operation_schedule
_ = reconcile_resource_read_schedule
_ = reconcile_sync_request_schedule
_ = reconcile_template_run_drain_schedule
_ = reconcile_template_schedule_reconcile_schedule

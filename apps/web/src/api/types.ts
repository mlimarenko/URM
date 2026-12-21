import type { Components } from './generated/schema';
import type { ResourceLaunchContract } from './resource-types';

export type {
  ResourceBatchSelection,
  ResourceBatchRetryItem,
  ResourceBatchRetryInput,
  ResourceBatchOperationTicket,
  ResourceBatchAttempt,
  ResourceBatchItem,
  ResourceBatchRoundMember,
  ResourceBatchTicket,
} from './resource-batches';

export type Branding = Components['schemas']['Branding'];
export type BrandingInput = Components['schemas']['BrandingInput'];
export type NotificationItem = Components['schemas']['NotificationItem'];
export type NotificationList = Components['schemas']['NotificationList'];
export type NotificationRecipientList = Components['schemas']['NotificationRecipientList'];

// URM-STUB(api): все типы этого файла описывают реальные ответы бэкенда URM
// (раздел «Данные» ТЗ). Сейчас эти ответы отдаёт мок из src/mocks/*.
// При подключении настоящего API файл остаётся без изменений.

export type Permission =
  | 'people.read'
  | 'people.create'
  | 'people.manage'
  | 'people.approve'
  | 'access.read'
  | 'access.manage'
  | 'sources.manage'
  | 'secrets.manage'
  | 'templates.publish'
  | 'runs.start'
  | 'schedules.manage'
  | 'runs.read'
  | 'runs.cancel'
  | 'runs.decide'
  | 'runs.tools.cleanup'
  | 'runs.data.cleanup'
  | 'audit.read'
  | 'notifications.read'
  | 'settings.manage';

export interface Me {
  subject: string;
  display_name: string;
  role: string | null;
  permissions: string[];
}

export interface Page<T> {
  items: T[];
  total: number;
  limit: number;
  offset: number;
}

/** У аудита и отчётов конверт без limit/offset. */
export interface Collection<T> {
  items: T[];
  total: number;
}

export interface Principal {
  id?: string;
  subject: string;
  display_name: string;
}

export interface PersonSummary {
  id: string;
  display_name: string;
  primary_source_id: string;
  primary_source_name: string;
  created_at: string;
  retired_at: string | null;
  email?: string | null;
  login?: string | null;
  disabled?: boolean | null;
}

export interface PreflightIssue {
  field: string;
  code: string;
  message: string;
}

export interface PreflightResult {
  valid: boolean;
  issues: PreflightIssue[];
}

interface AccountGroupRef {
  id: string;
  external_id: string;
  locator_dn: string | null;
}

export interface Account {
  id: string;
  source_id: string;
  source_name: string;
  external_id: string;
  locator_dn: string | null;
  attributes: Record<string, unknown>;
  /** null = источник не сообщил возможности. Это не «ничего не умеет». */
  capabilities: Record<string, boolean> | null;
  management_available: boolean;
  management_unavailable_reason: string | null;
  groups: AccountGroupRef[];
  absent_since: string | null;
}

interface OffboardingState {
  id: string;
  state: 'pending' | 'running' | 'completed' | 'failed';
  run_id: string | null;
  created_at: string;
}

export interface PersonDetail {
  id: string;
  display_name: string;
  primary_source_id: string;
  primary_source_name: string;
  disabled?: boolean;
  created_at: string;
  accounts: Account[];
  retirement: {
    retired_at: string;
    retired_by_principal_id: string | null;
    reason: string | null;
    offboarding: OffboardingState | null;
  } | null;
}

export interface PersonCreateRequest {
  source_name: string;
  login: string;
  given_name: string;
  surname: string;
  mail: string;
  password?: string | undefined;
}

/**
 * Карточка заявки на создание: одна форма и для таблицы согласования
 * (`person_request`), и для прежних заявок `person_create_request`.
 */
export type PersonRequest = Components['schemas']['PersonRequest'];

export type GrantNoticePolicy = Components['schemas']['GrantNoticePolicy'];
export type GrantNoticeStage = Components['schemas']['GrantNoticeStage'];
export type GrantNoticeDeliveryPage = Components['schemas']['GrantNoticeDeliveryPage'];

export type AccessGrant = Components['schemas']['AccessGrantItem'];
export type AccessGrantReportItem = Components['schemas']['AccessGrantReportItem'];
export type AccessEntry = Components['schemas']['AccessEntry'];
export type AccessInventoryPage = Components['schemas']['AccessInventoryPage'];

export interface Source {
  name: string;
  kind: string;
  config: Record<string, unknown>;
  can_create_person: boolean;
  /** Включено — создание ждёт решения роли с правом people.approve. */
  requires_person_approval: boolean;
  sync_requested_at: string | null;
  created_at: string;
  updated_at: string;
  id: string;
}

export interface Provider extends Omit<Components['schemas']['ProviderSummary'], 'config_schema'> {
  config_schema: JsonSchema;
}

export type * from './resource-types';

interface JsonSchema {
  type?: string;
  title?: string;
  description?: string;
  required?: string[];
  properties?: Record<string, JsonSchema>;
  items?: JsonSchema;
  enum?: string[];
  default?: unknown;
  format?: string;
  writeOnly?: boolean;
  minimum?: number;
  maximum?: number;
  /** Metrics the provider reports for directory accounts of this source,
   * keyed by canonical account attribute. The provider owns the labels. */
  'x-urm-report-metrics'?: Record<string, { title?: string; description?: string }>;
}

export interface Secret {
  name: string;
  key_version: number;
  created_at: string;
}

export type FormSummary = Components['schemas']['FormSummary'];
export type RunToolResultPage = Components['schemas']['RunToolResultPage'];
export type RunToolResultSummary = Components['schemas']['RunToolResultSummary'];
export type FormDetail = Components['schemas']['FormDetail'];

export type TemplateListItem = Components['schemas']['TemplateSummary'] & {
  resource_context?: ResourceLaunchContract | null;
};

export interface Template {
  name: string;
  revision: number;
  published: boolean;
  body: ProcessBody;
  updated_at: string;
  execution_manifest: Components['schemas']['TemplateDetail']['execution_manifest'];
}

type NodeType =
  'action' | 'condition' | 'wait' | 'set' | 'subflow' | 'approval' | 'form' | 'parallel' | 'join';

export interface ProcessNode {
  id: string;
  type: NodeType;
  /** Человекочитаемое имя: 1..160 кодовых точек, без управляющих символов. */
  name?: string | undefined;
  action?: string;
  inputs?: Record<string, unknown>;
  on_fail?: 'rollback' | 'pause' | 'continue' | 'fail';
  retry?: { attempts?: number; backoff?: string | null };
  until?: string;
  values?: Record<string, unknown>;
  template?: string;
  assignees?: string;
  form?: LaunchForm;
  prefill?: RunVariables;
  checks?: FormCheckDeclaration[];
  timeout?: string;
  wait_for?: 'all';
  ui?: { x: number; y: number };
}

export interface ProcessEdge {
  from: string;
  to: string | null;
  when?: string;
}

export type LaunchForm =
  { kind: 'inline'; schema: Record<string, unknown> } | { kind: 'catalog'; name: string };

export type RunVariables = Record<string, string | number | boolean | string[]>;

interface FormCheckDeclaration {
  id: string;
  action: string;
  inputs?: Record<string, unknown>;
  when?: string;
}

/** Каналы доставки правила. Порядок фиксирован: portal, затем smtp. */
export type NotificationChannel = 'portal' | 'smtp';

export interface ProcessNotificationRule {
  id: string;
  event: 'run.succeeded' | 'run.failed' | 'run.canceled';
  subject: string;
  body: string;
  recipients?: { initiator?: boolean; principal_ids?: string[] };
  channels?: NotificationChannel[];
  /**
   * Явный транспорт SMTP. Присутствует только когда выбран канал `smtp`; при
   * выключенном канале ключа нет — иначе он остался бы проигнорированным.
   */
  smtp?: { source_id: string; recipients: string[] };
}

export interface ProcessBody {
  schema_version: 1;
  launch_form?: LaunchForm;
  outputs?: Record<string, unknown>;
  outputs_schema?: Record<string, unknown>;
  notifications?: ProcessNotificationRule[];
  start: string;
  nodes: ProcessNode[];
  edges: ProcessEdge[];
}

export interface Violation {
  node_id?: string | null;
  code: string;
  /** JSON Pointer */
  path: string;
  message: string;
}

export interface ValidationError {
  violations: Violation[];
  message: string;
}

export interface RunForm {
  state: 'ready';
  revision: number;
  schema: Record<string, unknown>;
  resource_context?: ResourceLaunchContract | null;
}

export type RunStatus = 'running' | 'succeeded' | 'failed' | 'canceled';

export interface RunSummary {
  id: string;
  workflow_type: string;
  template_name: string | null;
  template_revision: number | null;
  schedule_id: string | null;
  is_dry_run: boolean;
  source_id: string | null;
  source_name: string | null;
  status: RunStatus;
  started_at: string;
  finished_at: string | null;
  error: string | null;
  payload_cleaned_at: string | null;
  payload_cleanup_available: boolean;
  payload_cleanup_unavailable_reason: Components['schemas']['RunSummary']['payload_cleanup_unavailable_reason'];
  cancel_requested_at: string | null;
  cancel_requested_by: { subject: string; display_name: string } | null;
  temporal_workflow_id: string;
  temporal_run_id: string;
  template_run_request_id: string | null;
}

export type RunStep = Components['schemas']['RunStepSummary'];
export type RunFormWait = Components['schemas']['FormWait'];
export type RunFormSubmission = Components['schemas']['SubmitInput'];

/* ----------------------------- Решения запуска ----------------------------- */

/**
 * Ожидание approval/pause-узла. Контракт API ещё не сгенерирован в
 * `generated/schema.ts`, поэтому тип описан здесь же — единственным местом
 * сетевой модели; при появлении схемы он станет её алиасом.
 */
export type RunDecisionKind = 'approval' | 'pause';
export type RunDecisionStatus = 'waiting' | 'decided' | 'completed' | 'canceled' | 'expired';
export type RunDecisionAction = 'approve' | 'reject' | 'resume' | 'skip';

export interface RunDecision {
  wait_id: string;
  run_id: string;
  node_id: string;
  occurrence: number;
  kind: RunDecisionKind;
  status: RunDecisionStatus;
  revision: number;
  action: RunDecisionAction | null;
  opened_at: string;
  deadline_at: string | null;
  /**
   * Что сервер разрешает именно этому человеку. Строки не сужаются на проводе:
   * незнакомое действие игнорируется, а не выдаётся за доступное.
   */
  allowed_actions: string[];
}

export interface RunDecisionList {
  items: RunDecision[];
}

export interface RunDecisionSubmission {
  /** Идемпотентность попытки: повтор с тем же id не создаёт второе решение. */
  decision_id: string;
  expected_revision: number;
  action: RunDecisionAction;
}

export interface RunDetail {
  run: RunSummary;
  steps: RunStep[];
}

export interface RunGraph {
  body: ProcessBody;
}

/** Одна строка лога одной попытки шага: seq монотонен в пределах попытки. */
export type RunStepLogItem = Components['schemas']['RunStepLogItem'];

/** Страница лога попытки с курсором последней строки; пустая страница сохраняет курсор. */
export type RunStepLogPage = Components['schemas']['RunStepLogPage'];

export interface Schedule {
  id: string;
  template_name: string;
  every_seconds: number;
  variables: RunVariables;
  enabled: boolean;
  created_by: string | null;
  last_run: { id: string; status: RunStatus; started_at: string } | null;
  created_at: string;
  updated_at: string;
}

export interface DeadAccount {
  account_id: string;
  login: string;
  external_id: string;
  display_name: string | null;
  person_id: string | null;
  person_name: string | null;
  source_id: string;
  source_name: string;
  last_login_at: string | null;
  days_inactive: number | null;
  never_logged_in: boolean;
  /** Canonical directory metrics; `null` means the source did not report the
   * value (or reported one that does not parse), never an inferred one. */
  password_changed_at?: string | null;
  account_expires_at?: string | null;
  locked_at?: string | null;
  bad_password_count?: number | null;
  password_must_change?: boolean | null;
}

export interface AuditEvent {
  id: string;
  grant_id?: string | null;
  run_id?: string | null;
  action: string;
  target: string;
  occurred_at: string;
  /** null: system event or deleted principal */
  actor: { subject: string; display_name: string } | null;
}

export interface GroupRoleMapping {
  group_name: string;
  role: string;
}

export interface RoleDefinition {
  name: string;
  permissions: string[];
  builtin: boolean;
}

export interface VersionInfo {
  name: string;
  version: string;
  revision: string | null;
  built_at: string | null;
}

export type DirectoryGroup = Components['schemas']['SourceGroupSummary'];

export type ActionDefinition = Components['schemas']['ActionSummary'];

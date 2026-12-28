// Сопоставление кодов бэкенда с ключами i18n/messages.ts и метаданными
// сервисов источников. Неизвестные коды остаются как есть.
import { translate, type MessageKey } from '@/i18n/messages';
import type { Language } from '@/i18n/context';
import type { AccessGrant, AccessGrantReportItem, ProcessNode, RunStatus } from '@/api/types';
import { servicePresentation } from '@/lib/source-presentation';

/** Wire identifiers may match Object.prototype names; only our own entries are translations. */
function ownEntry<T>(dictionary: Readonly<Record<string, T>>, code: string): T | undefined {
  return Object.hasOwn(dictionary, code) ? dictionary[code] : undefined;
}

const WORKFLOW_TYPE_KEYS: Record<string, MessageKey> = {
  'urm.run-template': 'workflowRunTemplate',
  'urm.run-scheduled-template': 'workflowRunScheduledTemplate',
  'urm.sync-source': 'workflowSyncSource',
  'urm.person-offboarding': 'workflowPersonOffboarding',
  'urm.people-create': 'workflowPeopleCreate',
  'urm.grant-lifecycle': 'workflowGrantLifecycle',
  'urm.access-expiry-timer': 'workflowAccessExpiryTimer',
};

export function workflowTypeLabel(type: string, language: Language = 'ru'): string {
  const key = ownEntry(WORKFLOW_TYPE_KEYS, type);
  return key ? translate(key, language) : type;
}

export function workflowTypeOptions(language: Language): { value: string; label: string }[] {
  return Object.entries(WORKFLOW_TYPE_KEYS).map(([value, key]) => ({
    value,
    label: translate(key, language),
  }));
}

export function sourceTypeLabel(kind: string, language: Language, schemaTitle?: string): string {
  const service = servicePresentation(kind);
  if (service) return service.title[language];
  const title = schemaTitle?.trim();
  if (title?.length) return title;
  return kind;
}

export function sourceTypeHint(kind: string, language: Language, description?: string): string {
  const service = servicePresentation(kind);
  if (service) return service.description[language];
  const hint = description?.trim();
  if (hint?.length) return hint;
  return translate('sourceCustomHint', language);
}

const RUN_STATUS_KEYS: Record<RunStatus, MessageKey> = {
  running: 'runStatusRunning',
  succeeded: 'runStatusSucceeded',
  failed: 'runStatusFailed',
  canceled: 'runStatusCanceled',
};

export function runStatusLabel(status: string, language: Language = 'ru'): string {
  const key = ownEntry(RUN_STATUS_KEYS, status);
  return key ? translate(key, language) : translate('runStatusUnknown', language);
}

const STEP_STATUS_KEYS: Record<string, MessageKey> = {
  planned: 'stepStatusPlanned',
  running: 'stepStatusRunning',
  succeeded: 'stepStatusSucceeded',
  failed: 'stepStatusFailed',
};

export function stepStatusLabel(status: string, language: Language = 'ru'): string {
  const key = ownEntry(STEP_STATUS_KEYS, status);
  return key ? translate(key, language) : translate('stepStatusUnknown', language);
}

const COMPENSATION_STATUS_KEYS: Record<string, MessageKey> = {
  planned: 'runCompensationNotStarted',
  running: 'runCompensationInProgress',
  succeeded: 'runCompensationRestored',
  failed: 'runCompensationFailed',
};

/**
 * Исход шага фазы `compensation`: «выполнено» здесь означает только откат,
 * а не успех действия, поэтому подписи отличаются от `stepStatusLabel`.
 */
export function compensationStatusLabel(status: string, language: Language = 'ru'): string {
  const key = ownEntry(COMPENSATION_STATUS_KEYS, status);
  return key ? translate(key, language) : translate('runCompensationUnconfirmed', language);
}

const GRANT_STATE_KEYS: Record<string, MessageKey> = {
  active: 'grantStateActive',
  expired: 'grantStateExpired',
  revoked: 'grantStateRevoked',
};

export function grantStateLabel(state: string, language: Language = 'ru'): string {
  const key = ownEntry(GRANT_STATE_KEYS, state);
  return key ? translate(key, language) : translate('unknown', language);
}

// Состояния заявки на создание — словарь пяти значений `person_request.state`.
// Незнакомый код показываем как «неизвестно», а не прячем.
const PERSON_REQUEST_STATE_KEYS: Record<string, MessageKey> = {
  pending_approval: 'requestStatePendingApproval',
  approved: 'requestStateApproved',
  created: 'requestStateCreated',
  rejected: 'requestStateRejected',
  failed: 'requestStateFailed',
};

export function personRequestStateLabel(state: string, language: Language = 'ru'): string {
  const key = ownEntry(PERSON_REQUEST_STATE_KEYS, state);
  return key ? translate(key, language) : translate('unknown', language);
}

const NODE_TYPE_KEYS: Record<ProcessNode['type'], MessageKey> = {
  action: 'nodeAction',
  condition: 'nodeCondition',
  wait: 'nodeWait',
  set: 'nodeSet',
  subflow: 'nodeSubflow',
  approval: 'nodeApproval',
  form: 'nodeForm',
  parallel: 'nodeParallel',
  join: 'nodeJoin',
};

export function nodeTypeLabel(type: string, language: Language = 'ru'): string {
  const key = ownEntry(NODE_TYPE_KEYS, type);
  return key ? translate(key, language) : type;
}

// Коды возможностей учётки открытые: провайдер объявляет свои. Известные
// переводим, незнакомые показываем кодом — честнее, чем прятать.
const CAPABILITY_KEYS: Record<string, MessageKey> = {
  create_user: 'capabilityCreateUser',
  add_to_groups: 'capabilityAddToGroups',
  remove_from_groups: 'capabilityRemoveFromGroups',
  disable: 'capabilityDisable',
  disable_user: 'capabilityDisable',
  enable: 'capabilityEnable',
  move_user: 'capabilityMoveUser',
  reset_password: 'capabilityResetPassword',
  set_password: 'capabilitySetPassword',
  unlock_user: 'capabilityUnlockUser',
};

export function capabilityLabel(name: string, language: Language = 'ru'): string {
  const key = ownEntry(CAPABILITY_KEYS, name);
  return key ? translate(key, language) : name;
}

const ON_FAIL_KEYS: Record<string, MessageKey> = {
  rollback: 'onFailRollback',
  pause: 'onFailPause',
  continue: 'onFailContinue',
  fail: 'onFailFail',
};

export function onFailLabel(value: string, language: Language = 'ru'): string {
  const key = ownEntry(ON_FAIL_KEYS, value);
  return key ? translate(key, language) : value;
}

const GRAPH_DIAGNOSTIC_KEYS: Record<string, MessageKey> = {
  body_not_object: 'graphStructureInvalid',
  v1_steps_plan: 'graphStructureInvalid',
  unknown_top_level_key: 'graphUnknownField',
  schema_version: 'graphSchemaVersion',
  nodes_not_array: 'graphNodesInvalid',
  edges_not_array: 'graphEdgesInvalid',
  node_not_object: 'graphNodeInvalid',
  node_missing_id: 'graphNodeIdRequired',
  duplicate_node_id: 'graphNodeIdDuplicate',
  node_unknown_key: 'graphUnknownField',
  unknown_node_type: 'graphNodeTypeUnknown',
  node_missing_field: 'graphRequiredParameter',
  field_not_object: 'graphObjectRequired',
  invalid_timeout: 'graphTimeoutInvalid',
  invalid_on_fail: 'graphFailureInvalid',
  invalid_retry: 'graphRetryInvalid',
  invalid_ui: 'graphPositionInvalid',
  invalid_node_name: 'graphNodeNameInvalid',
  unknown_action: 'graphActionUnknown',
  required_input: 'graphRequiredParameter',
  input_type: 'graphInputTypeInvalid',
  steps_reference: 'graphStepReferenceInvalid',
  secret_literal: 'graphSecretReferenceRequired',
  form_definition: 'graphFormDefinition',
  expression_syntax: 'graphExpressionInvalid',
  edge_not_object: 'graphEdgeInvalid',
  edge_unknown_key: 'graphUnknownField',
  invalid_edge_when: 'graphEdgeConditionInvalid',
  unknown_edge_source: 'graphEdgeSourceUnknown',
  unknown_edge_target: 'graphEdgeTargetUnknown',
  edge_missing_target: 'graphEdgeTargetRequired',
  invalid_edge_to: 'graphEdgeTargetInvalid',
  unknown_start: 'graphStartUnknown',
  unreachable_node: 'graphNodeUnreachable',
  closed_cycle: 'graphClosedCycle',
  missing_default_edge: 'graphDefaultRequired',
  multiple_default_edges: 'graphDefaultDuplicate',
  notifications_not_array: 'notificationRulesInvalid',
  too_many_notifications: 'notificationRulesLimit',
  notification_not_object: 'notificationRuleInvalid',
  notification_unknown_key: 'graphUnknownField',
  notification_missing_field: 'graphRequiredParameter',
  invalid_notification_id: 'notificationRuleInvalid',
  invalid_notification_event: 'notificationEventInvalid',
  invalid_notification_text: 'notificationTextInvalid',
  invalid_notification_recipients: 'notificationRecipientsInvalid',
  invalid_notification_channels: 'notificationChannelInvalid',
  // Коды SMTP-канала; точные имена взяты из паритетного фикстура
  // apps/worker/tests/fixtures/graph_diagnostics.json (URM-163).
  invalid_notification_smtp: 'notificationSmtpInvalid',
  notification_smtp_missing: 'notificationSmtpMissing',
  notification_smtp_unused: 'notificationSmtpUnused',
  // Пограничный код публикации (не из чистого валидатора графа): источник
  // notify.smtp по source_id не найден.
  notification_smtp_source_unavailable: 'notificationSmtpSourceUnavailable',
};

/** Localize stable diagnostic codes, never render backend message contents. */
export function graphDiagnosticLabel(code: string, language: Language = 'ru'): string {
  const key = ownEntry(GRAPH_DIAGNOSTIC_KEYS, code);
  return translate(key ?? 'graphParameterInvalid', language);
}

const ROLE_KEYS: Record<string, MessageKey> = {
  'urm-admin': 'roleAdmin',
  'urm-operator': 'roleOperator',
  'urm-readonly': 'roleReadonly',
};

export function roleLabel(role: string | null, language: Language = 'ru'): string {
  if (role === null) return translate('roleNone', language);
  const key = ownEntry(ROLE_KEYS, role);
  return key ? translate(key, language) : role;
}

const PERMISSION_KEYS: Record<string, MessageKey> = {
  'people.read': 'permissionPeopleRead',
  'people.create': 'permissionPeopleCreate',
  'people.manage': 'permissionPeopleManage',
  'people.approve': 'permissionPeopleApprove',
  'access.read': 'permissionAccessRead',
  'access.manage': 'permissionAccessManage',
  'sources.manage': 'permissionSourcesManage',
  'secrets.manage': 'permissionSecretsManage',
  'templates.publish': 'permissionTemplatesPublish',
  'runs.start': 'permissionRunsStart',
  'schedules.manage': 'permissionSchedulesManage',
  'runs.read': 'permissionRunsRead',
  'runs.cancel': 'permissionRunsCancel',
  'runs.decide': 'permissionRunsDecide',
  'runs.tools.cleanup': 'permissionRunsToolsCleanup',
  'audit.read': 'permissionAuditRead',
  'settings.manage': 'permissionSettingsManage',
  'notifications.read': 'permissionNotificationsRead',
  'mail.read': 'permissionMailRead',
};

export function permissionLabel(permission: string, language: Language = 'ru'): string {
  const key = ownEntry(PERMISSION_KEYS, permission);
  return key ? translate(key, language) : permission;
}

const PERMISSION_GROUP_KEYS: Record<string, MessageKey> = {
  people: 'permissionGroupPeople',
  access: 'permissionGroupAccess',
  sources: 'permissionGroupSources',
  secrets: 'permissionGroupSecrets',
  templates: 'permissionGroupTemplates',
  runs: 'permissionGroupRuns',
  schedules: 'permissionGroupSchedules',
  audit: 'permissionGroupAudit',
  notifications: 'permissionGroupNotifications',
  mail: 'permissionGroupMail',
  settings: 'permissionGroupSettings',
};

export function permissionGroupLabel(group: string, language: Language = 'ru'): string {
  const key = ownEntry(PERMISSION_GROUP_KEYS, group);
  return key ? translate(key, language) : translate('permissionGroupOther', language);
}

const AUDIT_ACTION_KEYS: Record<string, MessageKey> = {
  'auth.evidence': 'auditEvidence',
  'api_token.create': 'auditTokenCreate',
  'api_token.revoke': 'auditTokenRevoke',
  'settings.retention.updated': 'auditRetention',
  'run.data.cleaned': 'auditDataCleaned',
  'resource.grant.set': 'auditResourceGrant',
  'resource.grant.deleted': 'auditResourceRemoved',
  'resource.operation.running': 'auditResourceRunning',
  'resource.operation.succeeded': 'auditResourceSuccess',
  'resource.operation.failed': 'auditResourceFailed',
  'resource.operation.unknown': 'auditResourceUnknown',
  'auth.login': 'auditAuthLogin',
  'auth.local_admin.configure': 'auditLocalAdminConfigure',
  'auth.local_admin.disable': 'auditLocalAdminDisable',
  'person.create.requested': 'auditPersonCreateRequested',
  'person.create.approved': 'auditPersonCreateApproved',
  'person.create.rejected': 'auditPersonCreateRejected',
  'person.create': 'auditPersonCreate',
  'person.create.failed': 'auditPersonCreateFailed',
  'person.retire': 'auditPersonRetire',
  'person.offboarding.retry': 'auditPersonOffboardingRetry',
  'access.grant.create': 'auditAccessGrantCreate',
  'access.grant.adopt': 'accessAdopted',
  'access.grant.apply_preexisting': 'auditAccessGrantPreexisting',
  'access.grant.write_claimed': 'auditAccessWriteClaimed',
  'access.grant.renew': 'auditAccessGrantRenew',
  'access.grant.revoke': 'auditAccessGrantRevoke',
  'access.grant.cancellation_closed': 'auditAccessGrantCancellationClosed',
  'access.grant.applied': 'auditAccessGrantApplied',
  'access.grant.apply_failed': 'auditAccessGrantApplyFailed',
  'access.grant.recorded': 'auditAccessGrantRecorded',
  'access.grant.expired': 'auditAccessGrantExpired',
  'access.grant.membership_removed': 'auditAccessGrantMembershipRemoved',
  'access.grant.membership_remove_failed': 'auditAccessGrantMembershipRemoveFailed',
  'source.create': 'auditSourceCreate',
  'source.update': 'auditSourceUpdate',
  'source.delete': 'auditSourceDelete',
  'source.sync_requested': 'auditSourceSyncRequested',
  'secret.create': 'auditSecretCreate',
  'secret.delete': 'auditSecretDelete',
  'template.create': 'auditTemplateCreate',
  'template.delete': 'auditTemplateDelete',
  'form.create': 'auditFormCreate',
  'form.delete': 'auditFormDelete',
  'form.update': 'auditFormUpdate',
  'form.publish': 'auditFormPublish',
  'template.update': 'auditTemplateUpdate',
  'template.publish': 'auditTemplatePublish',
  'template.catalog.publish': 'auditTemplateCatalogPublish',
  'template.schedule.create': 'auditTemplateScheduleCreate',
  'template.schedule.update': 'auditTemplateScheduleUpdate',
  'template.schedule.delete': 'auditTemplateScheduleDelete',
  'run.cancel_requested': 'auditRunCancelRequested',
  'run.form.submit': 'auditRunFormSubmit',
  'run.decision': 'auditRunDecision',
  'run.tools.download': 'auditRunToolsDownload',
  'run.tools.cleaned': 'auditRunToolsCleaned',
  'settings.group_role_mapping.set': 'auditSettingsMappingSet',
  'settings.group_role_mapping.remove': 'auditSettingsMappingRemove',
  'settings.role.create': 'auditRoleCreate',
  'settings.role.update': 'auditRoleUpdate',
  'settings.role.delete': 'auditRoleDelete',
  'settings.group_role_mapping.bootstrap': 'auditSettingsMappingBootstrap',
  'settings.install_vars.set': 'auditSettingsInstallVarsSet',
  'settings.branding.set': 'auditBrandingSet',
  'settings.branding.reset': 'auditBrandingReset',
};

export function auditActionLabel(action: string, language: Language = 'ru'): string {
  const key = ownEntry(AUDIT_ACTION_KEYS, action);
  return translate(key ?? 'auditOther', language);
}

export function auditActionOptions(language: Language): { value: string; label: string }[] {
  return Object.entries(AUDIT_ACTION_KEYS).map(([value, key]) => ({
    value,
    label: translate(key, language),
  }));
}

/**
 * Состояние в каталоге — отдельная ось от state.
 * «Не проверено» / «неизвестно» никогда не равно «успех» или «ноль».
 */
export function directoryState(
  grant: Pick<
    AccessGrant | AccessGrantReportItem,
    'revoke_reason' | 'apply_state' | 'membership_removed_at' | 'remove_error' | 'apply_error'
  > & { state?: string },
  language: Language = 'ru',
): {
  tone: 'ok' | 'warn' | 'danger' | 'unknown';
  label: string;
  detail: string | null;
} {
  const tr = (key: MessageKey) => translate(key, language);
  const error = grant.remove_error ?? grant.apply_error;
  if (grant.revoke_reason === null) {
    switch (grant.apply_state) {
      case 'applied':
        return { tone: 'ok', label: tr('dirAdded'), detail: null };
      case 'recorded':
        return {
          tone: 'unknown',
          label: tr('dirRecordedOnly'),
          detail: tr('dirRecordedDetail'),
        };
      case 'failed':
        return { tone: 'danger', label: tr('dirWriteFailed'), detail: error };
      case 'pending':
        return { tone: 'warn', label: tr('dirWriting'), detail: null };
      default:
        return { tone: 'unknown', label: tr('dirUnknown'), detail: error };
    }
  }
  if (grant.membership_removed_at) {
    return { tone: 'ok', label: tr('dirRemoved'), detail: null };
  }
  if (grant.apply_state === 'recorded') {
    return { tone: 'unknown', label: tr('dirNothingToRemove'), detail: tr('dirNoWrite') };
  }
  if (grant.apply_state === 'failed') {
    return { tone: 'unknown', label: tr('dirNothingToRemove'), detail: error };
  }
  if (grant.remove_error) {
    return { tone: 'danger', label: tr('dirRemovalFailed'), detail: grant.remove_error };
  }
  return { tone: 'warn', label: tr('dirAwaitingRemoval'), detail: null };
}

import type { AuditEvent } from '@/api';
import type { Language } from '@/i18n/context';
import { translate, type MessageKey } from '@/i18n/messages';
import { roleLabel, workflowTypeLabel } from './vocabulary';

const uuid = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/i;
const readable = (value?: string | null) => (value && !uuid.test(value) ? value.trim() : '');

type AuditTarget =
  | { kind: 'person' | 'run'; id: string; label: string }
  | { kind: 'process'; name: string; label: string }
  | { kind: 'text'; label: string };

const systemActions = new Set([
  'template.catalog.publish',
  'settings.group_role_mapping.bootstrap',
  'person.create',
  'person.create.failed',
  'auth.local_admin.configure',
  'auth.local_admin.disable',
  'access.grant.recorded',
  'access.grant.write_claimed',
  'access.grant.expired',
  'access.grant.applied',
  'access.grant.apply_failed',
  'access.grant.apply_preexisting',
  'access.grant.membership_removed',
  'access.grant.membership_remove_failed',
]);

export function auditActor(
  { actor, action }: Pick<AuditEvent, 'actor' | 'action'>,
  language: Language,
) {
  if (!actor) return translate(systemActions.has(action) ? 'system' : 'unknown', language);
  return (
    readable(actor.display_name) || readable(actor.subject) || translate('accountLabel', language)
  );
}

function evidence(target: string, language: Language) {
  const outcome = /:outcome=(granted|denied)$/.exec(target)?.[1];
  const groups = /:group_count=(\d+):/.exec(target)?.[1];
  const result = translate(
    outcome === 'granted' ? 'auditGranted' : outcome === 'denied' ? 'auditDenied' : 'accountLabel',
    language,
  );
  return groups
    ? `${result} · ${translate('auditGroupCount', language, { count: groups })}`
    : result;
}

function resourceLabel(action: string, target: string, language: Language) {
  const parts = target.split(':');
  const grant = action.startsWith('resource.grant.');
  const operation = parts[grant ? 3 : 2]?.replace(/^access\./, '');
  const labels: Record<string, MessageKey> = {
    create: 'auditResourceCreate',
    edit: 'auditResourceEdit',
    delete: 'auditResourceDelete',
    grant: 'auditGrant',
    adopt: 'auditAdopt',
    renew: 'auditRenew',
    revoke: 'auditRevoke',
    move: 'auditMove',
    rename: 'auditRename',
    disable: 'auditDisable',
    enable: 'auditEnable',
  };
  const key = operation && Object.hasOwn(labels, operation) ? labels[operation] : undefined;
  const label = translate(key ?? (grant ? 'resourceGrantsTitle' : 'resourcesTitle'), language);
  if (!grant) return label;
  const type =
    parts[2] === 'user' ? 'accountLabel' : parts[2] === 'group' ? 'directoryGroupLabel' : null;
  return type ? `${translate(type, language)} · ${label}` : label;
}

export function auditTarget(
  event: Pick<AuditEvent, 'action' | 'target' | 'actor' | 'run_id' | 'target_label'>,
  language: Language = 'ru',
): AuditTarget {
  const { action, target } = event;
  const t = (key: MessageKey) => translate(key, language);
  const resolved = readable(event.target_label);
  const text = (label: string): AuditTarget => ({ kind: 'text', label });
  if (action === 'auth.login') return text('URM');
  if (action === 'auth.evidence') return text(evidence(target, language));
  if (action.startsWith('auth.local_admin.')) return text(t('auditLocalAccount'));
  if (action.startsWith('template.')) {
    const name = target.split('/')[0] ?? '';
    const label = resolved || readable(name) || t('processTitle');
    return name && action !== 'template.delete' ? { kind: 'process', name, label } : text(label);
  }
  if (action.startsWith('person.create')) return text(resolved || t('auditRequest'));
  if (action.startsWith('person.') && uuid.exec(target)?.[0] === target)
    return { kind: 'person', id: target, label: resolved || t('tablePerson') };
  if (action.startsWith('run.')) {
    const label = resolved
      ? workflowTypeLabel(resolved, language)
      : t(action === 'run.form.submit' ? 'formTitle' : 'runTitle');
    return event.run_id ? { kind: 'run', id: event.run_id, label } : text(label);
  }
  if (action.startsWith('access.grant.')) return text(resolved || t('settingsAccessTab'));
  if (action.startsWith('resource.'))
    return text(resolved || resourceLabel(action, target, language));
  if (action.startsWith('settings.branding.')) return text(t('brandingTitle'));
  if (action === 'settings.retention.updated') return text(t('retentionTitle'));
  if (action === 'settings.install_vars.set') return text(t('auditVariables'));
  if (action.startsWith('settings.role.') && readable(target))
    return text(roleLabel(target, language));
  if (action.startsWith('settings.group_role_mapping.') && readable(target)) {
    const separator = target.lastIndexOf('=');
    if (separator > 0 && action !== 'settings.group_role_mapping.remove')
      return text(
        `${target.slice(0, separator)} → ${roleLabel(target.slice(separator + 1), language)}`,
      );
  }
  return text(resolved || readable(target) || t('unknown'));
}

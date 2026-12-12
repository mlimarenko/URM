import type { NotificationChannel, ProcessNotificationRule } from '@/api';
import type { MessageKey } from '@/i18n/messages';
import { isSourceId } from '@/lib/sourceOptions';

export const NOTIFICATION_EVENTS = {
  'run.succeeded': 'notificationSucceeded',
  'run.failed': 'notificationFailed',
  'run.canceled': 'notificationCanceled',
} as const satisfies Record<ProcessNotificationRule['event'], MessageKey>;

/** Канонический порядок каналов: он же порядок ключей в сохранённом правиле. */
export const NOTIFICATION_CHANNELS = [
  'portal',
  'smtp',
] as const satisfies readonly NotificationChannel[];

/** Символы, запрещённые в одиночном адресе: разделители списка и заголовков. */
const EMAIL_FORBIDDEN = new Set([';', ',', '<', '>', '(', ')', '[', ']', '\\', '"']);

function hasControl(value: string, body: boolean): boolean {
  return Array.from(value).some((character) => {
    const code = character.codePointAt(0) ?? 0;
    if (body && [9, 10].includes(code)) return false;
    return code < 32 || (code >= 127 && code <= 159);
  });
}

/** Выбранные каналы правила в каноническом порядке; отсутствие канала — портал. */
export function nextNotificationRuleId(rules: readonly ProcessNotificationRule[]): string {
  const ids = new Set(rules.map((rule) => rule.id));
  let sequence = rules.length + 1;
  while (ids.has(`notice_${String(sequence)}`)) sequence++;
  return `notice_${String(sequence)}`;
}

export function selectedNotificationChannels(rule: ProcessNotificationRule): NotificationChannel[] {
  const channels = rule.channels ?? ['portal'];
  return NOTIFICATION_CHANNELS.filter((channel) => channels.includes(channel));
}

/**
 * Разбор многострочного ввода: одна строка — один адрес. Пустые строки
 * отбрасываются, непустые сохраняются как есть — неверный адрес остаётся в
 * черновике и получает явную ошибку, а не тихо исчезает.
 */
export function parseNotificationEmails(value: string): string[] {
  return value
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
}

/** Канонизация адреса: только обрезка краёв, значение не переписывается. */
function normalizeNotificationEmail(value: string): string {
  return value.trim();
}

/**
 * Консервативная проверка одного адреса по правилам бэкенда: обрезка краёв,
 * не длиннее 254 символов, без пробелов и управляющих символов, без
 * разделителей списка и заголовков, ровно один `@`, локальная часть до 64
 * символов и домен с точкой. Канонизация — только обрезка краёв.
 */
export function isNotificationEmail(value: string): boolean {
  const address = value.trim();
  if (!address) return false;
  if (Array.from(address).length > 254) return false;
  if (hasControl(address, false) || /\s/.test(address)) return false;
  if (Array.from(address).some((character) => EMAIL_FORBIDDEN.has(character))) return false;
  const at = address.indexOf('@');
  if (at <= 0 || at !== address.lastIndexOf('@')) return false;
  const local = address.slice(0, at);
  const domain = address.slice(at + 1);
  if (
    local.length > 64 ||
    local.startsWith('.') ||
    local.endsWith('.') ||
    local.includes('..') ||
    !/^[a-zA-Z0-9!#$%&'*+\-/=?^_`{|}~.]+$/.test(local)
  )
    return false;
  return (
    domain.includes('.') &&
    domain
      .split('.')
      .every(
        (label) => label.length <= 63 && /^[a-zA-Z0-9](?:[a-zA-Z0-9-]*[a-zA-Z0-9])?$/.test(label),
      )
  );
}

/** Текст правила: выражения, допустимые длины и управляющие символы. */
function textProblem(rule: ProcessNotificationRule): MessageKey | null {
  if ([rule.subject, rule.body].some((value) => /\{\{|\{%/.test(value)))
    return 'notificationExpressionsUnsupported';
  if (
    !rule.subject.trim() ||
    Array.from(rule.subject).length > 160 ||
    hasControl(rule.subject, false)
  )
    return 'notificationInvalidSubject';
  if (Array.from(rule.body).length > 4000 || hasControl(rule.body, true))
    return 'notificationInvalidBody';
  return null;
}

/** Аудитория портала: лимит, валидность и непустой состав при выключенном инициаторе. */
function portalRecipientsProblem(rule: ProcessNotificationRule): MessageKey | null {
  const recipients = rule.recipients?.principal_ids ?? [];
  if (recipients.length > 100) return 'notificationRecipientsLimit';
  if (
    recipients.some((id) => !isSourceId(id)) ||
    new Set(recipients.map((id) => id.toLowerCase())).size !== recipients.length
  )
    return 'notificationRecipientsInvalid';
  if (rule.recipients?.initiator === false && !recipients.length) return 'notificationNoRecipients';
  return null;
}

/** SMTP-канал: закреплённый источник и уникальные явные адреса. */
function smtpRecipientsProblem(rule: ProcessNotificationRule): MessageKey | null {
  if (!isSourceId(rule.smtp?.source_id ?? '')) return 'notificationSmtpSourceRequired';
  const addresses = rule.smtp?.recipients ?? [];
  if (!addresses.length) return 'notificationSmtpRecipientsRequired';
  if (addresses.length > 100) return 'notificationSmtpRecipientsLimit';
  const seen = new Set<string>();
  for (const address of addresses) {
    const key = address.trim().toLowerCase();
    if (!isNotificationEmail(address) || seen.has(key)) return 'notificationSmtpRecipientsInvalid';
    seen.add(key);
  }
  return null;
}

export function notificationRuleProblem(rule: ProcessNotificationRule): MessageKey | null {
  const channels = selectedNotificationChannels(rule);
  return (
    textProblem(rule) ??
    (channels.length ? null : 'notificationChannelNone') ??
    (channels.includes('portal') ? portalRecipientsProblem(rule) : null) ??
    (channels.includes('smtp') ? smtpRecipientsProblem(rule) : null) ??
    null
  );
}

/**
 * Правило в каноническом виде перед публикацией: выключенный канал не оставляет
 * ключей. Выключенный портал сериализуется как пустая аудитория, чтобы
 * черновой principal_ids не превратился в адреса SMTP; выключенный SMTP —
 * удалён целиком. Порядок каналов фиксирован.
 */
export function normalizeNotificationRule(rule: ProcessNotificationRule): ProcessNotificationRule {
  const channels = selectedNotificationChannels(rule);
  const normalized: ProcessNotificationRule = { ...rule, channels: [...channels] };
  if (channels.includes('portal')) {
    normalized.recipients = {
      initiator: rule.recipients?.initiator ?? true,
      principal_ids: rule.recipients?.principal_ids ?? [],
    };
  } else {
    normalized.recipients = { initiator: false, principal_ids: [] };
  }
  if (channels.includes('smtp')) {
    normalized.smtp = {
      source_id: rule.smtp?.source_id ?? '',
      recipients: (rule.smtp?.recipients ?? [])
        .map(normalizeNotificationEmail)
        .filter((address) => address.length > 0),
    };
  } else {
    delete normalized.smtp;
  }
  return normalized;
}
